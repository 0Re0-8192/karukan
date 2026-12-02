//! Live-conversion chunking of the composing buffer.
//!
//! Splitting bounds each model call and freezes settled text: once a
//! boundary is behind the caret that chunk's reading and lctx stop
//! changing, so it stays a cache hit and its display no longer flickers.
//! The user-facing rationale is `docs/chunking.md`.
//!
//! Every keystroke re-chunks the whole buffer from scratch. The conversion
//! cache turns unchanged chunks into lookups, so only chunks whose reading
//! or left context actually changed reach the model.
//!
//! Where the boundaries fall is [`split`], which knows nothing of the
//! engine.
mod split;

use tracing::debug;

use split::{ChunkLimits, group_chunks};

pub(super) use split::is_japanese;

use super::*;

impl InputMethodEngine {
    /// Auto-suggest over the composing buffer via [`Self::convert_chunks`],
    /// storing the chunks for display. Returns the concatenated conversion,
    /// or `None` when it equals the raw reading (no useful suggestion).
    /// Input no longer than one chunk — the common case — is a single
    /// whole-buffer model call.
    pub(super) fn chunked_auto_suggest(&mut self) -> Option<String> {
        let full_reading = self.input_buf.reading();
        if full_reading.is_empty() {
            self.chunks.clear();
            return None;
        }
        let text: Vec<char> = full_reading.chars().collect();
        let base_ctx = self.truncate_context_for_api();

        self.place_cuts(&text, &base_ctx);
        let chunks = self.convert_chunks(&text, &base_ctx);
        let combined: String = chunks.iter().map(|c| c.converted.as_str()).collect();

        self.chunks = chunks;
        self.log_chunk_state("convert");

        (combined != full_reading).then_some(combined)
    }

    /// The single implementation of the chunk-grid conversion: split with
    /// [`group_chunks`], each chunk built with the converted text of the
    /// preceding chunks as its left context. Live conversion and the
    /// explicit conversion's grid replay share it, so the two can never
    /// disagree about where the boundaries are.
    fn convert_chunks(&mut self, chars: &[char], base_ctx: &str) -> Vec<ComposingChunk> {
        let groups = self.split_chunks(chars);
        // A kept candidate (the bake) is a surface, not a reading: given to
        // the model again it comes back rewritten (「サンテん」 as 「さんてん」),
        // undoing the choice. It passes through and is left context for
        // what follows.
        let settled = self.settled_prefix_len(chars.len());
        let mut chunks: Vec<ComposingChunk> = Vec::new();
        let mut combined = String::new();
        let mut at = 0usize;
        for reading in groups {
            let len = reading.chars().count();
            let new = if at + len <= settled {
                ComposingChunk {
                    converted: reading.clone(),
                    reading,
                    from_model: false,
                }
            } else {
                self.convert_new_chunk(reading, base_ctx, &combined)
            };
            at += len;
            combined.push_str(&new.converted);
            chunks.push(new);
        }
        chunks
    }

    /// Start of the trailing run of Japanese chunks that fits `budget`
    /// chars, always at least the last chunk. Snapped to chunk boundaries,
    /// so a digit or symbol run is never swallowed into the span, and a
    /// manual break is a wall: the user froze everything left of it.
    pub(super) fn trailing_chunks_start(&self, chars: &[char], budget: usize) -> usize {
        let chunks = self.split_chunks(chars);
        let walls = self.chunk_walls(chars.len());
        let mut start = chars.len();
        let mut taken = 0;
        for chunk in chunks.iter().rev() {
            // A chunk with no Japanese has nothing to convert and must never
            // reach the model, so it walls the span off — including when it
            // is the last chunk, which then leaves the span empty.
            if !chunk.chars().any(is_japanese) {
                break;
            }
            let len = chunk.chars().count();
            if taken > 0 && taken + len > budget {
                break;
            }
            taken += len;
            start -= len;
            if walls.contains(&start) {
                break;
            }
        }
        start
    }

    /// How much of `chars` is a kept candidate, held out of the model.
    fn settled_prefix_len(&self, chars_len: usize) -> usize {
        self.input_buf.settled_prefix_len().min(chars_len)
    }

    /// Positions nothing may span: the manual breaks, plus the end of a kept
    /// candidate. A chunk never straddles a wall and the beam span stops at
    /// one, so a kept candidate stays a chunk of its own and nothing to its
    /// right pulls it back into the model.
    fn chunk_walls(&self, len: usize) -> Vec<usize> {
        let settled = self.settled_prefix_len(len);
        if settled == 0 || settled >= len {
            return self.chunk_breaks.clone();
        }
        let mut walls = self.chunk_breaks.clone();
        walls.push(settled);
        walls.sort_unstable();
        walls.dedup();
        walls
    }

