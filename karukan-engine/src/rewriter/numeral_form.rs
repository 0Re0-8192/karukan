//! The other way to write the numbers of a converted candidate: kanji
//! numerals with a counter (三つ, 十八時, 五百万円) in digits (3つ, 18時,
//! 500万円), or the model's digits (2回目) in kanji (二回目).
//!
//! A reading spells a number out (じゅうはちじ) and says nothing about which
//! of the two is meant; the text around it rarely settles it either (「3部作の
//! 第二弾」 mixes them in one sentence). So the candidate list carries both:
//! the model's answer, and this one right behind it.
//!
//! Only a number counted with a counter after it is rewritten (三つ, 一年後,
//! 第二弾): a numeral inside a word (一般, 一緒, 統一) has no other form, and
//! the idioms whose counter is part of the word (十分, 一部, 三日月) are left
//! as they are.

use super::number::{to_kanji, to_kanji_digits};
use crate::width::to_half_width;

/// Annotation of a variant in digits.
pub const DESC_DIGITS: &str = "数字";
/// Annotation of a variant in kanji numerals.
pub const DESC_KANJI: &str = "漢数字";

const KANJI_DIGIT: &str = "〇一二三四五六七八九";
const SMALL_UNIT: &str = "十百千";
const BIG_UNIT: &str = "万億兆";

/// Counters a number is counted with (the char right after it).
const COUNTERS: &str = "年月日時分秒週代世期巻号回度位番人名個つ枚本冊台匹頭羽杯件点歳才倍割階円軒戸社校席曲話章節条項局戦勝敗打球部種品着足段歩弾次版線級石対周%％";
/// Counters of more than one char.
const LONG_COUNTERS: [&str; 18] = [
    "試合",
    "箇所",
    "ヶ月",
    "か月",
    "カ月",
    "ヵ月",
    "ヶ所",
    "か所",
    "カ所",
    "キロ",
    "メートル",
    "センチ",
    "グラム",
    "トン",
    "ドル",
    "パーセント",
    "ページ",
    "ポイント",
];
/// Words a numeral and its counter make together, with no other form: the
/// places and names (千代田, 六本木, 四日市, 八戸) and the idioms (十分, 二度と).
const IDIOMS: [&str; 72] = [
    "一枚一枚",
    "千代",
    "八千代",
    "六本木",
    "三本木",
    "二本松",
    "一本松",
    "六本松",
    "一本杉",
    "四日市",
    "五日市",
    "八日市",
    "三日市",
    "十日市",
    "十日町",
    "六日町",
    "七日町",
    "八戸",
    "二戸",
    "一戸",
    "三戸",
    "五戸",
    "六戸",
    "九戸",
    "二階堂",
    "九段",
    "三軒茶屋",
    "一条",
    "二条",
    "三条",
    "四条",
    "五条",
    "七条",
    "九条",
    "十条",
    "千歳",
    "千曲",
    "十勝",
    "四万十",
    "五所川原",
    "一所懸命",
    "二度と",
    "一回り",
    "一人ひとり",
    "八つ当",
    "五月人形",
    "一石二鳥",
    "五月雨",
    "十分",
    "一部",
    "一時的",
    "一時期",
    "一人称",
    "一人前",
    "一世一代",
    "一枚岩",
    "一点張",
    "三日月",
    "三日坊主",
    "二日酔",
    "十八番",
    "一戸建",
    "二人三脚",
    "百人一首",
    "十人十色",
    "一期一会",
    "一度も",
    "一日一日",
    "一人一人",
    "一つ一つ",
    "一本化",
    "一段と",
];

fn is_kanji_numeral(c: char) -> bool {
    KANJI_DIGIT.contains(c) || SMALL_UNIT.contains(c) || BIG_UNIT.contains(c)
}

fn is_digit(c: char) -> bool {
    c.is_ascii_digit() || ('０'..='９').contains(&c)
}

/// Whether a counter starts `rest` (the text right after a number).
fn counted(rest: &[char]) -> bool {
    let Some(&first) = rest.first() else {
        return false;
    };
    if COUNTERS.contains(first) {
        return true;
    }
    let head: String = rest.iter().take(5).collect();
    LONG_COUNTERS.iter().any(|c| head.starts_with(c))
}

fn is_cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}

fn is_hiragana(c: char) -> bool {
    ('\u{3041}'..='\u{309f}').contains(&c)
}

