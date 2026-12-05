"""Fine-tunes a causal LM into a kana-kanji converter in the jinen format:

    <left_context><katakana input><output></s>

(NFKC, no BOS: karukan tokenizes without special tokens.) Loss only on <output></s>.
--zenz writes zenz-v3's own format instead (norm, prompt_ids), for a model measured on its own.
Kind to a shared machine: VRAM capped (per-process fraction), GPU duty cycle capped
(sleeps after each micro-step), pauses while other programs leave too little VRAM,
and stops cleanly when the file STOP appears in the output directory.

  python train_kk.py --model gemma-trim --out run1 \\
      --data wiki=sample_wikipedia.jsonl:0.35 cc=sample_llm-jp.jsonl:0.63 mine=mine_pairs.jsonl:0.02 \\
      --steps 20000 --vram-gb 6 --duty 0.5

With --teacher (a model with the same tokenizer), the loss mixes in the teacher's distribution
over each output token (distillation): --kd-alpha weighs it against the reference text.

Resumes from OUT/ckpt when it exists."""
import argparse, json, math, os, queue, random, subprocess, threading, time, unicodedata, zlib

import numpy as np
import torch
from tokenizers import Tokenizer
from transformers import AutoModelForCausalLM

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True)
ap.add_argument("--out", required=True)
ap.add_argument("--data", nargs="+", required=True, help="name=path:weight")
ap.add_argument("--steps", type=int, default=20000)
ap.add_argument("--micro-bs", type=int, default=32)
ap.add_argument("--accum", type=int, default=8)
ap.add_argument("--tok-budget", type=int, default=10240, help="padded tokens per micro-batch (the VRAM knob)")
ap.add_argument("--lr", type=float, default=1e-4)
ap.add_argument("--warmup", type=int, default=200)
ap.add_argument("--max-len", type=int, default=160)
ap.add_argument("--device", default="cuda")
ap.add_argument("--vram-gb", type=float, default=6.0)
ap.add_argument("--duty", type=float, default=0.5, help="max share of wall time the GPU computes")
ap.add_argument("--min-free-gb", type=float, default=2.0, help="pause while other programs leave less VRAM free")
ap.add_argument("--save-min", type=float, default=20)
ap.add_argument("--snapshot-at", type=int, nargs="*", default=[], help="also keep the model as it is at these steps, in OUT/step_N")
ap.add_argument("--eval-every", type=int, default=500)
ap.add_argument("--holdout-mine", type=int, default=300, help="first N rows of the `mine` source are never trained on")
ap.add_argument("--seed", type=int, default=1)
ap.add_argument("--eos", type=int, default=1, help="end-of-text id appended to every target (jinen: 3)")
ap.add_argument("--pad", type=int, default=0)
ap.add_argument("--threads", type=int, default=8)
ap.add_argument("--attn", default=None, help="attention implementation (sdpa / eager / flash_attention_2); default: the library's")
ap.add_argument("--compile", action="store_true", help="torch.compile the transformer body")
ap.add_argument("--teacher", default=None, help="distil from this model (same tokenizer): its distribution over each output token")
ap.add_argument("--kd-alpha", type=float, default=0.5, help="weight of the teacher term (the rest is the reference text)")
ap.add_argument("--kd-temp", type=float, default=1.0, help="temperature both distributions are softened by")
ap.add_argument("--typed-readings", action="store_true", help="read 決して as ケッシテ and 何か as ナニカ (TYPED_READINGS)")
ap.add_argument("--zenz", action="store_true", help="train in zenz-v3's own prompt format, not the jinen one karukan builds")
ap.add_argument("--pause-file",default="", help="the GPU waits while this file exists and was touched in the last 2 minutes (a watcher touches it while VR runs)")
a = ap.parse_args()
os.makedirs(a.out, exist_ok=True)
torch.set_num_threads(a.threads)
LOG = open(os.path.join(a.out, "train.log"), "a", encoding="utf-8", buffering=1)


def log(*m):
    s = time.strftime("%H:%M:%S ") + " ".join(str(x) for x in m)
    print(s, flush=True)
    LOG.write(s + "\n")


