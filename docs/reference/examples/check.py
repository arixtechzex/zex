#!/usr/bin/env python3
"""Runs the programs of the language reference and compares the text with what they do.

    python3 docs/reference/examples/check.py [--zex PATH] [--write] [--jobs N] [chapter[/name]]...

Every program lies in a directory named after its chapter. What stands beside it says what is done with it:

    name.zex, or a package name/ with a zex.toml
    name.out     `zex run` ends with 0 and prints this
    name.panic   `zex run` ends with an error and prints this on stderr (and name.out, if there is one)
    name.err     `zex check` refuses the program and says this
    name.warn    `zex check` accepts the program and says this
    name.test    `zex test` prints this, and ends with 0
    name.fails   `zex test` prints this, and ends with an error
    name.args    the arguments for `zex run`, one a line
    name.in      the input for `zex run`

In the chapters a block that begins with ```zex chapter/name.zex, or with another language and the name of a file, holds
that file and nothing else; so the text cannot differ from what was run. A block of Zex always has a name.

With --write the results are written instead of compared: look at every one of them before you keep it. The programs
run in a copy, in a temporary directory. ZEX_HOME says where `zex` keeps what it built; without it that is temporary too.
"""

import argparse
import concurrent.futures
import os
import re
import shutil
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
BOOK = os.path.dirname(HERE)
RESULTS = ("out", "panic", "err", "warn", "test", "fails")
KINDS = RESULTS + ("args", "in")
SECONDS = 120


def read(path):
    with open(path, encoding="utf-8", newline="") as f:
        return f.read()


def programs(wanted):
    found = []
    for chapter in sorted(os.listdir(HERE)):
        folder = os.path.join(HERE, chapter)
        if not os.path.isdir(folder) or chapter == "__pycache__":
            continue
        for entry in sorted(os.listdir(folder)):
            path = os.path.join(folder, entry)
            name = entry[:-4] if entry.endswith(".zex") else entry
            if not entry.endswith(".zex") and not os.path.exists(os.path.join(path, "zex.toml")):
                continue
            full = chapter + "/" + name
            if not wanted or chapter in wanted or full in wanted:
                found.append((chapter, name, entry))
    return found


def same_times(text):
    """The time that a test took is different every time."""
    return re.sub(r"\b\d+(\.\d+)?(ns|us|µs|ms|s)\b", "0ms", text)


def try_one(program, zex, work, env, write):
    chapter, name, entry = program
    kept = os.path.join(HERE, chapter, name)
    there = [k for k in RESULTS if os.path.exists(kept + "." + k)]
    problems = []
    if not there:
        return ["%s/%s: no file says what it should do" % (chapter, name)]

    def run(*what, **more):
        try:
            return subprocess.run([zex] + list(what), cwd=os.path.join(work, chapter), env=env, timeout=SECONDS,
                                  stdout=subprocess.PIPE, stderr=subprocess.PIPE, encoding="utf-8", **more)
        except subprocess.TimeoutExpired:
            problems.append("%s/%s: still running after %d s" % (chapter, name, SECONDS))
            return None

    def compare(kind, got):
        path = kept + "." + kind
        if write:
            with open(path, "w", encoding="utf-8", newline="") as f:
                f.write(got)
            return
        want = read(path)
        if same_times(want) != same_times(got) if kind in ("test", "fails") else want != got:
            problems.append("%s/%s.%s differs\n--- in the file\n%s--- now\n%s" % (chapter, name, kind, want, got))

    def ends(r, good, what):
        if (r.returncode == 0) != good:
            problems.append("%s/%s: `zex %s` ended with %d\n%s%s" % (chapter, name, what, r.returncode, r.stdout, r.stderr))
            return False
        return True

    if "out" in there or "panic" in there:
        args = read(kept + ".args").splitlines() if os.path.exists(kept + ".args") else []
        given = read(kept + ".in") if os.path.exists(kept + ".in") else ""
        r = run("run", entry, *(["--"] + args if args else []), input=given)
        if r is not None and ends(r, "panic" not in there, "run"):
            if "out" in there:
                compare("out", r.stdout)
            if "panic" in there:
                compare("panic", r.stderr)
            elif r.stderr:
                problems.append("%s/%s: `zex run` says\n%s" % (chapter, name, r.stderr))
    for kind, good in (("err", False), ("warn", True)):
        if kind in there:
            r = run("check", entry)
            if r is not None and ends(r, good, "check"):
                compare(kind, r.stdout + r.stderr)
    for kind, good in (("test", True), ("fails", False)):
        if kind in there:
            r = run("test", entry)
            if r is not None and ends(r, good, "test"):
                compare(kind, r.stdout + r.stderr)
    return problems


