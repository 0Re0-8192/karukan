//! Slipped keys in romaji typing: which keys were meant, judged by where each
//! key was touched (when the keyboard says) and by how the kana read
//! ([`KanaLm`]).
//!
//! A key sequence is scored as
//!
//! ```text
//! Σ over changed keys (ln weight of the key for its touch − CHANGE_COST)
//!   + LM_WEIGHT · ln P(kana)
//! ```
//!
//! and the best sequence with at most two keys changed wins. Without touch
//! information a key may be any QWERTY neighbour, at a cost high enough that
//! kana which read fine are changed only when the change reads far better
//! ([`KEYS_ONLY_COST`]); kana that keep a letter (`くfていき`) always take the
//! best reading there is. Only substitutions: the slip of a thumb lands on
//! a neighbour, and keeping the length keeps the typed keys and the
//! corrected ones aligned.

use std::ops::Range;

use crate::kana_lm::KanaLm;
use crate::romaji::RomajiConverter;

/// How much the kana count against the touch: below 1, since the n-gram
/// model is surer of itself than it should be.
pub const LM_WEIGHT: f32 = 0.7;
/// What changing a key costs beyond its touch weight (ln).
pub const CHANGE_COST: f32 = 2.0;
/// Weight of a neighbour when nothing is known about the touch (ln): the
/// kana have to read about 10^4.5 times better before a key is changed.
pub const KEYS_ONLY_COST: f32 = 7.3;
/// What letters the rules leave at the head of a word cost against putting
/// them right (ln): a correction is taken when it reads no more than about
/// 10^0.9 worse than the kana after the letters alone. `lsaizu` is Lサイズ,
/// `gdearu` gである, `mlno` mlの (おさいず, げである, もの read 10^1–10^2.5 worse
/// than さいず, である, の), while `tpmodachi` and `kskimasu` are slips
/// (ともだち, かきます read about as well as もだち, きます or better).
pub const WORD_HEAD_LETTERS_COST: f32 = 8.8;
/// Alternatives weaker than this (ln, against the typed key) are not tried.
const WEAKEST: f32 = -9.0;

/// One keystroke: the key that was hit, and the keys it may have been
/// meant as with their ln weights against it (the keyboard's touch model).
/// Any neighbour stays possible at [`KEYS_ONLY_COST`] whatever the touch
/// says; `None`: nothing known beyond that.
#[derive(Debug, Clone, PartialEq)]
pub struct Keystroke {
    pub key: char,
    pub alternatives: Option<Vec<(char, f32)>>,
}

impl Keystroke {
    pub fn typed(key: char) -> Self {
        Self {
            key,
            alternatives: None,
        }
    }
}

const ROWS: [&str; 3] = ["qwertyuiop", "asdfghjkl", "zxcvbnm"];

/// The keys next to `c` on a QWERTY keyboard, diagonals included.
pub fn qwerty_neighbours(c: char) -> Vec<char> {
    let pos = |c: char| {
        ROWS.iter()
            .enumerate()
            .find_map(|(r, row)| row.find(c).map(|i| (r as f32, i as f32 + 0.5 * r as f32)))
    };
    let Some((r, x)) = pos(c) else {
        return Vec::new();
    };
    ROWS.iter()
        .flat_map(|row| row.chars())
        .filter(|&d| d != c)
        .filter(|&d| pos(d).is_some_and(|(r2, x2)| (r2 - r).abs() <= 1.0 && (x2 - x).abs() <= 1.0))
        .collect()
}

/// What may be corrected, and how the reading is read.
pub struct Request<'a> {
    pub keys: &'a [Keystroke],
    /// Positions that may change (frozen keys before, an unfired tail after).
    pub editable: Range<usize>,
    /// How many keys at the end are still unfired in the composition (`d`
    /// of `wased`, `yk` of `waseyk`): they are typed on, not judged.
    pub tail: usize,
    /// The reading is complete (Enter, Space, nothing unfired): a last lone
    /// `n` is ん and the kana end there.
    pub ended: bool,
}

/// What a reading holds besides kana and letters (marks, katakana): a
/// correction must leave it as typed, or `rama-sko` would turn its `sk`
/// into ↑ and `a-` into 〜 through the rules for symbols.
fn marks(text: &str) -> String {
    text.chars()
        .filter(|&c| !c.is_ascii_alphabetic() && !matches!(c, 'ぁ'..='ゖ' | 'ー'))
        .collect()
}

