//! Composing input handling (Empty and Composing states)

use super::filter::source_for_key;
use super::*;

/// Append candidates to `target`, skipping duplicates by text.
fn append_candidates_dedup(target: &mut Vec<Candidate>, source: Vec<Candidate>) {
    for c in source {
        if !target.iter().any(|existing| existing.text == c.text) {
            target.push(c);
        }
    }
}

impl InputMethodEngine {
    /// Refresh the input state: rebuild preedit and run auto-suggest for candidates.
    pub(super) fn refresh_input_state(&mut self) -> EngineResult {
        let full_reading = self.input_buf.reading();
        self.english_live = None;

        // Alphabet mode with active live conversion but no kana left to convert:
        // preserve the existing conversion display without re-running the model.
        // (When the buffer still contains kana we fall through and reconvert below,
        // so a mixed reading like `きょうはABC` keeps live-converting.)
        if self.mode.current() == InputMode::Alphabet
            && !self.live_text().is_empty()
            && !karukan_engine::contains_kana(&full_reading)
        {
            let preedit = self.set_composing_state();
            return EngineResult::consumed().with_action(EngineAction::UpdatePreedit(preedit));
        }

        // Auto-suggest via chunked conversion. Skipped in alphabet mode
        // unless the buffer still contains kana (mode switched mid-word),
        // so live conversion stays alive on a mixed reading.
        let convert = !self.suppress_suggest
            && !full_reading.is_empty()
            && (self.mode.current() != InputMode::Alphabet
                || karukan_engine::contains_kana(&full_reading));
        let candidates = if convert {
            let reading = full_reading.clone();
            // The model leaving the reading as it is (`ごおgぇ。こm`) is "no suggestion",
            // but English words in it can still be restored (`google.com`).
            let suggestion = self.chunked_auto_suggest();
            let unchanged = suggestion.is_none();
            let converted = suggestion.or_else(|| {
                (full_reading.chars().any(|c| c.is_ascii_alphabetic())
                    || super::english_mix::vowelless_run(&self.raw_keys)
                    || super::english_mix::impossible_small_kana(&full_reading))
                .then(|| full_reading.clone())
            });
            converted.and_then(|converted| {
                self.english_live = self.live_english(&converted);
                if unchanged && self.english_live.is_none() {
                    return None;
                }
                // The window lists the whole line, pending keystrokes
                // included (the preedit appends them after the live text).
                let converted = match &self.english_live {
                    Some(text) => {
                        let pending = self.input_buf.pending();
                        format!("{text}{}", self.converters.romaji.convert_flush(&pending))
                    }
                    None => self.settle_text(&converted),
                };
                Some((vec![converted], reading))
            })
        } else {
            self.chunks.clear();
            None
        };

        let Some((candidates, reading)) = candidates else {
            // No useful model suggestion — still show learning, dictionary,
            // and rewriter variants (e.g. `「` → `『`, `【`, …).
            self.live.shown = false;
            let preedit = self.set_composing_state();
            let reading = full_reading;
            let mut all_candidates = self.lookup_learning_suggestions(&reading);
            // The model left the kana as they were (なんか, これ): that is its
            // answer, and it takes the model's place ahead of the dictionary,
            // whose 南下 would otherwise head the list — the first thing a
            // frontend showing only this list (Gboard's 12-key) offers.
            if self.mode.current() == InputMode::Hiragana
                && self.input_buf.pending().is_empty()
                && self.model_kept_reading()
            {
                append_candidates_dedup(
                    &mut all_candidates,
                    vec![Candidate::with_reading(reading.clone(), &reading)],
                );
            }
            append_candidates_dedup(&mut all_candidates, self.lookup_dict_candidates(&reading));
            // The rewriter's variants are of the settled reading alone: with a
            // romaji tail still being typed (は + `t`, heading for はて…) they
            // answer something nobody is typing — 齒, ㇵ and a row of hentaigana
            // for は.
            if self.input_buf.pending().is_empty() {
                append_candidates_dedup(
                    &mut all_candidates,
                    self.lookup_rewriter_variants(&reading),
                );
            }
            let aux = self.format_aux_composing();
            if all_candidates.is_empty() {
                self.shown_suggestions = CandidateList::default();
                return EngineResult::consumed()
                    .with_action(EngineAction::UpdatePreedit(preedit))
                    .with_action(EngineAction::HideCandidates)
                    .with_action(EngineAction::UpdateAuxText(aux));
            }
            return EngineResult::consumed()
                .with_action(EngineAction::UpdatePreedit(preedit))
                .with_action(self.show_suggestions(all_candidates))
                .with_action(EngineAction::UpdateAuxText(aux));
        };

        // Live conversion mode: show converted text in preedit. The displayed
        // text is derived from the chunks (`live_text`), which
        // `chunked_auto_suggest` just rebuilt — candidates[0] is that same
        // concatenation.
        if self.live.enabled && self.mode.current() != InputMode::Katakana {
            self.live.shown = true;
            return self.suggest_result(candidates, &reading);
        }

        // Normal auto-suggest: show hiragana preedit
        self.live.shown = false;
        self.suggest_result(candidates, &reading)
    }