/// The value of one section below 万 (`二千三百四十三` → 2343), `None` when
/// it is no well-formed number.
fn section_value(chars: &[char]) -> Option<u64> {
    if chars.is_empty() {
        return None;
    }
    // digit by digit (二〇二六, 七五三): no unit in it
    if chars.iter().all(|&c| KANJI_DIGIT.contains(c)) {
        return chars.iter().try_fold(0u64, |v, &c| {
            let d = KANJI_DIGIT.chars().position(|k| k == c)? as u64;
            v.checked_mul(10)?.checked_add(d)
        });
    }
    let mut total = 0u64;
    let mut digit: Option<u64> = None;
    let mut last_unit = u64::MAX;
    for &c in chars {
        if let Some(d) = KANJI_DIGIT.chars().position(|k| k == c) {
            if digit.is_some() {
                return None; // 二二十
            }
            digit = Some(d as u64);
        } else {
            let unit = match c {
                '十' => 10,
                '百' => 100,
                '千' => 1000,
                _ => return None,
            };
            if unit >= last_unit {
                return None; // 十十, 十百
            }
            let term = digit.take().unwrap_or(1).checked_mul(unit)?;
            total = total.checked_add(term)?;
            last_unit = unit;
        }
    }
    total.checked_add(digit.unwrap_or(0))
}

/// A run of kanji numerals in digits, 万億兆 kept as written (五百万 →
/// 500万, 二十三万四千 → 23万4000, 二〇二六 → 2026).
fn kanji_to_digits(run: &[char]) -> Option<String> {
    let mut out = String::new();
    let mut section: Vec<char> = Vec::new();
    for &c in run {
        if BIG_UNIT.contains(c) {
            out.push_str(&section_value(&section)?.to_string());
            out.push(c);
            section.clear();
        } else {
            section.push(c);
        }
    }
    if !section.is_empty() {
        out.push_str(&section_value(&section)?.to_string());
    }
    Some(out)
}

/// A run of digits (万億兆 between them kept) in kanji: positional, but a
/// year of four digits digit by digit (2026年 → 二〇二六年).
fn digits_to_kanji(run: &[char], year: bool) -> Option<String> {
    let is_four_digit_year = year && run.len() == 4 && !run.iter().any(|&c| BIG_UNIT.contains(c));
    let mut out = String::new();
    let mut section = String::new();
    let flush = |section: &mut String, out: &mut String| -> Option<()> {
        if section.is_empty() {
            return None;
        }
        let half = to_half_width(section);
        out.push_str(&if is_four_digit_year && half.len() == 4 {
            to_kanji_digits(&half)
        } else {
            to_kanji(&half, false)?
        });
        section.clear();
        Some(())
    };
    for &c in run {
        if BIG_UNIT.contains(c) {
            flush(&mut section, &mut out)?;
            out.push(c);
        } else {
            section.push(c);
        }
    }
    if !section.is_empty() {
        flush(&mut section, &mut out)?;
    }
    Some(out)
}

/// `text` with its counted numbers written the other way, and the
/// annotation for it: kanji numerals in digits where there are any,
/// otherwise digits in kanji — unless `digits_typed`: digits the user typed
/// are what they chose, so then only the kanji are rewritten. `None` when
/// no number in it is counted, or a number is part of a longer figure
/// (`2,343`, `10:30`) that has no kanji form to swap in.
pub fn other_numeral_form(text: &str, digits_typed: bool) -> Option<(String, &'static str)> {
    let chars: Vec<char> = text.chars().collect();
    swap(&chars, true).map(|t| (t, DESC_DIGITS)).or_else(|| {
        (!digits_typed)
            .then(|| swap(&chars, false).map(|t| (t, DESC_KANJI)))
            .flatten()
    })
}

