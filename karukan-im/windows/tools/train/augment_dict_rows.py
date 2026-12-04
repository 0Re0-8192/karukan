"""The dictionary rows with the way a reading is usually written made the most of.

  python augment_dict_rows.py DICT_ROWS.jsonl MOZC_DIR -o OUT.jsonl [--extra 2] [--max-cost 9500] [--seed 1]

DICT_ROWS (build_dict_pairs.py and the JMdict rows) hold one row per (reading, surface), none of them the
reading in kana, so every surface of a reading weighs the same: コレ was 是 as often as 之れ and never これ,
and with nothing before it the model wrote なんか as 南加. Mozc's cost says which surface is the usual one
(なんか 88, 南下 5332; これ 451, 之 3407; だる 3093, 怠 4184). OUT is DICT_ROWS, plus for every Mozc reading
its cheapest surface --extra more times — added once more where it is the reading in kana, which DICT_ROWS
leaves out. Kept as they were otherwise, so the vocabulary the rows teach does not shrink."""
import argparse
import glob
import json
import os
import random
import re
import unicodedata

ap = argparse.ArgumentParser()
ap.add_argument("rows")
ap.add_argument("mozc_dir")
ap.add_argument("-o", "--out", required=True)
ap.add_argument("--extra", type=int, default=2)
ap.add_argument("--max-cost", type=int, default=9500)
ap.add_argument("--min-cost", type=int, default=0,
                help="entries cheaper than this are left out of the choice: Mozc's cost 0 marks special entries (かく 各), not the usual word")
ap.add_argument("--skip-affix", action="store_true",
                help="a prefix or suffix (UniDic) is never the usual spelling; needs fugashi + unidic-lite")
ap.add_argument("--affix-gap", type=int, default=1500,
                help="with --skip-affix: the next entry stands in for a prefix/suffix only within this much cost")
ap.add_argument("--seed", type=int, default=1)
a = ap.parse_args()

HIRA = re.compile(r"^[ぁ-ゖー]+$")


def to_kata(s):
    return "".join(chr(ord(c) + 0x60) if "ぁ" <= c <= "ゖ" else c for c in s)


def ok_surface(s):
    if not (1 <= len(s) <= 24) or s.strip() != s or "　" in s:
        return False
    return not all(unicodedata.category(c)[0] in "PSZC" for c in s)


entries = {}    # reading (katakana) -> [(cost, surface)]
for p in sorted(glob.glob(os.path.join(a.mozc_dir, "mozc_dictionary*.txt"))):
    for line in open(p, encoding="utf-8"):
        f = line.rstrip("\n").split("\t")
        if len(f) < 5 or not HIRA.match(f[0]) or not ok_surface(f[4]):
            continue
        cost = int(f[3])
        if cost > a.max_cost or cost < a.min_cost:
            continue
        entries.setdefault(to_kata(f[0]), []).append((cost, f[4]))

if a.skip_affix:
    # A prefix or a suffix never stands alone, so it is no reading's usual spelling, however often
    # Mozc counts it: かく would be 各 (714, a prefix) rather than 書く (1451). The next entry takes its
    # place only when it is nearly as common (--affix-gap); otherwise the reading gets nothing extra
    # (など: 等 2077 is a suffix, and the next, 奈土 7582, is a place). UniDic tags a lone kanji affix
    # reliably (各, 等, 大, 超); a lone kana word it often gets wrong (とる 助動詞, かえる 名詞), which is
    # why only the affix test is asked of it.
    import fugashi
    tagger = fugashi.Tagger()
    affix_cache = {}

    def is_affix(s):
        if s not in affix_cache:
            toks = list(tagger(s))
            affix_cache[s] = len(toks) == 1 and toks[0].feature.pos1 in ("接頭辞", "接尾辞")
        return affix_cache[s]

best = {}       # reading (katakana) -> (cost, surface)
skipped = 0
for r, cands in entries.items():
    cands.sort()
    if a.skip_affix and is_affix(cands[0][1]):
        skipped += 1
        free = [c for c in cands if not is_affix(c[1])]
        if not free or free[0][0] - cands[0][0] > a.affix_gap:
            continue
        cands = free
    best[r] = cands[0]

rows = [line.rstrip("\n") for line in open(a.rows, encoding="utf-8") if line.strip()]
have = set()
for line in rows:
    j = json.loads(line)
    have.add((j["input"], j["output"]))
added = kana = 0
for r, (_, s) in best.items():
    n = a.extra + (0 if (r, s) in have else 1)
    kana += (r, s) not in have and to_kata(s) == r
    for _ in range(n):
        rows.append(json.dumps({"input": r, "output": s, "left_context": None}, ensure_ascii=False))
    added += n
random.Random(a.seed).shuffle(rows)
with open(a.out, "w", encoding="utf-8", newline="\n") as f:
    f.write("\n".join(rows) + "\n")
print(f"{len(best)} Mozc readings ({skipped} whose cheapest entry was a prefix or suffix); {added} rows added "
      f"({kana} readings whose usual form is the kana itself); {len(rows)} rows -> {a.out}")