    /// Build the auto-suggest result (preedit, candidates, aux), ordered
    /// learning → model → dictionary. The model candidates keep the list
    /// non-empty, so the candidate window — whose aux line shows the raw
    /// reading — stays on screen for the whole live conversion.
    fn suggest_result(&mut self, candidates: Vec<String>, reading: &str) -> EngineResult {
        let preedit = self.set_composing_state();
        let mut all_candidates = self.lookup_learning_suggestions(reading);
        let model_candidates: Vec<Candidate> = candidates
            .into_iter()
            .map(|s| Candidate::with_reading(s, reading))
            .collect();
        append_candidates_dedup(&mut all_candidates, model_candidates);
        append_candidates_dedup(&mut all_candidates, self.lookup_dict_candidates(reading));
        let aux = self.format_aux_suggest();
        EngineResult::consumed()
            .with_action(EngineAction::UpdatePreedit(preedit))
            .with_action(self.show_suggestions(all_candidates))
            .with_action(EngineAction::UpdateAuxText(aux))
    }

    /// Show `candidates` in the composing suggestion window, remembering the
    /// list so Ctrl+digit can select from exactly what is on screen.
    fn show_suggestions(&mut self, candidates: Vec<Candidate>) -> EngineAction {
        self.shown_suggestions = self.settle_candidates(candidates);
        EngineAction::ShowCandidates(self.shown_suggestions.clone())
    }

    /// Process key in empty state
    pub(super) fn process_key_empty(&mut self, key: &KeyEvent) -> EngineResult {
        // Shift+Space on its own is the "I want a full-width space" gesture,
        // whatever the setting says. Committed directly, so no composition
        // opens for a second Space to convert.
        if key.modifiers.shift_key && key.keysym == Keysym::SPACE && !key.modifiers.control_key {
            return EngineResult::consumed()
                .with_action(EngineAction::Commit("\u{3000}".to_string()));
        }

        // Bare Space from Empty: a full-width space is committed directly —
        // without entering Composing, where a second Space would open an
        // unwanted candidate window. A half-width one is passed through, so
        // the application keeps whatever it does with Space (scrolling a
        // page) when the IME has nothing to compose.
        if key.keysym == Keysym::SPACE && !key.modifiers.control_key && !key.modifiers.alt_key {
            return if self.space_char() == '\u{3000}' {
                EngineResult::consumed().with_action(EngineAction::Commit("\u{3000}".to_string()))
            } else {
                EngineResult::not_consumed()
            };
        }

        // `:` from Empty enters emoji shortcode mode. Accept both keysym
        // shapes a layout can emit for `:` — the `colon` keysym directly,
        // or `semicolon` with shift held.
        let typed_colon = key.to_char() == Some(':')
            || (key.modifiers.shift_key && key.keysym == Keysym(b';' as u32));
        if typed_colon
            && !key.modifiers.control_key
            && !key.modifiers.alt_key
            && self.mode.current() != InputMode::Alphabet
        {
            return self.start_emoji_mode();
        }

        // Only handle printable characters without modifiers (except shift)
        if let Some(ch) = key.to_char()
            && !key.modifiers.control_key
            && !key.modifiers.alt_key
        {
            // Detect Shift+letter: shift modifier with alphabetic, OR uppercase keysym.
            // fcitx5 may resolve Shift into the keysym (sending 'A' instead of 'a'+shift),
            // so we must also check for uppercase to handle both cases.
            let is_shift_alpha =
                ch.is_ascii_uppercase() || (key.modifiers.shift_key && ch.is_ascii_alphabetic());

            if is_shift_alpha {
                // Shift-alphabet is a temporary per-word mode, not a sticky
                // toggle: ModeState remembers the mode to restore when this
                // word is committed, so the next word returns to kana (#37).
                self.mode.enter_temporary(InputMode::Alphabet);
            }
            let ch = if self.mode.current() == InputMode::Alphabet && is_shift_alpha {
                ch.to_ascii_uppercase()
            } else {
                ch
            };
            return self.start_input(ch);
        }
        EngineResult::not_consumed()
    }

