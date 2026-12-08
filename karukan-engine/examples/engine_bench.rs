use karukan_engine::dict::Dictionary;
use karukan_engine::kana::{
    hiragana_to_katakana, is_pure_full_katakana, is_pure_hiragana, katakana_to_hiragana,
    normalize_nfkc,
};
use karukan_engine::kanji::{KanaKanjiConverter, ModelSource};
use serde_json::Value;
use std::collections::HashSet;
use std::fs;
use std::path::PathBuf;
use std::time::Instant;

fn median_ms(mut v: Vec<f64>) -> f64 {
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

fn bench_model(name: &str, gguf: &str) {
    let t_load = Instant::now();
    let conv = KanaKanjiConverter::from_source(&ModelSource::Path(PathBuf::from(gguf)), name)
        .unwrap_or_else(|e| panic!("failed to load {gguf}: {e}"));
    let load_ms = t_load.elapsed().as_secs_f64() * 1000.0;

    let cases = [
        ("きょうはいいてんきですね", "こんにちは。"),
        ("ぷろめちうむかごうぶつをつかったやこう", "研究者が"),
        ("せいふがけいざいせいさくにてをこまねいている", ""),
        ("しゅっせきぎいんのしょうにんをえた", "法案は"),
        ("でんしゃのじこでおくれてしまった", "今朝は"),
        ("あしたのかいぎのしりょうをじゅんびする", ""),
        ("わたしのともだちがとうきょうにきた", ""),
        ("あたらしいぷろぐらむをかいはつした", ""),
        ("にほんごのにゅうりょくがはやくなった", ""),
        ("かんじへんかんのせいどをあげたい", ""),
    ];

    let _ = conv.convert("てすと", "", 1).unwrap();
    let _ = conv.convert("てすと", "", 5).unwrap();

    let mut greedy_ms = Vec::new();
    let mut last_out = String::new();
    for (r, ctx) in cases {
        let t0 = Instant::now();
        let out = conv.convert(r, ctx, 1).unwrap();
        greedy_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
        last_out = out.into_iter().next().unwrap_or_default();
    }

    let mut beam_ms = Vec::new();
    for (r, ctx) in cases {
        let t0 = Instant::now();
        let _ = conv.convert(r, ctx, 5).unwrap();
        beam_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    let mut rerank_ms = Vec::new();
    let cands = vec![
        "橋".to_string(),
        "箸".to_string(),
        "端".to_string(),
        "はし".to_string(),
    ];
    for _ in 0..5 {
        let t0 = Instant::now();
        let _ = conv
            .score_candidates_within("はし", "ごはんをたべるための", &cands, None)
            .unwrap();
        rerank_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }

    println!(
        "[{name}] load={load_ms:.1}ms | greedy med={:.1}ms (avg={:.1}ms) | beam5 med={:.1}ms (avg={:.1}ms) | nll_rerank4 med={:.1}ms | sample={last_out}",
        median_ms(greedy_ms.clone()),
        greedy_ms.iter().sum::<f64>() / greedy_ms.len() as f64,
        median_ms(beam_ms.clone()),
        beam_ms.iter().sum::<f64>() / beam_ms.len() as f64,
        median_ms(rerank_ms),
    );
}

struct EvalItem {
    category: String,
    ctx: String,
    input_hira: String,
    expected: HashSet<String>,
}

fn load_json_eval(path: &str) -> Vec<EvalItem> {
    let text = fs::read_to_string(path).unwrap();
    let arr: Vec<Value> = serde_json::from_str(&text).unwrap();
    arr.into_iter()
        .filter_map(|v| {
            let inp = v.get("input")?.as_str()?.trim().to_string();
            if inp.is_empty() {
                return None;
            }
            let category = v
                .get("category")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .to_string();
            let ctx = v
                .get("context_text")
                .and_then(|c| c.as_str())
                .unwrap_or("")
                .chars()
                .rev()
                .take(40)
                .collect::<String>()
                .chars()
                .rev()
                .collect();
            let exp: HashSet<String> = v
                .get("expected_output")?
                .as_array()?
                .iter()
                .filter_map(|x| x.as_str().map(|s| normalize_nfkc(s.trim())))
                .collect();
            Some(EvalItem {
                category,
                ctx,
                input_hira: katakana_to_hiragana(&inp),
                expected: exp,
            })
        })
        .collect()
}

fn load_tsv_eval(path: &str) -> Vec<EvalItem> {
    let text = fs::read_to_string(path).unwrap();
    let mut items = Vec::new();
    for line in text.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 || cols[1].is_empty() {
            continue;
        }
        let exp: HashSet<String> = if cols[3] == "Conversion Match" {
            cols[4]
                .split('|')
                .map(|s| normalize_nfkc(s.replace('\\', "").trim()))
                .collect()
        } else {
            [normalize_nfkc(cols[4].trim())].into_iter().collect()
        };
        items.push(EvalItem {
            category: String::new(),
            ctx: String::new(),
            input_hira: katakana_to_hiragana(cols[1].trim()),
            expected: exp,
        });
    }
    items
}

/// Mirrors `karukan-im`'s `rescue_with_system_dict` logic directly on `karukan-engine`.
fn rescue_with_dict(
    conv: &KanaKanjiConverter,
    dict: &Dictionary,
    reading: &str,
    ctx: &str,
    raw_top1: &str,
) -> String {
    let Some(res) = dict.exact_match_search(reading) else {
        return raw_top1.to_string();
    };
    if res.candidates.is_empty() {
        return raw_top1.to_string();
    }
    let katakana = hiragana_to_katakana(reading);
    let is_kana_surrender = raw_top1 == reading || raw_top1 == katakana;
    let has_ascii_or_digit = |s: &str| s.chars().any(|c| c.is_ascii_alphanumeric());
    let is_non_kana = |s: &str| !is_pure_hiragana(s) && !is_pure_full_katakana(s);

    if is_kana_surrender {
        let mut pool = vec![raw_top1.to_string()];
        for c in &res.candidates {
            if c.surface != raw_top1 && (has_ascii_or_digit(&c.surface) || is_non_kana(&c.surface))
            {
                pool.push(c.surface.clone());
                if pool.len() >= 5 {
                    break;
                }
            }
        }
        if pool.len() <= 1 {
            return raw_top1.to_string();
        }
        if let Ok(scores) = conv.score_candidates_within(reading, ctx, &pool, None) {
            let top_score = scores[0];
            let mut best: Option<(String, f32)> = None;
            for (txt, &sc) in pool.iter().skip(1).zip(scores.iter().skip(1)) {
                if sc.is_finite() && sc > top_score + 0.25 && best.as_ref().is_none_or(|b| sc > b.1)
                {
                    best = Some((txt.clone(), sc));
                }
            }
            return best.map_or_else(|| raw_top1.to_string(), |(b, _)| b);
        }
        if let Some(ascii_hit) = pool.iter().skip(1).find(|t| has_ascii_or_digit(t)) {
            return ascii_hit.clone();
        }
        return raw_top1.to_string();
    }

    if reading.chars().count() <= 6 && !ctx.is_empty() {
        let mut pool = vec![raw_top1.to_string()];
        for c in &res.candidates {
            if c.surface != raw_top1 && is_non_kana(&c.surface) {
                pool.push(c.surface.clone());
                if pool.len() >= 4 {
                    break;
                }
            }
        }
        if pool.len() > 1
            && let Ok(scores) = conv.score_candidates_within(reading, ctx, &pool, None)
        {
            let top_score = scores[0];
            if let Some((best_txt, &best_sc)) = pool
                .iter()
                .skip(1)
                .zip(scores.iter().skip(1))
                .max_by(|a, b| a.1.total_cmp(b.1))
                && best_sc.is_finite()
                && best_sc > top_score + 0.5
            {
                return best_txt.clone();
            }
        }
    }

    raw_top1.to_string()
}

fn eval_single_set(
    conv: &KanaKanjiConverter,
    dict: &Dictionary,
    name: &str,
    items: &[EvalItem],
) -> (usize, usize, f64, Vec<serde_json::Value>) {
    let t0 = Instant::now();
    let mut ok = 0usize;
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let out = conv.convert(&item.input_hira, &item.ctx, 1).unwrap();
        let raw = out.into_iter().next().unwrap_or_default();
        let hyb = rescue_with_dict(conv, dict, &item.input_hira, &item.ctx, &raw);
        let hit = item.expected.contains(&normalize_nfkc(&hyb));
        if hit {
            ok += 1;
        }
        rows.push(serde_json::json!({
            "in": item.input_hira,
            "ctx": item.ctx,
            "out": hyb,
            "ok": hit,
        }));
    }
    let dt = t0.elapsed().as_secs_f64();
    let n = items.len();
    println!(
        "  [{name:12}] {ok:4}/{n:4} = {:.2}% ({dt:.1}s, {:.1}ms/item)",
        ok as f64 * 100.0 / n as f64,
        dt * 1000.0 / n as f64
    );
    (ok, n, dt, rows)
}

