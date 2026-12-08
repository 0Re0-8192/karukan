//! Model dispatch and the conversion cache in front of it.
//!
//! Every model call in the engine goes through here: strategy dispatch,
//! the per-computation cache, and the split conversion that Space's
//! mixed list and the AI view share.

use std::collections::HashSet;
use std::time::Instant;

use karukan_engine::kanji::KanjiError;
use tracing::{debug, warn};

use super::*;

impl InputMethodEngine {
    /// Kana-kanji conversion via the model(s). Every model call goes through
    /// the conversion cache, so re-running unchanged chunks is free.
    ///
    /// `api_context` is the left context fed to the model. The persona
    /// (`config.persona`, already normalized by `with_config`) is prepended
    /// to it here as `{persona} {ctx}`, so it reads as preceding text: the
    /// space keeps it from fusing with the context into one word
    /// (「プログラミング今日は」). This is the single model entry point, so
    /// live chunks and Space conversion both carry it and it lands in the
    /// cache key.
    ///
    /// Kana-free readings skip the model entirely: it hallucinates on
    /// symbol/alphabet-only input (rewriters cover those).
    pub(super) fn run_kana_kanji_conversion(
        &mut self,
        reading: &str,
        api_context: &str,
        num_candidates: usize,
        budget: Budget,
    ) -> Vec<String> {
        if !karukan_engine::contains_kana(reading) {
            return vec![];
        }
        let lctx = if self.config.persona.is_empty() {
            api_context.to_string()
        } else {
            format!("{} {}", self.config.persona, api_context)
        };
        let api_context = lctx.as_str();
        let strategy = self.determine_strategy(reading, num_candidates);
        let rerank_active = self.is_rerank_active(budget);
        let effective_strategy = if rerank_active && budget == Budget::Live {
            match strategy {
                ConversionStrategy::MainModelOnly => ConversionStrategy::MainModelBeam {
                    beam_width: self.config.beam_width.clamp(2, 4),
                },
                ConversionStrategy::LightModelOnly => ConversionStrategy::LightModelBeam {
                    beam_width: self.config.beam_width.clamp(2, 4),
                },
                other => other,
            }
        } else {
            strategy.clone()
        };
        let katakana = karukan_engine::hiragana_to_katakana(reading);

        debug!(
            "convert: reading=\"{}\" api_context=\"{}\" candidates={} strategy={:?}",
            reading, api_context, num_candidates, effective_strategy
        );

        let start = Instant::now();
        // Each arm yields the candidates, optional beam scores for zero-cost
        // rerank gating, plus the main model's *greedy* latency when it
        // actually ran — the only measurement the adaptive gate may act on.
        let (mut candidates, fast_scores, main_ms) = match &effective_strategy {
            ConversionStrategy::ParallelBeam { beam_width } => {
                self.run_parallel_beam(&katakana, api_context, *beam_width, budget)
            }
            ConversionStrategy::LightModelOnly => {
                let (cands, _, _) =
                    self.cached_convert(ModelRole::Light, 1, &katakana, api_context, budget);
                (cands, None, None)
            }
            ConversionStrategy::LightModelBeam { beam_width } => {
                let (cands, scores, _) = self.cached_convert(
                    ModelRole::Light,
                    *beam_width,
                    &katakana,
                    api_context,
                    budget,
                );
                (cands, scores, None)
            }
            ConversionStrategy::MainModelOnly => {
                let (cands, _, ms) =
                    self.cached_convert(ModelRole::Main, 1, &katakana, api_context, budget);
                (cands, None, ms)
            }
            ConversionStrategy::MainModelBeam { beam_width } => {
                let (cands, scores, _) = self.cached_convert(
                    ModelRole::Main,
                    *beam_width,
                    &katakana,
                    api_context,
                    budget,
                );
                (cands, scores, None)
            }
        };

        let mut model_name = self.model_name_for(&effective_strategy);
        self.metrics.rerank_applied = false;
        if rerank_active && candidates.len() >= 2 {
            let fast_role = match &effective_strategy {
                ConversionStrategy::LightModelOnly | ConversionStrategy::LightModelBeam { .. } => {
                    ModelRole::Light
                }
                _ => ModelRole::Main,
            };
            if let Some(rr_name) = self.maybe_selective_rerank(
                fast_role,
                &katakana,
                api_context,
                budget,
                fast_scores,
                &mut candidates,
            ) {
                model_name = format!("{model_name}+{rr_name}");
                self.metrics.rerank_applied = true;
            }
        }
        if num_candidates == 1 && candidates.len() > 1 {
            candidates.truncate(1);
        }

        self.metrics.conversion_ms = start.elapsed().as_millis() as u64;
        if let Some(ms) = main_ms {
            self.update_adaptive_model_flag(ms);
        }
        self.metrics.model_name = model_name;

        candidates
    }