    /// Start input with a character (first character of a new input session).
    /// In alphabet mode, inserts directly; otherwise goes through romaji conversion.
    pub(super) fn start_input(&mut self, ch: char) -> EngineResult {
        self.clear_composition();
        self.raw_keys.push(ch);
        self.record_typed_key(ch);

        if self.mode.current() == InputMode::Alphabet {
            self.input_buf.push_direct(ch);
        } else {
            // PassThrough chars (no romaji rule, e.g. `'`, `;`, `<`, `(`) used to
            // auto-commit immediately, but that prevented users from composing
            // sequences like `「」` or getting symbol variants. Treat them like
            // digits — let them enter Composing and accumulate in the preedit.
            self.input_buf.push_romaji(ch, &self.converters.romaji);
        }

        let preedit = self.set_composing_state();

        EngineResult::consumed()
            .with_action(EngineAction::UpdatePreedit(preedit))
            .with_action(EngineAction::UpdateAuxText(self.format_aux_composing()))
    }

    /// Make `reading` (kana composed elsewhere: a flick keyboard, whose
    /// toggles and dakuten its own composer handles) the composition, and
    /// show what typing it would — live conversion and suggestions. Empty
    /// ends the composition. Space, Enter and candidate selection then work
    /// on it as on a typed one.
    pub fn set_reading(&mut self, reading: &str) -> EngineResult {
        self.poll_loaded_models();
        self.state = InputState::Empty;
        self.clear_composition();
        self.mode = ModeState::default();
        if reading.is_empty() {
            return EngineResult::consumed()
                .with_action(EngineAction::UpdatePreedit(Preedit::new()))
                .with_action(EngineAction::HideCandidates)
                .with_action(EngineAction::HideAuxText);
        }
        for ch in reading.chars() {
            self.input_buf.push_direct(ch);
        }
        self.state = InputState::Composing {
            preedit: Preedit::new(),
        };
        let result = self.refresh_input_state();
        self.hide_candidate_window(result)
    }

    /// The space the Space key inputs: the configured one while typing
    /// kana, the ASCII one in direct input — the same edge the width rules
    /// stop at.
    pub(super) fn space_char(&self) -> char {
        match self.mode.current() {
            InputMode::Alphabet | InputMode::Emoji => ' ',
            InputMode::Hiragana | InputMode::Katakana => match self.config.space {
                SpaceStyle::Full => '\u{3000}',
                SpaceStyle::Half => ' ',
            },
        }
    }

    /// Insert the configured space after the active elements. Bare Space
    /// converts mid-composition, so Shift+Space is the only way to put a
    /// space into a composition — and the width wanted there is the
    /// everyday one, not the exception Shift+Space commits from Empty.
    pub(super) fn input_space(&mut self) -> EngineResult {
        let space = self.space_char();
        // the keystrokes keep spelling the composition (`jacket ふぁー…`),
        // which English typed with spaces between the words depends on
        self.raw_keys.push(space);
        self.record_typed_key(space);
        self.edit_with_chunk_breaks(|e| e.input_buf.push_direct(space));
        self.refresh_input_state()
    }

