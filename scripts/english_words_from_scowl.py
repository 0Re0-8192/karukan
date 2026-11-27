"""Build karukan-im/core/data/english_words.txt from SCOWL (ESDB).

The English-word mixing (`english_mix.rs`) splits plain-romaji keystrokes into
English words and kana; this is its list of English words. It is generated
from ESDB's source table, `data/scowl-pre.txt` in
https://github.com/en-wl/wordlist (the notice is in THIRD_PARTY_LICENSES):

  1. Every word of size 50 or less (SCOWL's sizes run from common to rare),
     in the American, British (-ise, -ize) and Canadian spellings, with its
     inflected forms; lowercased, ASCII letters only. Phrases, hyphenated
     words, abbreviations, acronyms of two or three letters with a vowel
     (SUV; typed with Shift) and affixes are left out, and so are the
     Australian spelling code D and the sizes given for the AU region, which
     carry a copyright of their own.
  2. With a corpus of Japanese text (--corpus, a jsonl whose `output` is the
     text and `input` its katakana reading, the shape of karukan-jinen's
     training data): a word of size 40 or 50 must occur in the text as
     English at least once (SCOWL's sizes follow dictionaries, not use, and
     a rare word no one writes only splits romaji the wrong way); the common
     words of size 35 stay whatever the corpus says, since a Japanese text
     rarely writes `afterwards` but someone mixing English types it. And a
     word of five letters or more, spelled the way kana are typed (no c
     outside ch, no q, no th before a/e/o/u) and reading wholly as kana
     (--kana), is dropped where its kana, ending where the mixing takes a
     word for English (the end of the reading, a mark, a particle), occurs
     in the readings at least twice as often as the word occurs as English
     (matte まって, the まって of まって！), since the mixing takes such a
     word for English where its kana is no dictionary word, and a conjugated
     form never is one. guide and session stay, and so does sense, whose
     センセ goes on with イ.

The kana readings come from the engine's own romaji rules:

  python -I scripts/english_words_from_scowl.py SCOWL_PRE WORDS.txt
  cargo run --release -p karukan-engine --example kana_scan -- WORDS.txt KANA.tsv
  python -I scripts/english_words_from_scowl.py SCOWL_PRE OUT \\
      --kana KANA.tsv --corpus CORPUS.jsonl [--level 50] [--every 5] \\
      [--report DROPPED.tsv]

The list in the repository was made from karukan-jinen's focus5/eng.jsonl
(the English-mixed rows of its training data) with --every 5.
"""

import argparse
import collections
import json
import re

LEVELS = re.compile(r"^((?:\d+(?:\s+[A-Z]{2})?(?:\s+\[[^\]]*\])*\s*)+):\s+(.*)$")
NUM = re.compile(r"(\d+)(?:\s+([A-Z]{2}))?")
# spelling codes before a word or an inflection: A (American), B and Z
# (British -ise / -ize), C (Canadian), _ (one spelling everywhere), with
# marks (A., B=, _~); Av, Bv, … are the variants; `.` and `?` stand for
# a form beside the main one (index: indexes | .: indices; got | ?: gotten)
CODES = re.compile(r"^([A-Za-z_~.?][A-Za-z_~.=?]*(?: [A-Za-z_~.?][A-Za-z_~.=?]*)*):\s+(.*)$")
WORD = re.compile(r"^(\S+)\s+<([^>]*)>(?:\s*\{[^}]*\})?(?::\s*(.*))?$")
SKIP_POS = ("abbr", "pre", "suf")


def allowed(codes):
    return any(c in (".", "?") or c.rstrip(".=~") in ("A", "B", "Z", "C", "_") for c in codes.split())


