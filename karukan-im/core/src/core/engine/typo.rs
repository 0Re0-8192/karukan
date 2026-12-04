//! Slipped keys while typing romaji (`[conversion] typo_correction`): the
//! composition is rebuilt from the keys meant (`kufteiki` → くってい…), as
//! [`karukan_engine::typo`] judges them, before it is converted.
//!
//! The keys as typed are kept beside `raw_keys` (which then holds the keys
//! the buffer was built from), with what the keyboard said about each touch
//! ([`InputMethodEngine::process_key_with_alternatives`]). Every keystroke
//! judges again the keys after the last kept cut, so a slip read wrong at
//! first is put right once the kana after it come in; Enter and Space judge
//! once more with the reading complete. Keys typed again after a Backspace
//! are the user's own correction and are never changed.

use karukan_engine::typo::{self, Keystroke, Request};
use karukan_engine::{KanaLm, RomajiConverter};

use super::english_mix::{vowelless_run, with_decimal_points};
use super::*;

/// Particles, as typed, that follow a word written in letters (`rno` Rの).
const PARTICLES: [&str; 12] = [
    "no", "wo", "ga", "ni", "de", "ha", "to", "mo", "he", "ya", "kara", "made",
];

/// Whether a run of letters in `keys` is a word in letters before a
/// particle (`rno` Rの, `mlno` mlの, `swrwo` SWRを, `18.7kwno`): letters with
/// no vowel the rules leave as letters, at the start of the run, then a
/// particle — the whole run when the word is one letter, since a slip at
/// the head of a word (`rmodachi` for ともだち) looks the same.
fn letters_before_particle(keys: &str, romaji: &RomajiConverter) -> bool {
    keys.split(|c: char| !c.is_ascii_alphabetic()).any(|run| {
        let run = run.to_ascii_lowercase();
        let head = run
            .find(|c: char| "aeiou".contains(c))
            .unwrap_or(run.len())
            .min(4);
        (1..=head).any(|k| {
            let (word, rest) = run.split_at(k);
            romaji
                .convert_settle(word)
                .chars()
                .any(|c| c.is_ascii_alphabetic())
                && PARTICLES.iter().any(|p| {
                    if k == 1 {
                        rest == *p
                    } else {
                        rest.starts_with(p)
                    }
                })
        })
    })
}

/// Keys before the last this many are never changed: a slip that far back
/// is the user's to see, and each keystroke stays cheap however long the
/// composition grows.
const WINDOW_KEYS: usize = 40;

impl InputMethodEngine {
    /// Like [`Self::process_key`], with the keys the touch may have been
    /// meant as and their ln weights against the key hit (a touchscreen
    /// keyboard's touch model: Mozc's `probable_key_event`).
    pub fn process_key_with_alternatives(
        &mut self,
        key: &KeyEvent,
        alternatives: Vec<(char, f32)>,
    ) -> EngineResult {
        self.key_alternatives = Some(alternatives);
        let result = self.process_key(key);
        self.key_alternatives = None;
        result
    }

    /// Record a typed key beside `raw_keys`. Keys typed outside kana input
    /// (direct input, katakana) turn the correction off for the composition.
    pub(super) fn record_typed_key(&mut self, ch: char) {
        if !self.config.typo_correction || self.typed.is_none() {
            return;
        }
        let kana_input = self.mode.current() == InputMode::Hiragana && ch.is_ascii();
        match self.typed.as_mut() {
            Some(typed) if kana_input => typed.push(Keystroke {
                key: ch,
                alternatives: self.key_alternatives.take(),
            }),
            _ => self.typed = None,
        }
    }

    /// Backspace took a key: the keys typed again up to where the
    /// composition reached are the user's own.
    pub(super) fn typed_keys_backspaced(&mut self, len_before: usize) {
        let Some(typed) = self.typed.as_mut() else {
            return;
        };
        self.typo_frozen = self.typo_frozen.max(len_before);
        let raw: Vec<char> = self.raw_keys.chars().collect();
        typed.truncate(raw.len());
        // the realignment after a Backspace may respell keys (`kyo` → き is `ki`)
        for (k, &c) in typed.iter_mut().zip(&raw) {
            if k.key != c {
                *k = Keystroke::typed(c);
            }
        }
        while typed.len() < raw.len() {
            typed.push(Keystroke::typed(raw[typed.len()]));
        }
    }

