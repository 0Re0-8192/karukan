//! Misconversion run: types each item through the real engine as a user would
//! — key by key with live conversion, then Enter — and records what came out.
//! Where that is not what was expected, it types the item again and presses
//! Space, recording the candidate page, so a miss can be told apart from an
//! answer the user could still pick.
//!
//!   misconv ITEMS.jsonl OUT.jsonl [--limit N]
//!
//! Items (one JSON object per line): id, src, ctx (text before the caret),
//! keys (romaji and punctuation keys; a space is typed as Shift+Space, a
//! capital with Shift, a newline as Enter mid-item),
//! expected, optional also (other accepted outputs), optional taps (per key
//! of `keys`: where a letter was touched, `[x, y]` in key widths/heights
//! from the centre of the key hit, as `sim_taps.py` writes them). With
//! `--touch SX,SY` the taps go to the engine as a touch model would give
//! them: a Gaussian of that spread around each QWERTY key (phone rows, the
//! bottom row 1.5 keys in). OUT gets one line per
//! item and is appended to: items already in it are skipped, so a run can be
//! stopped and resumed. Settings and data come from KARUKAN_CONFIG_DIR /
//! KARUKAN_DATA_DIR as for the server; the process runs at below-normal
//! priority so the machine stays usable.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Write};
use std::time::Instant;

use karukan_engine::kana::normalize_nfkc;
use karukan_im::server::ImServer;
use serde_json::{Value, json};

const RETURN: u32 = 0xff0d;
const ESCAPE: u32 = 0xff1b;

struct Session {
    server: ImServer,
    id: u64,
}

impl Session {
    fn call(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        let line = json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params});
        let reply = self
            .server
            .handle_line(&line.to_string())
            .unwrap_or_default();
        let v: Value = serde_json::from_str(&reply).unwrap_or(Value::Null);
        v.get("result").cloned().unwrap_or(Value::Null)
    }

    fn key(&mut self, keysym: u32, shift: bool) -> Value {
        self.call(
            "process_key",
            json!({"keysym": keysym, "modifiers": {"shift": shift}}),
        )
    }

    fn touched_key(&mut self, c: char, alternatives: Vec<(char, f32)>) -> Value {
        self.call(
            "process_key",
            json!({"keysym": c as u32, "alternatives": alternatives}),
        )
    }

    /// A fresh composition with `ctx` before the caret, the keys typed;
    /// returns whatever they committed on the way (a space typed into an
    /// empty composition is committed at once).
    fn type_item(&mut self, ctx: &str, keys: &str, touch: Option<(&[Value], Touch)>) -> String {
        let mut committed = String::new();
        self.call("reset", json!({}));
        self.call(
            "set_surrounding_text",
            json!({"text": ctx, "cursor_pos": ctx.chars().count()}),
        );
        for (i, c) in keys.chars().enumerate() {
            let tap = touch.and_then(|(taps, t)| {
                let xy = taps.get(i)?.as_array()?;
                Some(t.alternatives(c, xy[0].as_f64()?, xy[1].as_f64()?))
            });
            let r = match c {
                c if tap.is_some() => self.touched_key(c, tap.unwrap_or_default()),
                ' ' => self.key(0x20, true),
                // a commit inside the item (English typed with Shift stays
                // English until committed): Enter, and the app reports the
                // committed text as the text before the caret
                '\n' => {
                    let r = self.key(RETURN, false);
                    let mut before = ctx.to_string();
                    before.push_str(&committed);
                    before.extend(actions(&r, "commit").filter_map(|a| a["text"].as_str()));
                    self.call(
                        "set_surrounding_text",
                        json!({"text": before, "cursor_pos": before.chars().count()}),
                    );
                    r
                }
                c if c.is_ascii_uppercase() => self.key(c as u32, true),
                c => self.key(c as u32, false),
            };
            committed.extend(actions(&r, "commit").filter_map(|a| a["text"].as_str()));
        }
        committed
    }
}

/// A touch model for the simulated taps: a Gaussian around each key centre.
#[derive(Clone, Copy)]
struct Touch {
    sx: f64,
    sy: f64,
}

impl Touch {
    const ROWS: [&'static str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];
    const OFFSET: [f64; 3] = [0.0, 0.5, 1.5];

    fn centre(c: char) -> Option<(f64, f64)> {
        Self::ROWS.iter().enumerate().find_map(|(r, row)| {
            row.find(c)
                .map(|i| (Self::OFFSET[r] + i as f64 + 0.5, r as f64 + 0.5))
        })
    }

    /// The keys around `hit`, ln weight against it, for a touch at (x, y)
    /// from its centre.
    fn alternatives(&self, hit: char, x: f64, y: f64) -> Vec<(char, f32)> {
        let Some((cx, cy)) = Self::centre(hit) else {
            return Vec::new();
        };
        let (px, py) = (cx + x, cy + y);
        let ll = |(kx, ky): (f64, f64)| {
            let (dx, dy) = (px - kx, py - ky);
            -0.5 * (dx * dx / (self.sx * self.sx) + dy * dy / (self.sy * self.sy))
        };
        let base = ll((cx, cy));
        Self::ROWS
            .iter()
            .flat_map(|row| row.chars())
            .filter(|&d| d != hit)
            .filter_map(|d| {
                let (kx, ky) = Self::centre(d)?;
                ((kx - cx).abs() <= 1.6 && (ky - cy).abs() <= 1.0)
                    .then(|| (d, (ll((kx, ky)) - base) as f32))
            })
            .filter(|&(_, w)| w > -12.0)
            .collect()
    }
}

fn actions<'a>(r: &'a Value, kind: &str) -> impl Iterator<Item = &'a Value> + 'a {
    let kind = kind.to_string();
    r.get("actions")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(move |a| a.get("type").and_then(Value::as_str) == Some(kind.as_str()))
}