fn run_eval12(label: &str, gguf: &str, out_json: &str) {
    let dict = Dictionary::load(PathBuf::from(r"D:\Projects\karukan\dist\data\dict.bin")).unwrap();
    let conv = KanaKanjiConverter::from_source(&ModelSource::Path(PathBuf::from(gguf)), label)
        .unwrap_or_else(|e| panic!("failed to load {gguf}: {e}"));
    println!("=== EVAL12: {label} ({gguf}) ===");

    let ajimee = load_json_eval(r"D:\Projects\train-data\ajimee\evaluation_items.json");
    let ajimee_noctx: Vec<EvalItem> = ajimee
        .iter()
        .map(|i| EvalItem {
            category: i.category.clone(),
            ctx: String::new(),
            input_hira: i.input_hira.clone(),
            expected: i.expected.clone(),
        })
        .collect();

    let sets: Vec<(&str, Vec<EvalItem>)> = vec![
        (
            "jwtd",
            load_json_eval(r"D:\Projects\train-data\jwtd\s6\t310\pack\ev\data\jwtd\jwtd_eval.json"),
        ),
        (
            "jp3k",
            load_json_eval(
                r"D:\Projects\train-data\jwtd\s6\t310\pack\ev\data\misconv\jp3k_ajimee_format.json",
            ),
        ),
        (
            "homo1k",
            load_json_eval(
                r"D:\Projects\train-data\jwtd\s6\t310\pack\ev\data\homo_eval\homo1k.json",
            ),
        ),
        (
            "jwtd_fresh",
            load_json_eval(r"D:\Projects\train-data\jwtd\long\jwtd_fresh.json"),
        ),
        (
            "hard_casual",
            load_json_eval(r"D:\Projects\train-data\jwtd\s6\hard_casual_eval.json"),
        ),
        (
            "hard_ctx",
            load_json_eval(r"D:\Projects\train-data\jwtd\s6\hard_ctx_eval.json"),
        ),
        ("ajimee", ajimee),
        ("ajimee_noctx", ajimee_noctx),
        (
            "everyday",
            load_tsv_eval(r"D:\Projects\train-data\compare-sweet-zenz-20261204\everyday.tsv"),
        ),
        (
            "newwords",
            load_tsv_eval(r"D:\Projects\train-data\compare-sweet-zenz-20261204\newwords.tsv"),
        ),
        (
            "mixed",
            load_json_eval(r"D:\Projects\train-data\mixed\items.json"),
        ),
        (
            "read",
            load_json_eval(r"D:\Projects\train-data\mixed\items_read.json"),
        ),
    ];

    let mut out_sets = serde_json::Map::new();
    for (name, items) in &sets {
        let (_ok, _n, _dt, rows) = eval_single_set(&conv, &dict, name, items);
        out_sets.insert((*name).to_string(), Value::Array(rows));
    }
    let payload = serde_json::json!({
        "name": label,
        "gguf": gguf,
        "sets": Value::Object(out_sets),
    });
    fs::write(out_json, serde_json::to_string(&payload).unwrap()).unwrap();
    println!("SAVED {out_json}");
}

