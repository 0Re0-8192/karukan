//! English words typed as plain romaji ride along as a mixed candidate.

use super::*;

fn type_str(engine: &mut InputMethodEngine, s: &str) {
    for c in s.chars() {
        engine.process_key(&press(c));
    }
}

fn candidates_after_space(engine: &mut InputMethodEngine) -> Vec<String> {
    engine.process_key(&press(' '));
    match engine.state() {
        InputState::Conversion { candidates, .. } => candidates
            .candidates()
            .iter()
            .map(|c| c.text.clone())
            .collect(),
        other => panic!("not converting: {other:?}"),
    }
}

#[test]
fn word_plus_kana_is_offered() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "windowsdeha");
    let list = candidates_after_space(&mut engine);
    assert!(list.iter().any(|t| t == "windowsでは"), "{list:?}");
}

#[test]
fn plain_japanese_gets_no_mixed_candidate() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kyouhatenkiga");
    let list = candidates_after_space(&mut engine);
    // the typed keys themselves are the one ASCII candidate
    assert!(
        list.iter()
            .all(|t| t == "kyouhatenkiga" || t.chars().all(|c| !c.is_ascii_alphabetic())),
        "{list:?}"
    );
}

#[test]
fn typed_keys_sit_behind_the_kana_pair() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kaigi");
    let list = candidates_after_space(&mut engine);
    let pos = |s: &str| list.iter().position(|t| t == s);
    let (kata, typed) = (pos("カイギ"), pos("kaigi"));
    assert!(typed.is_some(), "{list:?}");
    assert!(kata < typed, "{list:?}");
}

#[test]
fn typed_keys_are_not_offered_after_the_buffer_is_edited_around_them() {
    // a cursor move leaves raw_keys stale; it is only trusted when it
    // reproduces the reading
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kaigi");
    engine.process_key(&press_key(Keysym::LEFT));
    type_str(&mut engine, "ka");
    let list = candidates_after_space(&mut engine);
    assert!(!list.iter().any(|t| t.starts_with("kai")), "{list:?}");
}

#[test]
fn typed_keys_survive_backing_out_of_conversion() {
    // a frontend counting keys would pop one letter here: Backspace in the
    // candidate list only cancels the conversion
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kaigi");
    assert_eq!(engine.typed_keys(), "kaigi");
    engine.process_key(&press(' '));
    assert_eq!(engine.typed_keys(), "kaigi");
    engine.process_key(&press_key(Keysym::BACKSPACE));
    assert_eq!(engine.preedit().unwrap().text(), "かいぎ");
    assert_eq!(engine.typed_keys(), "kaigi");
}

#[test]
fn typed_keys_are_dropped_once_edits_leave_them_stale() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kaigi");
    engine.process_key(&press_key(Keysym::LEFT));
    type_str(&mut engine, "x");
    assert_eq!(engine.typed_keys(), "");
    engine.process_key(&press_key(Keysym::ESCAPE));
    assert_eq!(engine.typed_keys(), "");
}

#[test]
fn valid_romaji_that_spells_english_words_is_not_hijacked() {
    // ohayou / genkidesuka contain English words (you, gen…) but are
    // perfectly good kana typing.
    for typed in ["ohayou", "genkidesuka", "tabemashita"] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert!(
            list.iter()
                .all(|t| t == typed || t.chars().all(|c| !c.is_ascii_alphabetic())),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn kana_continue_after_an_all_caps_word() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "PCno");
    assert_eq!(engine.preedit().unwrap().text(), "PCの");
    assert_eq!(engine.mode.current(), InputMode::Hiragana);
}

#[test]
fn a_single_capital_word_stays_english() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "Linuxno");
    assert_eq!(engine.preedit().unwrap().text(), "Linuxno");
}

#[test]
fn a_host_name_is_offered_whole_with_its_dots() {
    // `.` would settle into 。 and cut the word in two
    for host in [
        "example.jp",
        "example.com",
        "www.google.com",
        "windowsdeha.example.jp",
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, host);
        let list = candidates_after_space(&mut engine);
        assert!(list.iter().any(|t| t == host), "{host}: {list:?}");
        assert!(!list.first().unwrap().contains('。') || list.len() > 1);
    }
}

