//! Prints `word<TAB>kana` for each word (one per line) whose keystrokes read
//! wholly as kana, the way the English-word mixing reads them (`kana_of`).
//!
//!   kana_scan WORDS.txt OUT.tsv
use std::io::{BufRead, BufReader, Write};

use karukan_engine::RomajiConverter;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let romaji = RomajiConverter::new();
    let input = BufReader::new(std::fs::File::open(&args[1]).expect("input"));
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args[2]).expect("output"));
    for word in input.lines().map_while(Result::ok) {
        let kana = romaji.convert_settle(word.trim());
        if !kana.is_empty() && kana.chars().all(|c| !c.is_ascii()) {
            writeln!(out, "{}\t{kana}", word.trim()).unwrap();
        }
    }
}