def scowl_words(path, max_level):
    best = {}

    def take(word, level):
        # a short acronym with a vowel (SUV, SUVs) is typed with Shift, not
        # among the kana, where it would only take the syllables around it
        # (marinosu|vs|shounan as marino|suv|sshounan); english_extra.txt
        # carries the few typed in lowercase (ok, ai, cpu)
        if re.fullmatch(r"[A-Z]{2,3}s?", word) and re.search(r"[AEIOU]", word):
            return
        word = word.lower()
        if re.fullmatch(r"[a-z]{2,}", word) and level < best.get(word, 999):
            best[word] = level

    for line in open(path, encoding="utf-8"):
        line = line.rstrip("\n")
        if not line.strip() or line.lstrip().startswith("#"):
            continue
        m = LEVELS.match(line)
        if not m:
            continue
        # source names carry digits of their own ([3of6], [5d+2a]); a size
        # given for the AU region only is not used (Portland is size 50 for
        # everyone and 50 AU besides)
        levels = re.sub(r"\[[^\]]*\]", " ", m.group(1))
        nums = [int(n) for n, region in NUM.findall(levels) if region in ("", "US")]
        if not nums:
            continue
        level = min(nums)
        rest = m.group(2).split(" #")[0]
        cm = CODES.match(rest)
        if cm and not cm.group(2).startswith("<"):
            if not allowed(cm.group(1)):
                continue
            rest = cm.group(2)
        wm = WORD.match(rest)
        if not wm:
            if re.fullmatch(r"[A-Za-z]+", rest):
                take(rest, level)
            continue
        word, pos, inflections = wm.group(1), wm.group(2), wm.group(3) or ""
        if any(p in pos for p in SKIP_POS):
            continue
        if word != "-":
            take(word, level)
        for item in re.split(r",\s*", inflections):
            for alt in item.strip().strip("()").split("|"):
                alt = alt.strip()
                am = CODES.match(alt)
                if am:
                    if not allowed(am.group(1)):
                        continue
                    alt = am.group(2).strip()
                # -: a missing form; ~ ! @: a variant, unsure, archaic
                if not alt or alt == "-" or alt.startswith(("~", "@", "-:")) or alt[-1] in "~!@":
                    continue
                take(alt, level)
    return {w: level for w, level in best.items() if level <= max_level}


def typed_like_kana(word):
    """Spelled the way kana are typed (english_mix.rs `unnatural_spelling`)."""
    return not ("q" in word or re.search(r"c(?!h)", word) or re.search(r"th[aeou]", word))


# what the mixing takes a long word for English before (`at_edge`): the end of
# the letters, or a particle (AFTER_NOUN), in katakana
EDGE = "(?=$|[^ァ-ヴー]|[ヲガニデハワノトモヘヤカダナスシサテ]|マデ)"


def katakana(s):
    return "".join(chr(ord(c) + 0x60) if "ぁ" <= c <= "ゖ" else c for c in s)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("scowl_pre")
    ap.add_argument("out")
    ap.add_argument("--level", type=int, default=50)
    ap.add_argument("--kana", help="word<TAB>kana from the kana_scan example")
    ap.add_argument("--corpus", help="jsonl of Japanese text: output, and its katakana input")
    ap.add_argument("--every", type=int, default=5, help="read every Nth line for the kana counts")
    ap.add_argument("--report", help="write the words dropped for their kana, with the counts")
    a = ap.parse_args()

    levels = scowl_words(a.scowl_pre, a.level)
    words = sorted(levels)
    kept, why = words, collections.Counter()
    if a.corpus:
        wanted = set(words)
        english = collections.Counter()
        readings = []
        with open(a.corpus, encoding="utf-8") as f:
            for i, line in enumerate(f):
                try:
                    row = json.loads(line)
                except ValueError:
                    continue
                for t in re.findall(r"[A-Za-z]+", row.get("output") or ""):
                    if t.lower() in wanted:
                        english[t.lower()] += 1
                if i % a.every == 0:
                    readings.append(row.get("input") or "")
        text = "\n".join(readings)
        kana = {}
        if a.kana:
            for line in open(a.kana, encoding="utf-8"):
                w, k = line.rstrip("\n").split("\t")
                kana[w] = k
        kept, dropped = [], []
        for w in words:
            if levels[w] > 35 and english[w] == 0:
                why["rare and never written as English"] += 1
                continue
            if len(w) >= 5 and w in kana and typed_like_kana(w):
                k = katakana(kana[w])
                jp = len(re.findall(re.escape(k) + EDGE, text, re.M)) * a.every
                if jp > 0 and jp >= 2 * english[w]:
                    why["kana used more than the word"] += 1
                    dropped.append(f"{w}\t{k}\t{english[w]}\t{jp}\n")
                    continue
            kept.append(w)
        if a.report:
            with open(a.report, "w", encoding="utf-8", newline="\n") as f:
                f.write("".join(dropped))
    with open(a.out, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(kept) + "\n")
    print(f"{len(words)} words, {len(kept)} written", dict(why))


if __name__ == "__main__":
    main()