    /// Process key in hiragana input state
    pub(super) fn process_key_composing(&mut self, key: &KeyEvent) -> EngineResult {
        // Handle Ctrl+key shortcuts
        if key.modifiers.control_key {
            match key.keysym {
                // Ctrl+J: start a new live-conversion chunk at the caret
                Keysym::KEY_J | Keysym::KEY_J_UPPER => return self.insert_chunk_break(),
                // Ctrl+K: enter katakana mode
                Keysym::KEY_K | Keysym::KEY_K_UPPER => return self.enter_katakana_mode(),
                // Ctrl+M: commit, like Enter (mozc's MS-IME keymap binds it
                // the same way). Unbound it would leak to the application,
                // where a terminal reads Ctrl+M as a bare Enter.
                Keysym::KEY_M | Keysym::KEY_M_UPPER => return self.commit_composing(),
                // Ctrl+H: delete, like Backspace (mozc's MS-IME keymap).
                // Not bound in Empty, so the application keeps its own Ctrl+H.
                Keysym::KEY_H | Keysym::KEY_H_UPPER => return self.backspace_composing(),
                // Ctrl+A: move to beginning (Emacs-style Home)
                Keysym::KEY_A | Keysym::KEY_A_UPPER => return self.move_caret_home(),
                // Ctrl+B: move left (Emacs-style Left)
                Keysym::KEY_B | Keysym::KEY_B_UPPER => return self.move_caret_left(),
                // Ctrl+E: move to end (Emacs-style End)
                Keysym::KEY_E | Keysym::KEY_E_UPPER => return self.move_caret_end(),
                // Ctrl+F: move right (Emacs-style Right)
                Keysym::KEY_F | Keysym::KEY_F_UPPER => return self.move_caret_right(),
                // Ctrl+R / Ctrl+T: start the conversion already narrowed
                // (first source / the cycle's tail), straight from typing —
                // no Space needed to reach the filtered view.
                Keysym::KEY_R | Keysym::KEY_R_UPPER => {
                    return self.start_filtered_conversion(FilterDirection::Backward);
                }
                Keysym::KEY_T | Keysym::KEY_T_UPPER => {
                    return self.start_filtered_conversion(FilterDirection::Forward);
                }
                _ => {}
            }
            // Ctrl+Y/U/I/O: jump straight to one source's view.
            if let Some(source) = source_for_key(key.keysym) {
                return self.jump_to_source(source);
            }
            // Ctrl+1..9: commit the numbered candidate from the suggestion
            // window. Bare digits stay plain text input, so numbers can be
            // typed mid-word without ever selecting a candidate.
            if let Some(digit) = key.keysym.digit_value() {
                return self.select_shown_candidate(digit);
            }
        }

        match key.keysym {
            Keysym::RETURN => self.commit_composing(),
            Keysym::ESCAPE => self.cancel_composing(),
            Keysym::BACKSPACE => self.backspace_composing(),
            Keysym::DELETE => self.delete_composing(),
            // Shift+Space: a space, since bare Space converts here.
            Keysym::SPACE if key.modifiers.shift_key => self.input_space(),
            Keysym::SPACE if self.mode.current() == InputMode::Alphabet => {
                let space = self.space_char();
                self.input_char(space)
            }
            // Tab triggers conversion that bypasses the learning cache, so users
            // can escape stale or unwanted learned entries (mozc binds Tab to a
            // different conversion path — PredictAndConvert — in the same spirit).
            // Tab steps into the suggestion list on screen (Google IME's
            // predictive Tab): its first entry selected, Tab/↓ walk it, Enter
            // commits. With no list on screen it converts without the
            // learning cache, as before.
            Keysym::TAB if !self.shown_suggestions.is_empty() => self.enter_suggestions(),
            Keysym::TAB => self.start_conversion(LearningLookup::Skip),
            Keysym::SPACE | Keysym::DOWN => self.start_conversion(LearningLookup::Use),
            Keysym::LEFT => self.move_caret_left(),
            Keysym::RIGHT => self.move_caret_right(),
            Keysym::HOME => self.move_caret_home(),
            Keysym::END => self.move_caret_end(),
            Keysym::F6 => self.script_convert(6),
            Keysym::F7 => self.script_convert(7),
            Keysym::F8 => self.script_convert(8),
            Keysym::F9 => self.script_convert(9),
            Keysym::F10 => self.script_convert(10),
            Keysym::MUHENKAN => self.script_convert(0),
            _ => {
                if let Some(ch) = key.to_char()
                    && !key.modifiers.control_key
                    && !key.modifiers.alt_key
                {
                    // Detect Shift+letter: shift modifier with alphabetic, OR uppercase keysym.
                    // fcitx5 may resolve Shift into the keysym (sending 'A' instead of 'a'+shift).
                    let is_shift_alpha = ch.is_ascii_uppercase()
                        || (key.modifiers.shift_key && ch.is_ascii_alphabetic());

                    if is_shift_alpha
                        && !matches!(self.mode.current(), InputMode::Alphabet | InputMode::Emoji)
                    {
                        // Bake katakana before switching so preedit doesn't
                        // revert; in kana mode the live romaji stays live so
                        // typing next to it can still combine
                        if self.mode.current() == InputMode::Katakana {
                            self.settle_romaji();
                            self.bake_katakana();
                        }
                        // Shift-alphabet is a temporary per-word mode:
                        // ModeState remembers the mode to restore on
                        // commit/cancel, so the next word returns to the
                        // prior mode (issue #37).
                        self.mode.enter_temporary(InputMode::Alphabet);
                        self.live.shown = false;
                    }
                    let ch = if self.mode.current() == InputMode::Alphabet && is_shift_alpha {
                        ch.to_ascii_uppercase()
                    } else {
                        ch
                    };
                    return self.input_char(ch);
                }
                // Any other key is a no-op while composing, as it is in
                // Conversion (mozc consumes them in both): leaked, ↑ or
                // PageUp moves the application's caret away from the
                // composition, and a Ctrl chord acts on text the user is
                // still typing. Alt/Super chords, the modifier keys
                // themselves and the Japanese keyboard's IME keys (a chord
                // like Ctrl+変換 may be a desktop shortcut) still reach the
                // desktop.
                let k = key.keysym.0;
                let modifier_key = (0xffe1..=0xffee).contains(&k) || (0xfe01..=0xfe0f).contains(&k);
                let ime_key = (0xff20..=0xff3f).contains(&k);
                if key.modifiers.alt_key || key.modifiers.super_key || modifier_key || ime_key {
                    EngineResult::not_consumed()
                } else {
                    EngineResult::consumed()
                }
            }
        }
    }

