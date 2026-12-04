#!/usr/bin/env python3
"""Third-party notices for karukan's binaries: every crate they link, the license
texts those crates ship, and the native code vendored inside them (llama.cpp, ...).

    python scripts/third_party_notices.py --target x86_64-pc-windows-msvc \\
        -p karukan-tsf-loader -p karukan-tsf -p karukan-im -p karukan-setup \\
        --title "karukan for Windows" -o THIRD_PARTY_NOTICES.txt [--toolchain 1.96.0]

The crates are what `cargo tree -e normal,no-proc-macro` lists for the packages on
the target: build scripts and proc macros run at build time and are not in the
binary. Each crate's license files (LICENSE*, COPYING*, NOTICE*, ...) are read from
the package as cargo unpacked it, offline. Identical texts are printed once with the
crates that ship them; the Apache License 2.0, the same text for everyone, is printed
once with each crate's own copyright lines, and NOTICE files are printed as they are.
A crate that ships no license file is listed under the standard text of the license
its manifest names (Apache-2.0 where it offers it, else MIT); any other license
without a file stops the script, and so does a vendored file of NATIVE that a version
bump moved. The file opens with karukan's own license and THIRD_PARTY_LICENSES (the
data built in), and gives the crates.io address of every crate's source.
"""

import argparse
import json
import re
import subprocess
import sys
from collections import defaultdict
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

LICENSE_NAME = re.compile(r"^(LICEN[CS]E|COPYING|NOTICE|COPYRIGHT|UNLICENSE)", re.I)

# Native code a crate compiles in beyond what its own license files cover:
# (what, path in the package, kind, needle). kind: "file" the whole file, "comment"
# the comment block holding `needle`, "mit" the MIT License under the copyright
# line `needle` names (the file states MIT by SPDX id or in one line), "text" the
# fixed sentence `needle[1]` once `needle[0]` is found in the file.
NATIVE = {
    "llama-cpp-sys-2": [
        ("llama.cpp and ggml", "llama.cpp/LICENSE", "file", None),
        ("llamafile sgemm (ggml/src/ggml-cpu/llamafile)",
         "llama.cpp/ggml/src/ggml-cpu/llamafile/sgemm.cpp", "comment", "Mozilla Foundation"),
        ("YaRN rope scaling (ggml/src/ggml-cpu/ops.cpp)",
         "llama.cpp/ggml/src/ggml-cpu/ops.cpp", "mit",
         "Copyright (c) 2023 Jeffrey Quesnelle and Bowen Peng"),
        ("nlohmann/json (vendor/nlohmann)", "llama.cpp/vendor/nlohmann/json.hpp", "mit",
         "Copyright (c) 2013 - 2025 Niels Lohmann"),
        ("cpp-httplib (vendor/cpp-httplib)", "llama.cpp/vendor/cpp-httplib/LICENSE", "file", None),
        ("subprocess.h (vendor/sheredom)", "llama.cpp/vendor/sheredom/subprocess.h",
         "comment", "public domain"),
        ("base64.hpp (common)", "llama.cpp/common/base64.hpp", "comment", "public domain"),
        ("SHA-1 (vendor/hash/sha1)", "llama.cpp/vendor/hash/sha1/sha1.c", "text",
         ("100% Public Domain", "SHA-1 in C, by Steve Reid. 100% Public Domain.")),
        ("SHA-256 (vendor/hash/sha256)", "llama.cpp/vendor/hash/sha256/LICENSE", "file", None),
        ("xxHash (vendor/hash/xxhash)", "llama.cpp/vendor/hash/xxhash/LICENSE", "file", None),
        ("rotate-bits (vendor/hash/rotate-bits)",
         "llama.cpp/vendor/hash/rotate-bits/LICENSE.md", "file", None),
    ],
    "onig_sys": [("Oniguruma", "oniguruma/COPYING", "file", None)],
    "esaxx-rs": [
        ("esaxx (src/esa.hxx)", "src/esa.hxx", "comment", "Daisuke Okanohara"),
        ("sais (src/sais.hxx)", "src/sais.hxx", "comment", "Yuta Mori"),
    ],
}

RULE = "=" * 79
SUB = "-" * 79


def read(path: Path) -> str:
    text = path.read_text(encoding="utf-8", errors="replace").replace("\r\n", "\n")
    return "\n".join(line.rstrip() for line in text.split("\n")).strip("\n")


def cargo(toolchain, *args):
    cmd = ["cargo"] + ([f"+{toolchain}"] if toolchain else []) + list(args)
    cmd += ["--manifest-path", str(ROOT / "Cargo.toml"), "--offline", "--locked"]
    r = subprocess.run(cmd, capture_output=True, text=True, encoding="utf-8")
    if r.returncode != 0:
        sys.exit(f"{' '.join(cmd)} failed:\n{r.stderr}")
    return r.stdout