nfkc = lambda s: unicodedata.normalize("NFKC", s)
tok = Tokenizer.from_file(os.path.join(a.model, "tokenizer.json"))
enc = lambda s: tok.encode(s, add_special_tokens=False).ids
# the jinen markers (U+EE02 context, U+EE00 input, U+EE01 output): one token each in jinen's
# vocabulary, three byte tokens in zenz's, which the model was trained with all the same
M_CTX, M_IN, M_OUT = ([tok.token_to_id(c)] if tok.token_to_id(c) is not None else enc(c)
                      for c in ("\uee02", "\uee00", "\uee01"))
assert M_CTX and M_IN and M_OUT, "marker tokens missing from the tokenizer"
EOS, PAD = a.eos, a.pad


class Source:
    def __init__(self, name, path, weight, skip=0):
        self.name, self.weight, self.skip = name, weight, skip
        self.f = open(path, "rb")
        import mmap
        self.mm = mmap.mmap(self.f.fileno(), 0, access=mmap.ACCESS_READ)
        nl = np.flatnonzero(np.frombuffer(self.mm, dtype=np.uint8) == 10)
        self.start = np.concatenate([[0], nl[:-1] + 1]) if len(nl) else np.zeros(0, dtype=np.int64)
        self.end = nl
        self.n = len(self.end) - skip
        # crc32, not hash(): str hashes are salted per process, so the order changed with every run
        self.perm = np.random.RandomState(a.seed + zlib.crc32(name.encode()) % 1000).permutation(self.n) + skip
        self.counter = 0

    def row(self, i):
        return json.loads(self.mm[self.start[i]:self.end[i]].decode("utf-8"))

    def next(self):
        i = int(self.perm[self.counter % self.n])
        self.counter += 1
        return self.row(i)


sources = []
for spec in a.data:
    name, rest = spec.split("=", 1)
    path, w = rest.rsplit(":", 1)
    sources.append(Source(name, path, float(w), a.holdout_mine if name == "mine" else 0))
tot_w = sum(s.weight for s in sources)
log("sources", [(s.name, s.n, s.weight / tot_w) for s in sources])


# Readings the corpus gives that nobody types: zenz-v2.5's rows read 決して as ケシテ (cc: 373 rows
# against 195 for 消して), so けして came out 決して even after これ; and 何か as ナンカ, where なんか is
# written in kana (Mozc: なんか 88, no 何か). Swapped for the reading typed, only where the surface and the
# reading occur equally often in the row, so a row with 消して or なんか beside them is left alone.
TYPED_READINGS = [("決して", "ケシテ", "ケッシテ"), ("何か", "ナンカ", "ナニカ")]


def typed_input(inp, out):
    for surface, read, typed in TYPED_READINGS:
        if surface in out and read in inp and out.count(surface) == inp.count(read):
            inp = inp.replace(read, typed)
    return inp


def norm(s):
    """The text as the chosen format spells it. --zenz: no NFKC, and spaces full width (zenz's
    vocabulary has no half-width one)."""
    return s.replace(" ", "　").replace("\n", "").replace("\r", "") if a.zenz else nfkc(s)


def prompt_ids(ctx, inp):
    """(the context as encoded, the prompt's ids). zenz-v3's own prompt has no context tag without a
    context, and takes the last 40 chars of one."""
    ctx = norm(ctx)[-40:] if a.zenz else norm(ctx)
    head = M_CTX if ctx or not a.zenz else []
    return ctx, head + enc(ctx) + M_IN + enc(norm(inp)) + M_OUT


def encode_row(r):
    inp = typed_input(r["input"], r["output"]) if a.typed_readings else r["input"]
    ctx, ids_p = prompt_ids(r.get("left_context") or "", inp)
    ids_o = enc(norm(r["output"])) + [EOS]
    if len(ids_p) + len(ids_o) > a.max_len:
        if len(ids_p) + len(ids_o) - len(enc(ctx)) > a.max_len or not ctx:
            return None
        cut = len(ids_p) + len(ids_o) - a.max_len        # shave the oldest context
        ids_p = M_CTX + ids_p[len(M_CTX) + cut:]
    return ids_p, ids_o


