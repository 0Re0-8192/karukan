"""Make a zenz-v3.x GGUF loadable by karukan: a tokenizer.json beside it (karukan tokenizes with
the `tokenizers` crate; zenz ships vocab.json + merges.txt, or only the GGUF), and the GGUF's
end-of-text id set to </s> (its metadata names <s>, id 2, which never ends a conversion, so
generation ran on to the token cap), and its pre-tokenizer named one llama.cpp knows.

  python -I zenz_for_karukan.py TOKENIZER_SRC_DIR IN.gguf OUT_DIR
TOKENIZER_SRC_DIR holds vocab.json + merges.txt (zenz-v3.1-small's serve v3.2, the same 6000).
"""
import os
import sys

import gguf
import numpy as np
from gguf import GGUFReader, GGUFValueType, GGUFWriter
from transformers import AutoTokenizer

src, gin, out = sys.argv[1:4]
os.makedirs(out, exist_ok=True)

slow = AutoTokenizer.from_pretrained(src, use_fast=False)
fast = AutoTokenizer.from_pretrained(src, use_fast=True)
probe = ["前の文キョウハイイテンキ今日はいい天気", "東京 で ABC-1 ①", "𠮟る🍣ﾊﾝｶｸ"]
for t in probe:
    a, b = slow.encode(t, add_special_tokens=False), fast.encode(t, add_special_tokens=False)
    assert a == b, (t, slow.convert_ids_to_tokens(a), fast.convert_ids_to_tokens(b))
fast.backend_tokenizer.save(os.path.join(out, "tokenizer.json"))
EOS = slow.convert_tokens_to_ids("</s>")
print("tokenizer.json written; </s> =", EOS)

r = GGUFReader(gin)
arch = bytes(r.fields["general.architecture"].parts[-1]).decode()
w = GGUFWriter(os.path.join(out, os.path.basename(gin)), arch)
for name, f in r.fields.items():
    if name.startswith("GGUF.") or name == "general.architecture":
        continue
    if name == "tokenizer.ggml.eos_token_id":
        w.add_key_value(name, EOS, GGUFValueType.UINT32)
        continue
    if name == "tokenizer.ggml.pre":
        # llama.cpp refuses a pre-tokenizer it does not know (gpt2-small-japanese-char); karukan
        # never uses llama.cpp's tokenizer, so any known one does
        w.add_key_value(name, "default", GGUFValueType.STRING)
        continue
    t = f.types
    if t[0] == GGUFValueType.ARRAY:
        w.add_key_value(name, f.contents(), t[0], sub_type=t[-1])
    else:
        w.add_key_value(name, f.contents(), t[0])
for t in r.tensors:
    w.add_tensor(t.name, np.asarray(t.data), raw_dtype=t.tensor_type)
w.write_header_to_file()
w.write_kv_data_to_file()
w.write_tensors_to_file()
w.close()
print("gguf written with eos", EOS)