#[cfg(windows)]
fn lower_priority() {
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn SetPriorityClass(h: isize, class: u32) -> i32;
    }
    unsafe {
        SetPriorityClass(GetCurrentProcess(), 0x4000); // BELOW_NORMAL
    }
}
#[cfg(not(windows))]
fn lower_priority() {}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let (items_path, out_path) = (&args[1], &args[2]);
    let limit: usize = args
        .iter()
        .position(|a| a == "--limit")
        .map_or(usize::MAX, |i| args[i + 1].parse().unwrap());
    let touch = args.iter().position(|a| a == "--touch").map(|i| {
        let (sx, sy) = args[i + 1].split_once(',').expect("--touch SX,SY");
        Touch {
            sx: sx.parse().unwrap(),
            sy: sy.parse().unwrap(),
        }
    });
    lower_priority();

    let done: HashSet<u64> = std::fs::File::open(out_path)
        .map(|f| {
            BufReader::new(f)
                .lines()
                .map_while(Result::ok)
                .filter_map(|l| serde_json::from_str::<Value>(&l).ok())
                .filter_map(|v| v.get("id").and_then(Value::as_u64))
                .collect()
        })
        .unwrap_or_default();
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out_path)
        .expect("output");

    let mut s = Session {
        server: ImServer::new(),
        id: 0,
    };
    s.call("init", json!({}));
    let t0 = Instant::now();
    let model = loop {
        s.key(0xffe1, false);
        let m = s.call("status", json!({}))["model_name"]
            .as_str()
            .unwrap_or("")
            .to_string();
        if m != "loading" || t0.elapsed().as_secs() > 120 {
            break m;
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
    };
    eprintln!("model: {model}; {} done before", done.len());

    let items = BufReader::new(std::fs::File::open(items_path).expect("items"));
    let (mut n, mut ok_n) = (0usize, 0usize);
    let started = Instant::now();
    for line in items.lines().map_while(Result::ok) {
        if n >= limit {
            break;
        }
        let it: Value = serde_json::from_str(&line).expect("item");
        let id = it["id"].as_u64().unwrap();
        if done.contains(&id) {
            continue;
        }
        let ctx = it["ctx"].as_str().unwrap_or("");
        let keys = it["keys"].as_str().unwrap();
        let src = it["src"].as_str().unwrap_or("");
        let mut accepted: Vec<String> = vec![it["expected"].as_str().unwrap().to_string()];
        if let Some(also) = it.get("also").and_then(Value::as_array) {
            accepted.extend(also.iter().filter_map(|v| v.as_str().map(String::from)));
        }
        let fold = |t: &str| {
            let t = normalize_nfkc(t);
            if src.contains("eng") {
                t.to_lowercase()
            } else {
                t
            }
        };
        let accepted: Vec<String> = accepted.iter().map(|t| fold(t)).collect();

        let t = Instant::now();
        let taps = it.get("taps").and_then(Value::as_array).map(Vec::as_slice);
        let touched = taps.zip(touch);
        let mut got = s.type_item(ctx, keys, touched);
        let r = s.key(RETURN, false);
        got.extend(actions(&r, "commit").filter_map(|a| a["text"].as_str()));
        let live_ms = t.elapsed().as_millis() as u64;
        let ok = accepted.contains(&fold(&got));

        let mut rec = json!({
            "id": id, "src": src, "ctx": ctx, "reading": it["reading"], "expected": it["expected"],
            "got": got, "ok": ok, "ms": live_ms,
        });
        // Space's page only covers the last commit of a multi-commit item
        if !ok && !keys.contains('\n') {
            s.type_item(ctx, keys, touched);
            let r = s.key(0x20, false);
            let cands: Vec<String> = actions(&r, "show_candidates")
                .last()
                .and_then(|a| a["candidates"].as_array())
                .map(|c| {
                    c.iter()
                        .filter_map(|x| x["text"].as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
            let rank = cands.iter().position(|c| accepted.contains(&fold(c)));
            rec["space"] = json!(cands);
            rec["rank"] = json!(rank);
            s.key(ESCAPE, false);
            s.key(ESCAPE, false);
        }
        s.call("reset", json!({}));
        writeln!(out, "{rec}").unwrap();
        n += 1;
        ok_n += ok as usize;
        if n % 200 == 0 {
            out.flush().unwrap();
            eprintln!(
                "{n} items, {:.1}% right at Enter, {:.0} items/min",
                100.0 * ok_n as f64 / n as f64,
                n as f64 / started.elapsed().as_secs_f64() * 60.0
            );
        }
    }
    out.flush().unwrap();
    eprintln!("done: {n} items, {ok_n} right at Enter");
}