    /// Split `chars` with the engine's configured rules. The single place
    /// the settings, the manual breaks and the kept cuts meet
    /// [`group_chunks`], so a new rule reaches every caller at once.
    fn split_chunks(&self, chars: &[char]) -> Vec<String> {
        group_chunks(
            chars,
            self.chunk_limits(),
            &self.chunk_boundaries(chars.len()),
        )
    }

    fn chunk_limits(&self) -> ChunkLimits {
        ChunkLimits {
            chars: self.chunk_chars(),
            symbols: self.config.chunk_symbols,
            digits: self.config.chunk_digits,
            alphabets: self.config.chunk_alphabets,
        }
    }

    /// Every boundary given to the split: the walls and the kept cuts.
    fn chunk_boundaries(&self, len: usize) -> Vec<usize> {
        let mut at = self.chunk_walls(len);
        at.extend(self.auto_breaks.iter().copied().filter(|&b| b < len));
        at.sort_unstable();
        at.dedup();
        at
    }

    /// Where a chunk first runs over the length cap, choose its end and keep
    /// it ([`split::choose_cut`]): the last word start in the conversion of
    /// its first `chunk_chars` chars, so the word the cap would cut through
    /// goes whole into the next chunk instead of reaching the model in two
    /// halves (単なる長期 came out 単なる知ょうき, 匹敵 ひってき). That
    /// conversion is the one the previous keystroke made of the same text
    /// and left context, so it is a cache hit; it is decided once, so a later
    /// answer of the model (a tie, a rest, an eviction) never moves the cut
    /// and reconverts everything after it.
    fn place_cuts(&mut self, chars: &[char], base_ctx: &str) {
        let cap = self.chunk_chars();
        // each round keeps one more cut, so this many always ends it
        for _ in 0..chars.len() {
            let groups = split::group_chunks_capped(
                chars,
                self.chunk_limits(),
                &self.chunk_boundaries(chars.len()),
            );
            let settled = self.settled_prefix_len(chars.len());
            let mut combined = String::new();
            let mut at = 0usize;
            let mut cut = None;
            for (reading, capped) in groups {
                let len = reading.chars().count();
                if capped && at + len > settled && at + cap < chars.len() {
                    // a cut kept before an edit that still ends this chunk
                    let min = split::min_cut(cap);
                    if let Some(&hint) = self
                        .cut_hints
                        .iter()
                        .rev()
                        .find(|&&h| h >= at + min && h <= at + cap && split::can_open(chars, h))
                    {
                        cut = Some(hint);
                        break;
                    }
                    let window: String = chars[at..at + cap].iter().collect();
                    let converted = self.convert_new_chunk(window.clone(), base_ctx, &combined);
                    let starts = super::align::word_starts(&window, &converted.converted);
                    cut = Some(at + split::choose_cut(&chars[at..], cap, &starts));
                    break;
                }
                let converted = if at + len <= settled {
                    reading
                } else {
                    self.convert_new_chunk(reading, base_ctx, &combined)
                        .converted
                };
                combined.push_str(&converted);
                at += len;
            }
            let Some(cut) = cut else { break };
            debug!("chunk cut kept at {cut}");
            self.auto_breaks.push(cut);
            self.auto_breaks.sort_unstable();
            self.auto_breaks.dedup();
        }
        // a hint not taken this time ends no chunk any more
        self.cut_hints.clear();
    }

    /// Top-1 conversion of `chars` on the same chunk grid live conversion
    /// uses: chunks containing Japanese go through the model (cache hits
    /// while the user types), purely non-Japanese chunks pass through
    /// verbatim, and each chunk's lctx is `base_ctx` plus the converted text
    /// before it.
    pub(super) fn convert_on_chunk_grid(&mut self, chars: &[char], base_ctx: &str) -> String {
        self.convert_chunks(chars, base_ctx)
            .into_iter()
            .map(|c| c.converted)
            .collect()
    }

    /// Build one converted chunk: a reading containing any Japanese goes to
    /// the model with `base_ctx` + `combined` as its left context (absorbed
    /// marks included); a purely non-Japanese one passes through verbatim,
    /// so digit and symbol runs stay exact.
    fn convert_new_chunk(
        &mut self,
        reading: String,
        base_ctx: &str,
        combined: &str,
    ) -> ComposingChunk {
        let (converted, from_model) = if reading.chars().any(is_japanese) {
            let (lead, core, trail) = split_blanks(&reading);
            let lctx = self.lctx_for(base_ctx, &format!("{combined}{lead}"));
            let answer = self.chunk_answer(core, &lctx);
            let from_model = answer.is_some();
            let core = answer.unwrap_or_else(|| core.to_string());
            (format!("{lead}{core}{trail}"), from_model)
        } else {
            (reading.clone(), false)
        };
        ComposingChunk {
            reading,
            converted,
            from_model,
        }
    }