fn run_eval() {
    let dict = Dictionary::load(PathBuf::from(r"D:\Projects\karukan\dist\data\dict.bin")).unwrap();
    let gguf = r"D:\Projects\train-data\jwtd\s8_qat3\gguf_bench\g6-qat4-2000-q4_k_m.gguf";
    let conv = KanaKanjiConverter::from_source(
        &ModelSource::Path(PathBuf::from(gguf)),
        "g6-qat4-2000-q4_k_m",
    )
    .unwrap();

    let sets: Vec<(&str, Vec<EvalItem>)> = vec![
        (
            "read",
            load_json_eval(r"D:\Projects\train-data\mixed\items_read.json"),
        ),
        (
            "mixed",
            load_json_eval(r"D:\Projects\train-data\mixed\items.json"),
        ),
        (
            "newwords",
            load_tsv_eval(r"D:\Projects\train-data\compare-sweet-zenz-20261204\newwords.tsv"),
        ),
        (
            "everyday",
            load_tsv_eval(r"D:\Projects\train-data\compare-sweet-zenz-20261204\everyday.tsv"),
        ),
        (
            "homo1k",
            load_json_eval(
                r"D:\Projects\train-data\jwtd\s6\t310\pack\ev\data\homo_eval\homo1k.json",
            ),
        ),
    ];

    for (name, items) in sets {
        let t0 = Instant::now();
        let mut raw_ok = 0usize;
        let mut hyb_ok = 0usize;
        let mut flipped_good = Vec::new();
        let mut flipped_bad = Vec::new();
        for item in &items {
            let out = conv.convert(&item.input_hira, &item.ctx, 1).unwrap();
            let raw = out.into_iter().next().unwrap_or_default();
            let hyb = rescue_with_dict(&conv, &dict, &item.input_hira, &item.ctx, &raw);
            let r_hit = item.expected.contains(&normalize_nfkc(&raw));
            let h_hit = item.expected.contains(&normalize_nfkc(&hyb));
            if r_hit {
                raw_ok += 1;
            }
            if h_hit {
                hyb_ok += 1;
            }
            if !r_hit && h_hit {
                flipped_good.push(format!("{} -> {} -> {}", item.input_hira, raw, hyb));
            } else if r_hit && !h_hit {
                flipped_bad.push(format!("{} -> {} -> {}", item.input_hira, raw, hyb));
            }
        }
        let n = items.len();
        println!(
            "[{name:8}] raw={raw_ok}/{n} ({:.2}%) -> hybrid={hyb_ok}/{n} ({:.2}%) | +{}/-{} ({:.1}s)",
            raw_ok as f64 * 100.0 / n as f64,
            hyb_ok as f64 * 100.0 / n as f64,
            flipped_good.len(),
            flipped_bad.len(),
            t0.elapsed().as_secs_f64()
        );
        for g in flipped_good.iter().take(4) {
            println!("  +FIX: {g}");
        }
        for b in flipped_bad.iter().take(4) {
            println!("  -REG: {b}");
        }
    }
}