/// How many runs of letters `text` holds when every one stands at the
/// head of a word — at the start, or after anything but kana; `None` when
/// one follows kana.
fn letter_runs_at_word_heads(text: &str) -> Option<usize> {
    let mut runs = 0;
    let mut prev: Option<char> = None;
    for c in text.chars() {
        if c.is_ascii_alphabetic() && !prev.is_some_and(|p| p.is_ascii_alphabetic()) {
            if prev.is_some_and(|p| matches!(p, 'ぁ'..='ゖ' | 'ー')) {
                return None;
            }
            runs += 1;
        }
        prev = Some(c);
    }
    Some(runs)
}

/// How many runs of kana in `text` open with a small kana no word starts
/// with (ぁ ぃ ぅ ぇ ぉ ゃ ゅ ょ ゎ): a correction never makes one more (`xha`
/// Xは is not ゃ through `xya`).
fn small_kana_openings(text: &str) -> usize {
    let mut prev_kana = false;
    let mut n = 0;
    for c in text.chars() {
        let kana = matches!(c, 'ぁ'..='ゖ' | 'ー');
        if kana && !prev_kana && "ぁぃぅぇぉゃゅょゎ".contains(c) {
            n += 1;
        }
        prev_kana = kana;
    }
    n
}

/// The kana `keys` spell up to the unfired tail, the converter's own
/// pending keys, and whether the kana keep a letter no rule took.
fn read(romaji: &RomajiConverter, keys: &str, req: &Request) -> (String, String, bool) {
    let (mut text, pending) = if req.ended {
        (romaji.convert_settle(keys), String::new())
    } else {
        let c = romaji.convert(keys);
        (c.text, c.pending)
    };
    // a tail the rules cannot finish (`yk`) leaves its first keys as letters
    for _ in 0..req.tail.saturating_sub(pending.chars().count()) {
        if text.ends_with(|c: char| c.is_ascii_alphabetic()) {
            text.pop();
        }
    }
    let broken = text.chars().any(|c| c.is_ascii_alphabetic());
    (text, pending, broken)
}