    /// Configured maximum chunk length in chars, clamped to at least 1.
    pub(super) fn chunk_chars(&self) -> usize {
        self.config.chunk_chars.max(1)
    }

    /// The left context (lctx) a chunk is built with: `base` (editor
    /// surrounding text) + preceding converted text, truncated to the API
    /// budget. Defined once so conversion and the aux display can't drift.
    ///
    /// A whitespace-only result (a lone Shift+Space chunk ahead of the
    /// caret, or a truncation that kept only trailing blanks) is dropped to
    /// empty: blanks are noise to the model and would only split the cache
    /// between `""` and `"　"`.
    pub(super) fn lctx_for(&self, base: &str, preceding_converted: &str) -> String {
        let lctx = self.truncate_context(&format!("{base}{preceding_converted}"));
        if lctx.trim().is_empty() {
            String::new()
        } else {
            lctx
        }
    }

    /// Left context for the chunk at `index`, derived on demand from the
    /// chunks to its left.
    pub(super) fn chunk_lctx(&self, index: usize) -> String {
        let base = self.truncate_context_for_api();
        let preceding: String = self.chunks[..index.min(self.chunks.len())]
            .iter()
            .map(|c| c.converted.as_str())
            .collect();
        self.lctx_for(&base, &preceding)
    }

    /// Model conversion of one chunk's `reading` given `lctx`, falling back to
    /// the reading itself when the model yields nothing.
    pub(super) fn convert_chunk(&mut self, reading: &str, lctx: &str) -> String {
        self.chunk_answer(reading, lctx)
            .unwrap_or_else(|| reading.to_string())
    }

    /// The model's live conversion of one chunk, `None` when no model
    /// answered (none loaded, resting, or nothing to convert).
    fn chunk_answer(&mut self, reading: &str, lctx: &str) -> Option<String> {
        self.run_kana_kanji_conversion(reading, lctx, 1, Budget::Live)
            .into_iter()
            .next()
    }

    /// Every chunk with Japanese in it was answered by the model and the
    /// model left them all as they were: the kana are its conversion, not
    /// the absence of one.
    pub(super) fn model_kept_reading(&self) -> bool {
        let mut japanese = self
            .chunks
            .iter()
            .filter(|c| c.reading.chars().any(is_japanese))
            .peekable();
        japanese.peek().is_some() && japanese.all(|c| c.from_model && c.converted == c.reading)
    }

    /// Insert a manual chunk boundary at the caret, then reconvert. A
    /// boundary at the end of the reading takes effect as more text is
    /// typed: the settled text stops reconverting and the next keystroke
    /// starts a fresh chunk.
    pub(super) fn insert_chunk_break(&mut self) -> EngineResult {
        let pos = self.input_buf.reading_cursor();
        if pos > 0 && !self.chunk_breaks.contains(&pos) {
            self.chunk_breaks.push(pos);
            self.chunk_breaks.sort_unstable();
        }
        self.refresh_input_state()
    }

    /// Run a buffer edit, shifting the manual chunk boundaries with the text
    /// around the caret. Boundaries at or left of the edit stay put (text
    /// typed right after a break belongs to the new chunk); boundaries to
    /// the right move by the reading-length delta. Boundaries that fall off
    /// the reading are dropped.
    pub(super) fn edit_with_chunk_breaks<R>(&mut self, edit: impl FnOnce(&mut Self) -> R) -> R {
        let had_baked = self.baked.reading.is_some() || self.baked.skip_learning;
        let baked_chars = self.baked.chars;
        let old_cursor = self.input_buf.cursor();
        let out = if self.chunk_breaks.is_empty()
            && self.auto_breaks.is_empty()
            && self.cut_hints.is_empty()
        {
            edit(self)
        } else {
            let old_len = self.input_buf.reading().chars().count();
            let old_pos = self.input_buf.reading_cursor();
            let out = edit(self);
            let new_len = self.input_buf.reading().chars().count();
            let pos = old_pos.min(self.input_buf.reading_cursor());
            let shift = |b: usize| {
                if b <= pos {
                    b
                } else if new_len >= old_len {
                    b + (new_len - old_len)
                } else {
                    // A deletion can pull a boundary past the edit point; it
                    // stops there rather than moving left of it.
                    b.saturating_sub(old_len - new_len).max(pos)
                }
            };
            for b in &mut self.chunk_breaks {
                *b = shift(*b);
            }
            self.chunk_breaks.retain(|&b| b > 0 && b <= new_len);
            self.chunk_breaks.dedup();
            // A kept cut right of the edit was chosen for text that has changed
            // in front of it: it moves with the text and becomes a hint, which
            // `place_cuts` takes again where it still ends a chunk that runs over
            // (the word after it is the same), so an edit converts no window
            // but the one it overflows.
            let (kept, right): (Vec<usize>, Vec<usize>) =
                self.auto_breaks.iter().partition(|&&b| b <= pos);
            self.auto_breaks = kept;
            let hints = std::mem::take(&mut self.cut_hints);
            self.cut_hints = right
                .into_iter()
                .chain(hints)
                .map(shift)
                .filter(|&b| b > 0 && b <= new_len)
                .collect();
            self.cut_hints.sort_unstable();
            self.cut_hints.dedup();
            out
        };
        if had_baked
            && (self.input_buf.settled_prefix_len() < baked_chars
                || old_cursor < baked_chars
                || self.input_buf.cursor() < baked_chars)
        {
            self.baked = Baked::default();
        }
        out
    }

