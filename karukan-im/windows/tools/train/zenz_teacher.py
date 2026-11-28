"""zenz (Miwa-Keita/zenz-v2.5-*) as a teacher: score it on AJIMEE-Bench or engine-shaped rows,
and write its conversions of training rows for distillation into the jinen models.

zenz is a GPT-2 with a byte-level vocabulary of single characters (no token spans two
characters, so the merges file it ships without is not needed: a character is its own token
when the vocabulary has it, else its bytes, with the one partial token a merge would make).
The jinen markers U+EE00 (input), U+EE01 (output), U+EE02 (context) become three byte tokens.
Which order zenz-v2.5 wants the context in is not written down; --order picks it:
  ctx-first:   EE02 ctx EE00 input EE01   (the jinen order)
  input-first: EE00 input EE02 ctx EE01

  python -I zenz_teacher.py ajimee MODEL_DIR evaluation_items.json [--order ...] [--no-context]
  python -I zenz_teacher.py rows MODEL_DIR ROWS.jsonl [--limit N]          (exact match on output)
  python -I zenz_teacher.py label MODEL_DIR IN.jsonl OUT.jsonl [--limit N] (output := zenz's)
"""
import argparse
import json
import time
import unicodedata

import torch
from transformers import GPT2LMHeadModel

ap = argparse.ArgumentParser()
ap.add_argument("mode", choices=["ajimee", "rows", "label"])
ap.add_argument("model")
ap.add_argument("inp")
ap.add_argument("out", nargs="?")
ap.add_argument("--order", default="ctx-first", choices=["ctx-first", "input-first"])
ap.add_argument("--no-context", action="store_true")
ap.add_argument("--ctx-chars", type=int, default=25)
ap.add_argument("--limit", type=int, default=0)
ap.add_argument("--batch", type=int, default=64)
ap.add_argument("--max-new", type=int, default=80)
ap.add_argument("--show", type=int, default=10)
ap.add_argument("--vram-gb", type=float, default=6.0)
ap.add_argument("--gguf", default=None, help="a GGUF file in MODEL_DIR to load instead (zenz-v3.2 ships only that)")
a = ap.parse_args()
dev = "cuda"
torch.cuda.set_per_process_memory_fraction(a.vram_gb / (torch.cuda.get_device_properties(0).total_memory / 2**30))
nfkc = lambda s: unicodedata.normalize("NFKC", s or "")


def bytes_to_unicode():
    bs = list(range(ord("!"), ord("~") + 1)) + list(range(ord("¡"), ord("¬") + 1)) + list(range(ord("®"), ord("ÿ") + 1))
    cs, n = bs[:], 0
    for b in range(256):
        if b not in bs:
            bs.append(b)
            cs.append(256 + n)
            n += 1
    return dict(zip(bs, (chr(c) for c in cs)))


B2U = bytes_to_unicode()
U2B = {u: b for b, u in B2U.items()}
VOCAB = json.load(open(a.model + "/vocab.json", encoding="utf-8"))
ID2TOK = {i: t for t, i in VOCAB.items()}
EOS, PAD = VOCAB["</s>"], VOCAB["[PAD]"]


def enc(text):
    ids = []
    for ch in text:
        s = "".join(B2U[b] for b in ch.encode("utf-8"))
        if s in VOCAB:
            ids.append(VOCAB[s])
        elif len(s) == 3 and s[:2] in VOCAB:
            ids += [VOCAB[s[:2]], VOCAB[s[2]]]
        elif len(s) == 3 and s[1:] in VOCAB:
            ids += [VOCAB[s[0]], VOCAB[s[1:]]]
        else:
            ids += [VOCAB[c] for c in s if c in VOCAB]   # a byte it lacks (the space) is dropped, as zenz's own tokenizer does
    return ids


def dec(ids):
    bb = bytes(U2B[c] for i in ids if i in ID2TOK and not ID2TOK[i].startswith(("[", "<")) for c in ID2TOK[i])
    return bb.decode("utf-8", errors="replace")


IN, OUT, CTX = enc(""), enc(""), enc("")


