"""Short rows with no left context, cut from running text: what a user types first into an empty box.

  python build_short_rows.py IN.jsonl -o OUT.jsonl [--skip N] [--rows N] [--max-rows N] [--cap N] [--seed 1]
                             [--items ITEMS.jsonl --n-items N]

Every row with no context in the training mix is one of two kinds. The wiki/cc rows are long stretches cut
anywhere, and the dictionary rows (build_dict_pairs.py) are single words in kanji, kana-only surfaces dropped.
So for a short reading with nothing before it, the model has only ever seen dictionary entries: なんか came out
南加, これ 是, あの 阿野, だる 樽, because コレ was never once これ. These rows are short stretches of real text
(zenz-v2.5 shape, from IN's outputs), read with UniDic (fugashi + unidic-lite; the kana field, which is the
reading as typed: は ハ, を ヲ):
  head   1-3 bunsetsu from the start of a sentence (a row whose left context ends one, or after 。！？ inside it)
  inner  1-3 bunsetsu from anywhere else, since no context also means the app did not say where the caret is
each with the mark that follows it half the time (the engine sends なんか、 as one chunk). Japanese only (kana,
kanji, ー); a span holding a digit, a letter or a symbol is skipped. Each (input, output) pair is kept at most
--cap times, so natural frequency decides between これ and 是 without これは filling the file.

--items writes misconv items instead (romaji keys) from the spans of a later stretch of IN (--skip past the
training rows), for scoring the model on spans it was not trained on: each span typed with no context
(src none_<kind>_<pos>) and, where text stood before it, once more after the 25 chars before it (ctx_<kind>_<pos>);
<pos> is the first word's part of speech (verb, noun, pron, adj, adv, interj, adnom, conj, other)."""
import argparse
import json
import random
import re
import sys
from collections import Counter

import fugashi

ap = argparse.ArgumentParser()
ap.add_argument("inp")
ap.add_argument("-o", "--out")
ap.add_argument("--skip", type=int, default=0, help="source rows to pass over first")
ap.add_argument("--rows", type=int, default=2_000_000, help="source rows to read")
ap.add_argument("--max-rows", type=int, default=400_000)
ap.add_argument("--cap", type=int, default=200, help="most copies of one (input, output) pair")
ap.add_argument("--inner", type=float, default=0.5, help="chance of an inner span per row")
ap.add_argument("--seed", type=int, default=1)
ap.add_argument("--items", help="write misconv items instead of training rows")
ap.add_argument("--n-items", type=int, default=1500, help="spans (an item each with no context, one more with it)")
ap.add_argument("--legacy-items", action="store_true", help="the first held-out set's shape: no-context items only, src short_<kind>")
ap.add_argument("--pos-cap", type=int, default=0, help="most spans per part of speech, so verbs and adjectives are not drowned by nouns")
ap.add_argument("--casual", action="store_true",
                help="only spoken-style text: a span ending at the first casual turn of phrase in the row (CASUAL)")
ap.add_argument("--forward", action="store_true",
                help="with --casual: a phrase that opens what follows (OPENER: 要は, てか) starts the span instead")
ap.add_argument("--ctx-share", type=float, default=0.0,
                help="share of training rows written with the text before them as left context")
a = ap.parse_args()
rng = random.Random(a.seed)
TAG = fugashi.Tagger()

JP = re.compile(r"^[ぁ-ゖァ-ヺー一-鿿々〆ヶ]+$")
KATA = re.compile(r"^[ァ-ヺー]+$")
ENDS = "。！？!?」』）)"
MARKS = {"、": "、", "。": "。", "！": "！", "？": "？", "!": "！", "?": "？"}
ATTACH = {"助詞", "助動詞", "接尾辞"}
# turns of phrase that mark spoken, casual Japanese
CASUAL = re.compile(r"(?<![一-鿿])要は|(?:^|[、。！？!?\s」])(?:てか|つーか)(?!ら)|ぶっちゃけ|めっちゃ|めちゃくちゃ|マジで|まじで|やば[いかっ]|じゃん|っしょ|じゃね|"
                    r"だっけ|っぽい|ちゃう|ちゃった|といて|とくわ|ねー|なー|そっか|"
                    r"[わかさまらなたが]ん[。、！？!?]|だろ[。？！]|だよな|よな[。！？]|かな[。？]|ぜ[。！]|わ[。！]|"
                    r"いいや|しよっか|やっぱ|とりあえず|みたいな")
OPENER = re.compile(r"要は|てか|つーか|ぶっちゃけ|やっぱ|とりあえず|まじで|マジで|めっちゃ|めちゃくちゃ")
POS = {"動詞": "verb", "名詞": "noun", "代名詞": "pron", "形容詞": "adj", "形状詞": "adj", "副詞": "adv",
       "感動詞": "interj", "連体詞": "adnom", "接続詞": "conj"}


