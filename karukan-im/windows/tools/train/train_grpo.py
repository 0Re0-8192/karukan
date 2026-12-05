"""Reward training (GRPO) of a zenz-v3 converter, in zenz's own prompt format.

Each step samples --group conversions per prompt, rewards the ones that equal the reference (NFKC),
penalises the ones that never end or are not text, and moves the model toward those above their
group's mean, held to --ref by a KL term. Prompts whose samples all earn the same teach nothing and
are skipped.

  python train_grpo.py --model SFT_DIR --ref BASE_DIR --out run --data jwtd=a.jsonl:0.5 wiki=b.jsonl:0.5
"""
import argparse, json, math, os, random, time, unicodedata

import torch
from tokenizers import Tokenizer
from transformers import AutoModelForCausalLM

ap = argparse.ArgumentParser()
ap.add_argument("--model", required=True, help="where training starts")
ap.add_argument("--ref", required=True, help="the model the KL term holds to (same tokenizer)")
ap.add_argument("--out", required=True)
ap.add_argument("--data", nargs="+", required=True, help="name=path:weight")
ap.add_argument("--steps", type=int, default=500)
ap.add_argument("--snapshot-at", type=int, nargs="*", default=[])
ap.add_argument("--prompts", type=int, default=96, help="prompts per step")
ap.add_argument("--group", type=int, default=8, help="samples per prompt")
ap.add_argument("--lr", type=float, default=2e-6)
ap.add_argument("--warmup", type=int, default=20)
ap.add_argument("--beta", type=float, default=0.1, help="weight of KL(model || ref)")
ap.add_argument("--temperature", type=float, default=1.0)
ap.add_argument("--max-len", type=int, default=160)
ap.add_argument("--micro", type=int, default=64, help="sequences per backward pass")
ap.add_argument("--gen-prompts", type=int, default=32, help="prompts sampled from at once")
ap.add_argument("--device", default="cuda")
ap.add_argument("--vram-gb", type=float, default=0, help="cap this process's VRAM (0: no cap)")
ap.add_argument("--seed", type=int, default=1)
a = ap.parse_args()
os.makedirs(a.out, exist_ok=True)
torch.manual_seed(a.seed)
rng = random.Random(a.seed)
dev = a.device
if dev == "cuda" and a.vram_gb:
    torch.cuda.set_per_process_memory_fraction(a.vram_gb / (torch.cuda.get_device_properties(0).total_memory / 2**30))
EOS, PAD = 3, 1
nfkc = lambda s: unicodedata.normalize("NFKC", s)
tok = Tokenizer.from_file(os.path.join(a.model, "tokenizer.json"))
enc = lambda s: tok.encode(s, add_special_tokens=False).ids
M_CTX, M_IN, M_OUT = enc(""), enc(""), enc("")
norm = lambda s: s.replace(" ", "　").replace("\n", "").replace("\r", "")


def log(*m):
    s = time.strftime("%H:%M:%S ") + " ".join(str(x) for x in m)
    print(s, flush=True)
    with open(os.path.join(a.out, "train.log"), "a", encoding="utf-8") as f:
        f.write(s + "\n")


sources, weights = [], []
for spec in a.data:
    name, rest = spec.split("=", 1)
    path, w = rest.rsplit(":", 1)
    rows = [l for l in open(path, encoding="utf-8")]
    rng.shuffle(rows)
    sources.append([name, rows, 0])
    weights.append(float(w))
log("sources", [(n, len(r), w) for (n, r, _), w in zip(sources, weights)])


def next_prompt():
    """(prompt ids, reference text, reference length in ids)"""
    while True:
        s = rng.choices(sources, weights)[0]
        r = json.loads(s[1][s[2] % len(s[1])])
        s[2] += 1
        ctx = norm(r.get("left_context") or "")[-40:]
        p = (M_CTX + enc(ctx) if ctx else []) + M_IN + enc(norm(r["input"])) + M_OUT
        gold = norm(r["output"])
        n = len(enc(gold)) + 1
        if len(p) + n * 1.5 + 8 <= a.max_len:
            return p, gold, n


def load(path):
    m = AutoModelForCausalLM.from_pretrained(path, dtype=torch.float32).to(dev)
    m.config.use_cache = True
    return m


model, ref = load(a.model), load(a.ref).eval()
for p_ in ref.parameters():
    p_.requires_grad_(False)
model.eval()          # no dropout: the samples and the update must see one distribution
opt = torch.optim.AdamW(model.parameters(), lr=a.lr, betas=(0.9, 0.95), weight_decay=0.01)
amp = lambda: torch.autocast(dev, dtype=torch.bfloat16, enabled=(dev == "cuda"))


def keep(path):
    model.save_pretrained(path)
    for f in ("tokenizer.json", "tokenizer_config.json"):
        open(os.path.join(path, f), "wb").write(open(os.path.join(a.model, f), "rb").read())
    log("saved", path)


