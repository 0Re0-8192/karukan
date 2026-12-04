//! English words mixed into kana typing: `konopcnowindowsdehenkan` reads
//! このpcのwindowsでへんかん, with the kana runs between the words converted
//! by the model as usual.
//!
//! The typed keystrokes are split into English words (a bundled list of
//! common words) and runs that are complete kana. An English piece is only
//! allowed where the keystrokes are *not* readable as kana (`windows`,
//! `pc`), so ordinary Japanese typing (`ten`, `kan`, `ohayou`) is never
//! reinterpreted, and the whole thing is only attempted when the romaji
//! leaves something that cannot be kana.

use std::collections::HashSet;
use std::sync::OnceLock;

use super::*;

const MIN_WORD: usize = 2;
const MAX_KANA_RUN: usize = 12;
/// Two-letter words are mostly noise (`uh`, `ou`); only these count.
const SHORT_WORDS: [&str; 13] = [
    "pc", "tv", "os", "id", "ok", "ui", "ai", "cd", "dj", "pm", "vs", "ip", "mp",
];

fn words() -> &'static HashSet<&'static str> {
    static WORDS: OnceLock<HashSet<&'static str>> = OnceLock::new();
    WORDS.get_or_init(|| {
        // common words, plus product and tech names the list lacks
        include_str!("../../../data/english_words.txt")
            .lines()
            .chain(include_str!("../../../data/english_extra.txt").lines())
            .map(str::trim)
            .filter(|w| w.len() >= 3 || SHORT_WORDS.contains(w))
            .collect()
    })
}

/// Whether `s` (lowercase) is how a listed English word starts.
pub(super) fn starts_english_word(s: &str) -> bool {
    static SORTED: OnceLock<Vec<&'static str>> = OnceLock::new();
    let sorted = SORTED.get_or_init(|| {
        let mut v: Vec<&str> = words().iter().copied().collect();
        v.sort_unstable();
        v
    });
    let i = sorted.partition_point(|w| *w < s);
    sorted.get(i).is_some_and(|w| w.starts_with(s))
}

/// Long product and tech names that win even where the keystrokes also
/// read as kana (`youtube` is also ようつべ).
fn names() -> &'static HashSet<&'static str> {
    static NAMES: OnceLock<HashSet<&'static str>> = OnceLock::new();
    NAMES.get_or_init(|| {
        include_str!("../../../data/english_extra.txt")
            .lines()
            .map(str::trim)
            .filter(|w| w.len() >= 6)
            .collect()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Piece {
    /// An English word, as typed.
    English(String),
    /// Keystrokes that read as kana.
    Kana(String),
    /// Marks and digits beside kana: what kana input makes of them (`]` 」,
    /// `.` 。), without the model.
    Typed(String),
}

/// Top-level domains that mark `a.b` as a host name (`example.com`).
const LONG_TLDS: [&str; 9] = [
    "com", "net", "org", "dev", "app", "info", "biz", "edu", "gov",
];
/// Two-letter ones: also ordinary kana typing (`asu.ne` is あす。ね), so a host
/// name needs a label before them that cannot be kana (`example.jp`).
const SHORT_TLDS: [&str; 12] = [
    "jp", "io", "ai", "co", "tv", "us", "uk", "de", "fr", "cn", "kr", "me",
];

/// Byte ranges of `raw` that are host names: letters joined by single dots,
/// ending in a known top-level domain. `kana` says whether a run of keys
/// reads as kana on its own. A trailing dot or a half-typed domain
/// (`example.j`) is not one yet, so the word flips to English when the
/// domain is complete.
pub(super) fn host_names(raw: &str, kana: &impl Fn(&str) -> bool) -> Vec<(usize, usize)> {
    let bytes = raw.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if !bytes[i].is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        // a run of letters and dots, ending on a letter
        let start = i;
        while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] == b'.') {
            i += 1;
        }
        let mut end = i;
        while end > start && bytes[end - 1] == b'.' {
            end -= 1;
        }
        let run = raw[start..end].to_ascii_lowercase();
        let labels: Vec<&str> = run.split('.').collect();
        if labels.len() < 2 || labels.iter().any(|l| l.is_empty()) {
            continue;
        }
        let tld = labels[labels.len() - 1];
        let before = &labels[..labels.len() - 1];
        let host = LONG_TLDS.contains(&tld)
            || (SHORT_TLDS.contains(&tld) && before.iter().any(|l| !kana(l)));
        if host {
            out.push((start, end));
        }
    }
    out
}

/// Keys no one types kana with: `q`, `c` outside `ch`, and `th` before a,
/// e, o, u (`the` てぇ; `thi` is the ティ of ぱーてぃー). An English word that
/// only reads as kana through them (`income` いんこめ, `the`) was typed as
/// English. (`l`/`x` small kana and `v` are typed in Japanese too — あぁ,
/// ねゔぁろ —, so they count only where the kana they make cannot be
/// Japanese: see [`impossible_small_kana`].)
pub(super) fn unnatural_spelling(word: &str) -> bool {
    let b = word.as_bytes();
    b.iter().enumerate().any(|(i, &c)| match c {
        b'q' => true,
        b'c' => b.get(i + 1) != Some(&b'h'),
        b't' => {
            b.get(i + 1) == Some(&b'h') && matches!(b.get(i + 2), Some(b'a' | b'e' | b'o' | b'u'))
        }
        _ => false,
    })
}

/// The vowel a kana ends in, for the small vowel that lengthens it (かぁ).
fn vowel_of(c: char) -> Option<char> {
    const ROWS: [(&str, char); 5] = [
        ("あかさたなはまやらわがざだばぱぁゃゎ", 'a'),
        ("いきしちにひみりぎじぢびぴぃ", 'i'),
        ("うくすつぬふむゆるぐずづぶぷゔぅゅ", 'u'),
        ("えけせてねへめれげぜでべぺぇ", 'e'),
        ("おこそとのほもよろをごぞどぼぽぉょ", 'o'),
    ];
    ROWS.iter()
        .find(|(row, _)| row.contains(c))
        .map(|&(_, v)| v)
}

