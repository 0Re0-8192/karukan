//! The learning screen of the Gboard patch lists and edits what was learned through the same
//! calls the JNI makes. Its own test binary: it points the data directory at a temp folder.

use karukan_im::config::Settings;
use karukan_im::server::ImServer;
use karukan_mozc::bridge::{Backend, ImBackend};
use serde_json::{Value, json};

#[test]
fn what_was_learned_is_listed_edited_and_moved() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("learning.tsv");
    std::fs::write(&file, "きょう\t協\t3\t100\nあす\t明日\t1\t200\n").unwrap();
    // SAFETY: the only test in this binary, before any thread is spawned.
    unsafe { std::env::set_var("KARUKAN_DATA_DIR", dir.path()) };
    let mut settings = Settings::default();
    // no model: nothing is loaded or downloaded
    settings.conversion.model = "none".into();
    settings.conversion.light_model = "none".into();
    let mut b = ImBackend::with_server(ImServer::with_settings(settings));

    assert_eq!(b.call("learning_list", json!({})), None, "before init");
    b.call("init", json!({})).unwrap();
    let list = |b: &mut ImBackend| -> Value { b.call("learning_list", json!({})).unwrap() };
    assert_eq!(
        list(&mut b)["entries"],
        json!([["あす", "明日", 1, 200], ["きょう", "協", 3, 100]])
    );
    let export = b.call("learning_export", json!({})).unwrap()["text"]
        .as_str()
        .unwrap()
        .to_string();

    let edit = json!({"reading": "きょう", "surface": "協", "new_reading": "きょう", "new_surface": "今日"});
    assert_eq!(b.call("learning_edit", edit).unwrap()["changed"], true);
    let gone = json!({"reading": "あす", "surface": "明日"});
    assert_eq!(b.call("learning_remove", gone).unwrap()["changed"], true);
    // both are on disk already
    assert_eq!(
        std::fs::read_to_string(&file).unwrap(),
        "# karukan learning cache v1\nきょう\t今日\t3\t100\n"
    );

    let taken = b
        .call("learning_import", json!({ "text": export }))
        .unwrap();
    assert_eq!(taken["taken"], 2);
    assert_eq!(list(&mut b)["entries"].as_array().unwrap().len(), 3);
}