fn run_eval_core(label: &str, gguf: &str, out_json: &str) {
    let dict = Dictionary::load(PathBuf::from(r"D:\Projects\karukan\dist\data\dict.bin")).unwrap();
    let conv = KanaKanjiConverter::from_source(&ModelSource::Path(PathBuf::from(gguf)), label)
        .unwrap_or_else(|e| panic!("failed to load {gguf}: {e}"));
    println!("=== EVAL_CORE: {label} ({gguf}) ===");
    let sets: Vec<(&str, Vec<EvalItem>)> = vec![
        (
            "jwtd",
            load_json_eval(r"D:\Projects\train-data\jwtd\s6\t310\pack\ev\data\jwtd\jwtd_eval.json"),
        ),
        (
            "jp3k",
            load_json_eval(
                r"D:\Projects\train-data\jwtd\s6\t310\pack\ev\data\misconv\jp3k_ajimee_format.json",
            ),
        ),
        (
            "homo1k",
            load_json_eval(
                r"D:\Projects\train-data\jwtd\s6\t310\pack\ev\data\homo_eval\homo1k.json",
            ),
        ),
    ];
    let mut out_sets = serde_json::Map::new();
    for (name, items) in &sets {
        let (_ok, _n, _dt, rows) = eval_single_set(&conv, &dict, name, items);
        out_sets.insert((*name).to_string(), Value::Array(rows));
    }
    let payload = serde_json::json!({
        "name": label,
        "gguf": gguf,
        "sets": Value::Object(out_sets),
    });
    fs::write(out_json, serde_json::to_string(&payload).unwrap()).unwrap();
    println!("SAVED {out_json}");
}