    /// Make the composing suggestion list on screen the conversion list,
    /// its first entry selected. Each entry carries its own reading, so a
    /// predictive one (例えば under た) is learned under its full reading.
    fn enter_suggestions(&mut self) -> EngineResult {
        let mut list = self.shown_suggestions.clone();
        list.set_cursor(0);
        let reading = self.input_buf.settled_reading(&self.converters.romaji);
        self.live.shown = false;
        self.enter_conversion_state(&reading, list)
    }

    /// Begin a new emoji-shortcode composing session.
    ///
    /// Resets any leftover state, switches the input mode to
    /// [`InputMode::Emoji`], seeds the buffer with `:`, and refreshes
    /// the candidate list so the user sees emoji suggestions appear
    /// the moment they press `:`.
    pub(super) fn start_emoji_mode(&mut self) -> EngineResult {
        self.clear_composition();
        // Remember where the user was so commit/cancel/erase-to-empty
        // can drop them back into the same mode (e.g. Katakana stays
        // Katakana). ModeState guards against clobbering the saved mode
        // on re-entry just in case start_emoji_mode is ever called while
        // already in Emoji mode.
        self.mode.enter_temporary(InputMode::Emoji);
        self.input_buf.push_direct(':');
        self.refresh_input_state()
    }

    /// First emoji candidate the rewriter would surface for `reading`,
    /// or `None` if none match. Used by Enter in emoji mode so committing
    /// `:smile` produces 😄 directly rather than the literal `:smile`.
    fn first_emoji_candidate(&self, reading: &str) -> Option<String> {
        self.rewriter_variants(reading)
            .into_iter()
            .map(|(text, _desc)| text)
            .next()
    }