def reward(ids, gold):
    """(reward, tokens that count: up to and with EOS)"""
    if EOS not in ids:
        return -0.5, len(ids)
    n = ids.index(EOS)
    text = tok.decode(ids[:n], skip_special_tokens=False)
    if "�" in text:
        return -0.5, n + 1
    return float(nfkc(text) == nfkc(gold)), n + 1


t0 = time.time()
hit = seen = used_groups = 0
for step in range(1, a.steps + 1):
    batch = [next_prompt() for _ in range(a.prompts)]
    L = max(len(p) for p, _, _ in batch)
    new = int(max(n for _, _, n in batch) * 1.5) + 8
    ids = torch.tensor([[PAD] * (L - len(p)) + p for p, _, _ in batch], device=dev)
    att = torch.tensor([[0] * (L - len(p)) + [1] * len(p) for p, _, _ in batch], device=dev)
    comp = []
    with torch.no_grad(), amp():
        for k in range(0, len(batch), a.gen_prompts):     # the K/V cache of all samples at once does not fit
            y = model.generate(ids[k:k + a.gen_prompts], attention_mask=att[k:k + a.gen_prompts], max_new_tokens=new,
                               do_sample=True, temperature=a.temperature, top_k=0, top_p=1.0,
                               num_return_sequences=a.group, eos_token_id=EOS, pad_token_id=PAD)
            comp += y[:, L:].tolist()
    if dev == "cuda" and step % 10 == 0:
        torch.cuda.empty_cache()      # padded lengths differ every step, and the freed blocks pile up
    seqs = []                                       # (prompt, completion, advantage)
    for i, (p, gold, _) in enumerate(batch):
        got = [reward(c, gold) for c in comp[i * a.group:(i + 1) * a.group]]
        rs = [r for r, _ in got]
        hit += sum(r == 1.0 for r in rs)
        seen += len(rs)
        mean = sum(rs) / len(rs)
        std = math.sqrt(sum((r - mean) ** 2 for r in rs) / len(rs))
        if std == 0:
            continue
        used_groups += 1
        for (r, n), c in zip(got, comp[i * a.group:(i + 1) * a.group]):
            seqs.append((p, c[:n], (r - mean) / (std + 1e-4)))
    lr = a.lr * min(1.0, step / a.warmup)
    for g in opt.param_groups:
        g["lr"] = lr
    kl_sum = 0.0
    for k in range(0, len(seqs), a.micro):
        part = seqs[k:k + a.micro]
        W = max(len(p) + len(c) for p, c, _ in part)
        x = torch.tensor([p + c + [PAD] * (W - len(p) - len(c)) for p, c, _ in part], device=dev)
        am = torch.tensor([[1] * (len(p) + len(c)) + [0] * (W - len(p) - len(c)) for p, c, _ in part], device=dev)
        m = torch.zeros((len(part), W - 1), dtype=torch.bool, device=dev)     # positions that predict a sampled token
        for j, (p, c, _) in enumerate(part):
            m[j, len(p) - 1:len(p) + len(c) - 1] = True
        adv = torch.tensor([v for _, _, v in part], device=dev)
        with amp():
            lg = model(input_ids=x, attention_mask=am, use_cache=False).logits[:, :-1]
            with torch.no_grad():
                rl = ref(input_ids=x, attention_mask=am, use_cache=False).logits[:, :-1]
        lp = torch.log_softmax(lg[m].float(), -1)
        lq = torch.log_softmax(rl[m].float(), -1)
        row = torch.arange(len(part), device=dev)[:, None].expand_as(m)[m]
        chosen = lp.gather(-1, x[:, 1:][m][:, None]).squeeze(-1)
        count = m.sum(1).clamp(min=1).float()
        pg = torch.zeros(len(part), device=dev).index_add_(0, row, chosen) / count
        kl = torch.zeros(len(part), device=dev).index_add_(0, row, (lp.exp() * (lp - lq)).sum(-1)) / count
        loss = (-(adv * pg) + a.beta * kl).sum() / len(seqs)
        loss.backward()
        kl_sum += float(kl.detach().sum())
    if seqs:
        torch.nn.utils.clip_grad_norm_(model.parameters(), 1.0)
        opt.step()
        opt.zero_grad(set_to_none=True)
    if step % 20 == 0 or step == 1:
        log(f"step {step}/{a.steps} sampled-exact {hit / seen:.1%} mixed groups {used_groups / min(step, 20) / a.prompts:.0%} "
            f"kl {kl_sum / max(1, len(seqs)):.4f} {(time.time() - t0) / step:.2f} s/step eta {(a.steps - step) * (time.time() - t0) / step / 3600:.2f} h")
        hit = seen = used_groups = 0
    if step in a.snapshot_at:
        keep(os.path.join(a.out, f"step_{step}"))
keep(os.path.join(a.out, "final"))
log("done")