    /// One model computation, served from the cache when possible. Returns
    /// the candidates, optional beam scores (when `beam_width > 1` ran fresh),
    /// and the inference time — `None` when nothing ran (a cache hit, a
    /// resting model, or no such model loaded).
    ///
    /// The call runs against the overload guard's deadline for `budget`; one
    /// cut off at it comes back empty, and one that ends past it either way
    /// rests the model.
    ///
    /// Empty results are not cached: they mean a conversion error or an
    /// overrun, and pinning one would keep replaying the failure.
    fn cached_convert(
        &mut self,
        model: ModelRole,
        beam_width: usize,
        katakana: &str,
        lctx: &str,
        budget: Budget,
    ) -> (Vec<String>, Option<Vec<f32>>, Option<u64>) {
        // The lookup comes before everything else: a hit needs no model,
        // so it is served while the model rests too.
        if let Some(candidates) = self.cached_result(model, beam_width, katakana, lctx) {
            debug!("convert: cache hit {:?} beam={}", model, beam_width);
            return (candidates, None, None);
        }
        let start = Instant::now();
        if self.guard.is_resting(model, start) {
            debug!("convert: {:?} model is resting, skipped", model);
            return (Vec::new(), None, None);
        }
        let Some(converter) = self.converter_for(model) else {
            return (Vec::new(), None, None);
        };
        let key = Self::cache_key(model, beam_width, katakana, lctx);
        let deadline = self.guard.deadline(start, budget);
        let scored_result = converter.convert_scored_within(katakana, lctx, beam_width, deadline);
        let finished = Instant::now();
        let elapsed = finished.duration_since(start).as_millis() as u64;
        let (texts_res, raw_scores) = match scored_result {
            Ok(pairs) => {
                let (texts, scores): (Vec<String>, Vec<f32>) = pairs.into_iter().unzip();
                (Ok(texts), (beam_width > 1).then_some(scores))
            }
            Err(e) => (Err(e), None),
        };
        let candidates = self.settle_model_call(model, texts_res, deadline, finished);
        if !candidates.is_empty() {
            self.conversion_cache.insert(key, candidates.clone());
        }
        (candidates, raw_scores, Some(elapsed))
    }

    /// Reduce a model call that ended at `finished` to its candidates,
    /// telling the overload guard how it went: an overrun rests the model, a
    /// call that finished in time clears whatever rest it was coming back
    /// from. A call that returned its answer past `deadline` is an overrun
    /// too — the answer is kept, the model rests. Any other failure yields
    /// no candidates, as it always has.
    fn settle_model_call(
        &mut self,
        model: ModelRole,
        result: Result<Vec<String>, KanjiError>,
        deadline: Option<Instant>,
        finished: Instant,
    ) -> Vec<String> {
        match result {
            Ok(candidates) => {
                self.guard.settle(model, deadline, finished);
                if self.guard.is_resting(model, finished) {
                    warn!(
                        "convert: {:?} model answered past its time budget, resting it",
                        model
                    );
                }
                candidates
            }
            Err(KanjiError::Timeout) => {
                warn!(
                    "convert: {:?} model overran its time budget, resting it",
                    model
                );
                self.guard.overran(model, finished);
                Vec::new()
            }
            Err(e) => {
                debug!("convert: {:?} model failed: {e}", model);
                Vec::new()
            }
        }
    }