def comment_blocks(text):
    """The comment blocks of a C/C++ file, comment markers stripped."""
    blocks, slash, star = [], None, None
    for line in text.split("\n"):
        s = line.strip()
        if star is not None:
            end = "*/" in s
            star.append(re.sub(r"^\*+ ?", "", s.split("*/")[0] if end else s))
            if end:
                blocks.append(star)
                star = None
            continue
        if s.startswith("//"):
            slash = (slash or []) + [re.sub(r"^//+ ?", "", s)]
            continue
        if slash is not None:
            blocks.append(slash)
            slash = None
        if s.startswith("/*"):
            body = s[2:]
            if "*/" in body:
                blocks.append([body.split("*/")[0]])
            else:
                star = [re.sub(r"^\*+ ?", "", body)]
    blocks += [b for b in (slash, star) if b is not None]
    return ["\n".join(b).strip("\n") for b in blocks]


def native_text(pkg_dir: Path, path, kind, needle, mit_body):
    f = pkg_dir / path
    if not f.is_file():
        sys.exit(f"{f} is gone: update NATIVE in {Path(__file__).name}")
    text = read(f)
    if kind == "file":
        return text
    if kind == "comment":
        for block in comment_blocks(text):
            if needle.lower() in block.lower():
                return block
        sys.exit(f"{f}: no comment block with {needle!r}: update NATIVE")
    if kind == "mit":
        holder = re.sub(r"^Copyright \(c\) [0-9 -]+", "", needle)
        if holder not in text:
            sys.exit(f"{f}: {holder!r} not found: update NATIVE")
        return f"MIT License\n\n{needle}\n\n{mit_body}"
    if kind == "text":
        if needle[0] not in text:
            sys.exit(f"{f}: {needle[0]!r} not found: update NATIVE")
        return needle[1]
    raise ValueError(kind)


def is_plain_apache(text):
    head = text.lstrip()
    return (
        head.startswith("Apache License")
        and "TERMS AND CONDITIONS FOR USE, REPRODUCTION, AND DISTRIBUTION" in text
        and not any(
            m in text
            for m in ("Permission is hereby granted", "Redistribution and use",
                      "Permission to use, copy, modify", "LLVM Exception")
        )
    )


def norm(text):
    return re.sub(r"\s+", " ", text).strip()


def mit_preamble(text, mit_key):
    """The lines before the permission notice of an MIT text whose notice is the
    standard one (its copyright lines), or None for any other text."""
    i = text.find("Permission is hereby granted")
    if i < 0 or norm(text[i:]) != mit_key:
        return None
    lines = [line.strip() for line in text[:i].split("\n") if line.strip()]
    lines = [s for s in lines if not re.fullmatch(r"(The )?MIT License( \(MIT\))?:?", s, re.I)]
    # anything but copyright lines before the notice (another license, a note) is
    # printed with the text as it is
    if not all(re.search(r"copyright|\(c\)|©", s, re.I) for s in lines):
        return None
    return lines


def own_copyright_lines(text):
    """Copyright lines of an Apache text other than the appendix template."""
    return [
        line.strip()
        for line in text.split("\n")
        if re.match(r"\s*Copyright\b", line)
        and not re.search(r"\[yyyy\]|\{yyyy\}|name of copyright owner", line)
    ]


