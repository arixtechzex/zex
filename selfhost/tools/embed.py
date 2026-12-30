#!/usr/bin/env python3
"""Writes `src/embed.zex`: the texts that the compiler carries, as the compiler in Rust
has them with `include_str!`.

    embed.py            writes src/embed.zex
    embed.py --check    only says whether src/embed.zex is what it would write

The texts are those of `lib-0x/`: the library, the runtime and the explanations of the errors
of Zex 0.x, the language that this compiler knows. Those of the repository go on with the
compiler in Rust and use what is not here yet, tasks first of all. `lib-0x/modules.txt` has the
modules, their names and their order. Every text is read back out of the file that was
written, by the rules of the language for texts of several lines, and must be equal to its
file byte for byte; else nothing is written.
"""

import pathlib
import re
import sys

HERE = pathlib.Path(__file__).resolve().parent.parent
FROM = HERE / "lib-0x"
OUT = HERE / "src" / "embed.zex"
QUOTES = '"""'

# Name of the constant, and its file.
OTHERS = [
    ("RT_H", "runtime/zex_rt.h"),
    ("RT_C", "runtime/zex_rt.c"),
    ("OS_C", "runtime/zex_os.c"),
    ("WV_H", "runtime/zex_wv.h"),
    ("WV_MACOS_M", "runtime/zex_wv_macos.m"),
    ("ERRORS_MD", "docs/ERRORS.md"),
]


def stop(why):
    sys.exit(f"embed: {why}")


def library():
    """(name of the module, file) in the order of the list."""
    rows = [line.split() for line in (FROM / "modules.txt").read_text(encoding="utf-8").splitlines()]
    if not rows or any(len(r) != 2 for r in rows):
        stop("modules.txt: each line has a name and a file")
    there = {p.relative_to(FROM).as_posix() for p in (FROM / "lib").rglob("*.zex")}
    if {path for _, path in rows} != there:
        stop("modules.txt does not name the files of lib-0x/lib")
    return rows


def literal(path):
    """The file as a text of several lines, raw unless it has three quotes in it."""
    text = (FROM / path).read_bytes().decode("utf-8")
    if "\r" in text:
        stop(f"{path} has a carriage return, which a text of several lines may lose")
    if QUOTES not in text:
        return f"r{QUOTES}\n{text}\n{QUOTES}"
    text = text.replace("\\", "\\\\").replace("{", "\\{").replace(QUOTES, '\\"\\"\\"')
    return f"{QUOTES}\n{text}\n{QUOTES}"


def make():
    lib = library()
    out = [
        "// The texts that the compiler carries: the library, the runtime and the explanations",
        "// of the errors. Written by `tools/embed.py`: change the files, not this one.",
        "",
        "/// The modules of the standard library written in Zex, in `lib/`: the name and the text.",
        f"pub const LIB: [(str, str); {len(lib)}] = [",
    ]
    out += [f'    ("{name}", LIB_{i}),' for i, (name, _) in enumerate(lib)]
    out.append("]")
    for i, (_, path) in enumerate(lib):
        out += ["", f"// {path}", f"const LIB_{i}: str = {literal(path)}"]
    for name, path in OTHERS:
        out += ["", f"// {path}", f"pub const {name}: str = {literal(path)}"]
    made = "\n".join(out) + "\n"
    read_back(made, [(f"LIB_{i}", path) for i, (_, path) in enumerate(lib)] + OTHERS)
    return made


def read_back(made, want):
    """What the lexer makes of each text, against the file. The quotes that close a text
    are the first ones that a line begins with, blanks aside."""
    got = {}
    lines = made.split("\n")
    i = 0
    while i < len(lines):
        m = re.fullmatch(r'(?:pub )?const (\w+): str = (r?)"""', lines[i])
        i += 1
        if not m:
            continue
        body = []
        while not lines[i].lstrip().startswith(QUOTES):
            if QUOTES in lines[i]:
                stop(f"{m[1]}: three quotes in a line")
            body.append(lines[i])
            i += 1
        if lines[i] != QUOTES:
            stop(f"{m[1]}: the quotes that close it do not stand alone")
        i += 1
        text = "\n".join(body)
        got[m[1]] = text if m[2] else unescape(m[1], text)
    if list(got) != [n for n, _ in want]:
        stop("other texts were written than were asked for")
    for name, path in want:
        if got[name].encode("utf-8") != (FROM / path).read_bytes():
            stop(f"{name} is not what is in {path}")


def unescape(name, text):
    out, i = [], 0
    while i < len(text):
        c = text[i]
        if c == "{":
            stop(f"{name}: a brace that would be interpolation")
        if c == "\\":
            i += 1
            c = text[i]
            if c not in '\\{"':
                stop(f"{name}: an escape that this script does not write")
        out.append(c)
        i += 1
    return "".join(out)


def main():
    if sys.argv[1:] not in ([], ["--check"]):
        sys.exit(__doc__)
    made = make()
    if sys.argv[1:]:
        if not OUT.exists() or OUT.read_text(encoding="utf-8") != made:
            stop("src/embed.zex is old: run tools/embed.py")
        return
    OUT.write_bytes(made.encode("utf-8"))
    print(f"{OUT.relative_to(HERE.parent)}: {len(made.encode('utf-8'))} bytes, every text equal to its file")


main()