/// Whether `kana` holds a small kana no Japanese word has where it stands:
/// at the start (ぁちん, `latin`), after ん or another small kana (おんぃね,
/// `online`; ふぃぇ, `file`) unless it draws that one out (まぁぁ), or after
/// a kana it neither lengthens (かぁ) nor forms a sound with (ふぁ, てぃ,
/// うぇ, きゃ). Typed so, the letters were English.
pub(super) fn impossible_small_kana(kana: &str) -> bool {
    let chars: Vec<char> = kana.chars().collect();
    chars.iter().enumerate().any(|(i, &c)| {
        let combos = match c {
            'ゃ' | 'ゅ' | 'ょ' => "きしちにひみりぎじぢびぴてでふゔ",
            'ゎ' => "くぐ",
            'ぁ' => "ふゔつくぐうすず",
            'ぃ' => "ふゔつくぐうてでとどすずい",
            'ぅ' => "とどふゔくぐう",
            'ぇ' => "ふゔつくぐうしじちいきぎひびぴみりにてで",
            'ぉ' => "ふゔつくぐうとど",
            _ => return false,
        };
        let Some(&p) = i.checked_sub(1).and_then(|j| chars.get(j)) else {
            return true;
        };
        // a small vowel drawn out after one of its own vowel, small ones
        // too (まぁぁ, へぇぇ, きゃぁ)
        let lengthens =
            "ぁぃぅぇぉ".contains(c) && vowel_of(p).is_some() && vowel_of(p) == vowel_of(c);
        if lengthens {
            return false;
        }
        if "んっぁぃぅぇぉゃゅょゎー".contains(p) {
            return true;
        }
        !combos.contains(p)
    })
}

/// Whether the keys start with a small vowel or ゃゅょゎ (`la`, `xyo`, `lwa`;
/// not the っ of `ltu`, nor the ん of `xn`).
fn small_kana_start(keys: &str) -> bool {
    let b = keys.as_bytes();
    matches!(b.first(), Some(b'l' | b'x'))
        && matches!(
            b.get(1),
            Some(b'a' | b'i' | b'u' | b'e' | b'o' | b'y' | b'w')
        )
}

/// A listed word, or the plural of one of four letters or more (`relatives`,
/// `boxes`; `cons` would take the start of こんsちつて for `con`). `after` is
/// the letters that follow: where they could make a syllable with the `s`
/// (`pack|shudou` しゅどう, not `packs|hudou`), the plural needs a particle
/// after it (`relatives|ha`).
fn listed(w: &str, after: &str) -> bool {
    if derived(w) {
        return true;
    }
    let plural = [w.strip_suffix("es"), w.strip_suffix('s')]
        .into_iter()
        .flatten()
        .any(|b| b.len() >= 4 && derived(b));
    let s_starts_syllable = after.starts_with(['a', 'i', 'u', 'e', 'o', 'h', 'y']);
    plural && (!s_starts_syllable || AFTER_NOUN.iter().any(|p| after.starts_with(p)))
}

/// A listed word, or one with -er, -ed or -ing on a listed word of four
/// letters or more (`install|er`, `updat|er`, `scan|n|er`, `upload|ed`,
/// `updat|ing`): the list holds the common words, not every form of them, and
/// `installer` came out installえr, its `er` read as kana. None of these
/// forms reads as kana (they end in r, d, g), so they are only taken where
/// the keys are not kana anyway.
fn derived(w: &str) -> bool {
    let words = words();
    if words.contains(w) {
        return true;
    }
    // a base that is a form itself is not one to build on: the list holds
    // inflections (owed), and owed + d + ing + s made `kon|oweddings` of
    // このweddingsは
    let base = |b: &str| words.contains(b) && !b.ends_with("ed") && !b.ends_with("ing");
    let listed_base = |b: &str| {
        b.len() >= 4
            && (base(b)
                // update → updater, updated, updating
                || base(format!("{b}e").as_str())
                // scan → scanner, debug → debugged
                || (b.as_bytes()[b.len() - 1] == b.as_bytes()[b.len() - 2]
                    && !b"aeiou".contains(&b.as_bytes()[b.len() - 1])
                    && base(&b[..b.len() - 1])))
    };
    ["er", "ed", "ing"]
        .iter()
        .any(|suffix| w.strip_suffix(suffix).is_some_and(listed_base))
}

/// What a Japanese sentence goes on with after a noun: a particle, だ/です,
/// する. An English word reading as kana is only taken for English where
/// the kana after it starts so (`session|wo`), or where nothing follows: a
/// listed word at the head of plain romaji (`woman|aberu` をまなべる,
/// `dense|tu` でんせつ) is followed by the rest of a Japanese word instead.
const AFTER_NOUN: [&str; 21] = [
    "wo", "ga", "ni", "de", "ha", "wa", "no", "to", "mo", "he", "ya", "ka", "da", "na", "su",
    "shi", "si", "sa", "te", "kara", "made",
];

/// Whether `run[i..end]` is a word standing at the edge of the letters: it
/// starts them, and what follows it is nothing or the start of [`AFTER_NOUN`].
fn at_edge(run: &str, i: usize, end: usize) -> bool {
    i == 0 && (end == run.len() || AFTER_NOUN.iter().any(|p| run[end..].starts_with(p)))
}

/// Whether the keys hold three letters or more with no vowel between other
/// keys (ssh, npm, hmm): no romaji reads so, and with the last of them still
/// pending (っ + sh) the reading has no letter left to say so.
pub(super) fn vowelless_run(raw: &str) -> bool {
    raw.split(|c: char| !c.is_ascii_alphabetic()).any(|run| {
        run.len() >= 3
            && !run.bytes().any(|b| b"aeiouAEIOU".contains(&b))
            && !run.bytes().all(|b| b == b'n' || b == b'N')
    })
}

/// How many letters at the head of `tok` (letters right after a digit) end
/// a model number: one to three consonants, kana after them, and no word of
/// three letters or more starting the letters (3055c|doraiba-, not 14|pro).
fn model_suffix(tok: &str, kana: impl Fn(&str) -> bool) -> Option<usize> {
    let low = tok.to_ascii_lowercase();
    if kana(&low) || (3..=low.len()).any(|e| listed(&low[..e], &low[e..])) {
        return None;
    }
    (1..=3.min(low.len().saturating_sub(1)))
        .take_while(|&k| !low[..k].bytes().any(|b| b"aeiou".contains(&b)))
        .find(|&k| kana(&low[k..]))
}

/// Whether a listed word that passes `test` sits anywhere in the letters of
/// `raw` (lowercase; other keys break the runs). `test` is told whether the
/// word stands at the edge of its run of letters ([`at_edge`]).
pub(super) fn contains_word(raw: &str, test: impl Fn(&str, bool) -> bool) -> bool {
    contains_word_after(raw, |w, edge, _| test(w, edge))
}

/// [`contains_word`], `test` also told whether the run of letters follows a
/// digit.
pub(super) fn contains_word_after(raw: &str, test: impl Fn(&str, bool, bool) -> bool) -> bool {
    let b = raw.as_bytes();
    let mut at = 0;
    while at < b.len() {
        if !b[at].is_ascii_alphabetic() {
            at += 1;
            continue;
        }
        let start = at;
        while at < b.len() && b[at].is_ascii_alphabetic() {
            at += 1;
        }
        let after_digit = start > 0 && b[start - 1].is_ascii_digit();
        let run = raw[start..at].to_ascii_lowercase();
        let found = (0..run.len()).any(|i| {
            ((i + MIN_WORD)..=run.len()).any(|end| {
                let w = &run[i..end];
                listed(w, &run[end..]) && test(w, at_edge(&run, i, end), after_digit)
            })
        });
        if found {
            return true;
        }
    }
    false
}