rng = random.Random(a.seed)



def collate(items):
    L = max(len(p) + len(o) for p, o in items)
    ids = np.full((len(items), L), PAD, dtype=np.int64)
    lab = np.full((len(items), L), -100, dtype=np.int64)
    att = np.zeros((len(items), L), dtype=np.int64)
    for i, (p, o) in enumerate(items):
        n = len(p) + len(o)
        ids[i, :n] = p + o
        lab[i, len(p):n] = o
        att[i, :n] = 1
    return torch.from_numpy(ids), torch.from_numpy(att), torch.from_numpy(lab)


POOL_STEPS = 8          # steps' worth of rows sorted by length together


def step_groups():
    """One optimizer step's micro-batches at a time. Rows are drawn POOL_STEPS steps at a time and
    sorted by length, then cut into micro-batches of about --tok-budget padded tokens: short rows
    (dictionary words ~15 tokens, sentences up to 160) share a long micro-batch instead of a
    fixed row count, so neither padding nor the number of kernel launches is wasted. The
    micro-batches are shuffled and regrouped into steps of >= micro_bs * accum rows."""
    per = a.accum * a.micro_bs
    while True:
        items = []
        while len(items) < per * POOL_STEPS:
            s = rng.choices(sources, weights=[x.weight for x in sources])[0]
            e = encode_row(s.next())
            if e:
                items.append(e)
        items.sort(key=lambda x: len(x[0]) + len(x[1]))
        mbs, cur = [], []
        for it in items:
            if cur and (len(cur) + 1) * (len(it[0]) + len(it[1])) > a.tok_budget:
                mbs.append(collate(cur))
                cur = []
            cur.append(it)
        if cur:
            mbs.append(collate(cur))
        rng.shuffle(mbs)
        step, rows = [], 0
        for mb in mbs:
            step.append(mb)
            rows += mb[0].shape[0]
            if rows >= per:
                yield step
                step, rows = [], 0


def prefetch(gen, depth=6):
    """Builds the next steps' batches on a thread while the GPU works on this one."""
    q = queue.Queue(maxsize=depth)

    def work():
        for g in gen:
            q.put(g)

    threading.Thread(target=work, daemon=True).start()
    while True:
        yield q.get()


dev = a.device
if dev == "cuda":
    total_gb = torch.cuda.get_device_properties(0).total_memory / 2**30
    torch.cuda.set_per_process_memory_fraction(min(0.95, a.vram_gb / total_gb))


def free_gb():
    try:
        out = subprocess.run(["nvidia-smi", "--query-gpu=memory.free", "--format=csv,noheader,nounits"],
                             capture_output=True, text=True, timeout=10).stdout.strip().splitlines()[0]
        return float(out) / 1024
    except Exception:
        return 99.0


def own_gb():
    return torch.cuda.memory_reserved() / 2**30 if dev == "cuda" and torch.cuda.is_initialized() else 0.0


def wait_for_room(need):
    """Pause while the GPU, counting what this process itself already holds, has less than
    `need` GB to give. (Counting only the free memory made a run starve itself: its own cache
    filled the card and the loop waited for 'other programs' that were not there.)"""
    shown = False
    while dev == "cuda" and free_gb() + own_gb() < need:
        if not shown:
            log(f"VRAM free {free_gb():.1f} GB < {need:.1f}: waiting for the other programs")
            shown = True
        if os.path.exists(os.path.join(a.out, "STOP")):
            return
        time.sleep(30)
    wait_while_running()


def paused_by_file():
    """--pause-file exists and is fresh: something the user runs (VR) wants the GPU. A watcher outside
    this process touches it every 30 s while that runs, so a watcher that died lets the run go on."""
    try:
        return bool(a.pause_file) and time.time() - os.path.getmtime(a.pause_file) < 120
    except OSError:
        return False


def wait_while_running():
    """A VR session drops frames when the GPU is shared, so the run holds its memory and computes
    nothing while --pause-file says so."""
    since = None
    while paused_by_file():
        if since is None:
            since = time.time()
            log("paused: " + a.pause_file)
        if os.path.exists(os.path.join(a.out, "STOP")):
            return
        time.sleep(30)
    if since is not None:
        log(f"resumed after {(time.time() - since) / 60:.0f} min")