    /// Cached result for a computation, if any.
    ///
    /// A light-model request also accepts the main model's entry for the same
    /// reading and beam width: the main model is the better of the two, so
    /// substituting it can only improve the result, and it costs no
    /// inference. This is what keeps a latency downgrade from re-running
    /// every chunk the main model had already converted — backspacing
    /// through a word after the downgrade stays free. Never the reverse: a
    /// main-model request must not be served a light-model result.
    pub(super) fn cached_result(
        &mut self,
        model: ModelRole,
        beam_width: usize,
        katakana: &str,
        lctx: &str,
    ) -> Option<Vec<String>> {
        let key = Self::cache_key(model, beam_width, katakana, lctx);
        if let Some(candidates) = self.conversion_cache.get(&key) {
            return Some(candidates);
        }
        if model == ModelRole::Light {
            let main_key = Self::cache_key(ModelRole::Main, beam_width, katakana, lctx);
            return self.conversion_cache.get(&main_key);
        }
        None
    }

    fn cache_key(
        model: ModelRole,
        beam_width: usize,
        katakana: &str,
        lctx: &str,
    ) -> ConversionCacheKey {
        ConversionCacheKey {
            katakana: katakana.to_string(),
            lctx: lctx.to_string(),
            model,
            beam_width,
        }
    }

    fn converter_for(&self, model: ModelRole) -> Option<&KanaKanjiConverter> {
        match model {
            ModelRole::Main => self.converters.kanji.as_ref(),
            ModelRole::Light => self.converters.light_kanji.as_ref(),
            ModelRole::Rerank => self.converters.rerank_kanji.as_ref(),
        }
    }

    fn is_rerank_active(&self, budget: Budget) -> bool {
        if self.converters.rerank_kanji.is_none() || self.config.rerank_tau <= 0.0 {
            return false;
        }
        match self.config.rerank_mode {
            crate::config::settings::RerankMode::Off => false,
            crate::config::settings::RerankMode::Space => budget == Budget::Space,
            crate::config::settings::RerankMode::All => true,
        }
    }

    /// Selective 2-stage rerank: uses precomputed beam scores (zero extra fast
    /// inference) or falls back to `score_candidates_within`, and if
    /// `top1 - top2 < rerank_tau`, invokes `rerank_kanji` under the
    /// `OverloadGuard` budget and blends scores `(1 - w)*fast + w*rerank`.
    /// Returns the rerank model display name if reranking ran.
    fn maybe_selective_rerank(
        &mut self,
        fast_role: ModelRole,
        katakana: &str,
        lctx: &str,
        budget: Budget,
        precomputed_fast_scores: Option<Vec<f32>>,
        candidates: &mut Vec<String>,
    ) -> Option<String> {
        if candidates.len() < 2 {
            return None;
        }
        let head_len = candidates.len().min(4);
        let cache_key = Self::cache_key(ModelRole::Rerank, head_len, katakana, lctx);
        if let Some(cached) = self.conversion_cache.get(&cache_key) {
            let rr_name = self
                .converters
                .rerank_kanji
                .as_ref()
                .map(|c| c.model_display_name().to_string())?;
            let tail: Vec<String> = candidates
                .iter()
                .filter(|c| !cached.contains(c))
                .cloned()
                .collect();
            *candidates = cached.into_iter().chain(tail).collect();
            return Some(rr_name);
        }

        let now = Instant::now();
        if self.guard.is_resting(ModelRole::Rerank, now) {
            debug!("rerank: Rerank model is resting, skipped");
            return None;
        }

        let head: Vec<String> = candidates.iter().take(head_len).cloned().collect();
        let fast_scores = match precomputed_fast_scores {
            Some(scores) if scores.len() >= head_len => scores[..head_len].to_vec(),
            _ => {
                let deadline = self.guard.deadline(now, budget);
                let fast_conv = self
                    .converter_for(fast_role)
                    .or(self.converters.kanji.as_ref())?;
                fast_conv
                    .score_candidates_within(katakana, lctx, &head, deadline)
                    .ok()?
            }
        };
        if !should_trigger_rerank(&fast_scores, self.config.rerank_tau) {
            debug!("rerank: skipped (margin >= tau={})", self.config.rerank_tau);
            return None;
        }

        let rr_start = Instant::now();
        let rr_deadline = self.guard.deadline(rr_start, budget);
        let (rr_res, rr_name) = {
            let rr_conv = self.converters.rerank_kanji.as_ref()?;
            (
                rr_conv.score_candidates_within(katakana, lctx, &head, rr_deadline),
                rr_conv.model_display_name().to_string(),
            )
        };
        let finished = Instant::now();
        let rr_scores = match rr_res {
            Ok(scores) => {
                self.guard.settle(ModelRole::Rerank, rr_deadline, finished);
                if self.guard.is_resting(ModelRole::Rerank, finished) {
                    warn!("rerank: Rerank model answered past its time budget, resting it");
                }
                scores
            }
            Err(KanjiError::Timeout) => {
                warn!("rerank: Rerank model overran its time budget, resting it");
                self.guard.overran(ModelRole::Rerank, finished);
                return None;
            }
            Err(e) => {
                debug!("rerank: Rerank model failed: {e}");
                return None;
            }
        };

        let reordered =
            blend_rerank_order(&head, &fast_scores, &rr_scores, self.config.rerank_weight);
        debug!(
            "rerank: fired ({} -> {}, {}ms)",
            head[0],
            reordered[0],
            finished.duration_since(rr_start).as_millis()
        );
        self.conversion_cache.insert(cache_key, reordered.clone());
        let tail: Vec<String> = candidates.iter().skip(head_len).cloned().collect();
        *candidates = reordered.into_iter().chain(tail).collect();
        Some(rr_name)
    }