/// Best split of `raw` (ASCII letters) into pieces, or `None` when it has no
/// English word or does not split at all. `kana` says whether a run of
/// keystrokes is complete kana on its own; `foreign` whether a listed word
/// that reads as kana is still English (see `InputMethodEngine::is_foreign_after`;
/// told whether the word stands at the edge of `raw`, [`at_edge`]), which
/// lets it win like a product name.
pub(super) fn split(
    raw: &str,
    kana: impl Fn(&str) -> bool,
    learned: impl Fn(&str) -> bool,
    foreign: impl Fn(&str, bool) -> bool,
) -> Option<Vec<Piece>> {
    if raw.len() < MIN_WORD || !raw.bytes().all(|b| b.is_ascii_alphabetic()) {
        return None;
    }
    let lower = raw.to_ascii_lowercase();
    // all kana already, and no word in it that is English all the same:
    // nothing to restore
    if kana(&lower) && !contains_word(&lower, &foreign) {
        return None;
    }
    let n = raw.len();

    // Score, compared in order: fewest common words, then the English gain,
    // then the fewest pieces. A common word is only there because the keys
    // around it cannot be kana, so the split needing the fewest of them wins;
    // without that a word would grab letters of the syllables beside it
    // (`ko|no` read as `k|ok|`, `a|ri|ma|su` as `a|rim|ass|u`), each such
    // fragment being a word that is not kana on its own — and always one word
    // more. Counting words, not letters, keeps a whole word whole where its
    // start also reads as kana (`return`, not `re|turn`). Product names and
    // learned words are free: they are meant to win where the keys also read
    // as kana. What follows a word in Japanese is a particle or する — が, を,
    // に, で, する — not a bare vowel, so a word leaving the kana a vowel start
    // gains less: 3·len² less, which is about what one more letter is worth
    // (len³ − (len−1)³), so `return|suru` beats `returns|uru` while
    // `international|ization` still beats `inter|nationalization`.
    #[derive(Clone)]
    struct Step {
        score: (i64, usize, i64),
        end: usize,
        english: bool,
    }
    let mut best: Vec<Option<Step>> = vec![None; n + 1];
    best[n] = Some(Step {
        score: (0, 0, 0),
        end: n,
        english: false,
    });
    for i in (0..n).rev() {
        let mut here: Option<Step> = None;
        let consider = |end: usize, english: bool, cost: i64, here: &mut Option<Step>| {
            let Some(next) = &best[end] else { return };
            // cubed, so one long word beats several short ones that merely
            // fit (windows, not now+in+dow+sd)
            let len = end - i;
            let b = lower.as_bytes();
            let kana_after = english && end < n && !next.english;
            let vowel_after = kana_after && matches!(b[end], b'a' | b'i' | b'u' | b'e' | b'o');
            // likewise a word ending in an `s` that would start the kana's
            // first syllable (`packs|hudou` for `pack|shudou` しゅどう), unless
            // a particle follows (`relatives|ha`)
            let s_borrowed = kana_after
                && b[end - 1] == b's'
                && matches!(b[end], b'h' | b'y')
                && !AFTER_NOUN.iter().any(|p| lower[end..].starts_with(p));
            // and no kana after a word starts with a small vowel (`le` ぇ):
            // no Japanese does, so the split that leaves one cut a word
            // wrong (`ko|nosing|le` for `kono|single`)
            if kana_after && small_kana_start(&lower[end..]) {
                return;
            }
            let gain = match (english, vowel_after || s_borrowed) {
                (false, _) => 0,
                (true, false) => len.pow(3),
                (true, true) => len.pow(3).saturating_sub(3 * len.pow(2)).max(1),
            };
            let score = (next.score.0 - cost, next.score.1 + gain, next.score.2 - 1);
            if here.as_ref().is_none_or(|h| score > h.score) {
                *here = Some(Step {
                    score,
                    end,
                    english,
                });
            }
        };
        for end in (i + MIN_WORD)..=n {
            let run = &lower[i..end];
            let learned = learned(run);
            let named = names().contains(run);
            // a form the list only has the base of (bard → barded) whose last
            // consonant would start the kana's first syllable took it from
            // them: `bar|deatta` (であった), not `barded|eatta`
            let borrowed_ending = !learned
                && !words().contains(run)
                && lower[end..].starts_with(['a', 'i', 'u', 'e', 'o']);
            if (listed(run, &lower[end..]) && !borrowed_ending) || learned {
                let edge = at_edge(&lower, i, end);
                // the plural of an English word that reads as kana is English
                // too (`relatives`, though `relative|sha` would also fit), of
                // four letters or more as in `listed` (`cons` would take the
                // start of `constitute` as the plural of `con`)
                let foreign_word = |w: &str| kana(w) && foreign(w, edge);
                let free = named
                    || learned
                    || foreign_word(run)
                    || run
                        .strip_suffix('s')
                        .is_some_and(|b| b.len() >= 4 && foreign_word(b));
                if !kana(run) || free {
                    consider(end, true, if free { 0 } else { 1 }, &mut here);
                }
            }
        }
        for end in (i + 1)..=n.min(i + MAX_KANA_RUN) {
            if kana(&lower[i..end]) {
                consider(end, false, 0, &mut here);
            }
        }
        best[i] = here;
    }

    if best[0].as_ref()?.score.1 == 0 {
        return None;
    }
    let mut pieces: Vec<Piece> = Vec::new();
    let mut i = 0;
    while i < n {
        let step = best[i].as_ref()?;
        if step.english {
            pieces.push(Piece::English(raw[i..step.end].to_string()));
        } else {
            match pieces.last_mut() {
                Some(Piece::Kana(run)) => run.push_str(&raw[i..step.end]),
                _ => pieces.push(Piece::Kana(raw[i..step.end].to_string())),
            }
        }
        i = step.end;
    }
    Some(pieces)
}

impl InputMethodEngine {
    /// Whether the typed romaji left something that cannot be kana: an ASCII
    /// letter already settled into the reading (`ウィンドws`) or a pending
    /// tail no kana starts with (`ws`). Plain Japanese typing never does.
    fn has_romaji_leftover(&self, converted: &str) -> bool {
        let pending = self.input_buf.pending();
        converted.chars().any(|c| c.is_ascii_alphabetic())
            || self
                .input_buf
                .reading()
                .chars()
                .any(|c| c.is_ascii_alphabetic())
            || (!pending.is_empty()
                && self
                    .converters
                    .romaji
                    .pending_expansions(&pending)
                    .is_empty())
    }

