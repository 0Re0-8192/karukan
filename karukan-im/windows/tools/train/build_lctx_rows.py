"""Training rows in the shape the engine sends English-mixed text: Latin letters and digits
never reach the model (chunk_alphabets = chunk_digits = 0), they are passed through and
become the left context of the kana after them. Rows whose input carries them (`SN2" ハ`
→ `SN2" は`, the shape of focus5/q_eng.jsonl) are cut at every run of them: each Japanese
piece becomes a row of its own, with everything before it as its left context.

A row is cut only where its input and output hold the same runs of letters and digits in the
same order (the reading kept them as they are), and a piece is kept only where it has kana or
kanji. Pieces sharing a stretch of --n chars with an evaluation text (--eval, jsonl with
`expected` and `ctx`, or AJIMEE's json) are dropped, left context included.

  python -I build_lctx_rows.py IN.jsonl OUT.jsonl [--eval FILE ...] [--n 10] [--ctx 40]
"""
import argparse
import json
import re
import unicodedata

ap = argparse.ArgumentParser()
ap.add_argument("inp")
ap.add_argument("out")
ap.add_argument("--eval", nargs="*", default=[])
ap.add_argument("--n", type=int, default=10)
ap.add_argument("--ctx", type=int, default=40, help="chars of left context kept")
a = ap.parse_args()
nfkc = lambda s: unicodedata.normalize("NFKC", s)

grams = set()


def add(text):
    t = nfkc(text or "")
    grams.update(t[i:i + a.n] for i in range(len(t) - a.n + 1))


for path in a.eval:
    if path.endswith(".json"):
        for it in json.load(open(path, encoding="utf-8")):
            for e in it.get("expected_output", []) + [it.get("original_text") or "", it.get("context_text") or ""]:
                add(e)
    else:
        for line in open(path, encoding="utf-8"):
            it = json.loads(line)
            add(it.get("expected"))
            add(it.get("ctx"))


def contaminated(text):
    t = nfkc(text)
    return any(t[i:i + a.n] in grams for i in range(len(t) - a.n + 1))


RUN = re.compile(r"[A-Za-z0-9]+")
JAPANESE = re.compile(r"[ぁ-ゖァ-ヺー一-鿿]")
rows_in = cut = pieces = dropped = 0
with open(a.inp, encoding="utf-8") as f, open(a.out, "w", encoding="utf-8", newline="\n") as o:
    for line in f:
        rows_in += 1
        try:
            r = json.loads(line)
        except ValueError:
            continue
        inp, out, lctx = r.get("input") or "", r.get("output") or "", r.get("left_context") or ""
        runs_in, runs_out = RUN.findall(inp), RUN.findall(out)
        if not runs_out or runs_in != runs_out:
            continue
        cut += 1
        parts_in, parts_out = RUN.split(inp), RUN.split(out)
        before = lctx
        for k, (pi, po) in enumerate(zip(parts_in, parts_out)):
            if JAPANESE.search(po) and JAPANESE.search(pi):
                ctx = before[-a.ctx:]
                if contaminated(ctx + po):
                    dropped += 1
                else:
                    pieces += 1
                    o.write(json.dumps({"input": pi, "output": po, "left_context": ctx}, ensure_ascii=False) + "\n")
            before += po + (runs_out[k] if k < len(runs_out) else "")
print(f"rows {rows_in}, cut {cut}, pieces written {pieces}, dropped for the eval {dropped}")