    /// Judge the typed keys again and rebuild the composition from the keys
    /// meant when they differ from what it holds. `ended`: the reading is
    /// complete (Enter, Space). True when the composition changed.
    pub(super) fn correct_typos(&mut self, ended: bool) -> bool {
        let Some(keys) = self.typo_request_keys() else {
            return false;
        };
        // The keys still unfired stay as typed and are not judged: `wased`
        // + Space looks up わせ + `d` (早稲田), and a `d` left at Enter is the
        // user's. The reading is complete only when nothing is left unfired.
        let tail = self.input_buf.pending().chars().count().min(keys.len());
        let end = keys.len() - tail;
        let ended = ended && tail == 0;
        let typed: String = keys.iter().map(|k| k.key).collect();
        let start = self
            .typo_frozen
            .max(keys.len().saturating_sub(WINDOW_KEYS))
            .max(self.typo_cut_start(&keys));
        // English typed among the kana is no slip: the keys stand as typed,
        // and a slip read into them before the word was whole is taken back
        let meant = if start < end && !self.typed_as_english() {
            typo::correct(
                &Request {
                    keys: &keys,
                    editable: start..end,
                    tail,
                    ended,
                },
                &self.converters.romaji,
                KanaLm::shared(),
            )
        } else {
            None
        }
        .unwrap_or(typed);
        if meant == self.raw_keys {
            return false;
        }
        self.rebuild_from_keys(&meant)
    }

    /// The keys to judge: the typed ones where they may still change, the
    /// ones the composition holds before that. `None` when the composition
    /// is not plain kana typing straight from the keys.
    fn typo_request_keys(&self) -> Option<Vec<Keystroke>> {
        let typed = self.typed.as_ref()?;
        let romaji = &self.converters.romaji;
        if !self.config.typo_correction
            || self.mode.current() != InputMode::Hiragana
            || romaji.uses_chain_table()
            || !self.chunk_breaks.is_empty()
            || self.baked.reading.is_some()
            || self.input_buf.cursor() != self.input_buf.char_count()
            || typed.is_empty()
            || typed.len() != self.raw_keys.chars().count()
        {
            return None;
        }
        // the buffer must be what the keys spell, typed straight
        if !with_decimal_points(romaji.convert_settle(&self.raw_keys))
            .eq_ignore_ascii_case(&self.input_buf.settled_reading(romaji))
        {
            return None;
        }
        let frozen = self.typo_frozen.min(typed.len());
        Some(
            self.raw_keys
                .chars()
                .take(frozen)
                .map(Keystroke::typed)
                .chain(typed[frozen..].iter().cloned())
                .collect(),
        )
    }

    /// Whether the typed keys hold English among the kana (`pdf`,
    /// `windowsdeha`, `rno`), the unfired tail aside: `windowsd` is
    /// `windows` and a `d` on its way to で.
    fn typed_as_english(&self) -> bool {
        let Some(typed) = self.typed.as_ref() else {
            return false;
        };
        if !self.config.english_mix {
            return false;
        }
        let keys: String = typed.iter().map(|k| k.key).collect();
        if vowelless_run(&keys)
            || letters_before_particle(&keys, &self.converters.romaji)
            || self.has_foreign_word(&keys)
            || self.corrections.is_known(&keys.to_ascii_lowercase())
        {
            return true;
        }
        let tail = self.converters.romaji.convert(&keys).pending.len().min(3);
        (0..=tail).any(|k| {
            let head = &keys[..keys.len() - k];
            !head.is_empty() && self.english_pieces_of(head)
        })
    }

    /// The first key after the last kept cut: the chunks before it are
    /// converted and stay as they are.
    fn typo_cut_start(&self, keys: &[Keystroke]) -> usize {
        let Some(&cut) = self.auto_breaks.iter().max() else {
            return 0;
        };
        let romaji = &self.converters.romaji;
        let mut spelled = String::new();
        for (i, k) in keys.iter().enumerate() {
            spelled.push(k.key);
            if romaji.convert(&spelled).text.chars().count() >= cut {
                return i + 1;
            }
        }
        keys.len()
    }

    /// Replace the composition with `keys` typed fresh, keeping the typed
    /// keys aside. False (nothing changed) when the result would not spell
    /// what the keys do.
    fn rebuild_from_keys(&mut self, keys: &str) -> bool {
        let romaji = &self.converters.romaji;
        let space = self.space_char();
        let mut buf = InputBuffer::new();
        for ch in keys.chars() {
            if ch == space || ch == ' ' || ch == '\u{3000}' {
                buf.push_direct(ch);
            } else {
                buf.decimal_point_before_digit(ch);
                buf.push_romaji(ch, romaji);
            }
        }
        if !with_decimal_points(romaji.convert_settle(keys))
            .eq_ignore_ascii_case(&buf.settled_reading(romaji))
        {
            return false;
        }
        debug!("typo: {} -> {}", self.raw_keys, keys);
        self.input_buf = buf;
        self.raw_keys = keys.to_string();
        let len = self.input_buf.reading().chars().count();
        self.auto_breaks.retain(|&b| b < len);
        self.cut_hints.retain(|&b| b < len);
        true
    }
}