    /// ParallelBeam: main greedy and light beam at the same time, merged.
    /// Both halves are ordinary cached computations, so each is served from
    /// the cache when live typing or another strategy already ran it, and
    /// only the missing halves are spawned — and of those, only the ones
    /// whose model is not resting. Returns the merged candidates, optional
    /// beam scores aligned to the merged head, and the main half's latency.
    fn run_parallel_beam(
        &mut self,
        katakana: &str,
        lctx: &str,
        beam_width: usize,
        budget: Budget,
    ) -> (Vec<String>, Option<Vec<f32>>, Option<u64>) {
        let main_key = Self::cache_key(ModelRole::Main, 1, katakana, lctx);
        let light_key = Self::cache_key(ModelRole::Light, beam_width, katakana, lctx);
        let cached_main = self.cached_result(ModelRole::Main, 1, katakana, lctx);
        let cached_light = self.cached_result(ModelRole::Light, beam_width, katakana, lctx);
        let (Some(main_converter), Some(light_converter)) = (
            self.converter_for(ModelRole::Main),
            self.converter_for(ModelRole::Light),
        ) else {
            return (Vec::new(), None, None);
        };

        let start = Instant::now();
        let run_main = cached_main.is_none() && !self.guard.is_resting(ModelRole::Main, start);
        let run_light = cached_light.is_none() && !self.guard.is_resting(ModelRole::Light, start);
        // Both halves answer the one request, so both get its budget.
        let deadline = self.guard.deadline(start, budget);

        let (computed_main, computed_light) = std::thread::scope(|s| {
            let h_main = run_main.then(|| {
                s.spawn(|| {
                    let result = main_converter.convert_within(katakana, lctx, 1, deadline);
                    (result, Instant::now())
                })
            });
            let h_light = run_light.then(|| {
                s.spawn(|| {
                    let result =
                        light_converter.convert_scored_within(katakana, lctx, beam_width, deadline);
                    (result, Instant::now())
                })
            });
            // A half that panicked is a half with no candidates. Each half
            // carries the instant it ended: joining waits for the slower
            // one, and that wait must not count against the faster.
            (
                h_main.map(|h| h.join().unwrap_or_else(|_| (Ok(Vec::new()), start))),
                h_light.map(|h| h.join().unwrap_or_else(|_| (Ok(Vec::new()), start))),
            )
        });

        let (main_top1, main_ms) = match computed_main {
            Some((result, finished)) => {
                let elapsed = finished.duration_since(start).as_millis() as u64;
                let result = self.settle_model_call(ModelRole::Main, result, deadline, finished);
                if !result.is_empty() {
                    self.conversion_cache.insert(main_key, result.clone());
                }
                (result, Some(elapsed))
            }
            None => (cached_main.unwrap_or_default(), None),
        };
        let (light, light_scored) = match computed_light {
            Some((scored_res, finished)) => {
                let (texts_res, scored) = match scored_res {
                    Ok(pairs) => {
                        let texts: Vec<String> = pairs.iter().map(|(t, _)| t.clone()).collect();
                        (Ok(texts), Some(pairs))
                    }
                    Err(e) => (Err(e), None),
                };
                let result = self.settle_model_call(ModelRole::Light, texts_res, deadline, finished);
                if !result.is_empty() {
                    self.conversion_cache.insert(light_key, result.clone());
                }
                (result, scored)
            }
            None => (cached_light.unwrap_or_default(), None),
        };

        let merged = Self::merge_candidates_dedup(main_top1, light, beam_width);
        let head_len = merged.len().min(4);
        let aligned_scores = light_scored.and_then(|pairs| {
            let mut out = Vec::with_capacity(head_len);
            for cand in merged.iter().take(head_len) {
                let score = pairs.iter().find(|(t, _)| t == cand)?.1;
                out.push(score);
            }
            Some(out)
        });

        (merged, aligned_scores, main_ms)
    }