    /// The kana a run of keystrokes spells, `None` when part of it cannot
    /// be kana. A last lone `n` counts as ん here: inside a longer word
    /// (`kensaku`) it is one, so `ken` must not pass for an English word.
    fn kana_of(&self, run: &str) -> Option<String> {
        let k = self.converters.romaji.convert_settle(run);
        (!k.is_empty() && k.chars().all(|c| !c.is_ascii())).then_some(k)
    }

    /// Whether `word` (listed, lowercase) is English even though it reads as
    /// kana: spelled with keys no one types kana with ([`unnatural_spelling`]:
    /// `income`), reading as kana no Japanese has ([`impossible_small_kana`]:
    /// `online` おんぃね), or — where it stands at the edge of its run of
    /// letters (`at_start`, [`at_edge`]) — long and reading as no word the dictionaries know
    /// (`session` せっしおん, `animation` あにまちおん). A Japanese word typed
    /// in romaji is one the dictionary has (`karaoke` からおけ); and inside a
    /// run the letters of Japanese words fall into English ones all the time
    /// (しんしゃで holds `shade`, されたいんたー `retain`), so there the
    /// dictionary test is not made.
    ///
    /// Right after a digit (`after_digit`) the kana are often a counter and a
    /// particle (3|shade is 3社で), so there kana that split into a
    /// dictionary word and a particle are Japanese too.
    pub(super) fn is_foreign_after(&self, word: &str, at_start: bool, after_digit: bool) -> bool {
        if unnatural_spelling(word) {
            return true;
        }
        let Some(k) = self.kana_of(word) else {
            return false;
        };
        let known = |k: &str| {
            [self.dicts.user.as_ref(), self.dicts.system.as_ref()]
                .into_iter()
                .flatten()
                .any(|d| d.exact_match_search(k).is_some())
        };
        let counted = || {
            after_digit
                && ["で", "が", "を", "に", "は", "の", "と", "も", "へ", "や"]
                    .iter()
                    .any(|p| k.strip_suffix(p).is_some_and(|w| !w.is_empty() && known(w)))
        };
        impossible_small_kana(&k) || (at_start && word.len() >= 5 && !known(&k) && !counted())
    }

    /// Whether the keys hold a listed word that is English though it reads
    /// as kana (see [`Self::is_foreign_after`]).
    pub(super) fn has_foreign_word(&self, raw: &str) -> bool {
        contains_word_after(raw, |w, at_start, after_digit| {
            self.kana_of(w).is_some() && self.is_foreign_after(w, at_start, after_digit)
        })
    }