def prompt(ctx, inp):
    ctx = "" if a.no_context else nfkc(ctx)[-a.ctx_chars:] if a.ctx_chars else nfkc(ctx)
    if a.order == "ctx-first":
        return CTX + enc(ctx) + IN + enc(nfkc(inp)) + OUT
    return IN + enc(nfkc(inp)) + CTX + enc(ctx) + OUT


model = GPT2LMHeadModel.from_pretrained(a.model, dtype=torch.bfloat16, **({"gguf_file": a.gguf} if a.gguf else {})).to(dev).eval()


@torch.no_grad()
def convert(pairs):
    """Greedy conversions of [(ctx, input)], batched with left padding."""
    outs = []
    for k in range(0, len(pairs), a.batch):
        ps = [prompt(c, i) for c, i in pairs[k:k + a.batch]]
        L = max(len(p) for p in ps)
        ids = torch.full((len(ps), L), PAD, dtype=torch.long)
        att = torch.zeros((len(ps), L), dtype=torch.long)
        for j, p in enumerate(ps):
            ids[j, L - len(p):] = torch.tensor(p)
            att[j, L - len(p):] = 1
        y = model.generate(ids.to(dev), attention_mask=att.to(dev), max_new_tokens=a.max_new, do_sample=False,
                           eos_token_id=EOS, pad_token_id=PAD)
        for row in y[:, L:].tolist():
            if EOS in row:
                row = row[:row.index(EOS)]
            outs.append(dec(row).strip())
    return outs


t0 = time.time()
if a.mode == "ajimee":
    items = [i for i in json.load(open(a.inp, encoding="utf-8")) if i.get("input")]
    got = convert([(i.get("context_text") or "", i["input"]) for i in items])
    ok = 0
    for it, g in zip(items, got):
        hit = nfkc(g) in {nfkc(e) for e in it["expected_output"]}
        ok += hit
        if not hit and a.show > 0:
            print("  MISS", it["input"], "| got:", g, "| want:", it["expected_output"][0])
            a.show -= 1
    print(f"zenz {a.model} order={a.order} context={'off' if a.no_context else 'on'}: "
          f"AJIMEE {ok / len(items):.1%} ({ok}/{len(items)}) {time.time() - t0:.0f}s")
else:
    rows = []
    for line in open(a.inp, encoding="utf-8"):
        rows.append(json.loads(line))
        if a.limit and len(rows) >= a.limit:
            break
    got = convert([(r.get("left_context") or "", r["input"]) for r in rows])
    if a.mode == "rows":
        ok = sum(nfkc(g) == nfkc(r["output"]) for r, g in zip(rows, got))
        for r, g in [(r, g) for r, g in zip(rows, got) if nfkc(g) != nfkc(r["output"])][:a.show]:
            print("  MISS", r["input"][:30], "| got:", g[:30], "| want:", r["output"][:30])
        print(f"zenz rows {a.inp}: exact {ok / len(rows):.1%} ({ok}/{len(rows)}) {time.time() - t0:.0f}s")
    else:
        # zenz's vocabulary has no space and few ASCII bytes, and its answer falls apart around
        # them (Kritik請der〕reinen): those rows keep their reference text
        clean = lambda r, g: (not any(c.isascii() and (c.isalnum() or c == " ") for c in r["input"] + (r.get("left_context") or ""))
                              and g and "�" not in g)
        used = 0
        with open(a.out, "w", encoding="utf-8", newline="\n") as o:
            for r, g in zip(rows, got):
                t = bool(clean(r, g))
                used += t
                o.write(json.dumps({"input": r["input"], "output": g if t else r["output"],
                                    "left_context": r.get("left_context") or "", "reference": r["output"],
                                    "teacher": bool(t)}, ensure_ascii=False) + "\n")
        print(f"labelled {len(rows)} rows -> {a.out}, the teacher's answer in {used} "
              f"({sum(1 for r, g in zip(rows, got) if clean(r, g) and nfkc(g) != nfkc(r['output']))} differing), "
              f"{time.time() - t0:.0f}s ({len(rows) / (time.time() - t0):.0f} rows/s)")
