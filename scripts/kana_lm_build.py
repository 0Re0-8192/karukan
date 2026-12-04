"""Build karukan-engine/data/kana_lm.bin: a hiragana character n-gram model of how kana
readings go on, for telling a slipped key from a meant one (karukan-engine/src/kana_lm.rs).

  python scripts/kana_lm_build.py OUT.bin CORPUS.jsonl [CORPUS.jsonl ...]
      [--order 4] [--mb 150] [--min-count 10]

The corpora are karukan-jinen training rows (jsonl, the katakana reading in "input"):
--mb megabytes of each, read at twelve points spread over the file. Every reading is
folded to hiragana and cut at each char that is no kana or ー; each piece is one
sentence, ^ before it and $ after it. Interpolated Kneser-Ney (discount 0.75), written
in backoff form; n-grams of order 3 and up seen fewer than --min-count times are left
out and back off.

Format (little endian), read by kana_lm.rs:
  b"KLM1", u8 order
  for n in 1..=order: u32 count, then count u32 keys (sorted), count u8 log10 p
      (q = round(-log10 p / 0.02)), and for n < order count u8 log10 backoff
      (q = round((0.6 - bow) / 0.02))
A key packs n symbols of 7 bits, the first symbol highest: ^ = 1, $ = 2,
ぁ..ゖ = 3.., ー = 89.
"""
import argparse
import json
import math
import os
import struct
from collections import Counter, defaultdict

ap = argparse.ArgumentParser()
ap.add_argument("out")
ap.add_argument("corpora", nargs="+")
ap.add_argument("--order", type=int, default=4)
ap.add_argument("--mb", type=float, default=150)
ap.add_argument("--min-count", type=int, default=10)
args = ap.parse_args()
ORDER = args.order


def sym(c):
    if c == "^":
        return 1
    if c == "$":
        return 2
    if c == "ー":
        return 89
    return 3 + ord(c) - 0x3041


def kana_runs(s):
    run = []
    for c in s:
        o = ord(c)
        if 0x30A1 <= o <= 0x30F6:
            run.append(chr(o - 0x60))
        elif 0x3041 <= o <= 0x3096 or c == "ー":
            run.append(c)
        else:
            if run:
                yield "".join(run)
            run = []
    if run:
        yield "".join(run)


counts = [Counter() for _ in range(ORDER + 1)]
chars = 0
for f in args.corpora:
    size = os.path.getsize(f)
    per = int(args.mb * 1e6 / 12)
    with open(f, "rb") as fh:
        for k in range(12):
            fh.seek(int(size * k / 12))
            fh.readline()
            got = 0
            while got < per:
                line = fh.readline()
                if not line:
                    break
                got += len(line)
                try:
                    s = json.loads(line)["input"]
                except (ValueError, KeyError, TypeError):
                    continue
                for r in kana_runs(s):
                    if len(r) < 2:
                        continue
                    t = "^" + r + "$"
                    chars += len(r)
                    for n in range(1, ORDER + 1):
                        counts[n].update(t[i:i + n] for i in range(len(t) - n + 1))
    print(f, "kana so far", chars, flush=True)

D = 0.75
cont = [Counter() for _ in range(ORDER + 1)]
for n in range(2, ORDER + 1):
    for g in counts[n]:
        cont[n - 1][g[1:]] += 1

logp = {}
bow = {}
vocab = [g for g in counts[1] if g != "^"]
tot = sum(cont[1][g] for g in vocab)
p_prev = {g: max(cont[1][g], 0.5) / tot for g in vocab}
logp.update({g: math.log10(p) for g, p in p_prev.items()})
for n in range(2, ORDER + 1):
    c = cont[n] if n < ORDER else counts[n]
    ctx_tot, ctx_types = Counter(), Counter()
    for g, v in c.items():
        ctx_tot[g[:-1]] += v
        ctx_types[g[:-1]] += 1
    cur = {}
    for g, v in c.items():
        if n >= 3 and counts[n][g] < args.min_count:
            continue
        lower = p_prev.get(g[1:])
        if lower is None:
            continue
        h = g[:-1]
        cur[g] = max(v - D, 0) / ctx_tot[h] + D * ctx_types[h] / ctx_tot[h] * lower
        logp[g] = math.log10(cur[g])
    seen_p, seen_lower = defaultdict(float), defaultdict(float)
    for g, p in cur.items():
        seen_p[g[:-1]] += p
        seen_lower[g[:-1]] += p_prev.get(g[1:], 0.0)
    for h in seen_p:
        bow[h] = math.log10(max(1.0 - seen_p[h], 1e-9) / max(1.0 - seen_lower[h], 1e-9))
    p_prev = cur | {g: p for g, p in p_prev.items() if len(g) < n}
    print("order", n, "kept", len(cur), flush=True)


# ^ is never predicted, but it is a context: keep it so its backoff is written
logp.setdefault("^", -5.1)


def key(g):
    k = 0
    for c in g:
        k = (k << 7) | sym(c)
    return k


with open(args.out, "wb") as out:
    out.write(b"KLM1" + bytes([ORDER]))
    for n in range(1, ORDER + 1):
        grams = sorted((g for g in logp if len(g) == n), key=key)
        out.write(struct.pack("<I", len(grams)))
        out.write(b"".join(struct.pack("<I", key(g)) for g in grams))
        out.write(bytes(min(255, round(-logp[g] / 0.02)) for g in grams))
        if n < ORDER:
            out.write(bytes(min(255, max(0, round((0.6 - bow.get(g, 0.0)) / 0.02))) for g in grams))
print("wrote", args.out, os.path.getsize(args.out), "bytes,", len(logp), "n-grams from", chars, "kana")