wait_for_room(a.vram_gb + 0.3)
ck = os.path.join(a.out, "ckpt")
resume = os.path.exists(os.path.join(ck, "state.json"))
model = AutoModelForCausalLM.from_pretrained(ck if resume else a.model, dtype=torch.float32,
                                             **({"attn_implementation": a.attn} if a.attn else {})).to(dev)
log("attn", getattr(model.config, "_attn_implementation", "?"))
model.config.use_cache = False
opt = torch.optim.AdamW(model.parameters(), lr=a.lr, betas=(0.9, 0.95), weight_decay=0.01, fused=(dev == "cuda"))
step = 0
if resume:
    st = json.load(open(os.path.join(ck, "state.json")))
    step = st["step"]
    for s in sources:
        s.counter = st["counters"].get(s.name, 0)
    opt.load_state_dict(torch.load(os.path.join(ck, "opt.pt"), map_location=dev))
    rng.setstate(tuple(tuple(x) if isinstance(x, list) else x for x in st["rng"]))
    log("resumed at step", step)
log("params %.1fM" % (sum(p.numel() for p in model.parameters()) / 1e6))
teacher = None
if a.teacher:
    # the teacher's own tokenizer must be the student's: the distributions are compared id by id
    assert open(os.path.join(a.teacher, "tokenizer.json"), "rb").read() == open(os.path.join(a.model, "tokenizer.json"), "rb").read(), \
        "teacher and student tokenizers differ"
    teacher = AutoModelForCausalLM.from_pretrained(a.teacher, dtype=torch.bfloat16,
                                                   **({"attn_implementation": a.attn} if a.attn else {})).to(dev).eval()
    teacher.config.use_cache = False
    for p_ in teacher.parameters():
        p_.requires_grad_(False)
    log("teacher %s params %.1fM alpha %.2f temp %.2f" % (a.teacher, sum(p.numel() for p in teacher.parameters()) / 1e6,
                                                         a.kd_alpha, a.kd_temp))


def save():
    model.save_pretrained(ck)
    torch.save(opt.state_dict(), os.path.join(ck, "opt.pt"))
    json.dump({"step": step, "counters": {s.name: s.counter for s in sources}, "rng": rng.getstate()},
              open(os.path.join(ck, "state.json"), "w"))
    for f in ("tokenizer.json", "tokenizer_config.json"):
        open(os.path.join(ck, f), "wb").write(open(os.path.join(a.model, f), "rb").read())
    log("checkpoint saved at step", step)


mine = next((s for s in sources if s.name == "mine"), None)
held = []
if mine is not None and a.holdout_mine:
    mp = a.data[[s.name for s in sources].index("mine")].split("=", 1)[1].rsplit(":", 1)[0]
    held = [json.loads(l) for _, l in zip(range(a.holdout_mine), open(mp, encoding="utf-8"))]


@torch.no_grad()
def evaluate():
    model.eval()
    ok, n = 0, min(100, len(held))
    for r in held[:n]:
        _, p = prompt_ids(r.get("left_context") or "", r["input"])
        x = torch.tensor([p], device=dev)
        with torch.autocast(dev, dtype=torch.bfloat16, enabled=(dev == "cuda")):
            y = model.generate(x, attention_mask=torch.ones_like(x), max_new_tokens=80, do_sample=False,
                               eos_token_id=EOS, pad_token_id=PAD)
        out = tok.decode(y[0, len(p):].tolist(), skip_special_tokens=True)
        ok += out.strip() == norm(r["output"]).strip()
    model.train()
    return ok / max(1, n)


CAP = getattr(model.config, "final_logit_softcapping", None)


# the transformer body: Qwen3 calls it model, GPT-2 (zenz) transformer
trunk = lambda m: m.model if hasattr(m, "model") else m.transformer
body = torch.compile(trunk(model)) if a.compile else trunk(model)


