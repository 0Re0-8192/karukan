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
ap.add_argument("--seed", type=int, default=1)
a = ap.parse_args()

HIRA = re.compile(r"^[ぁ-ゖー]+$")


def to_kata(s):
    return "".join(chr(ord(c) + 0x60) if "ぁ" <= c <= "ゖ" else c for c in s)


def ok_surface(s):
    if not (1 <= len(s) <= 24) or s.strip() != s or "　" in s:
        return False
    return not all(unicodedata.category(c)[0] in "PSZC" for c in s)


best = {}       # reading (katakana) -> (cost, surface)
for p in sorted(glob.glob(os.path.join(a.mozc_dir, "mozc_dictionary*.txt"))):
    for line in open(p, encoding="utf-8"):
        f = line.rstrip("\n").split("\t")
        if len(f) < 5 or not HIRA.match(f[0]) or not ok_surface(f[4]):
            continue
        cost = int(f[3])
        if cost > a.max_cost or cost < a.min_cost:
            continue
        r = to_kata(f[0])
        if r not in best or cost < best[r][0]:
            best[r] = (cost, f[4])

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
print(f"{len(best)} Mozc readings; {added} rows added ({kana} readings whose usual form is the kana itself); {len(rows)} rows -> {a.out}")
