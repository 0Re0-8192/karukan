//! Slipped keys in romaji typing are put right (see `engine::typo`).

use super::*;

fn engine() -> InputMethodEngine {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
    engine.config.typo_touch = true;
    engine
}

fn type_str(engine: &mut InputMethodEngine, s: &str) {
    for c in s.chars() {
        engine.process_key(&press(c));
    }
}

#[test]
fn a_letter_no_rule_takes_is_put_right_while_typing() {
    let mut engine = engine();
    type_str(&mut engine, "kufteikimashita");
    assert_eq!(engine.input_buf.reading(), "くっていきました");
    assert_eq!(engine.raw_keys, "kutteikimashita");
}

#[test]
fn keys_that_read_well_stand() {
    let mut engine = engine();
    type_str(&mut engine, "watashihagakuseidesu");
    assert_eq!(engine.raw_keys, "watashihagakuseidesu");
    assert_eq!(engine.input_buf.reading(), "わたしはがくせいです");
}

#[test]
fn english_typed_among_kana_is_no_slip() {
    let mut engine = engine();
    type_str(&mut engine, "windowsdeha");
    assert_eq!(engine.raw_keys, "windowsdeha");
}

#[test]
fn an_english_word_being_typed_is_left_alone() {
    let mut engine = engine();
    let mut typed = String::new();
    for c in "kinouspotlightwo".chars() {
        engine.process_key(&press(c));
        typed.push(c);
        assert_eq!(engine.raw_keys, typed);
    }
}

#[test]
fn words_in_letters_stand() {
    for keys in [
        "rno",
        "500mlnoryou",
        "mlno",
        "kmwo",
        "swrwokeishou",
        "18.7kwno",
        "25kteidode",
        "lsaizu",
        "gdearu",
        "fgunn",
    ] {
        let mut engine = engine();
        type_str(&mut engine, keys);
        assert_eq!(engine.raw_keys, keys);
    }
    // a slip at the head of a word stays a slip
    for (typed, meant) in [
        ("tpmodachiga", "tomodachiga"),
        ("wstakushiga", "watakushiga"),
    ] {
        let mut slipped = engine();
        type_str(&mut slipped, typed);
        assert_eq!(slipped.raw_keys, meant);
    }
}

#[test]
fn a_word_the_user_knows_is_typed_as_they_want_it() {
    // whether ありがとい, its `i` touched at the edge toward `u`, became ありがとう
    let edge_of_i = |e: &mut InputMethodEngine| {
        type_str(e, "arigato");
        e.process_key_with_alternatives(&press('i'), vec![('u', -0.2)]);
        e.correct_typos(true);
        e.input_buf.reading() == "ありがとう"
    };
    // ありがとい is no word, and the kana model makes it ありがとう …
    assert!(edge_of_i(&mut engine()));
    // … unless the user registered it
    let mut registered = engine();
    registered.dicts.user = Some(std::sync::Arc::new(dict_from_json(
        r#"[{"reading":"ありがとい","candidates":[{"surface":"アリガトイ","score":1000.0}]}]"#,
    )));
    assert!(!edge_of_i(&mut registered));
    // or committed it before
    let mut learned = engine_with_learned("ありがとい", "アリガトイ");
    learned.config.typo_touch = true;
    assert!(!edge_of_i(&mut learned));
}

#[test]
fn keys_typed_again_after_a_backspace_stay() {
    let mut engine = engine();
    type_str(&mut engine, "kufte");
    assert_eq!(engine.input_buf.reading(), "くって");
    // the user takes the correction back and types the keys as they want them
    engine.process_key(&press_key(Keysym::BACKSPACE));
    engine.process_key(&press_key(Keysym::BACKSPACE));
    assert_eq!(engine.input_buf.reading(), "く");
    type_str(&mut engine, "fte");
    assert_eq!(engine.input_buf.reading(), "くfて");
}

#[test]
fn the_touch_decides_a_slip_that_reads_as_kana() {
    let mut engine = engine();
    type_str(&mut engine, "arigato");
    // `i` touched at its edge toward `u`: ありがとい was ありがとう
    engine.process_key_with_alternatives(&press('i'), vec![('u', -0.2), ('o', -3.0)]);
    engine.correct_typos(true);
    assert_eq!(engine.input_buf.reading(), "ありがとう");
}

#[test]
fn a_touch_in_the_middle_of_its_key_stands() {
    let mut engine = engine();
    type_str(&mut engine, "arigato");
    engine.process_key_with_alternatives(&press('i'), vec![('u', -8.0)]);
    assert!(!engine.correct_typos(true));
    assert_eq!(engine.input_buf.reading(), "ありがとい");
}

#[test]
fn the_touch_counts_only_when_configured() {
    let mut engine = engine();
    engine.config.typo_touch = false;
    type_str(&mut engine, "arigato");
    engine.process_key_with_alternatives(&press('i'), vec![('u', -0.2), ('o', -3.0)]);
    assert!(!engine.correct_typos(true));
    assert_eq!(engine.input_buf.reading(), "ありがとい");
}

#[test]
fn off_in_the_config() {
    let mut engine = engine();
    engine.config.typo_correction = false;
    type_str(&mut engine, "kufteikimashita");
    assert_eq!(engine.raw_keys, "kufteikimashita");
}