    /// Pieces for the keystrokes in `raw` (see [`split`]), or `None` when no
    /// English word is in them. Host names such as `example.jp` are carried
    /// whole, dots included. The letters between other keys (marks, digits)
    /// are split on their own, and those keys then go by what is around
    /// them: between two English words they are typed as they are
    /// (`energy-bill.pdf`); beside kana they are part of the kana typing
    /// (`-` is the ー of でーた, `]` the 」 before と); digits elsewhere stay
    /// digits, out of the model. Letters that are neither kana nor a word (`pdf`) are English
    /// where a mark joins them to a word, and spoil the whole otherwise — a
    /// typo in Japanese romaji must not turn into English.
    fn english_pieces(&self, raw: &str) -> Option<Vec<Piece>> {
        enum Part {
            Word(String),
            /// Kana keys; `true` when they are a whole run of letters on
            /// their own (`you` in `where you can`)
            Kana(String, bool),
            Mark(String),
            /// Spaces (Shift+Space)
            Blank(String),
            /// Digits, with the marks between them (`1.48.83`, `2019/06`)
            Number(String),
            Unknown(String),
        }
        let is_blank = |c: char| c == ' ' || c == '\u{3000}';
        // kana no Japanese has (`pageswo` ぱげすぉ) are no kana typing
        let kana = |run: &str| {
            self.kana_of(run)
                .is_some_and(|k| !impossible_small_kana(&k))
        };
        let learned = |w: &str| self.corrections.is_known(w);
        let foreign_after = |w: &str, at_start: bool, after_digit: bool| {
            self.is_foreign_after(w, at_start, after_digit)
        };
        let mut parts: Vec<Part> = Vec::new();
        let push_gap = |gap: &str, parts: &mut Vec<Part>| {
            let mut rest = gap;
            while let Some(first) = rest.chars().next() {
                let take = |pred: &dyn Fn(char) -> bool| {
                    rest.char_indices()
                        .find(|&(_, c)| !pred(c))
                        .map_or(rest.len(), |(i, _)| i)
                };
                let (n, kind) = if first.is_ascii_alphabetic() {
                    (take(&|c| c.is_ascii_alphabetic()), 0)
                } else if is_blank(first) {
                    (take(&is_blank), 1)
                } else if first.is_ascii_digit() {
                    // digits, and a mark only where a digit follows it
                    let b = rest.as_bytes();
                    let mut n = 0;
                    while n < b.len()
                        && (b[n].is_ascii_digit()
                            || (b".,:/-".contains(&b[n])
                                && b.get(n + 1).is_some_and(u8::is_ascii_digit)))
                    {
                        n += 1;
                    }
                    (n, 3)
                } else {
                    (
                        take(&|c| !c.is_ascii_alphabetic() && !is_blank(c) && !c.is_ascii_digit()),
                        2,
                    )
                };
                let (tok, tail) = rest.split_at(n);
                rest = tail;
                match kind {
                    1 => parts.push(Part::Blank(tok.to_string())),
                    2 => parts.push(Part::Mark(tok.to_string())),
                    3 => parts.push(Part::Number(tok.to_string())),
                    // a few consonants right after a digit, then kana, with no
                    // word at the head of the letters, are the end of a model
                    // number (3055c|doraiba-, 1441cc|dearu); 14|pro, 1|lesson
                    // start with a word and are looked up as usual
                    _ if matches!(parts.last(), Some(Part::Number(_)))
                        && model_suffix(tok, kana).is_some() =>
                    {
                        let k = model_suffix(tok, kana).unwrap_or(0);
                        parts.push(Part::Number(tok[..k].to_string()));
                        parts.push(Part::Kana(tok[k..].to_string(), false));
                    }
                    // letters with no vowel are no romaji (ssh came out っsh,
                    // hmm hっm, npm んpm): they are typed as they are, unless
                    // the rules turn them wholly into kana or a mark (nn ん,
                    // zl →, zk ↑)
                    _ if !tok.bytes().any(|b| b"aeiouAEIOU".contains(&b)) && !kana(tok) => {
                        parts.push(Part::Word(tok.to_string()))
                    }
                    _ => match split(tok, kana, learned, {
                        let after_digit = matches!(parts.last(), Some(Part::Number(_)));
                        move |w: &str, at_start: bool| foreign_after(w, at_start, after_digit)
                    }) {
                        Some(ps) => parts.extend(ps.into_iter().map(|p| match p {
                            Piece::English(w) => Part::Word(w),
                            Piece::Kana(k) | Piece::Typed(k) => Part::Kana(k, false),
                        })),
                        // letters that hold no word stay kana even where the kana
                        // are odd (わぃふぁい for Wi-Fi): only a word is a reason
                        // to leave kana typing
                        None if self.kana_of(tok).is_some() => {
                            parts.push(Part::Kana(tok.to_string(), true))
                        }
                        None => parts.push(Part::Unknown(tok.to_string())),
                    },
                }
            }
        };
        let mut at = 0;
        for (s, e) in host_names(raw, &kana) {
            push_gap(&raw[at..s], &mut parts);
            parts.push(Part::Word(raw[s..e].to_string()));
            at = e;
        }
        push_gap(&raw[at..], &mut parts);

        // Words that read as kana (`you`, `can`) are English among English
        // words: a listed word standing on its own with a word one space
        // away (`where you can post`), spreading along the phrase.
        let is_word = |p: Option<&Part>| matches!(p, Some(Part::Word(_)));
        loop {
            let found = (0..parts.len()).find(|&i| {
                let Part::Kana(run, true) = &parts[i] else {
                    return false;
                };
                let alone = |j: Option<usize>| {
                    j.and_then(|j| parts.get(j))
                        .is_none_or(|p| matches!(p, Part::Blank(_) | Part::Mark(_)))
                };
                let spaced_word = |j: Option<usize>, k: Option<usize>| {
                    matches!(j.and_then(|j| parts.get(j)), Some(Part::Blank(_)))
                        && is_word(k.and_then(|k| parts.get(k)))
                };
                // nn is how ん is typed (`mann` まん), not an English ending
                listed(&run.to_ascii_lowercase(), "")
                    && !run.to_ascii_lowercase().ends_with("nn")
                    && alone(i.checked_sub(1))
                    && alone(Some(i + 1))
                    && (spaced_word(i.checked_sub(1), i.checked_sub(2))
                        || spaced_word(Some(i + 1), Some(i + 2)))
            });
            let Some(i) = found else { break };
            if let Part::Kana(run, _) = &parts[i] {
                parts[i] = Part::Word(run.clone());
            }
        }

        // Letters that are neither kana nor a word are English beside a word
        // across a mark (`bill.pdf`) or standing apart after a space (`ver
        // 1.48`); anywhere else they are a typo in romaji, and the whole is
        // left to kana input.
        let word_beside = |parts: &[Part], i: usize, step: isize| -> bool {
            let mut j = i as isize + step;
            let mut crossed = false;
            while j >= 0 && (j as usize) < parts.len() {
                match &parts[j as usize] {
                    Part::Mark(_) | Part::Blank(_) | Part::Number(_) => crossed = true,
                    Part::Word(_) => return crossed,
                    _ => return false,
                }
                j += step;
            }
            false
        };
        let blank_beside = |parts: &[Part], i: usize| {
            [i.checked_sub(1), Some(i + 1)]
                .into_iter()
                .any(|j| matches!(j.and_then(|j| parts.get(j)), Some(Part::Blank(_))))
        };
        let unknown_is_word: Vec<bool> = (0..parts.len())
            .map(|i| {
                matches!(parts[i], Part::Unknown(_))
                    && (word_beside(&parts, i, -1)
                        || word_beside(&parts, i, 1)
                        || blank_beside(&parts, i))
            })
            .collect();
        for (i, is_word) in unknown_is_word.into_iter().enumerate() {
            if let Part::Unknown(w) = &parts[i] {
                if !is_word {
                    return None;
                }
                parts[i] = Part::Word(w.clone());
            }
        }
        if !parts.iter().any(|p| matches!(p, Part::Word(_))) {
            return None;
        }
        let mut pieces: Vec<Piece> = Vec::new();
        for i in 0..parts.len() {
            let prev = i.checked_sub(1).and_then(|j| parts.get(j));
            let next = parts.get(i + 1);
            let kana = |p: Option<&Part>| matches!(p, Some(Part::Kana(..)));
            let piece = match &parts[i] {
                Part::Word(w) => Piece::English(w.clone()),
                Part::Kana(k, _) => Piece::Kana(k.clone()),
                // a space inside an English phrase is part of it; beside
                // kana it is typed as it is, held out of the model
                Part::Blank(b) if is_word(prev) && is_word(next) => Piece::English(b.clone()),
                Part::Blank(b) => Piece::Typed(b.clone()),
                // digits stay out of the model, as on the chunk grid
                Part::Number(d) => Piece::Typed(d.clone()),
                Part::Mark(m) => {
                    let word_or_number =
                        |p: Option<&Part>| matches!(p, Some(Part::Word(_) | Part::Number(_)));
                    let open = |p: Option<&Part>| p.is_none_or(|p| matches!(p, Part::Blank(_)));
                    // a path or an address: `/restaurants/24/`, `.org`
                    let path = m.chars().all(|c| "./-_@#:~".contains(c))
                        && ((word_or_number(prev)
                            && (word_or_number(next) || (open(next) && m == "/")))
                            || (open(prev) && is_word(next) && (m == "." || m == "/")));
                    if path || (is_word(prev) && is_word(next)) {
                        Piece::English(m.clone())
                    } else if kana(prev) || kana(next) {
                        // part of the kana typing beside it: `-` is ー in でーた,
                        // `]` closes 「」 before と
                        Piece::Kana(m.clone())
                    } else {
                        Piece::Typed(m.clone())
                    }
                }
                Part::Unknown(_) => unreachable!("resolved above"),
            };
            // neighbouring runs of one kind are one run, as `split` leaves them
            match (pieces.last_mut(), piece) {
                (Some(Piece::Kana(a)), Piece::Kana(b)) => a.push_str(&b),
                (Some(Piece::English(a)), Piece::English(b)) => a.push_str(&b),
                (_, p) => pieces.push(p),
            }
        }
        Some(pieces)
    }

    /// Whether the keystrokes in `raw` hold an English word among the kana
    /// (see [`Self::english_pieces`]).
    pub(super) fn english_pieces_of(&self, raw: &str) -> bool {
        self.english_pieces(raw).is_some()
    }