def out_loss(ids, att, lab):
    """Cross-entropy on the output positions only: the output layer (60k wide) is applied
    to just those rows instead of every position, which is most of the memory otherwise."""
    h = body(input_ids=ids, attention_mask=att).last_hidden_state[:, :-1]
    tgt = lab[:, 1:]
    m = tgt != -100
    lg = model.lm_head(h[m]).float()
    if CAP:
        lg = torch.tanh(lg / CAP) * CAP
    ce = torch.nn.functional.cross_entropy(lg, tgt[m], reduction="sum")   # the caller divides by the step's token count
    if teacher is None:
        return ce
    # distillation: the teacher's distribution over each output token, the alternatives it
    # weighs included, beside the reference text (KL(teacher || student), softened by T, x T^2)
    with torch.no_grad():
        th = trunk(teacher)(input_ids=ids, attention_mask=att).last_hidden_state[:, :-1]
        tl = teacher.lm_head(th[m]).float()
    T = a.kd_temp
    kd = torch.nn.functional.kl_div(torch.log_softmax(lg / T, -1), torch.log_softmax(tl / T, -1),
                                    log_target=True, reduction="sum") * (T * T)
    return (1 - a.kd_alpha) * ce + a.kd_alpha * kd


model.train()
groups = prefetch(step_groups())
t_save, t_start, tok_seen = time.time(), time.time(), 0
total = a.steps
while step < total:
    if os.path.exists(os.path.join(a.out, "STOP")):
        log("STOP file found")
        break
    if step % 50 == 0:
        wait_for_room(torch.cuda.max_memory_allocated() / 2**30 + a.min_free_gb if dev == "cuda" else 0)   # what the run has needed so far, plus a margin
    lr = a.lr * min(1.0, (step + 1) / a.warmup) * (0.1 + 0.9 * 0.5 * (1 + math.cos(math.pi * step / total)))
    for g in opt.param_groups:
        g["lr"] = lr
    loss_sum = 0.0
    group = next(groups)
    n_out = sum(int((lab[:, 1:] != -100).sum()) for _, _, lab in group)   # every output token weighs the same, whichever micro-batch it is in
    n_tok = [int(att.sum()) for _, att, _ in group]
    for ids, att, lab in group:
        t0 = time.perf_counter()
        ids, att, lab = ids.to(dev, non_blocking=True), att.to(dev, non_blocking=True), lab.to(dev, non_blocking=True)
        with torch.autocast(dev, dtype=torch.bfloat16, enabled=(dev == "cuda")):
            loss = out_loss(ids, att, lab) / n_out
        loss.backward()
        loss_sum += loss.detach()        # no per-micro-batch host sync
        tok_seen += n_tok.pop(0)
        if a.duty < 1.0:
            if dev == "cuda":
                torch.cuda.synchronize()
            time.sleep((time.perf_counter() - t0) * (1 / a.duty - 1))
    torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
    opt.step()
    opt.zero_grad(set_to_none=True)
    step += 1
    if step in a.snapshot_at:
        snap = os.path.join(a.out, f"step_{step}")
        model.save_pretrained(snap)
        for f in ("tokenizer.json", "tokenizer_config.json"):
            open(os.path.join(snap, f), "wb").write(open(os.path.join(a.model, f), "rb").read())
        log("snapshot", snap)
    if step % 20 == 0:
        loss_sum = float(loss_sum)
        el = time.time() - t_start
        log(f"step {step}/{total} loss {loss_sum:.4f} lr {lr:.2e} {tok_seen / el:.0f} tok/s  eta {(total - step) * el / max(1, step - 0) / 3600:.2f} h"
            + (f"  vram {torch.cuda.max_memory_allocated() / 2**30:.1f} GB" if dev == "cuda" else ""))
    if step % a.eval_every == 0 and held:
        log(f"step {step}: greedy exact match on held-out own text {evaluate():.1%}")
    if time.time() - t_save > a.save_min * 60:
        save()
        t_save = time.time()
save()
model.save_pretrained(os.path.join(a.out, "final"))
for f in ("tokenizer.json", "tokenizer_config.json"):
    open(os.path.join(a.out, "final", f), "wb").write(open(os.path.join(a.model, f), "rb").read())
log("done at step", step)
