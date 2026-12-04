//! Slipped keys on Gboard's QWERTY romaji keyboard are put right by the engine behind the
//! bridge, with what the keyboard said about each touch (`probable_key_event`) counting only
//! with `typo_touch`; a reading Mozc composed (flick, 12-key) is never touched.

use karukan_im::config::Settings;
use karukan_im::server::ImServer;
use karukan_mozc::bridge::{Backend, Bridge, ImBackend};
use karukan_mozc::proto::{self, W};
use serde_json::{Value, json};

/// The real engine with no dictionary or model: `init` is skipped and `status` reads ready.
struct Engine(ImBackend);

impl Backend for Engine {
    fn call(&mut self, method: &str, params: Value) -> Option<Value> {
        match method {
            "init" => Some(json!({})),
            "status" => {
                let mut s = self.0.call(method, params)?;
                s["initialized"] = json!(true);
                s["model_name"] = json!("none");
                Some(s)
            }
            _ => self.0.call(method, params),
        }
    }
}

fn bridge(touch: bool) -> Bridge<Engine> {
    let mut settings = Settings::default();
    settings.conversion.typo_touch = touch;
    Bridge::new(Engine(ImBackend::with_server(ImServer::with_settings(
        settings,
    ))))
}

/// A QWERTY key, with Gboard's touch model: (key, probability) of each key the touch may be.
fn key(c: char, probable: &[(char, f64)]) -> Vec<u8> {
    let mut w = W::new();
    w.message(1, |i| {
        i.uint(1, 3);
        i.uint(2, 5);
        i.message(3, |k| {
            k.uint(1, c as u64);
            for &(p, prob) in probable {
                k.message(8, |e| {
                    e.uint(1, p as u64);
                    e.double(10, prob);
                });
            }
        });
    });
    w.0
}

fn enter() -> Vec<u8> {
    let mut w = W::new();
    w.message(1, |i| {
        i.uint(1, 3);
        i.uint(2, 5);
        i.message(3, |k| k.uint(3, 5));
    });
    w.0
}

/// What the reply commits.
fn committed(out: &[u8]) -> String {
    let top = proto::parse(out).unwrap();
    let o = proto::parse(proto::get(&top, 2).unwrap().as_bytes().unwrap()).unwrap();
    let r = proto::parse(proto::get(&o, 4).expect("result").as_bytes().unwrap()).unwrap();
    proto::get(&r, 2).unwrap().as_str().unwrap().to_string()
}

fn type_and_commit(b: &mut Bridge<Engine>, keys: &[Vec<u8>]) -> String {
    for k in keys {
        b.handle(k).expect("claimed");
    }
    committed(&b.handle(&enter()).expect("claimed"))
}

#[test]
fn a_letter_left_in_the_kana_is_put_right() {
    let mut b = bridge(false);
    let keys: Vec<_> = "kufte".chars().map(|c| key(c, &[])).collect();
    assert_eq!(type_and_commit(&mut b, &keys), "くって");
}

#[test]
fn the_touch_counts_only_when_configured() {
    // the last touch, an `i`, was nearly as likely the `u` beside it
    let keys = |b: &mut Bridge<Engine>| {
        let mut keys: Vec<_> = "arigato".chars().map(|c| key(c, &[])).collect();
        keys.push(key('i', &[('i', 0.55), ('u', 0.45)]));
        type_and_commit(b, &keys)
    };
    assert_eq!(keys(&mut bridge(false)), "ありがとい");
    assert_eq!(keys(&mut bridge(true)), "ありがとう");
}

#[test]
fn a_reading_mozc_composed_is_left_as_it_is() {
    // flick and 12-key kana are composed by Mozc and handed over as a reading
    let mut b = bridge(false);
    b.backend().call("set_reading", json!({"text": "くfて"}));
    let r = b
        .backend()
        .call("process_key", json!({"keysym": 0xff0d}))
        .unwrap();
    let commit: Vec<_> = r["actions"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["type"] == "commit")
        .collect();
    assert_eq!(commit[0]["text"], "くfて");
}