def bunsetsu(tokens):
    """[start char, end char, reading, surface] per bunsetsu: a word with the particles, auxiliaries
    and suffixes after it. The reading is None where a token has none usable; a symbol, a digit or a
    letter stands alone with a None reading, so no span runs through it. The fifth field is the part
of speech of the first word."""
    out, pos, prev = [], 0, None
    for t in tokens:
        s = t.surface
        f = t.feature
        start = pos + len(t.white_space or "")
        pos = start + len(s)
        kana = f.kana if f.kana and f.kana != "*" and KATA.match(f.kana) else None
        if f.pos1 in ("補助記号", "記号", "空白") or not JP.match(s):
            out.append([start, pos, None, s, None])
            prev = None
            continue
        if out and prev is not None and (f.pos1 in ATTACH or prev == "接頭辞"):
            b = out[-1]
            b[1] = pos
            b[2] = b[2] + kana if (kana and b[2] is not None) else None
            b[3] += s
        else:
            out.append([start, pos, kana, s, f.pos1])
        prev = f.pos1
    return out


def span(bs, i, k):
    """k bunsetsu from index i, plus the mark after them half the time; None if not all Japanese."""
    take = bs[i:i + k]
    if len(take) < k or any(b[2] is None for b in take):
        return None
    if take[0][4] in ATTACH:      # の, を, 月 left over after a digit or a letter: never typed alone
        return None
    if "".join(b[3] for b in take).count("ー") != "".join(b[2] for b in take).count("ー"):
        return None               # UniDic reads ねー as ネエ: not what is typed
    reading = "".join(b[2] for b in take)
    surface = "".join(b[3] for b in take)
    if take[-1][1] - take[0][0] != len(surface):      # a blank inside
        return None
    nxt = bs[i + k] if i + k < len(bs) else None
    if nxt and nxt[2] is None and nxt[3] in MARKS and nxt[0] == take[-1][1] and rng.random() < 0.5:
        reading += MARKS[nxt[3]]
        surface += MARKS[nxt[3]]
    if not (1 <= len(reading) <= 14):
        return None
    return reading, surface


def k_bunsetsu():
    r = rng.random()
    return 1 if r < 0.45 else 2 if r < 0.8 else 3


ROMA = {}
for row in """ア a イ i ウ u エ e オ o カ ka キ ki ク ku ケ ke コ ko サ sa シ shi ス su セ se ソ so
タ ta チ chi ツ tsu テ te ト to ナ na ニ ni ヌ nu ネ ne ノ no ハ ha ヒ hi フ fu ヘ he ホ ho
マ ma ミ mi ム mu メ me モ mo ヤ ya ユ yu ヨ yo ラ ra リ ri ル ru レ re ロ ro ワ wa ヲ wo ン nn
ガ ga ギ gi グ gu ゲ ge ゴ go ザ za ジ ji ズ zu ゼ ze ゾ zo ダ da ヂ di ヅ du デ de ド do
バ ba ビ bi ブ bu ベ be ボ bo パ pa ピ pi プ pu ペ pe ポ po ヴ vu
キャ kya キュ kyu キョ kyo シャ sha シュ shu ショ sho チャ cha チュ chu チョ cho ニャ nya ニュ nyu ニョ nyo
ヒャ hya ヒュ hyu ヒョ hyo ミャ mya ミュ myu ミョ myo リャ rya リュ ryu リョ ryo ギャ gya ギュ gyu ギョ gyo
ジャ ja ジュ ju ジョ jo ビャ bya ビュ byu ビョ byo ピャ pya ピュ pyu ピョ pyo ヂャ dya ヂュ dyu ヂョ dyo
シェ she チェ che ジェ je ティ thi ディ dhi デュ dhu テュ thu ファ fa フィ fi フェ fe フォ fo フュ fyu
ウィ wi ウェ we ウォ who ヴァ va ヴィ vi ヴェ ve ヴォ vo トゥ twu ドゥ dwu イェ ye
ァ xa ィ xi ゥ xu ェ xe ォ xo ャ xya ュ xyu ョ xyo ヮ xwa ヵ xka ヶ xke ー -""".split("\n"):
    p = row.split()
    for kk, rr in zip(p[::2], p[1::2]):
        ROMA[kk] = rr
MARK_KEYS = {"、": ",", "。": ".", "！": "!", "？": "?"}