    /// Index of the chunk the cursor sits in, by walking the actual chunk
    /// lengths (chunks are variable-length, so `cursor / chunk_chars` is
    /// wrong). Right after a manual break at the end of the reading this is
    /// `chunks.len()` — one past the end — because the new chunk is still
    /// empty. 0 for an empty buffer or a cursor at the very start.
    pub(super) fn current_chunk_index(&self) -> usize {
        let lengths: Vec<usize> = self
            .chunks
            .iter()
            .map(|c| c.reading.chars().count())
            .collect();
        self.caret_chunk_index(&lengths)
    }

    /// The walk itself, over the chunk lengths in order, so the grid and a
    /// fresh split answer the question the same way.
    fn caret_chunk_index(&self, lengths: &[usize]) -> usize {
        let cursor = self.input_buf.reading_cursor();
        let at_break = self.chunk_breaks.contains(&cursor);
        let pos = if at_break {
            cursor
        } else {
            cursor.saturating_sub(1)
        };
        let mut end = 0;
        for (i, len) in lengths.iter().enumerate() {
            end += len;
            if pos < end {
                return i;
            }
        }
        if at_break {
            lengths.len()
        } else {
            lengths.len().saturating_sub(1)
        }
    }

    /// The caret's chunk read off a fresh split of the buffer, so it stands
    /// whatever state the grid is in: typing inside a filtered view
    /// suppresses the suggestion, which clears `self.chunks`, and the aux
    /// counter has to survive that. Empty while the caret is past the last
    /// chunk (a break armed at the end of the reading), which restarts the
    /// counter at 0 as the composing line does.
    pub(super) fn caret_chunk_reading(&self) -> String {
        let chars: Vec<char> = self.input_buf.reading().chars().collect();
        let groups = self.split_chunks(&chars);
        let lengths: Vec<usize> = groups.iter().map(|g| g.chars().count()).collect();
        groups
            .get(self.caret_chunk_index(&lengths))
            .cloned()
            .unwrap_or_default()
    }

    /// Debug-log the current chunking; `at` labels the call site
    /// (`"convert"`, `"cursor"`, …).
    pub(super) fn log_chunk_state(&self, at: &str) {
        let current = self.current_chunk_index();
        let current_len = self
            .chunks
            .get(current)
            .map(|chunk| chunk.reading.chars().count())
            .unwrap_or(0);
        debug!(
            "chunks [{}]: {} chunk(s); cursor at pos {} in chunk {} ({} char(s))",
            at,
            self.chunks.len(),
            self.input_buf.reading_cursor(),
            current,
            current_len
        );
    }
}

/// A reading as (blanks before, the rest, blanks after). The blanks at
/// either end of a chunk are the user's spacing (Shift+Space before an
/// English word), not something the model reads: it answers without them,
/// so they are held out of its input and put back around its answer.
pub(super) fn split_blanks(reading: &str) -> (&str, &str, &str) {
    let blank = |c: char| c == ' ' || c == '\u{3000}';
    let start = reading.len() - reading.trim_start_matches(blank).len();
    let end = reading.trim_end_matches(blank).len().max(start);
    (&reading[..start], &reading[start..end], &reading[end..])
}

#[cfg(test)]
mod blank_tests {
    use super::split_blanks;

    #[test]
    fn blanks_at_either_end_are_held_out() {
        assert_eq!(split_blanks("つうしん "), ("", "つうしん", " "));
        assert_eq!(split_blanks("\u{3000}きょう"), ("\u{3000}", "きょう", ""));
        assert_eq!(split_blanks("あ い"), ("", "あ い", ""));
        assert_eq!(split_blanks("  "), ("  ", "", ""));
    }
}
