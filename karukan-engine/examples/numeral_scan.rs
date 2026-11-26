//! Runs `other_numeral_form` over text lines, printing `in<TAB>out<TAB>description`
//! for each line it rewrites: what the Space list would offer behind it.
//!
//!   numeral_scan IN.txt OUT.tsv
use std::io::{BufRead, BufReader, Write};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let input = BufReader::new(std::fs::File::open(&args[1]).expect("input"));
    let mut out = std::io::BufWriter::new(std::fs::File::create(&args[2]).expect("output"));
    for line in input.lines().map_while(Result::ok) {
        if let Some((text, desc)) = karukan_engine::other_numeral_form(&line, false) {
            writeln!(out, "{line}\t{text}\t{desc}").unwrap();
        }
    }
}