/// Rewrite every counted run of kanji numerals (`from_kanji`) or of digits.
fn swap(chars: &[char], from_kanji: bool) -> Option<String> {
    let n = chars.len();
    let mut out = String::new();
    let mut changed = false;
    let mut i = 0;
    while i < n {
        let starts_run = if from_kanji {
            // a run never starts at 万億兆 (万一, 億万長者)
            is_kanji_numeral(chars[i]) && !BIG_UNIT.contains(chars[i])
        } else {
            is_digit(chars[i])
        };
        if !starts_run {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut end = i;
        while end < n
            && (if from_kanji {
                is_kanji_numeral(chars[end])
            } else {
                is_digit(chars[end]) || (BIG_UNIT.contains(chars[end]) && end > i)
            })
        {
            end += 1;
        }
        let run = &chars[i..end];
        let rest = &chars[end..];
        let before = i.checked_sub(1).map(|j| chars[j]);
        // part of a longer figure (2,343, 10、000, 1~2ヶ月, 10:30) or a cut
        // one (000万円): no kanji form to swap in
        const FIGURE: &str = ",.:/-，．：／－、。・~〜～";
        if !from_kanji
            && (before.is_some_and(|c| FIGURE.contains(c))
                || rest.first().is_some_and(|&c| FIGURE.contains(c))
                || (run.len() > 1 && matches!(run[0], '0' | '０')))
        {
            return None;
        }
        // after 第 every one is a number (第一部, 第九条, 第一番)
        let from_here: String = chars[i..].iter().take(6).collect();
        if from_kanji
            && before != Some('第')
            && let Some(w) = IDIOMS.iter().find(|w| from_here.starts_with(*w))
        {
            // the whole of it, or the 一 of 一つ一つ would be rewritten next
            let len = w.chars().count();
            out.extend(&chars[i..i + len]);
            i += len;
            continue;
        }
        let idiom = from_kanji && before != Some('第') && {
            // 一番 before hiragana is "most" (一番だ, 一番いい); before
            // anything else (一番目, 一番・遊撃手) it is a number
            (from_here.starts_with("一番")
                    && chars.get(i + 2).is_some_and(|&c| is_hiragana(c)))
                // 一時 before a kanji is "for a while" (一時停止, 一時雇用), but
                // for an hour's (一時間, 一時半)
                || (from_here.starts_with("一時")
                    && chars
                        .get(i + 2)
                        .is_some_and(|&c| is_cjk(c) && !"間半頃過".contains(c)))
        };
        // 416千円, 5千円: the kanji is a unit of the digits before it
        let beside_digits = from_kanji
            && (before.is_some_and(is_digit) || rest.first().is_some_and(|&c| is_digit(c)));
        // 100% reads as 百% nowhere
        let percent = !from_kanji && rest.first().is_some_and(|&c| c == '%' || c == '％');
        // 統一, 同一, 唯一: a lone 一 after these is part of the word (小学六年生,
        // 弘安三年, 防音一級 are numbers)
        let in_word = from_kanji
            && run == ['一']
            && before.is_some_and(|c| "統同唯単均画万逐随純専択帰合斉精".contains(c));
        let whole = i == 0 && end == n;
        // 第 makes any number an ordinal (第三ターミナル)
        let ordinal = before == Some('第');
        let rewritten =
            if idiom || in_word || beside_digits || percent || !(counted(rest) || whole || ordinal)
            {
                None
            } else if from_kanji {
                kanji_to_digits(run)
            } else {
                digits_to_kanji(run, rest.first() == Some(&'年'))
            };
        match rewritten {
            Some(r) => {
                out.push_str(&r);
                changed = true;
            }
            None => out.extend(run),
        }
        i = end;
    }
    changed.then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn other(text: &str) -> Option<String> {
        other_numeral_form(text, false).map(|(t, _)| t)
    }

    #[test]
    fn counted_kanji_numerals_come_out_in_digits() {
        assert_eq!(other("三つ").as_deref(), Some("3つ"));
        assert_eq!(other("十八時").as_deref(), Some("18時"));
        assert_eq!(other("この一年後").as_deref(), Some("この1年後"));
        assert_eq!(other("九月二日に").as_deref(), Some("9月2日に"));
        assert_eq!(other("第二弾").as_deref(), Some("第2弾"));
        assert_eq!(other("第二号輸送艦").as_deref(), Some("第2号輸送艦"));
        assert_eq!(other("三種類").as_deref(), Some("3種類"));
        assert_eq!(other("約一週間").as_deref(), Some("約1週間"));
        assert_eq!(other("七か月").as_deref(), Some("7か月"));
        assert_eq!(other("三").as_deref(), Some("3"));
        assert_eq!(other("小学六年生").as_deref(), Some("小学6年生"));
        assert_eq!(other("弘安三年(").as_deref(), Some("弘安3年("));
        assert_eq!(other("防音一級").as_deref(), Some("防音1級"));
        assert_eq!(other("第三ターミナル").as_deref(), Some("第3ターミナル"));
        assert_eq!(other("一試合").as_deref(), Some("1試合"));
        assert_eq!(
            other("。一年生から続く探究活動の集大成。").as_deref(),
            Some("。1年生から続く探究活動の集大成。")
        );
    }

    #[test]
    fn typed_digits_are_never_turned_to_kanji() {
        assert_eq!(
            other_numeral_form("2022.05.30から一年", true)
                .map(|(t, _)| t)
                .as_deref(),
            Some("2022.05.30から1年")
        );
        assert_eq!(other_numeral_form("3つ", true), None);
    }

    #[test]
    fn big_units_stay_as_written() {
        assert_eq!(other("五百万円").as_deref(), Some("500万円"));
        assert_eq!(other("二十三万四千円").as_deref(), Some("23万4000円"));
        assert_eq!(
            other("十六兆二千三百四十三億円").as_deref(),
            Some("16兆2343億円")
        );
        assert_eq!(other("二〇二六年").as_deref(), Some("2026年"));
        assert_eq!(other("千五百円").as_deref(), Some("1500円"));
    }

    #[test]
    fn numerals_inside_words_and_idioms_are_left_alone() {
        for t in [
            "一般的",
            "一緒に",
            "十分です",
            "唯一の",
            "万一",
            "三日月",
            "一部の人",
            "統一人",
            "千葉県",
            "四国",
            "一期一会",
            "十人十色",
            "同一人物",
            "一石二鳥",
        ] {
            assert_eq!(other(t), None, "{t}");
        }
        // places, names, idioms
        for t in [
            "千代田区",
            "六本木ヒルズ",
            "四日市市",
            "十日町市",
            "八戸市",
            "一本杉が",
            "千歳で",
            "二度と",
            "精一杯",
            "一番だ",
            "八つ当たり",
            "一人ひとり",
            "五所川原",
            "四万十川",
        ] {
            assert_eq!(other(t), None, "{t}");
        }
        // the next word may start with a kanji
        assert_eq!(other("二枚有する").as_deref(), Some("2枚有する"));
        assert_eq!(
            other("もう一回行きましょう").as_deref(),
            Some("もう1回行きましょう")
        );
        assert_eq!(
            other("十一月四日午前七時に").as_deref(),
            Some("11月4日午前7時に")
        );
        assert_eq!(other("一時停止"), None);
        assert_eq!(other("一時間").as_deref(), Some("1時間"));
        assert_eq!(other("一枚一枚"), None);
        assert_eq!(other("一つ一つ"), None);
        assert_eq!(other("一人一人"), None);
        // after 第 every one is a number
        assert_eq!(other("第一部").as_deref(), Some("第1部"));
        assert_eq!(other("第一番」").as_deref(), Some("第1番」"));
        assert_eq!(other("「一番・遊撃手").as_deref(), Some("「1番・遊撃手"));
        // a kanji unit of the digits before it
        assert_eq!(other("416千円"), None);
        assert_eq!(other("5千円)"), None);
        // a counted number goes on with the kanji of a count
        assert_eq!(other("一年後").as_deref(), Some("1年後"));
        assert_eq!(other("一番目").as_deref(), Some("1番目"));
        assert_eq!(other("三日間").as_deref(), Some("3日間"));
        assert_eq!(other("十周年").as_deref(), Some("10周年"));
        // a malformed run is left as it is
        assert_eq!(other("十十回"), None);
    }

    #[test]
    fn the_models_digits_come_out_in_kanji() {
        let k = |t: &str| {
            other_numeral_form(t, false)
                .filter(|(_, d)| *d == DESC_KANJI)
                .map(|(t, _)| t)
        };
        assert_eq!(k("2回目").as_deref(), Some("二回目"));
        assert_eq!(k("3つ").as_deref(), Some("三つ"));
        assert_eq!(k("500万円").as_deref(), Some("五百万円"));
        assert_eq!(k("1000万年").as_deref(), Some("千万年"));
        assert_eq!(k("2026年").as_deref(), Some("二〇二六年"));
        assert_eq!(k("18時").as_deref(), Some("十八時"));
        // huge kanji digit section returns None cleanly instead of overflowing u64
        let twenty_one: Vec<char> = std::iter::repeat_n('九', 21).collect();
        assert_eq!(section_value(&twenty_one), None);
        // part of a longer figure: no kanji form
        assert_eq!(other("10:30"), None);
        assert_eq!(other("16兆2,343億円"), None);
        assert_eq!(other("10、000枚"), None);
        assert_eq!(other("1~2ヶ月"), None);
        assert_eq!(other("000万円)"), None);
    }
}