def anchors(path):
    """The names that GitHub gives to the headings of a file."""
    names, fenced, seen = set(), False, {}
    for line in read(path).splitlines():
        if line.startswith("```"):
            fenced = not fenced
        m = None if fenced else re.match(r"#+ +(.*?) *$", line)
        if m:
            text = re.sub(r"\[([^\]]*)\]\([^)]*\)", r"\1", m.group(1)).lower()
            slug = re.sub(r"[^\w\- ]", "", text).replace(" ", "-")
            n = seen.get(slug, 0)
            seen[slug] = n + 1
            names.add(slug if n == 0 else "%s-%d" % (slug, n))
    return names


def check_text(all_programs):
    problems, shown = [], set()
    for page in sorted(n for n in os.listdir(BOOK) if n.endswith(".md")):
        text, block, plain = read(os.path.join(BOOK, page)), None, []
        for number, line in enumerate(text.splitlines(), 1):
            if block is None:
                if not line.startswith("```"):
                    plain.append(line)
                    continue
                info = line[3:].split()
                block = (number, info[0] if info else "", info[1] if len(info) > 1 else None, [])
            elif line == "```":
                at, language, name, lines = block
                block = None
                if name is None:
                    if language == "zex":
                        problems.append("%s:%d: a block of Zex without the name of its file" % (page, at))
                    continue
                path = os.path.join(HERE, name)
                if not os.path.isfile(path):
                    problems.append("%s:%d: there is no %s" % (page, at, name))
                elif read(path).rstrip("\n") != "\n".join(lines).rstrip("\n"):
                    problems.append("%s:%d: the block is not what %s holds" % (page, at, name))
                shown.add(name)
            else:
                block[3].append(line)
        if block is not None:
            problems.append("%s:%d: a block without an end" % (page, block[0]))
        for target in re.findall(r"\]\(([^)\s]+)\)", re.sub(r"`[^`]*`", "``", "\n".join(plain))):
            if re.match(r"[a-z]+:", target):
                continue
            file, _, name = target.partition("#")
            path = os.path.normpath(os.path.join(BOOK, file)) if file else os.path.join(BOOK, page)
            if not os.path.exists(path):
                problems.append("%s: the link %s leads nowhere" % (page, target))
            elif name and name not in anchors(path):
                problems.append("%s: %s has no heading #%s" % (page, file or page, name))
    for chapter, name, entry in all_programs:
        full = chapter + "/" + entry
        if not any(s == full or s.startswith(full + "/") for s in shown):
            problems.append("%s: no chapter shows it" % full)
        for kind in RESULTS:
            path = os.path.join(HERE, chapter, name + "." + kind)
            if os.path.exists(path) and os.path.getsize(path) > 0 and "%s/%s.%s" % (chapter, name, kind) not in shown:
                problems.append("%s/%s.%s: no chapter shows it" % (chapter, name, kind))
    return problems


def main():
    p = argparse.ArgumentParser(description="Runs the programs of the language reference.")
    p.add_argument("--zex", default="zex", help="the program to use (default: the one on the PATH)")
    p.add_argument("--write", action="store_true", help="write the results down instead of comparing")
    p.add_argument("--jobs", type=int, default=2)
    p.add_argument("--text-only", action="store_true", help="run nothing, only look at the chapters")
    p.add_argument("wanted", nargs="*", metavar="chapter[/name]")
    a = p.parse_args()
    zex = shutil.which(a.zex)
    if zex is None and not a.text_only:
        sys.exit("there is no program %s" % a.zex)
    chosen, problems = programs(set(a.wanted)), []
    if a.wanted and not chosen:
        sys.exit("no program has that name")
    if not a.text_only:
        with tempfile.TemporaryDirectory(prefix="zex-reference-") as work:
            work = os.path.realpath(work)
            env = dict(os.environ)
            env.setdefault("ZEX_HOME", os.path.join(work, "home"))
            copy = os.path.join(work, "examples")
            shutil.copytree(HERE, copy)
            with concurrent.futures.ThreadPoolExecutor(max(1, a.jobs)) as pool:
                for found in pool.map(lambda c: try_one(c, os.path.abspath(zex), copy, env, a.write), chosen):
                    problems += found
    if not a.wanted:
        problems += check_text(chosen)
    for line in problems:
        print(line)
    print("%d programs, %d problems" % (len(chosen), len(problems)))
    sys.exit(1 if problems else 0)


if __name__ == "__main__":
    main()