    /// Display name of the model(s) a strategy dispatches to.
    fn model_name_for(&self, strategy: &ConversionStrategy) -> String {
        let main = self
            .converters
            .kanji
            .as_ref()
            .map(|c| c.model_display_name().to_string())
            .unwrap_or_default();
        let light = self
            .converters
            .light_kanji
            .as_ref()
            .map(|c| c.model_display_name().to_string());
        match strategy {
            ConversionStrategy::ParallelBeam { .. } => {
                format!("{}+{}", main, light.unwrap_or_default())
            }
            ConversionStrategy::LightModelOnly | ConversionStrategy::LightModelBeam { .. } => {
                light.unwrap_or(main)
            }
            ConversionStrategy::MainModelOnly | ConversionStrategy::MainModelBeam { .. } => main,
        }
    }

    /// Merge two candidate lists, primary first, dropping duplicates.
    pub(super) fn merge_candidates_dedup(
        primary: Vec<String>,
        secondary: Vec<String>,
        max_candidates: usize,
    ) -> Vec<String> {
        let mut seen = HashSet::new();
        primary
            .into_iter()
            .chain(secondary)
            .filter(|c| seen.insert(c.clone()))
            .take(max_candidates)
            .collect()
    }

    /// the cost stays bounded however long the reading grows. An empty
    /// result means "the model produced nothing"; a candidate equal to the
    /// reading is a real answer (kana-only words convert to themselves).
    pub(super) fn model_candidates(&mut self, reading: &str, num_candidates: usize) -> Vec<String> {
        if !karukan_engine::contains_kana(reading) {
            return Vec::new();
        }
        let base_ctx = self.truncate_context_for_api();
        let chars: Vec<char> = reading.chars().collect();
        let span_start = self.beam_span_start(&chars);
        let prefix = self.convert_on_chunk_grid(&chars[..span_start], &base_ctx);

        // Nothing to beam (the reading ends outside Japanese): the grid
        // conversion is the only candidate.
        if span_start >= chars.len() {
            return if prefix == reading {
                // Nothing converted, so there is no model answer here.
                Vec::new()
            } else {
                vec![prefix]
            };
        }

        // The span is the last chunk, so its main-model greedy is exactly
        // what the whole-reading grid would compute for it: `prefix` plus
        // that greedy IS the head, no separate pass. ParallelBeam runs it
        // alongside the light beam and puts it first, so the head costs no
        // extra wall time instead of a serial conversion before the beam.
        let span: String = chars[span_start..].iter().collect();
        // blanks at the span's ends stay out of the model, as on the grid
        let (lead, core, trail) = super::chunk::split_blanks(&span);
        let lctx = self.lctx_for(&base_ctx, &format!("{prefix}{lead}"));
        // An empty beam means the model produced nothing (unavailable, or a
        // conversion error), which is what "no model suggestion" means to
        // the callers. A beam that returns the reading unchanged is a real
        // answer — words that stay in kana (きゃりーぱみゅぱみゅ) convert to
        // themselves — so it rides like any other candidate.
        self.run_kana_kanji_conversion(core, &lctx, num_candidates, Budget::Space)
            .into_iter()
            .map(|tail| format!("{prefix}{lead}{tail}{trail}"))
            .collect()
    }