def keys(reading):
    out, i = [], 0
    while i < len(reading):
        if reading[i] == "ッ":
            nxt = keys_one(reading, i + 1)
            if not nxt or not nxt[0][0].isalpha() or nxt[0][0] in "aiueon":
                out.append("xtu")
            else:
                out.append(nxt[0][0])
            i += 1
            continue
        got = keys_one(reading, i)
        if not got:
            return None
        out.append(got[0])
        i += got[1]
    return "".join(out)


def keys_one(reading, i):
    if i >= len(reading):
        return None
    if reading[i] in MARK_KEYS:
        return MARK_KEYS[reading[i]], 1
    if reading[i:i + 2] in ROMA:
        return ROMA[reading[i:i + 2]], 2
    if reading[i] in ROMA:
        return ROMA[reading[i]], 1
    return None


def to_hira(s):
    return "".join(chr(ord(c) - 0x60) if "ァ" <= c <= "ヶ" else c for c in s)


seen = Counter()
rows = []
n_src = 0
with open(a.inp, encoding="utf-8") as f:
    for n, line in enumerate(f):
        if n < a.skip:
            continue
        if n >= a.skip + a.rows or len(rows) >= (a.n_items * 4 if a.items else a.max_rows * 2):
            break
        try:
            j = json.loads(line)
        except Exception:
            continue
        text = j.get("output") or ""
        if not text or len(text) > 200:
            continue
        n_src += 1
        if a.casual and not CASUAL.search(text):
            continue
        bs = bunsetsu(TAG(text))
        if not bs:
            continue
        lctx = (j.get("left_context") or "").rstrip()
        heads = set()
        if not lctx or lctx[-1] in ENDS:
            heads.add(0)
        for i in range(1, len(bs)):
            if bs[i - 1][2] is None and bs[i - 1][3] in "。！？!?":
                heads.add(i)
        cands = []
        if a.casual:
            # spans holding a casual turn of phrase: ending in it (使わん, じゃん), or, for one that
            # opens what follows (要は, てか, やっぱ), starting there and running on (要は使わん)
            m = CASUAL.search(text)
            if not m:
                continue
            k = k_bunsetsu()
            opener = OPENER.search(m.group())
            if opener and a.forward:
                at = m.start() + opener.start()
                start = next((i for i, b in enumerate(bs) if b[0] <= at < b[1]), None)
                if start is None:
                    continue
                cands.append(("casual", start, min(max(k, 2), len(bs) - start)))
            else:
                end = next((i for i, b in enumerate(bs) if b[0] <= m.end() - 1 < b[1]), None)
                if end is None:
                    continue
                cands.append(("casual", max(0, end - k + 1), min(k, end + 1)))
        else:
            for i in sorted(heads):
                if i < len(bs):
                    cands.append(("head", i, k_bunsetsu()))
            inner = [i for i in range(len(bs)) if i not in heads and bs[i][2] is not None]
            if inner and rng.random() < a.inner:
                cands.append(("inner", rng.choice(inner), k_bunsetsu()))
        for kind, i, k in cands:
            got = span(bs, i, k)
            if not got:
                continue
            if seen[got] >= a.cap:
                continue
            seen[got] += 1
            before = ((j.get("left_context") or "") + text[:bs[i][0]])[-25:]
            rows.append((kind, got, before, POS.get(bs[i][4], "other")))

rng.shuffle(rows)
if a.items:
    out = open(a.items, "w", encoding="utf-8", newline="\n")
    n = spans = 0
    per_pos = Counter()
    for kind, (reading, surface), before, pos in rows:
        k = keys(reading)
        if not k or spans >= a.n_items or (a.pos_cap and per_pos[pos] >= a.pos_cap):
            continue
        spans += 1
        per_pos[pos] += 1
        variants = [("none", "")] + ([("ctx", before)] if before.strip() and not a.legacy_items else [])
        for label, ctx in variants:
            n += 1
            src = f"short_{kind}" if a.legacy_items else f"{label}_{kind}_{pos}"
            out.write(json.dumps({"id": n, "src": src, "ctx": ctx, "reading": to_hira(reading),
                                  "keys": k, "expected": surface}, ensure_ascii=False) + "\n")
    print(f"{n} items ({spans} spans) from {n_src} source rows", file=sys.stderr)
else:
    rows = rows[:a.max_rows]
    with open(a.out, "w", encoding="utf-8", newline="\n") as out:
        for kind, (reading, surface), before, _ in rows:
            lctx = before if before.strip() and rng.random() < a.ctx_share else None
            out.write(json.dumps({"input": reading, "output": surface, "left_context": lctx}, ensure_ascii=False) + "\n")
    kinds = Counter(r[0] for r in rows)
    print(f"{len(rows)} rows ({dict(kinds)}) from {n_src} source rows; distinct pairs {len(seen)}", file=sys.stderr)