def license_files(pkg_dir: Path, manifest_license_file):
    files = []
    for entry in sorted(pkg_dir.iterdir()):
        if entry.is_file() and LICENSE_NAME.match(entry.name):
            files.append(entry)
        elif entry.is_dir() and entry.name.upper() in ("LICENSES", "LICENSE"):
            files += sorted(p for p in entry.iterdir() if p.is_file())
    if manifest_license_file:
        f = (pkg_dir / manifest_license_file).resolve()
        if f.is_file() and f not in [x.resolve() for x in files]:
            files.append(f)
    return files


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--target", required=True)
    ap.add_argument("-p", "--package", action="append", required=True)
    ap.add_argument("--title", required=True)
    ap.add_argument("-o", "--output", required=True, type=Path)
    ap.add_argument("--toolchain")
    args = ap.parse_args()

    tree = cargo(args.toolchain, "tree", *sum((["-p", p] for p in args.package), []),
                 "-e", "normal,no-proc-macro", "--target", args.target, "--prefix", "none")
    meta = json.loads(cargo(args.toolchain, "metadata", "--format-version", "1",
                            "--filter-platform", args.target))
    packages = {(p["name"], p["version"]): p for p in meta["packages"]}
    crates = set()
    for line in tree.split("\n"):
        m = re.match(r"(\S+) v(\S+)", line.strip())
        if not m:
            continue
        p = packages[(m.group(1), m.group(2))]
        if p["source"] is not None:  # path packages are karukan's own
            crates.add((p["name"], p["version"]))
    crates = sorted(crates, key=lambda k: (k[0].lower(), k[1]))

    apache_std = read(ROOT / "LICENSE-APACHE")
    mit_karukan = read(ROOT / "LICENSE-MIT")
    mit_body = mit_karukan[mit_karukan.index("Permission is hereby granted"):]

    apache = {}  # crate label -> its own copyright lines, or a note
    texts = defaultdict(list)  # normalized text -> [labels]
    text_of = {}
    notices = []  # (label, file name, text)
    mit_key = norm(mit_body)
    mit = {}  # crate label -> its copyright lines, or a note
    native = []  # (crate label, what, text)
    rows = []
    for name, version in crates:
        p = packages[(name, version)]
        label = f"{name} {version}"
        lic = p.get("license") or ("see " + p["license_file"] if p.get("license_file") else "?")
        rows.append((label, lic, f"https://crates.io/crates/{name}/{version}"))
        pkg_dir = Path(p["manifest_path"]).parent
        files = license_files(pkg_dir, p.get("license_file"))
        for f in files:
            text = read(f)
            if not text:
                continue
            if f.name.upper().startswith("NOTICE"):
                notices.append((label, f.name, text))
            elif is_plain_apache(text):
                apache.setdefault(label, [])
                apache[label] += own_copyright_lines(text)
            elif (pre := mit_preamble(text, mit_key)) is not None:
                mit.setdefault(label, [])
                mit[label] += pre or ["(the license file carries no copyright line)"]
            else:
                key = norm(text)
                texts[key].append(label)
                text_of.setdefault(key, text)
        if not files:
            ids = set(re.findall(r"[A-Za-z0-9.+-]+", lic))
            if "Apache-2.0" in ids:
                apache[label] = ["(the package ships no license file; under the standard text)"]
            elif "MIT" in ids:
                authors = ", ".join(p.get("authors") or []) or f"the {name} authors"
                mit[label] = [f"Copyright (c) {authors} (the package ships no license file)"]
            else:
                sys.exit(f"{label}: no license file and license {lic!r}: add its text by hand")
        for what, path, kind, needle in NATIVE.get(name, []):
            native.append((label, what, native_text(pkg_dir, path, kind, needle, mit_body)))
    missing = set(NATIVE) - {n for n, _ in crates}
    if missing:
        print(f"note: not linked on {args.target}: {', '.join(sorted(missing))}", file=sys.stderr)

    out = []
    w = out.append
    w(f"Third-party notices: {args.title}")
    w("")
    w(f"Generated by scripts/third_party_notices.py from Cargo.lock for {args.target}:")
    w(f"  {', '.join(args.package)}")
    w("The software and data built into these programs, and the license each one is")
    w("used under, follow.")
    w("")
    w(RULE)
    w("karukan")
    w("https://github.com/togatoga/karukan")
    w(RULE)
    w("")
    w("karukan is licensed under the MIT License or the Apache License 2.0, at your")
    w("option. The MIT License follows; the Apache License 2.0 text is in the section")
    w("of that name below.")
    w("")
    w(mit_karukan)
    w("")
    w(read(ROOT / "THIRD_PARTY_LICENSES"))
    w("")
    w(RULE)
    w(f"Rust crates ({len(rows)})")
    w(RULE)
    w("")
    w("Each crate's source code is at the crates.io address beside it.")
    w("")
    width = max(len(r[0]) for r in rows)
    for label, lic, url in rows:
        w(f"{label:<{width}}  {lic}")
        w(f"{'':<{width}}  {url}")
    w("")
    w(RULE)
    w("Apache License 2.0")
    w(RULE)
    w("")
    w("Used by the crates below (with the copyright lines each one's license file")
    w("carries), and offered by karukan itself.")
    w("")
    for label in sorted(apache, key=str.lower):
        w(f"  {label}")
        for line in dict.fromkeys(apache[label]):
            w(f"      {line}")
    w("")
    w(apache_std)
    w("")
    w(RULE)
    w("MIT License")
    w(RULE)
    w("")
    w("Used by the crates below, under the copyright lines each one's license file")
    w("carries, with this permission notice (karukan's own is at the top):")
    w("")
    for label in sorted(mit, key=str.lower):
        w(f"  {label}")
        for line in dict.fromkeys(mit[label]):
            w(f"      {line}")
    w("")
    w(mit_body)
    w("")
    w(RULE)
    w("Other license texts of the crates")
    w(RULE)
    for key in sorted(texts, key=lambda k: (texts[k][0].lower(), k)):
        w("")
        w(SUB)
        w(", ".join(sorted(dict.fromkeys(texts[key]), key=str.lower)))
        w(SUB)
        w("")
        w(text_of[key])
    w("")
    if notices:
        w(RULE)
        w("NOTICE files of the crates")
        w(RULE)
        for label, fname, text in notices:
            w("")
            w(SUB)
            w(f"{label}: {fname}")
            w(SUB)
            w("")
            w(text)
        w("")
    if native:
        w(RULE)
        w("Native code compiled into the crates")
        w(RULE)
        for label, what, text in native:
            w("")
            w(SUB)
            w(f"{what}, in {label}")
            w(SUB)
            w("")
            w(text)
        w("")
    args.output.parent.mkdir(parents=True, exist_ok=True)
    args.output.write_text("\n".join(out).rstrip("\n") + "\n", encoding="utf-8", newline="\n")
    print(f"{args.output}: {len(rows)} crates, {len(texts)} distinct license texts, "
          f"{len(apache)} under Apache-2.0, {len(mit)} under MIT, {len(native)} native notices")


if __name__ == "__main__":
    main()