    /// English words verbatim; kana runs through the model, each with the
    /// text before it as left context.
    fn assemble_pieces(&mut self, pieces: &[Piece]) -> String {
        let base = self.truncate_context_for_api();
        let mut out = String::new();
        for piece in pieces {
            match piece {
                Piece::English(w) => out.push_str(w),
                Piece::Typed(t) => out.push_str(&with_decimal_points(
                    self.converters.romaji.convert_settle(t),
                )),
                Piece::Kana(run) => {
                    let reading = self
                        .kana_of(run)
                        .unwrap_or_else(|| self.converters.romaji.convert_flush(run));
                    let lctx = self.lctx_for(&base, &out);
                    let converted = self.convert_chunk(&reading, &lctx);
                    let after_word = out.ends_with(|c: char| c.is_ascii_alphabetic());
                    if after_word {
                        out.push_str(&keep_typed_spelling(run, &converted));
                    } else {
                        out.push_str(&converted);
                    }
                }
            }
        }
        out
    }

    /// The English-mixed reading of what was typed, for the Space
    /// conversion, when the keystrokes are known and consistent with the
    /// reading.
    pub(super) fn english_mix_candidate(&mut self, reading: &str) -> Option<String> {
        if !self.config.english_mix
            || self.mode.current() != InputMode::Hiragana
            || self.raw_keys.is_empty()
        {
            return None;
        }
        // letters the settled reading still holds (っsh for ssh: the sh
        // could still start しゃ while typing, but Space settles it) are left over
        let leftover = self.has_romaji_leftover(reading);
        let raw = self.raw_keys.clone();
        // Edits around the keystrokes (cursor moves, mid-buffer inserts)
        // leave raw_keys stale; only trust it when it reproduces the reading.
        if !with_decimal_points(self.converters.romaji.convert_settle(&raw))
            .eq_ignore_ascii_case(reading)
        {
            return None;
        }
        // A lone English word (tokyo) is offered even when it reads as kana,
        // and so is one the user spelled out before (repo).
        let lower = raw.to_ascii_lowercase();
        if (raw.len() >= 4 && words().contains(lower.as_str())) || self.corrections.is_known(&lower)
        {
            return (raw != reading).then_some(raw);
        }
        if !leftover && !self.has_foreign_word(&raw) && !impossible_small_kana(reading) {
            return None;
        }
        let pieces = self.english_pieces(&raw)?;
        let text = self.assemble_pieces(&pieces);
        (text != reading).then_some(text)
    }

    /// The keys as typed (`kaigi` for かいぎ), offered at the tail of the
    /// Space list like MS-IME's raw-input candidate. Only when the
    /// keystrokes are known and reproduce the reading.
    pub(super) fn typed_keys_candidate(&self, reading: &str) -> Option<String> {
        if self.mode.current() != InputMode::Hiragana
            || self.raw_keys.is_empty()
            || !self.raw_keys.chars().all(|c| c.is_ascii_graphic())
        {
            return None;
        }
        if !with_decimal_points(self.converters.romaji.convert_settle(&self.raw_keys))
            .eq_ignore_ascii_case(reading)
        {
            return None;
        }
        (self.raw_keys != reading).then(|| self.raw_keys.clone())
    }

    /// The keystrokes of the current composition as typed, for a frontend to
    /// show beside the candidates. Empty when unknown, or when edits around
    /// them (cursor moves, mid-buffer inserts) mean they no longer spell the
    /// composition. Keeps following Backspace-out-of-conversion and the like,
    /// which a frontend counting keys itself cannot see.
    pub fn typed_keys(&self) -> String {
        if self.raw_keys.is_empty() || !self.raw_keys.chars().all(|c| c.is_ascii_graphic()) {
            return String::new();
        }
        if self.mode.current() == InputMode::Hiragana {
            let romaji = &self.converters.romaji;
            if !with_decimal_points(romaji.convert_settle(&self.raw_keys))
                .eq_ignore_ascii_case(&self.input_buf.settled_reading(romaji))
            {
                return String::new();
            }
        }
        self.raw_keys.clone()
    }

    /// The typed keys as kana (`かいぎ` for `kaigi`), for the frontend's
    /// typed-keys row: the reading of what was typed, while the preedit shows its
    /// conversion. Direct input (alphabet, emoji) shows the keys themselves.
    pub fn typed_kana(&self) -> String {
        let keys = self.typed_keys();
        if keys.is_empty() || matches!(self.mode.current(), InputMode::Alphabet | InputMode::Emoji)
        {
            return keys;
        }
        // While typing a last `n` may still become な; once the composition
        // is converted it has settled into ん, like the reading behind the list.
        let romaji = &self.converters.romaji;
        let kana = if matches!(self.state, InputState::Composing { .. }) {
            romaji.convert_flush(&keys)
        } else {
            romaji.convert_settle(&keys)
        };
        with_decimal_points(kana)
    }

    /// Live conversion text with English words restored, for a model answer
    /// that still carries unresolved romaji (`ウィンドws`): the keystrokes
    /// before the pending tail, mixed. `None` when the answer is clean or
    /// the keystrokes do not make an English-mixed reading.
    pub(super) fn live_english(&mut self, converted: &str) -> Option<String> {
        if !self.config.english_mix
            || self.mode.current() != InputMode::Hiragana
            || self.raw_keys.is_empty()
        {
            return None;
        }
        let pending = self.input_buf.pending();
        let tail = self.converters.romaji.convert_flush(&pending);
        // nothing left over that cannot be kana: only a word that is English
        // all the same (`online`, `session`) or one the user spelled out
        // before turns the text to English
        if !self.has_romaji_leftover(converted)
            && !self.has_foreign_word(&self.raw_keys)
            && !vowelless_run(&self.raw_keys)
            && !impossible_small_kana(&self.input_buf.reading())
        {
            return self.learned_word_as_typed(&pending);
        }
        let romaji = &self.converters.romaji;
        if !with_decimal_points(romaji.convert_settle(&self.raw_keys))
            .eq_ignore_ascii_case(&self.input_buf.settled_reading(romaji))
        {
            return None;
        }
        // The caller appends `tail` (the pending keystrokes as typed) after
        // this text, so the mixed text must end with it. A partial last
        // syllable (`windowsd`) is carried over verbatim.
        let raw = self.raw_keys.clone();
        let n = raw.len();
        let (pieces, rest) = (0..=3.min(n))
            .filter(|k| raw.is_char_boundary(n - k))
            .find_map(|k| {
                let (head, rest) = raw.split_at(n - k);
                // What is carried over verbatim must be the pending keystrokes
                // themselves, never settled letters.
                if !rest.chars().all(|c| c.is_ascii_alphabetic()) || !tail.ends_with(rest) {
                    return None;
                }
                let pieces = self.english_pieces(head)?;
                // Cheap shape check before any model call: the text has to
                // end with the pending tail the caller will append (a kana
                // run counts as one non-ASCII char).
                let shape: String = pieces
                    .iter()
                    .map(|p| match p {
                        Piece::English(w) | Piece::Typed(w) => w.as_str(),
                        Piece::Kana(_) => "\u{3042}",
                    })
                    .chain(std::iter::once(rest))
                    .collect();
                shape
                    .ends_with(tail.as_str())
                    .then(|| (pieces, rest.to_string()))
            })?;
        // The model already wrote out an English word the keys spell that
        // the lists lack, longer than any word the split found (こんsちつて →
        // `constitute`, where the split could only take the listed `cons`):
        // its answer stands. A shorter one (`Inves` for `investigation`) is
        // the model breaking off, and the split's word wins, and so does a
        // listed word the model ran on into its particle (`typega` for
        // `type|が`).
        let raw_lower = self.raw_keys.to_ascii_lowercase();
        let longest = pieces
            .iter()
            .filter_map(|p| match p {
                Piece::English(w) => Some(w.len()),
                _ => None,
            })
            .max()
            .unwrap_or(0);
        let model_spelled = converted
            .split(|c: char| !c.is_ascii_alphabetic())
            .map(str::to_ascii_lowercase)
            .any(|w| {
                w.len() >= 5
                    && w.len() > longest
                    && raw_lower.contains(&w)
                    && !listed(&w, "")
                    && !AFTER_NOUN.iter().any(|p| {
                        w.strip_suffix(p)
                            .is_some_and(|word| word.len() >= 2 && listed(word, p))
                    })
            });
        if model_spelled {
            return None;
        }
        let text = format!("{}{}", self.assemble_pieces(&pieces), rest);
        text.strip_suffix(tail.as_str()).map(str::to_string)
    }