fn run_eval_json(
    label: &str,
    gguf: &str,
    json_path: &str,
    out_json: &str,
    start: usize,
    end: usize,
) {
    let dict = Dictionary::load(PathBuf::from(r"D:\Projects\karukan\dist\data\dict.bin")).unwrap();
    let conv = KanaKanjiConverter::from_source(&ModelSource::Path(PathBuf::from(gguf)), label)
        .unwrap_or_else(|e| panic!("failed to load {gguf}: {e}"));
    let all = load_json_eval(json_path);
    let end = end.min(all.len());
    let slice = &all[start..end];
    let t0 = Instant::now();
    let mut ok = 0usize;
    let mut rows = Vec::with_capacity(slice.len());
    for (offset, item) in slice.iter().enumerate() {
        let out = conv.convert(&item.input_hira, &item.ctx, 1).unwrap();
        let raw = out.into_iter().next().unwrap_or_default();
        let hyb = rescue_with_dict(&conv, &dict, &item.input_hira, &item.ctx, &raw);
        let hit = item.expected.contains(&normalize_nfkc(&hyb));
        if hit {
            ok += 1;
        }
        rows.push(serde_json::json!({
            "idx": start + offset,
            "category": item.category,
            "in": item.input_hira,
            "ctx": item.ctx,
            "raw": raw,
            "out": hyb,
            "ok": hit,
        }));
    }
    let dt = t0.elapsed().as_secs_f64();
    println!(
        "=== EVAL_JSON [{label}] [{start}..{end}] {ok}/{} ({:.2}%) in {dt:.1}s ({:.1}ms/item) ===",
        slice.len(),
        ok as f64 * 100.0 / slice.len().max(1) as f64,
        dt * 1000.0 / slice.len().max(1) as f64
    );
    let payload = serde_json::json!({
        "name": label,
        "gguf": gguf,
        "start": start,
        "end": end,
        "rows": rows,
    });
    fs::write(out_json, serde_json::to_string(&payload).unwrap()).unwrap();
    println!("SAVED {out_json}");
}

fn run_cascade(
    fast_gguf: &str,
    rerank_gguf: &str,
    json_path: &str,
    out_json: &str,
    start: usize,
    end: usize,
) {
    let dict = Dictionary::load(PathBuf::from(r"D:\Projects\karukan\dist\data\dict.bin")).unwrap();
    let fast = KanaKanjiConverter::from_source(&ModelSource::Path(PathBuf::from(fast_gguf)), "fast")
        .unwrap_or_else(|e| panic!("failed to load {fast_gguf}: {e}"));
    let rerank =
        KanaKanjiConverter::from_source(&ModelSource::Path(PathBuf::from(rerank_gguf)), "rerank")
            .unwrap_or_else(|e| panic!("failed to load {rerank_gguf}: {e}"));
    let all = load_json_eval(json_path);
    let end = end.min(all.len());
    let slice = &all[start..end];
    // Warmup
    let _ = fast.convert("てすと", "", 4);
    let _ = rerank.score_candidates_within("てすと", "", &["テスト".to_string(), "てすと".to_string()], None);

    let t0 = Instant::now();
    let mut rows = Vec::with_capacity(slice.len());
    for (offset, item) in slice.iter().enumerate() {
        let tf = Instant::now();
        let beam = fast.convert(&item.input_hira, &item.ctx, 4).unwrap_or_default();
        let t_fast_ms = tf.elapsed().as_secs_f64() * 1000.0;
        let raw_top1 = beam.first().cloned().unwrap_or_default();
        let hyb_top1 = rescue_with_dict(&fast, &dict, &item.input_hira, &item.ctx, &raw_top1);

        let mut cands: Vec<String> = Vec::new();
        for c in std::iter::once(hyb_top1.clone()).chain(beam.into_iter()) {
            if !c.is_empty() && !cands.contains(&c) {
                cands.push(c);
                if cands.len() >= 4 {
                    break;
                }
            }
        }
        let (fast_scores, rerank_scores, t_rerank_ms) = if cands.len() >= 2 {
            let fs = fast
                .score_candidates_within(&item.input_hira, &item.ctx, &cands, None)
                .unwrap_or_else(|_| vec![0.0; cands.len()]);
            let tr = Instant::now();
            let rs = rerank
                .score_candidates_within(&item.input_hira, &item.ctx, &cands, None)
                .unwrap_or_else(|_| vec![0.0; cands.len()]);
            let dt_r = tr.elapsed().as_secs_f64() * 1000.0;
            (fs, rs, dt_r)
        } else {
            (vec![0.0; cands.len()], vec![0.0; cands.len()], 0.0)
        };
        rows.push(serde_json::json!({
            "idx": start + offset,
            "category": item.category,
            "cands": cands,
            "fast_scores": fast_scores,
            "rerank_scores": rerank_scores,
            "t_fast_ms": t_fast_ms,
            "t_rerank_ms": t_rerank_ms,
        }));
    }
    let dt = t0.elapsed().as_secs_f64();
    println!(
        "=== CASCADE [{start}..{end}] {} items in {dt:.1}s ===",
        slice.len()
    );
    let payload = serde_json::json!({
        "fast_gguf": fast_gguf,
        "rerank_gguf": rerank_gguf,
        "start": start,
        "end": end,
        "rows": rows,
    });
    fs::write(out_json, serde_json::to_string(&payload).unwrap()).unwrap();
    println!("SAVED {out_json}");
}