#[test]
fn sentence_dots_stay_kana() {
    // two-letter endings are also plain Japanese (あす。ね): no host name
    for typed in ["asu.ne", "kyou.", "tokyo.ne"] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert!(
            !list
                .iter()
                .any(|t| t.is_ascii() && t.contains('.') && t != typed),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn can_be_switched_off() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    engine.config.english_mix = false;
    type_str(&mut engine, "windowsdeha");
    let list = candidates_after_space(&mut engine);
    assert!(list.iter().all(|t| t != "windowsでは"), "{list:?}");
}

#[test]
fn backspace_keeps_the_typed_keys_row_after_a_kana_is_deleted() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kyo");
    engine.process_key(&press_key(Keysym::BACKSPACE));
    assert_eq!(engine.preedit().unwrap().text(), "き");
    assert_eq!(engine.typed_keys(), "ki");
    type_str(&mut engine, "o");
    assert_eq!(engine.preedit().unwrap().text(), "きお");
    assert_eq!(engine.typed_keys(), "kio");
}

#[test]
fn backspace_keeps_the_typed_keys_row_down_a_word() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kaigi");
    for want in ["kai", "ka", ""] {
        engine.process_key(&press_key(Keysym::BACKSPACE));
        assert_eq!(
            engine.typed_keys(),
            want,
            "{:?}",
            engine.preedit().map(|p| p.text().to_string())
        );
    }
}

#[test]
fn typed_keys_stay_on_the_first_page() {
    // こう has a long list of dictionary hits: the keys as typed must not be
    // pushed off the first page behind them
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kou");
    let list = candidates_after_space(&mut engine);
    let at = list.iter().position(|t| t == "kou");
    assert!(
        at.is_some_and(|i| i < CandidateList::DEFAULT_PAGE_SIZE),
        "{at:?} {list:?}"
    );
}

#[test]
fn picking_the_typed_keys_learns_the_word() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "repo");
    let list = candidates_after_space(&mut engine);
    assert_ne!(list.first().map(String::as_str), Some("repo"), "{list:?}");
    for _ in 0..list.len() {
        let InputState::Conversion { candidates, .. } = engine.state() else {
            panic!("not converting");
        };
        if candidates.selected_text() == Some("repo") {
            break;
        }
        engine.process_key(&press(' '));
    }
    let result = engine.process_key(&press_key(Keysym::RETURN));
    assert!(
        result
            .actions
            .iter()
            .any(|a| matches!(a, EngineAction::Commit(t) if t == "repo")),
        "{:?}",
        result.actions
    );
    assert!(engine.corrections.is_known("repo"));
}

#[test]
fn a_learned_word_leads_and_shows_as_typed() {
    // Once `repo` was picked as typed, it heads the Space list and the live
    // preedit shows it as typed, so Enter alone commits it.
    let mut engine = InputMethodEngine::new();
    seed_model_cache(&mut engine, "レポ", "", &["レポ"]);
    engine.live.enabled = true;
    engine.corrections.learn_english("repo");
    type_str(&mut engine, "repo");
    assert_eq!(engine.live_text(), "repo");
    let list = candidates_after_space(&mut engine);
    assert_eq!(list.first().map(String::as_str), Some("repo"), "{list:?}");
}

#[test]
fn an_unlearned_kana_word_stays_kana_while_typed() {
    let mut engine = InputMethodEngine::new();
    seed_model_cache(&mut engine, "レポ", "", &["レポ"]);
    engine.live.enabled = true;
    type_str(&mut engine, "repo");
    assert_eq!(engine.live_text(), "レポ");
}

#[test]
fn the_typed_keys_row_reads_in_kana() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "kaigi");
    assert_eq!(engine.typed_keys(), "kaigi");
    assert_eq!(engine.typed_kana(), "かいぎ");
    // an unfired tail stays as typed
    type_str(&mut engine, "n");
    assert_eq!(engine.typed_kana(), "かいぎn");
}

#[test]
fn marks_between_english_words_are_typed_as_they_are() {
    // the dash and the dot used to stop the English reading altogether
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "energy-bill.pdf");
    let list = candidates_after_space(&mut engine);
    assert_eq!(
        list.first().map(String::as_str),
        Some("energy-bill.pdf"),
        "{list:?}"
    );
}

#[test]
fn a_mark_beside_kana_reads_as_kana_input_does() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "server]to");
    let list = candidates_after_space(&mut engine);
    assert_eq!(
        list.first().map(String::as_str),
        Some("server」と"),
        "{list:?}"
    );
}