    /// In alphabet mode (Shift+letter), a lowercase letter right after a
    /// run of two or more capitals (`PC`, `USB`) closes that acronym: it is
    /// the first romaji of the Japanese that follows. A single capital
    /// (`Linux`, `Windows`) keeps running as one word.
    fn acronym_just_ended(&self, ch: char) -> bool {
        if self.mode.current() != InputMode::Alphabet
            || !ch.is_ascii_lowercase()
            || self.input_buf.cursor() != self.input_buf.char_count()
        {
            return false;
        }
        let text = self.input_buf.display();
        let mut rev = text.chars().rev().peekable();
        let mut caps = 0;
        while rev.next_if(|c| c.is_ascii_uppercase()).is_some() {
            caps += 1;
        }
        caps >= 2 && !rev.peek().is_some_and(|c| c.is_ascii_alphabetic())
    }

    /// Input a character during composing.
    /// In alphabet mode, inserts directly; otherwise goes through romaji conversion.
    pub(super) fn input_char(&mut self, ch: char) -> EngineResult {
        self.raw_keys.push(ch);
        self.record_typed_key(ch);
        if self.acronym_just_ended(ch) {
            // `PC` + `no`: the all-caps word is over, the kana go on.
            self.mode.exit_temporary();
        }
        if matches!(self.mode.current(), InputMode::Alphabet | InputMode::Emoji) {
            self.edit_with_chunk_breaks(|e| e.input_buf.push_direct(ch));
            return self.refresh_input_state();
        }

        // PassThrough chars accumulate in the preedit alongside hiragana,
        // allowing users to compose `「」`, type `'word'`, and access symbol
        // variants from the candidate list.
        // `1.5`: the `.` already settled as 。, and a digit right after a digit
        // and that mark says it was a decimal point
        self.input_buf.decimal_point_before_digit(ch);
        self.edit_with_chunk_breaks(|e| e.input_buf.push_romaji(ch, &e.converters.romaji));
        self.correct_typos(false);

        if let Some(result) = self.try_reset_if_empty() {
            return result;
        }

        self.refresh_input_state()
    }

    /// Resolve what committing the composition produces, as (reading, text).
    /// Settles pending romaji as a side effect. Emoji mode commits the first
    /// emoji candidate (falling back to the literal query), katakana mode
    /// commits katakana, live conversion commits the converted text.
    pub(super) fn resolve_composing_commit(&mut self) -> (String, String) {
        // Resolve the live text before settling: it needs the pending run.
        // A last lone `n` settles into ん, so what live conversion showed
        // (`佐藤さn`) is converted again from the settled reading (さとうさん).
        // So is a composition edited away from its end: the kana shown there
        // is the editing view, and Enter commits the conversion of the whole,
        // what the caret back at the end would show — unless Escape turned
        // the conversion off.
        let caret_inside = self.input_buf.cursor() != self.input_buf.char_count();
        let reconvert = !matches!(self.mode.current(), InputMode::Katakana | InputMode::Emoji)
            && ((caret_inside && self.live.enabled && self.live.shown)
                || (self.pending_settles_differently()
                    && !self.live_text_with_pending().is_empty()));
        // Unfired keystrokes that stay letters when settled were waiting for
        // a vowel that never came, and may end an English word the live text
        // could not show yet (`nogauntil` is のがうんち + l while typing):
        // settled, the keys are English-mixed again (のがuntil, `sekitancoal`)
        let letters_left = self.config.english_mix && {
            let pending = self.input_buf.pending();
            !pending.is_empty()
                && self
                    .converters
                    .romaji
                    .convert_settle(&pending)
                    .chars()
                    .any(|c| c.is_ascii_alphabetic())
        };
        let live_text = if reconvert {
            String::new()
        } else {
            self.live_text_with_pending()
        };
        self.settle_romaji();
        let reading = self.input_buf.reading();
        let live_text = if reconvert {
            let converted = self
                .chunked_auto_suggest()
                .unwrap_or_else(|| reading.clone());
            self.live_english(&converted)
                .unwrap_or_else(|| self.settle_text(&converted))
        } else if letters_left && !live_text.is_empty() {
            // a word of four letters or more: a shorter one takes the kana
            // before the letters by chance (`wase|dad` for 早稲田 + d)
            self.live_english(&live_text)
                .filter(|text| {
                    let tail = text.len()
                        - text
                            .trim_end_matches(|c: char| c.is_ascii_alphabetic())
                            .len();
                    tail >= 4
                })
                .unwrap_or(live_text)
        } else {
            live_text
        };
        let text = if self.mode.current() == InputMode::Emoji {
            self.first_emoji_candidate(&reading)
                .unwrap_or_else(|| reading.clone())
        } else if self.mode.current() == InputMode::Katakana {
            karukan_engine::hiragana_to_katakana(&reading)
        } else if !live_text.is_empty() {
            live_text
        } else {
            reading.clone()
        };
        (reading, text)
    }