    /// A word the user spelled out before (picked as typed from the list,
    /// F9/F10) shows as typed while it is typed, even where it reads as
    /// kana (`repo`, not レポ), so Enter commits it as it is. Only the whole
    /// composition, with nothing pending.
    fn learned_word_as_typed(&self, pending: &str) -> Option<String> {
        let raw = &self.raw_keys;
        let word = raw.to_ascii_lowercase();
        if !pending.is_empty() || !self.corrections.is_known(&word) {
            return None;
        }
        let romaji = &self.converters.romaji;
        with_decimal_points(romaji.convert_settle(raw))
            .eq_ignore_ascii_case(&self.input_buf.settled_reading(romaji))
            .then(|| raw.clone())
    }
}

/// A word the list lacks (`internationalization`) splits into a word it has
/// and a kana run (`international` + いざちおん), which the model, reading the
/// word as context, may answer in English — spelled its own way
/// (`isation`). Where the answer opens with letters that are the typed ones
/// give or take two, the typed spelling is kept; the rest of the answer
/// (`は難しい`) stays the model's.
fn keep_typed_spelling(run: &str, converted: &str) -> String {
    let letters = converted
        .bytes()
        .take_while(|b| b.is_ascii_alphabetic())
        .count();
    if letters < 3 || run.len() < letters || !run.is_char_boundary(letters) {
        return converted.to_string();
    }
    let typed = &run[..letters];
    let differ = typed
        .bytes()
        .zip(converted.bytes())
        .filter(|(a, b)| !a.eq_ignore_ascii_case(b))
        .count();
    if differ > 2 {
        return converted.to_string();
    }
    format!("{typed}{}", &converted[letters..])
}

