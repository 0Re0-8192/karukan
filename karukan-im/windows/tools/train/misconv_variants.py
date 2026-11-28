"""Right at Enter in misconv results (karukan-im/core/examples/misconv.rs), three ways strict:

  exact     the expected text (what misconv reports)
  +marks    the same once NFKC'd, punctuation and symbols ignored, Latin case folded
            (…/。。。, ／/・, ()/（）, Github/github)
  +spelling the same words: the UniDic lemma of every word agrees (時/とき, 下さい/ください,
            色々/いろいろ, おしゃれ/オシャレ), unknown words compared as written. Different
            words with one reading stay wrong (女医/ジョイ, この/古野, まだ/馬田), and so does
            a name in other kanji (正男/正雄: UniDic gives names their reading as the lemma).

  python -I misconv_variants.py LABEL=GLOB ... [--exclude-names] [--show-spelling N]   (needs fugashi + unidic-lite)

--exclude-names leaves out the items whose expected text holds a person's name (UniDic 人名).
"""
import glob
import json
import random
import re
import sys
import unicodedata

import fugashi

args = [x for x in sys.argv[1:] if "=" in x]
show = int(sys.argv[sys.argv.index("--show-spelling") + 1]) if "--show-spelling" in sys.argv else 0
no_names = "--exclude-names" in sys.argv
nfkc = lambda s: unicodedata.normalize("NFKC", s)
MARKS = re.compile(r"[\s　、。,.・「」『』()（）\[\]【】!！?？:：;；\-‐ー〜~'\"“”‘’/／…‥]")
TAG = fugashi.Tagger()
cache = {}


def marks_norm(s):
    return MARKS.sub("", nfkc(s)).lower()


def lemmas(s):
    if s not in cache:
        out = []
        for w in TAG(nfkc(s)):
            if MARKS.fullmatch(w.surface or " "):
                continue
            lem = getattr(w.feature, "lemma", None)
            # a name keeps its kanji: UniDic gives 正男 and 正雄 the one lemma マサオ
            if getattr(w.feature, "pos2", None) == "固有名詞":
                lem = None
            out.append(lem if lem else w.surface.lower())
        cache[s] = tuple(out)
    return cache[s]


def load(p):
    r = {}
    for f in glob.glob(p):
        for line in open(f, encoding="utf-8"):
            try:
                x = json.loads(line)
            except ValueError:
                continue
            r[x["id"]] = x
    return r


def has_name(s):
    """Whether the text holds a person's name (UniDic: 固有名詞, 人名): no model can know which
    kanji 尾崎寔 or 佐伯三貴 is written in, so such items only measure luck."""
    return any(getattr(w.feature, "pos2", None) == "固有名詞" and getattr(w.feature, "pos3", None) == "人名"
               for w in TAG(nfkc(s)))


runs = [(spec.split("=", 1)[0], load(spec.split("=", 1)[1])) for spec in args]
ids = set.intersection(*(set(r) for _, r in runs))
if no_names:
    before = len(ids)
    ids = {i for i in ids if not has_name(runs[0][1][i]["expected"])}
    print(f"items with a person's name left out: {before - len(ids)} of {before}")
src_of = {i: runs[0][1][i]["src"] for i in ids}
GROUPS = [("Japanese (web, wiki, word)", {"web", "wiki", "word"}),
          ("numbers (num, num_ctx)", {"num", "num_ctx"}),
          ("English (eng_*, kana2eng*, eng, web_eng)", {"eng_inline", "eng_shift", "kana2eng", "kana2eng_word", "eng_word", "eng", "web_eng"}),
          ("all", None)]
grade = {}
for label, r in runs:
    for i in ids:
        e, g = r[i]["expected"], r[i]["got"]
        if r[i]["ok"]:
            grade[label, i] = 0
        elif marks_norm(e) == marks_norm(g):
            grade[label, i] = 1
        elif lemmas(marks_norm(e)) == lemmas(marks_norm(g)):
            grade[label, i] = 2
        else:
            grade[label, i] = 3
print(f"items {len(ids)}")
for gname, srcs in GROUPS:
    sel = [i for i in ids if srcs is None or src_of[i] in srcs]
    n = len(sel)
    print(f"== {gname}  n={n}")
    print(f"  {'':12} {'exact':>7} {'+marks':>7} {'+spelling':>10}")
    for label, _ in runs:
        c = [sum(grade[label, i] <= k for i in sel) for k in (0, 1, 2)]
        print(f"  {label:12} {100*c[0]/n:6.1f}% {100*c[1]/n:6.1f}% {100*c[2]/n:9.1f}%")
if show:
    label, r = runs[-1]
    hits = [i for i in sorted(ids) if grade[label, i] == 2]
    random.Random(3).shuffle(hits)
    print(f"--- counted by +spelling for {label} (random {show} of {len(hits)})")
    for i in hits[:show]:
        print(f"  {r[i]['expected'][:34]}  |  {r[i]['got'][:34]}")