    /// Commit the current composition (Enter).
    pub(super) fn commit_composing(&mut self) -> EngineResult {
        // the reading is complete: a slip at its end can be judged now
        if self.correct_typos(true) {
            self.refresh_input_state();
        }
        let (reading, text) = self.resolve_composing_commit();

        if text.is_empty() {
            self.end_composition();
            return EngineResult::consumed()
                .with_action(EngineAction::HideCandidates)
                .with_action(EngineAction::HideAuxText);
        }

        let reading = self.learning_reading(&reading);
        self.record_live_learning(&reading, &text);
        self.note_live_commit(&reading, &text);
        self.end_composition();

        // HideCandidates is required here: the auto-suggest/live-conversion
        // window may be open while Composing, and the macOS frontend's
        // NSPanel only closes on an explicit hide (fcitx5 resets its panel
        // on commit implicitly, which masked this on Linux).
        EngineResult::consumed()
            .with_action(EngineAction::Commit(text))
            .with_action(EngineAction::HideCandidates)
            .with_action(EngineAction::HideAuxText)
    }

    /// Cancel the current input
    /// In live conversion mode: first Escape clears live conversion and shows hiragana,
    /// second Escape cancels input entirely.
    pub(super) fn cancel_composing(&mut self) -> EngineResult {
        // If live conversion is on screen, first Escape returns to hiragana
        // display (with the caret inside, the display is already kana: Escape
        // cancels)
        if !self.live_text_with_pending().is_empty() {
            self.live.shown = false;
            self.shown_suggestions = CandidateList::default();
            let preedit = self.set_composing_state();
            return EngineResult::consumed()
                .with_action(EngineAction::UpdatePreedit(preedit))
                .with_action(EngineAction::HideCandidates)
                .with_action(EngineAction::UpdateAuxText(self.format_aux_composing()));
        }

        // Emoji mode: Escape closes the picker but commits the literal
        // buffer (the typed `:smile` or `:xyz`) — Slack-style escape.
        // The user is saying "abandon the emoji lookup but keep what I
        // typed as plain text". Without this, Escape would silently
        // discard the typed characters which is surprising when the
        // user just wanted to dismiss the candidate list.
        let emoji_literal = if self.mode.current() == InputMode::Emoji {
            Some(self.input_buf.reading()).filter(|r| !r.is_empty())
        } else {
            None
        };

        self.end_composition();

        if let Some(literal) = emoji_literal {
            EngineResult::consumed()
                .with_action(EngineAction::Commit(literal))
                .with_action(EngineAction::HideCandidates)
                .with_action(EngineAction::HideAuxText)
        } else {
            EngineResult::consumed()
                .with_action(EngineAction::UpdatePreedit(Preedit::new()))
                .with_action(EngineAction::HideCandidates)
                .with_action(EngineAction::HideAuxText)
        }
    }
}