#[test]
fn a_word_reading_as_kana_only_through_small_kana_keys_is_english() {
    // online is おんぃね with `li`, file ふぃぇ, income いんこめ with `co`
    for (typed, want) in [
        ("onlinede", "onlineで"),
        ("filewo", "fileを"),
        ("incomega", "incomeが"),
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert_eq!(
            list.first().map(String::as_str),
            Some(want),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn a_long_word_whose_kana_is_no_word_is_english() {
    // せっしおん is no word the dictionaries know
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "sessionwotukau");
    let list = candidates_after_space(&mut engine);
    assert_eq!(
        list.first().map(String::as_str),
        Some("sessionをつかう"),
        "{list:?}"
    );
}

#[test]
fn a_typo_in_japanese_romaji_does_not_turn_english() {
    // letters that are neither kana nor a word stay what kana input made of
    // them (with the slip left alone: putting it right is `typo`'s, and
    // turns this into ありがとう)
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    engine.config.typo_correction = false;
    type_str(&mut engine, "arigatpu.");
    let list = candidates_after_space(&mut engine);
    assert!(
        list.iter()
            .all(|t| t == "arigatpu." || !t.contains("arigat")),
        "{list:?}"
    );
}

#[test]
fn a_long_vowel_mark_inside_kana_stays_in_the_kana() {
    // `-` beside kana is the ー of でーた, not a break between words
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "pdfde-tawo");
    let list = candidates_after_space(&mut engine);
    assert_eq!(
        list.first().map(String::as_str),
        Some("pdfでーたを"),
        "{list:?}"
    );
}

/// Type `s`, a space as Shift+Space (bare Space converts).
fn type_spaced(engine: &mut InputMethodEngine, s: &str) {
    for c in s.chars() {
        if c == ' ' {
            engine.process_key(&press_shift(' '));
        } else {
            engine.process_key(&press(c));
        }
    }
}

#[test]
fn english_words_with_spaces_between_them() {
    // a space used to leave the keystrokes out of step with the reading,
    // and the English reading was dropped altogether
    for (typed, want) in [
        ("jacket fa-ko-to", "jacket ふぁーこーと"),
        ("with the door", "with the door"),
        ("where you can post", "where you can post"),
        ("ver 1.48", "ver 1.48"),
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_spaced(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert_eq!(
            list.first().map(String::as_str),
            Some(want),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn nn_beside_an_english_word_is_kana() {
    // nn is how ん is typed: `mann` beside an English word is まん
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_spaced(&mut engine, "the mann");
    let list = candidates_after_space(&mut engine);
    assert_eq!(
        list.first().map(String::as_str),
        Some("the まん"),
        "{list:?}"
    );
}

#[test]
fn japanese_typed_with_spaces_stays_kana() {
    for typed in ["kyou ha ame", "sore ha dame", "kono pc ha"] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_spaced(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        let first = list.first().cloned().unwrap_or_default();
        assert!(
            !first.contains("kyou") && !first.contains("dame") && !first.contains("ha"),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn english_letters_inside_japanese_romaji_stay_kana() {
    // しんしゃで holds `shade`, されたいん `retain`, あぁ `ala`, ねゔぁろ `eva`:
    // all of them plain Japanese typing
    for (typed, word) in [
        ("sinsyadeha", "shade"),
        ("shinshadeha", "shade"),
        ("hyoujunkasaretainntafe-su", "retain"),
        ("aalayappari", "ala"),
        ("nevaronimodoru", "eva"),
        ("wasyadearu", "shade"),
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        let first = list.first().cloned().unwrap_or_default();
        assert!(!first.contains(word), "{typed}: {list:?}");
    }
}

#[test]
fn a_word_at_the_head_of_japanese_romaji_stays_kana() {
    // をまなべる starts with `woman`, でんせつ with `dense`, しゃでん with
    // `shade`; what follows is the rest of a Japanese word, not a particle
    for (typed, word) in [
        ("womanaberu", "woman"),
        ("womanekuneko", "woman"),
        ("densetureido", "dense"),
        ("shadentosita", "shade"),
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        let first = list.first().cloned().unwrap_or_default();
        assert!(!first.contains(word), "{typed}: {list:?}");
    }
}

#[test]
fn plurals_numbers_and_paths_beside_english() {
    for (typed, want) in [
        ("relativesha", "relativesは"),
        ("ver 1.48.83kara", "ver 1.48.83から"),
        (".orgga", ".orgが"),
        ("/restaurants/24/", "/restaurants/24/"),
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_spaced(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert_eq!(
            list.first().map(String::as_str),
            Some(want),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn a_plural_does_not_take_the_s_of_the_kana_after_it() {
    // `pack|shudou` (手動), not `packs|hudou`
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_spaced(&mut engine, "mod packshudou");
    let list = candidates_after_space(&mut engine);
    assert!(
        !list.first().is_some_and(|f| f.contains("packs")),
        "{list:?}"
    );
}

#[test]
fn a_listed_word_is_not_cut_short_or_run_on() {
    // `cons` is no plural of `con` (four letters or more, as for any
    // plural): `constitute` is taken whole
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "constitutetohikakusuru");
    let text = engine.live_english("consちつてと比較する");
    assert!(
        text.as_deref()
            .is_some_and(|t| t.starts_with("constituteと")),
        "{text:?}"
    );

    // `typega` is the listed `type` run on into が: the split's word wins
    // over the model's spelling
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "typegakyousaide");
    let text = engine.live_english("typega共催で");
    assert!(
        text.as_deref().is_some_and(|t| t.starts_with("typeが")),
        "{text:?}"
    );
}

#[test]
fn letters_right_after_a_digit_that_read_as_kana_are_no_english() {
    // 3|shade is 3社で, and 3055c|doraiba- a model number before ドライバー
    for typed in ["3shade", "3055cdoraiba-", "1441ccdearu"] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        engine.dicts.system = Some(std::sync::Arc::new(dict_from_json(
            r#"[{"reading":"しゃ","candidates":[{"surface":"社","score":1.0}]}]"#,
        )));
        type_str(&mut engine, typed);
        assert!(
            !engine.has_foreign_word(&engine.raw_keys.clone()),
            "{typed}"
        );
        let list = candidates_after_space(&mut engine);
        assert!(
            !list
                .first()
                .is_some_and(|f| f.contains("shade") || f.contains("driver")),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn a_word_reading_as_kana_right_after_a_digit_is_still_english() {
    // せあそん, れっそん split into no word and particle
    for raw in ["2012season", "1lesson"] {
        let engine = InputMethodEngine::new();
        assert!(engine.has_foreign_word(raw), "{raw}");
    }
}

#[test]
fn a_word_right_after_a_digit_is_still_english() {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "64bitbannno");
    let list = candidates_after_space(&mut engine);
    assert!(list.iter().any(|t| t.starts_with("64bit")), "{list:?}");
}

#[test]
fn a_listed_word_with_er_ed_or_ing_is_english_whole() {
    // installer came out installえr: the list has install, not installer
    for (typed, want) in [
        ("installer", "installer"),
        ("installerwo", "installerを"),
        ("downloaderde", "downloaderで"),
        ("uploadedno", "uploadedの"),
        ("scannerga", "scannerが"),
        ("installers", "installers"),
        // no form is built on a form (owed + d + ing + s)
        ("konoweddingsha", "このweddingsは"),
        // and a form with a word in it stays whole (re|seller)
        ("resellerha", "resellerは"),
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert!(list.iter().any(|t| t == want), "{typed}: {list:?}");
    }
}

#[test]
fn letters_with_no_vowel_are_typed_as_they_are() {
    // ssh came out っsh, hmm hっm: no romaji has no vowel
    for (typed, want) in [
        ("ssh", "ssh"),
        ("hmm", "hmm"),
        ("npm", "npm"),
        ("sshde", "sshで"),
        ("pwd", "pwd"),
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert_eq!(
            list.first().map(String::as_str),
            Some(want),
            "{typed}: {list:?}"
        );
    }
    // a double consonant in romaji is still っ
    // and so are the marks of the z keys (zl →, zk ↑)
    for typed in ["sshi", "matte", "kitte", "atta", "kyouhaatta", "zl", "zk"] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        let list = candidates_after_space(&mut engine);
        assert!(
            !list.first().is_some_and(|f| f.is_ascii()),
            "{typed}: {list:?}"
        );
    }
}

#[test]
fn letters_with_no_vowel_show_as_typed_while_typing() {
    // the reading of ssh is っ with sh pending, of npm ん with pm pending: no
    // letter is left in it, but the keys can only be English
    for (typed, conv, want) in [("ssh", "っ", "s"), ("npm", "ん", "n")] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        assert_eq!(engine.live_english(conv).as_deref(), Some(want), "{typed}");
        assert_eq!(engine.english_live.as_deref(), Some(want), "{typed}");
    }
    // a double consonant on its way to っ is left alone
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "tt");
    assert_eq!(engine.english_live, None);
}

#[test]
fn kana_no_japanese_has_are_no_kana_typing() {
    // pageswo reads wholly as kana, ぱげすぉ, but no Japanese has すぉ
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_str(&mut engine, "pageswo");
    assert_eq!(engine.english_live.as_deref(), Some("pagesを"));
    // and odd kana with no word in them stay kana (わぃふぁい)
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    type_spaced(&mut engine, "robotto walifai");
    assert_eq!(engine.english_live, None);
}

#[test]
fn drawn_out_small_kana_stay_kana() {
    // a small vowel after one of its own vowel is Japanese: まぁぁ is no `max`
    for typed in [
        "maxaxa",
        "hexexe",
        "faxaxa",
        "uwaxaxa",
        "maxaxadesu",
        "kyaxa",
    ] {
        let mut engine = InputMethodEngine::new();
        engine.converters.kanji = None;
        type_str(&mut engine, typed);
        assert_eq!(engine.english_live, None, "{typed}");
    }
}