/// The keys meant, when they differ from the typed ones; `None` when the
/// typed keys stand.
pub fn correct(req: &Request, romaji: &RomajiConverter, lm: &KanaLm) -> Option<String> {
    let typed: String = req.keys.iter().map(|k| k.key).collect();
    let (typed_text, typed_pending, typed_broken) = read(romaji, &typed, req);
    let typed_marks = marks(&typed_text);
    let typed_small = small_kana_openings(&typed_text);
    // Letters the rules leave inside the kana are a slip (`くfて`); at the
    // head of a word (the start, or after a space, a mark or a digit) they
    // may be a word in letters (Lサイズ, mlの), and stand unless a
    // correction reads about as well as the kana after them alone.
    let word_heads = letter_runs_at_word_heads(&typed_text);
    let lm_score = |text: &str| LM_WEIGHT * std::f32::consts::LN_10 * lm.score(text, req.ended);
    let typed_score = match word_heads {
        _ if !typed_broken => lm_score(&typed_text),
        Some(runs) => lm_score(&typed_text) - WORD_HEAD_LETTERS_COST * runs as f32,
        None => f32::NEG_INFINITY,
    };

    // Per editable position: the other keys it may have been, with weights.
    let mut spots: Vec<(usize, Vec<(char, f32)>)> = Vec::new();
    for i in req.editable.clone() {
        let Some(k) = req.keys.get(i) else { break };
        if !k.key.is_ascii_lowercase() {
            continue;
        }
        // A neighbour is never less likely than with nothing known about the
        // touch: a touch model is right about how far off a key is on
        // average, and a slip far from the edge happens all the same.
        let mut alts: Vec<(char, f32)> = qwerty_neighbours(k.key)
            .into_iter()
            .map(|c| (c, -KEYS_ONLY_COST))
            .collect();
        for &(c, w) in k.alternatives.iter().flatten() {
            if c == k.key || !c.is_ascii_lowercase() || w - CHANGE_COST <= WEAKEST {
                continue;
            }
            match alts.iter_mut().find(|(d, _)| *d == c) {
                Some((_, v)) => *v = v.max(w - CHANGE_COST),
                None => alts.push((c, w - CHANGE_COST)),
            }
        }
        if !alts.is_empty() {
            spots.push((i, alts));
        }
    }

    let mut best: Option<(String, f32)> = None;
    let mut keys: Vec<char> = typed.chars().collect();
    let try_keys = |keys: &[char], weight: f32, best: &mut Option<(String, f32)>| {
        let s: String = keys.iter().collect();
        let (text, pending, broken) = read(romaji, &s, req);
        if broken
            || pending != typed_pending
            || marks(&text) != typed_marks
            || small_kana_openings(&text) > typed_small
        {
            return;
        }
        let score = weight + lm_score(&text);
        if score > typed_score && best.as_ref().is_none_or(|(_, b)| score > *b) {
            *best = Some((s, score));
        }
    };
    for (a, (i, alts)) in spots.iter().enumerate() {
        for &(c, w) in alts {
            keys[*i] = c;
            try_keys(&keys, w, &mut best);
            // a second change, where the keyboard says both keys were
            // touched near an edge
            for (j, alts2) in &spots[a + 1..] {
                for &(d, v) in alts2 {
                    if w + v <= WEAKEST || req.keys[*i].alternatives.is_none() {
                        continue;
                    }
                    keys[*j] = d;
                    try_keys(&keys, w + v, &mut best);
                    keys[*j] = req.keys[*j].key;
                }
            }
            keys[*i] = req.keys[*i].key;
        }
    }
    best.map(|(s, _)| s)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fix(keys: &str, ended: bool) -> Option<String> {
        let keys: Vec<Keystroke> = keys.chars().map(Keystroke::typed).collect();
        let romaji = RomajiConverter::new();
        let tail = if ended {
            0
        } else {
            romaji
                .convert(&keys.iter().map(|k| k.key).collect::<String>())
                .pending
                .len()
        };
        correct(
            &Request {
                editable: 0..keys.len() - tail,
                keys: &keys,
                tail,
                ended,
            },
            &romaji,
            KanaLm::shared(),
        )
    }

    #[test]
    fn neighbours() {
        let mut n = qwerty_neighbours('g');
        n.sort();
        assert_eq!(n, vec!['b', 'f', 'h', 't', 'v', 'y']);
        assert!(qwerty_neighbours('1').is_empty());
    }

    #[test]
    fn a_letter_no_rule_takes_is_corrected() {
        assert_eq!(
            fix("kufteikimashita", true).as_deref(),
            Some("kutteikimashita")
        );
        assert_eq!(fix("arigayou", true).as_deref(), Some("arigatou"));
    }

    #[test]
    fn kana_that_read_well_stand() {
        for keys in [
            "kutteikimashita",
            "arigatou",
            "watashiha",
            "konnichiha",
            "nakattayo",
        ] {
            assert_eq!(fix(keys, true), None, "{keys}");
            assert_eq!(fix(keys, false), None, "{keys}");
        }
    }

    #[test]
    fn no_mark_comes_out_of_a_correction() {
        // `zk` is ↑ and `z-` 〜 in the rules: no slip turns into them
        assert_ne!(fix("ra-skomu", true).as_deref(), Some("ra-zkomu"));
        assert_ne!(fix("a-bitora-zi", true).as_deref(), Some("z-bitora-zi"));
    }

    #[test]
    fn a_word_in_letters_stands_and_a_slip_at_the_head_does_not() {
        // Lサイズ, gである: the kana after the letter read better alone
        for keys in ["lsaizu", "gdearu", "xha"] {
            assert_eq!(fix(keys, true), None, "{keys}");
        }
        // ともだち reads far better than もだち
        assert_eq!(fix("tpmodachi", true).as_deref(), Some("tomodachi"));
    }

    #[test]
    fn the_unfired_tail_stays() {
        // `sh` may still become しゃ: nothing to judge there yet
        assert_eq!(fix("watash", false), None);
    }

    #[test]
    fn touch_decides_a_slip_that_reads_as_kana() {
        let romaji = RomajiConverter::new();
        let judge = |alternatives: Vec<(char, f32)>| {
            let mut keys: Vec<Keystroke> = "arigatoi".chars().map(Keystroke::typed).collect();
            keys[7].alternatives = Some(alternatives);
            correct(
                &Request {
                    editable: 0..keys.len(),
                    keys: &keys,
                    tail: 0,
                    ended: true,
                },
                &romaji,
                KanaLm::shared(),
            )
        };
        // `i` touched at its edge toward `u`: ありがとい was ありがとう
        assert_eq!(
            judge(vec![('u', -0.2), ('o', -3.0)]).as_deref(),
            Some("arigatou")
        );
        // touched in the middle of `i`: it stands
        assert_eq!(judge(vec![('u', -8.0)]), None);
        // and without a word from the keyboard the kana alone are not enough
        assert_eq!(fix("arigatoi", true), None);
    }
}