    /// Start of the beam span: the trailing Japanese chunks fitting
    /// `beam_chars`, at least the last one. Only a grid boundary will do —
    /// cutting anywhere else leaves a prefix live conversion never
    /// converted, which costs an extra inference and shows a seam the user
    /// never saw, and could feed a digit run to the model.
    pub(super) fn beam_span_start(&self, chars: &[char]) -> usize {
        self.trailing_chunks_start(chars, self.config.beam_chars)
    }

    /// Score a small set of candidate surfaces against `(reading, left_context)`
    /// using the active converter's single-prefill scorer within a tight 30 ms
    /// deadline so dictionary reranking never stalls typing.
    pub(super) fn score_dict_candidates(
        &self,
        reading: &str,
        candidates: &[String],
    ) -> Option<Vec<f32>> {
        if candidates.is_empty() || !karukan_engine::contains_kana(reading) {
            return None;
        }
        let converter = self
            .converters
            .kanji
            .as_ref()
            .or(self.converters.light_kanji.as_ref())?;
        let base_ctx = self.truncate_context_for_api();
        let lctx = if self.config.persona.is_empty() {
            base_ctx
        } else {
            format!("{} {}", self.config.persona, base_ctx)
        };
        let deadline = Some(Instant::now() + std::time::Duration::from_millis(30));
        converter
            .score_candidates_within(reading, &lctx, candidates, deadline)
            .ok()
    }
}

pub(super) fn should_trigger_rerank(fast_scores: &[f32], tau: f32) -> bool {
    if fast_scores.len() < 2 || tau <= 0.0 {
        return false;
    }
    let mut sorted: Vec<f32> = fast_scores.iter().copied().filter(|s| s.is_finite()).collect();
    if sorted.len() < 2 {
        return false;
    }
    sorted.sort_by(|a, b| b.total_cmp(a));
    (sorted[0] - sorted[1]) < tau
}

pub(super) fn blend_rerank_order(
    cands: &[String],
    fast_scores: &[f32],
    rerank_scores: &[f32],
    weight: f32,
) -> Vec<String> {
    let w = weight.clamp(0.0, 1.0);
    let mut indexed: Vec<(usize, f32)> = cands
        .iter()
        .enumerate()
        .map(|(i, _)| {
            let f = fast_scores.get(i).copied().unwrap_or(f32::NEG_INFINITY);
            let r = rerank_scores.get(i).copied().unwrap_or(f32::NEG_INFINITY);
            let score = if f.is_finite() && r.is_finite() {
                (1.0 - w) * f + w * r
            } else {
                f32::NEG_INFINITY
            };
            (i, score)
        })
        .collect();
    indexed.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    indexed.into_iter().map(|(i, _)| cands[i].clone()).collect()
}

#[cfg(test)]
mod rerank_tests {
    use super::*;

    #[test]
    fn trigger_margin_respects_tau() {
        assert!(should_trigger_rerank(&[-1.0, -2.0, -5.0], 1.5));
        assert!(!should_trigger_rerank(&[-1.0, -3.0, -5.0], 1.5));
        assert!(!should_trigger_rerank(&[-1.0], 1.5));
        assert!(!should_trigger_rerank(&[-1.0, -1.2], 0.0));
    }

    #[test]
    fn blend_order_combines_fast_and_rerank() {
        let cands = vec!["解放".to_string(), "快方".to_string(), "開放".to_string()];
        let fast = vec![-2.0, -2.5, -4.0];
        let rerank = vec![-3.2, -1.5, -4.5];
        // w = 0.7: 解放 = -2.84, 快方 = -1.80 -> 快方 wins!
        let out = blend_rerank_order(&cands, &fast, &rerank, 0.7);
        assert_eq!(out[0], "快方");
        assert_eq!(out[1], "解放");
    }
}