fn main() {
    let mode = std::env::args().nth(1).unwrap_or_else(|| "all".to_string());
    if mode == "cascade" {
        let fast_gguf = std::env::args().nth(2).expect("fast_gguf");
        let rerank_gguf = std::env::args().nth(3).expect("rerank_gguf");
        let json_path = std::env::args().nth(4).expect("json_path");
        let out_json = std::env::args().nth(5).expect("out_json");
        let start: usize = std::env::args().nth(6).and_then(|s| s.parse().ok()).unwrap_or(0);
        let end: usize = std::env::args().nth(7).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
        run_cascade(&fast_gguf, &rerank_gguf, &json_path, &out_json, start, end);
        return;
    }
    if mode == "eval12" {
        let label = std::env::args().nth(2).expect("label");
        let gguf = std::env::args().nth(3).expect("gguf");
        let out_json = std::env::args().nth(4).expect("out_json");
        run_eval12(&label, &gguf, &out_json);
        return;
    }
    if mode == "eval_core" {
        let label = std::env::args().nth(2).expect("label");
        let gguf = std::env::args().nth(3).expect("gguf");
        let out_json = std::env::args().nth(4).expect("out_json");
        run_eval_core(&label, &gguf, &out_json);
        return;
    }
    if mode == "eval_json" {
        let label = std::env::args().nth(2).expect("label");
        let gguf = std::env::args().nth(3).expect("gguf");
        let json_path = std::env::args().nth(4).expect("json_path");
        let out_json = std::env::args().nth(5).expect("out_json");
        let start: usize = std::env::args()
            .nth(6)
            .and_then(|s| s.parse().ok())
            .unwrap_or(0);
        let end: usize = std::env::args()
            .nth(7)
            .and_then(|s| s.parse().ok())
            .unwrap_or(usize::MAX);
        run_eval_json(&label, &gguf, &json_path, &out_json, start, end);
        return;
    }
    if mode == "eval" {
        run_eval();
        return;
    }

    let dict_path = PathBuf::from(r"D:\Projects\karukan\dist\data\dict.bin");
    let t0 = Instant::now();
    let dict = Dictionary::load(&dict_path).unwrap();
    let dict_load_ms = t0.elapsed().as_secs_f64() * 1000.0;
    let t1 = Instant::now();
    let exact = dict.exact_match_search("とうきょう").unwrap();
    let exact_us = t1.elapsed().as_secs_f64() * 1_000_000.0;
    let t2 = Instant::now();
    let pred = dict.predictive_search("わせ", 10);
    let pred_us = t2.elapsed().as_secs_f64() * 1_000_000.0;
    println!(
        "[dict v2 mmap={}] entries={} | load={dict_load_ms:.2}ms | exact={exact_us:.1}us ({} cands) | pred={pred_us:.1}us ({} cands)",
        dict.is_mmap(),
        dict.len(),
        exact.candidates.len(),
        pred.len()
    );

    if mode == "g6" || mode == "all" {
        bench_model(
            "g6-qat4-2000-q4_k_m",
            r"D:\Projects\train-data\jwtd\s8_qat3\gguf_bench\g6-qat4-2000-q4_k_m.gguf",
        );
    }
    if mode == "t310" || mode == "all" {
        bench_model(
            "t310-qat3-q3_k_m",
            r"D:\Projects\train-data\jwtd\s8_qat3\gguf_bench\t310-qat3-q3_k_m.gguf",
        );
    }
}
