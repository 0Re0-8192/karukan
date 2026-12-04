//! How kana readings go on: a hiragana character n-gram model, for telling a
//! slipped key from a meant one (`くfていき` was くってい…, `なかったい` was
//! なかったよ). Built by `scripts/kana_lm_build.py` from the readings of
//! karukan-jinen's training corpus (interpolated Kneser-Ney, order 4, rare
//! n-grams left to back off); the format is described there.

use std::sync::OnceLock;

const DATA: &[u8] = include_bytes!("../data/kana_lm.bin");

/// log10 p of a symbol the model never saw.
const UNSEEN: f32 = -7.0;

/// One order's n-grams: sorted keys, their log10 p, and (below the top
/// order) their log10 backoff as a context.
struct Table {
    keys: Vec<u32>,
    logp: Vec<u8>,
    bow: Vec<u8>,
}

pub struct KanaLm {
    order: usize,
    /// `tables[n - 1]` holds the n-grams
    tables: Vec<Table>,
}

/// The model's symbol for `c`: ^ (sentence start) 1, $ (end) 2, ぁ..ゖ from
/// 3, ー 89; `None` for anything else, which ends a piece of kana.
fn symbol(c: char) -> Option<u32> {
    match c {
        '^' => Some(1),
        '$' => Some(2),
        'ー' => Some(89),
        'ぁ'..='ゖ' => Some(3 + c as u32 - 'ぁ' as u32),
        _ => None,
    }
}

impl KanaLm {
    /// The model shipped with the engine, parsed once.
    pub fn shared() -> &'static KanaLm {
        static LM: OnceLock<KanaLm> = OnceLock::new();
        LM.get_or_init(|| Self::parse(DATA).expect("kana_lm.bin is malformed"))
    }

    fn parse(data: &[u8]) -> Option<Self> {
        let rest = data.strip_prefix(b"KLM1")?;
        let (&order, mut rest) = rest.split_first()?;
        let order = order as usize;
        let mut take = |n: usize| -> Option<&[u8]> {
            let (head, tail) = rest.split_at_checked(n)?;
            rest = tail;
            Some(head)
        };
        let mut tables = Vec::with_capacity(order);
        for n in 1..=order {
            let count = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            let keys = take(count * 4)?
                .chunks_exact(4)
                .map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect();
            let logp = take(count)?.to_vec();
            let bow = if n < order {
                take(count)?.to_vec()
            } else {
                Vec::new()
            };
            tables.push(Table { keys, logp, bow });
        }
        Some(Self { order, tables })
    }

    fn find(&self, syms: &[u32]) -> Option<(f32, f32)> {
        let table = self.tables.get(syms.len().checked_sub(1)?)?;
        let key = syms.iter().fold(0u32, |k, &s| (k << 7) | s);
        let i = table.keys.binary_search(&key).ok()?;
        let logp = -(table.logp[i] as f32) * 0.02;
        let bow = table.bow.get(i).map_or(0.0, |&q| 0.6 - q as f32 * 0.02);
        Some((logp, bow))
    }

    /// log10 p of `syms`' last symbol after the ones before it.
    fn cond(&self, syms: &[u32]) -> f32 {
        let start = syms.len().saturating_sub(self.order);
        let mut ctx = &syms[start..syms.len() - 1];
        let w = syms[syms.len() - 1];
        let mut backoff = 0.0;
        loop {
            let mut gram = ctx.to_vec();
            gram.push(w);
            if let Some((logp, _)) = self.find(&gram) {
                return backoff + logp;
            }
            if ctx.is_empty() {
                return backoff + UNSEEN;
            }
            backoff += self.find(ctx).map_or(0.0, |(_, bow)| bow);
            ctx = &ctx[1..];
        }
    }

    /// log10 probability of the kana in `text`: every run of hiragana (and
    /// ー) scored as one sentence, from its start. A run at the very end is
    /// closed only when `ended` (the reading is complete); otherwise more
    /// may follow it. Anything else (katakana, letters, marks) splits runs
    /// and scores nothing.
    pub fn score(&self, text: &str, ended: bool) -> f32 {
        let mut total = 0.0;
        let mut syms: Vec<u32> = vec![1];
        let flush = |syms: &mut Vec<u32>, close: bool, total: &mut f32| {
            if syms.len() > 1 {
                if close {
                    syms.push(2);
                }
                for i in 2..=syms.len() {
                    *total += self.cond(&syms[..i]);
                }
            }
            syms.truncate(1);
        };
        for c in text.chars() {
            match symbol(c).filter(|&s| s > 2) {
                Some(s) => syms.push(s),
                None => flush(&mut syms, true, &mut total),
            }
        }
        flush(&mut syms, ended, &mut total);
        total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_the_shipped_model() {
        let lm = KanaLm::shared();
        assert_eq!(lm.order, 4);
        assert!(lm.tables.iter().all(|t| !t.keys.is_empty()));
    }

    #[test]
    fn a_meant_reading_beats_its_slip() {
        let lm = KanaLm::shared();
        for (meant, slip) in [
            ("くっていきまして", "くえていきまして"),
            ("および", "おいび"),
            ("ありがとう", "ありがとい"),
            ("おもいます", "おもいまう"),
        ] {
            assert!(
                lm.score(meant, true) > lm.score(slip, true) + 1.0,
                "{meant} {} vs {slip} {}",
                lm.score(meant, true),
                lm.score(slip, true)
            );
        }
    }

    #[test]
    fn only_kana_is_scored() {
        let lm = KanaLm::shared();
        assert_eq!(lm.score("ABC。", true), 0.0);
        let one = lm.score("きょう", true);
        assert!((lm.score("きょうABC", true) - one).abs() < 1e-4);
        assert!(lm.score("きょう", false) != one);
    }
}