/// What the keys read as, with `.` `,` `-` `/` between digits left as they
/// are (`1.5`, `20,000`, `03-1234`, `2026/11`) — the romaji rules alone read
/// them as `。` `、` `ー` `・`, which the composition no longer holds once the
/// digit after them has been typed.
pub(super) fn with_decimal_points(reading: String) -> String {
    let chars: Vec<char> = reading.chars().collect();
    chars
        .iter()
        .enumerate()
        .map(|(i, &c)| {
            let between = i > 0
                && i + 1 < chars.len()
                && chars[i - 1].is_ascii_digit()
                && chars[i + 1].is_ascii_digit();
            match c {
                '。' if between => '.',
                '、' if between => ',',
                'ー' if between => '-',
                '・' if between => '/',
                c => c,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_kana(run: &str) -> bool {
        let table = [
            "de", "ha", "wo", "ga", "da", "no", "ko", "he", "ni", "n", "u", "ho", "ka", "te",
        ];
        let mut rest = run;
        'outer: while !rest.is_empty() {
            for r in table {
                if let Some(t) = rest.strip_prefix(r) {
                    rest = t;
                    continue 'outer;
                }
            }
            return false;
        }
        !run.is_empty()
    }

    fn show(raw: &str) -> Option<String> {
        split(raw, is_kana, |_| false, |_, _| false).map(|ps| {
            ps.iter()
                .map(|p| match p {
                    Piece::English(w) => format!("[{w}]"),
                    Piece::Kana(k) | Piece::Typed(k) => format!("<{k}>"),
                })
                .collect()
        })
    }

    #[test]
    fn splits_word_and_kana() {
        assert_eq!(show("windowsdeha").as_deref(), Some("[windows]<deha>"));
        assert_eq!(
            show("konopcnowindowsdehenkan").as_deref(),
            Some("<kono>[pc]<no>[windows]<dehenkan>")
        );
    }

    #[test]
    fn kana_readable_runs_stay_kana() {
        // "ten" and "no" are English words but read as kana
        assert_eq!(show("konotenno"), None);
        assert_eq!(show("dehaga"), None);
    }

    #[test]
    fn a_word_never_takes_letters_from_the_syllables_beside_it() {
        // `ok` fits k|ok|... and `rim`/`ass` fit a|rim|ass|u, and none of
        // them is kana on its own; the kana around `null` must still win
        let is_kana = |run: &str| {
            let table = [
                "ko", "no", "wo", "a", "ri", "ma", "su", "ha", "ka", "n", "u",
            ];
            let mut rest = run;
            'outer: while !rest.is_empty() {
                for r in table {
                    if let Some(t) = rest.strip_prefix(r) {
                        rest = t;
                        continue 'outer;
                    }
                }
                return false;
            }
            !run.is_empty()
        };
        let show = |raw: &str| {
            split(raw, is_kana, |_| false, |_, _| false).map(|ps| {
                ps.iter()
                    .map(|p| match p {
                        Piece::English(w) => format!("[{w}]"),
                        Piece::Kana(k) | Piece::Typed(k) => format!("<{k}>"),
                    })
                    .collect::<String>()
            })
        };
        assert_eq!(
            show("kononullwoarimasu").as_deref(),
            Some("<kono>[null]<woarimasu>")
        );
        assert_eq!(show("konokanhanull").as_deref(), Some("<konokanha>[null]"));
    }

    #[test]
    fn a_whole_word_stays_whole_where_its_start_reads_as_kana() {
        // `re`/`to`/`u` are kana, `turn`/`day`/`pdate` are not: still one word
        let is_kana = |run: &str| {
            let table = ["re", "to", "u", "su", "ru", "ha", "wo"];
            let mut rest = run;
            'outer: while !rest.is_empty() {
                for r in table {
                    if let Some(t) = rest.strip_prefix(r) {
                        rest = t;
                        continue 'outer;
                    }
                }
                return false;
            }
            !run.is_empty()
        };
        let show = |raw: &str| {
            split(raw, is_kana, |_| false, |_, _| false).map(|ps| {
                ps.iter()
                    .map(|p| match p {
                        Piece::English(w) => format!("[{w}]"),
                        Piece::Kana(k) | Piece::Typed(k) => format!("<{k}>"),
                    })
                    .collect::<String>()
            })
        };
        assert_eq!(show("returnha").as_deref(), Some("[return]<ha>"));
        assert_eq!(show("todayha").as_deref(), Some("[today]<ha>"));
        assert_eq!(show("updatewo").as_deref(), Some("[update]<wo>"));
    }

    #[test]
    fn a_word_leaves_the_kana_a_consonant_start() {
        // returns|uru and return|suru both fit; Japanese goes on with する
        let is_kana = |run: &str| {
            let table = ["su", "ru", "u", "ha", "wo"];
            let mut rest = run;
            'outer: while !rest.is_empty() {
                for r in table {
                    if let Some(t) = rest.strip_prefix(r) {
                        rest = t;
                        continue 'outer;
                    }
                }
                return false;
            }
            !run.is_empty()
        };
        let pieces = split("returnsuru", is_kana, |_| false, |_, _| false).unwrap();
        assert_eq!(
            pieces,
            vec![Piece::English("return".into()), Piece::Kana("suru".into())]
        );
    }

    #[test]
    fn no_kana_after_a_word_starts_with_a_small_vowel() {
        // ko|nosing|leha and kono|single|ha score alike, but no Japanese
        // goes on with ぇ
        let is_kana = |run: &str| {
            let table = ["ko", "no", "le", "ha"];
            let mut rest = run;
            'outer: while !rest.is_empty() {
                for r in table {
                    if let Some(t) = rest.strip_prefix(r) {
                        rest = t;
                        continue 'outer;
                    }
                }
                return false;
            }
            !run.is_empty()
        };
        let learned = |w: &str| w == "nosing" || w == "single";
        let pieces = split("konosingleha", is_kana, learned, |_, _| false).unwrap();
        assert_eq!(
            pieces,
            vec![
                Piece::Kana("kono".into()),
                Piece::English("single".into()),
                Piece::Kana("ha".into())
            ]
        );
        assert!(small_kana_start("le") && small_kana_start("xyo") && small_kana_start("lwa"));
        assert!(!small_kana_start("ltu") && !small_kana_start("xn") && !small_kana_start("l"));
    }

    #[test]
    fn a_form_of_a_listed_word_leaves_the_kana_their_consonant() {
        // bard is listed and barded only derived from it: its d would start
        // であった
        let is_kana = |run: &str| {
            let table = ["de", "e", "a", "tta", "ko", "u", "cha", "o"];
            let mut rest = run;
            'outer: while !rest.is_empty() {
                for r in table {
                    if let Some(t) = rest.strip_prefix(r) {
                        rest = t;
                        continue 'outer;
                    }
                }
                return false;
            }
            !run.is_empty()
        };
        let show = |raw: &str| {
            split(raw, is_kana, |_| false, |_, _| false).map(|ps| {
                ps.iter()
                    .map(|p| match p {
                        Piece::English(w) => format!("[{w}]"),
                        Piece::Kana(k) | Piece::Typed(k) => format!("<{k}>"),
                    })
                    .collect::<String>()
            })
        };
        assert_eq!(show("bardeatta").as_deref(), Some("[bar]<deatta>"));
        // and vs (english_extra.txt: SCOWL leaves abbreviations out) sits
        // between kana
        assert_eq!(show("kouchavsocha").as_deref(), Some("<koucha>[vs]<ocha>"));
    }

    #[test]
    fn the_typed_spelling_survives_the_model() {
        assert_eq!(
            keep_typed_spelling("izationhamuzukashii", "isationは難しい"),
            "izationは難しい"
        );
        // a real conversion is left alone
        assert_eq!(keep_typed_spelling("dehenkan", "で変換"), "で変換");
        // letters that are not the typed ones are not a respelling
        assert_eq!(keep_typed_spelling("wosuru", "update"), "update");
    }

    #[test]
    fn keeps_typed_case() {
        assert_eq!(show("WindowsDeha").as_deref(), Some("[Windows]<Deha>"));
    }

    #[test]
    fn spellings_no_one_types_kana_with() {
        for w in ["income", "quiz", "the", "though"] {
            assert!(unnatural_spelling(w), "{w}");
        }
        // small kana and ヴ are typed in Japanese too
        for w in [
            "konnichiha",
            "chikara",
            "tabemasu",
            "kyou",
            "aala",
            "nevaro",
            "pa-thi-",
        ] {
            assert!(!unnatural_spelling(w), "{w}");
        }
    }

    #[test]
    fn small_kana_where_no_japanese_has_them() {
        for k in ["おんぃね", "ふぃぇ", "ぁちん", "たぃ"] {
            assert!(impossible_small_kana(k), "{k}");
        }
        for k in [
            "あぁ",
            "ねぇ",
            "ふぁいる",
            "ぱーてぃー",
            "きゃく",
            "うぇぶ",
            "ねゔぁろ",
            "くゎ",
            "まぁぁ",
            "へぇぇ",
            "きゃぁ",
        ] {
            assert!(!impossible_small_kana(k), "{k}");
        }
    }

    #[test]
    fn a_foreign_word_wins_where_it_reads_as_kana() {
        // `online` is also o|n|li|ne; told it is English all the same, it wins
        let is_kana = |run: &str| {
            let table = ["o", "li", "ne", "de", "n"];
            let mut rest = run;
            'outer: while !rest.is_empty() {
                for r in table {
                    if let Some(t) = rest.strip_prefix(r) {
                        rest = t;
                        continue 'outer;
                    }
                }
                return false;
            }
            !run.is_empty()
        };
        let pieces = split("onlinede", is_kana, |_| false, |w, _| w == "online").unwrap();
        assert_eq!(
            pieces,
            vec![Piece::English("online".into()), Piece::Kana("de".into())]
        );
        // and without that it stays kana, as before
        assert_eq!(split("onlinede", is_kana, |_| false, |_, _| false), None);
    }
}
