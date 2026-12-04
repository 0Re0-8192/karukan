//! Slipped keys in romaji typing are put right (see `engine::typo`).

use super::*;

fn engine() -> InputMethodEngine {
    let mut engine = InputMethodEngine::new();
    engine.converters.kanji = None;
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
fn letters_before_a_particle_are_a_word() {
    for keys in ["rno", "mlnoryou", "swrwokeishou", "18.7kwno"] {
        let mut engine = engine();
        type_str(&mut engine, keys);
        assert_eq!(engine.raw_keys, keys);
    }
    // a slip at the head of a word stays a slip
    let mut engine = engine();
    type_str(&mut engine, "rmodachiga");
    assert_ne!(engine.raw_keys, "rmodachiga");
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
fn off_in_the_config() {
    let mut engine = engine();
    engine.config.typo_correction = false;
    type_str(&mut engine, "kufteikimashita");
    assert_eq!(engine.raw_keys, "kufteikimashita");
}
