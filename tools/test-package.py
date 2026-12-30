#!/usr/bin/env python3
"""tools/test-package.py <archive.tar.gz>: tries a package as someone who has just got it.
tools/test-package.py --elf <zex> <arm64 | x64>: only looks at a `zex` for Linux, as tools/package.sh does.

Everything runs in a new folder (its name has a space and letters with marks), with an empty HOME, a cleared
environment and only the system's PATH. It checks the archive, every block of GETTING-STARTED.md and of GETTING-STARTED.vi.md, `zex new`,
`run`, `test` and `build --release`, every example, and a machine with no C compiler. It downloads nothing.
Of a package for another system it looks at the archive and, when that is Linux, at `zex`, and runs nothing.
Exit code 1 when a check fails, when nothing was run or when fewer checks ran than there must be.

Blocks of GETTING-STARTED.md: ```zex <file>``` is written to that file; ```bash [exit=N | os=macos | os=linux]```
runs, all in one shell session; ```text``` is all that the command before it must print. Any other block is an error.
"""
import fnmatch
import hashlib
import os
import re
import shutil
import socket
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading

PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
HOST = "macos" if sys.platform == "darwin" else sys.platform
CPU = {"aarch64": "arm64", "x86_64": "x64"}.get(os.uname().machine, os.uname().machine)
# How many checks a whole run has at least; on Linux, without the development package of SQLite. A translation of the
# guide adds its own: each block that runs here, each file and output it shows, and 3 about the guide as a whole.
LEAST = {"macos": 161, "linux": 164}
TRANSLATION = {"macos": 33, "linux": 32}
# The guide, and its translation where the source tree has it.
GUIDES = [n for n in ("GETTING-STARTED.md", "GETTING-STARTED.vi.md")
          if n == "GETTING-STARTED.md" or os.path.exists(os.path.join(os.path.dirname(os.path.abspath(__file__)), "../docs", n))]

# The newest glibc that a `zex` for Linux may need: the one in RHEL 9. Ubuntu 22.04 and Debian 12 have newer ones. Both
# language versions of GETTING-STARTED.md name it.
GLIBC_MAX = "2.34"
# The processor number in an ELF file, and the path of the glibc loader.
ELF = {"arm64": (183, "/lib/ld-linux-aarch64.so.1"), "x64": (62, "/lib64/ld-linux-x86-64.so.2")}
# Parts of glibc (some of them empty since 2.34), and the gcc library that unwinds the stack.
LIBRARIES = {"libc.so.6", "libm.so.6", "libpthread.so.0", "libdl.so.2", "librt.so.1", "libgcc_s.so.1"}
done, failed = 0, []


def check(what, ok, detail=""):
    global done
    done += 1
    print(("ok    " if ok else "RED   ") + what, flush=True)
    if not ok:
        failed.append(what)
        print("      " + str(detail).strip().replace("\n", "\n      ")[:3000], flush=True)
    return ok


def run(args, cwd, env, stdin=""):
    """The exit code and what was printed, both streams together."""
    p = subprocess.run(args, cwd=cwd, env=env, input=stdin.encode(), timeout=600,
                       stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    return p.returncode, p.stdout.decode("utf-8", "replace")


# Crates of the Rust project itself. Its notices list them under "In-tree files".
RUST = {"__rustc", "alloc", "compiler_builtins", "core", "panic_abort", "panic_unwind", "std", "std_detect", "unwind"}

# The other crates inside the Rust library. A program can contain code of each even if no name of it is left, so each
# needs its notice. tools/package.sh compares the installed Rust with the notices and so finds new crates.
INSIDE = {"addr2line", "adler2", "cfg_if", "gimli", "hashbrown", "libc", "memchr", "miniz_oxide", "object",
          "rustc_demangle"}


def crates(zex):
    """The crates that `zex` holds code of: from the names of functions, and with a version from the paths of sources."""
    names = set()
    for symbol in re.findall(rb"_R[0-9A-Za-z_]{8,}", zex):
        for m in re.finditer(rb"C(?:s[0-9A-Za-z]*_)?([1-9][0-9]?)_?(?=[a-z_])", symbol):
            name = symbol[m.end():m.end() + int(m.group(1))]
            if len(name) == int(m.group(1)) and re.fullmatch(rb"[a-z_][a-z0-9_]*", name):
                names.add(name.decode())
    paths = set(re.findall(rb"/([a-z][a-z0-9_-]*)-([0-9]+\.[0-9]+\.[0-9]+)[^/\0]*/src/", zex))
    return names, {(n.decode().replace("-", "_"), v.decode()) for n, v in paths}


def notices(zex, third, rust):
    """Whether the notices name every crate in `zex` that is not of this project or of the Rust project."""
    names, versions = crates(zex)
    foreign = {n for n in names if n not in RUST and not re.match("zex(_|$)", n)} | {n for n, _ in versions}
    check("zex says which crates it holds", "std" in names and "zex_check" in names and foreign, sorted(names))
    foreign |= INSIDE
    named = {(n.replace("-", "_"), v) for n, v in re.findall(r"<h3>[^<]* ([A-Za-z0-9_-]+?)-([0-9]+\.[^<\s]*)", rust)}
    # The Debian file names folders such as `vendor/libc-*/*`, where the version is a pattern.
    named |= {(n.replace("-", "_"), v)
              for n, v in re.findall(r"^(?:Files:)?[ \t]+vendor/([A-Za-z0-9_-]+?)-([0-9*][^/\s]*)/", rust, re.M)}
    # In THIRD-PARTY.md: a row `| `crate` | version |`, and the notice under `### crate`.
    rows = dict(re.findall(r"^\| `([a-z0-9_-]+)` \| ([^|]+?) \|", third, re.M))
    ours = {n.replace("-", "_"): rows.get(n) for n in re.findall(r"^### ([a-z0-9_-]+)\n\n```text\n(?=\S)", third, re.M)}
    missing = sorted(foreign - {n for n, _ in named} - {n for n, v in ours.items() if v})
    check(f"the notices name every crate that can be in zex: {', '.join(sorted(foreign))}", not missing, f"missing: {missing}")
    other = sorted((n, v) for n, v in versions
                   if ours.get(n) != v and not any(n == m and fnmatch.fnmatchcase(v, w) for m, w in named))
    check("the notices name the versions of the crates that zex tells", not other, other)


def elf(data):
    """What the loader of Linux reads in a program. An error of Python when it is none."""
    def at(form, where):
        return struct.unpack_from("<" + form, data, where)

    def text(where):
        return data[where:data.index(b"\0", where)].decode()

    if data[:6] != b"\x7fELF\2\1":
        raise ValueError("no ELF file of 64 bits, little-endian")
    found = {"machine": at("H", 18)[0], "loader": None, "needed": [], "paths": [], "versions": set(), "sections": []}
    phoff, shoff = at("QQ", 32)
    phsize, phnum, shsize, shnum, shnames = at("5H", 54)
    loads, dynamic = [], []
    for i in range(phnum):
        kind, _, offset, address, _, size = at("IIQQQQ", phoff + i * phsize)
        if kind == 1:
            loads.append((address, size, offset))
        elif kind == 2:
            dynamic = [at("QQ", offset + k) for k in range(0, size, 16)]
        elif kind == 3:
            found["loader"] = text(offset)

    def place(address):
        for start, size, offset in loads:
            if start <= address < start + size:
                return address - start + offset
        raise ValueError(f"nothing is loaded at {address:#x}")

    if (0, 0) in dynamic:
        dynamic = dynamic[:dynamic.index((0, 0))]
    tags = dict(dynamic)
    need = None
    if dynamic:
        names = place(tags.get(5, 0))
        found["needed"] = [text(names + v) for t, v in dynamic if t == 1]
        found["paths"] = [text(names + v) for t, v in dynamic if t in (15, 29)]  # RPATH, RUNPATH
        need = place(tags[0x6FFFFFFE]) if 0x6FFFFFFE in tags else None  # VERNEED
    while need is not None:
        _, count, _, first, after = at("HHIII", need)
        entry = need + first
        for _ in range(count):
            _, _, _, name, step = at("IHHII", entry)
            found["versions"].add(text(names + name))
            entry += step
        need = need + after if after else None
    if shnum:
        names = at("Q", shoff + shnames * shsize + 24)[0]
        found["sections"] = [text(names + at("I", shoff + i * shsize)[0]) for i in range(shnum)]
    return found


def linux_program(data, cpu):
    """Whether `zex` starts on the systems that the guide names. It is only read, so this works on every system."""
    machine, loader = ELF[cpu]
    try:
        e = elf(data)
    except (ValueError, OverflowError, struct.error) as why:
        check("zex is a program for Linux", False, why)
        return
    check(f"zex is a program for Linux on {cpu}", e["machine"] == machine, f"it is for the processor {e['machine']}")
    check(f"zex starts with {loader}", e["loader"] == loader, e["loader"])
    needed = set(e["needed"])
    check("zex needs glibc, and no library but those of glibc and gcc",
          "libc.so.6" in needed and needed <= LIBRARIES | {os.path.basename(loader)}, e["needed"])
    check("zex names no folder to look for libraries in", not e["paths"], e["paths"])

    def number(version):
        return tuple(int(n) for n in version.split("."))

    versions = [v[len("GLIBC_"):] for v in e["versions"] if v.startswith("GLIBC_")]
    odd = [v for v in versions if not re.fullmatch(r"[0-9]+(\.[0-9]+)+", v)]  # such as GLIBC_PRIVATE
    top = "?" if odd or not versions else max(versions, key=number)
    if check(f"zex needs no newer glibc than {GLIBC_MAX}", top != "?" and number(top) <= number(GLIBC_MAX),
             f"it needs {top}, {sorted(e['versions'])}\nbuild it on a system with glibc {GLIBC_MAX} or older"):
        print(f"      it needs glibc {top}")
    # As on macOS, function names stay in the binary, but debug information does not.
    debug = [s for s in e["sections"] if s.startswith((".debug", ".zdebug"))]
    check("zex has no debug information", not debug, debug)


def archive(path, top, system, cpu):
    name = os.path.basename(path)
    with open(path, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    with open(path + ".sha256") as f:
        check("the .sha256 file names the archive and its sum", f.read().split() == [digest, name], digest)
    with tarfile.open(path) as t:
        members = t.getmembers()
    bad = [m.name for m in members
           if not (m.isfile() or m.isdir()) or m.uid or m.gid or m.uname or m.gname or m.mode & 0o022
           or ".." in m.name.split("/") or not (m.name == top or m.name.startswith(top + "/"))
           or os.path.basename(m.name).startswith("._") or "target" in m.name.split("/")]
    check("the archive: one folder, plain files that only the owner can write, no owner, nothing built", not bad, bad)
    names = {m.name for m in members}
    need = {f"{top}/{n}" for n in ("zex", *GUIDES, "examples/hello.zex", "LICENSE", "THIRD-PARTY.md")}
    # Those of the Rust that built it: the official one has a page, that of Debian and Ubuntu a text, which names the
    # text of the Apache license as a file of the system.
    rust = "licenses/rust-standard-library.html"
    if f"{top}/{rust}" not in names:
        rust = "licenses/rust-standard-library.txt"
        need.add(f"{top}/licenses/Apache-2.0.txt")
    need.add(f"{top}/{rust}")
    check("the archive has zex, the guide, examples/ and the licenses", need <= names, need - names)
    with tarfile.open(path) as t:
        def read(n):
            return t.extractfile(f"{top}/{n}").read() if f"{top}/{n}" in names else b""

        texts = [read(n).decode() for n in ("LICENSE", "THIRD-PARTY.md", rust, "licenses/Apache-2.0.txt")]
        guides = [read(n).decode() for n in GUIDES]
        zex = read("zex")
    marks = ["MIT License", "UNICODE LICENSE V3", "Copyright notices for The Rust Standard Library"]
    if rust.endswith(".txt"):
        marks[2:] = ["Upstream-Name: rust\n", "END OF TERMS AND CONDITIONS"]
        texts[2] = texts[2] if "\nLicense: MIT\n Permission is hereby granted" in texts[2] else ""
    check("the licenses say what they must", all(m in x for m, x in zip(marks, texts)), marks)
    notices(zex, texts[1], texts[2])
    check(f"the guide says that Linux needs glibc {GLIBC_MAX}", all(f"glibc {GLIBC_MAX} " in g for g in guides))
    if system == "linux":
        linux_program(zex, cpu)


def guide(text, cwd, env):
    blocks = re.findall(r"^```([^\n]*)\n(.*?)^```$", text, re.S | re.M)
    check("the guide has at least 25 blocks", len(blocks) >= 25, len(blocks))
    state = os.path.join(env["TMPDIR"], "state")
    with open(state, "w") as f:
        f.write(f"cd {sh(cwd)}\n")
    said, ran = None, 0
    for info, body in blocks:
        kind, _, arg = info.partition(" ")
        line = body.split("\n")[0]
        if kind == "zex" and arg:
            where = run(["/bin/bash", "-c", f". {sh(state)}; pwd"], cwd, env)[1].strip()
            check(f"guide: the text names the file {arg}", f"`{arg}`" in text)
            with open(os.path.join(where, arg), "w") as f:
                f.write(body)
        elif kind == "bash" and arg in ("os=macos", "os=linux") and arg != "os=" + HOST:
            continue
        elif kind == "bash" and re.fullmatch(r"(exit=\d+|os=macos|os=linux)?", arg):
            want = int(arg[5:]) if arg.startswith("exit=") else 0
            # The folder and the environment carry over from one block to the next.
            script = (f". {sh(state)}\nset -e\n{body}\n"
                      f"{{ echo cd \"$(printf %q \"$PWD\")\"; export -p; }} > {sh(state)}\n")
            code, said = run(["/bin/bash", "-c", script], cwd, env)
            check(f"guide: {line}", code == want, f"exit {code}\n{said}")
            ran += 1
        elif kind == "text" and said is not None:
            same = re.sub(r"\(\d+ms\)", "(0ms)", said) == body  # how long a test took is not fixed
            check(f"guide: … prints `{line}` …", same, f"printed:\n{said}")
            said = None
        else:
            check(f"guide: a block of no known kind: ```{info}", False, line)
    check("the guide ran at least 12 command blocks", ran >= 12, ran)


def sh(s):
    return "'" + s.replace("'", "'\\''") + "'"


def commands(zex, cwd, env):
    code, said = run([zex, "--version"], cwd, env)
    check("zex --version", code == 0 and re.fullmatch(r"zex \d+\.\d+\.\d+\S*\n", said), said)
    code, said = run([zex, "doctor"], cwd, env)
    check("zex doctor", code == 0 and said.startswith("C compiler        ok"), said)
    code, said = run([zex, "new", "demo"], cwd, env)
    check("zex new", code == 0, said)
    demo = os.path.join(cwd, "demo")
    code, first = run([zex, "run"], demo, env)
    check("zex run, of a new package", code == 0 and first, first)
    code, said = run([zex, "test"], demo, env)
    check("zex test, of a new package", code == 0 and said.endswith(" 0 failed, 0 skipped\n"), said)
    code, said = run([zex, "build", "--release"], demo, env)
    check("zex build --release", code == 0 and said == "target/release/demo\n", said)
    code, said = run([os.path.join(demo, "target/release/demo")], cwd, env)
    check("the release program prints the same", code == 0 and said == first, said)
    # The guide says this about Ubuntu, where mkdir creates such folders.
    shared = os.path.join(cwd, "shared")
    os.mkdir(shared)
    os.chmod(shared, 0o775)
    with open(os.path.join(shared, "a.zex"), "w") as f:
        f.write('fc main() {\n    print("chạy")\n}\n')
    code, said = run([zex, "run", "a.zex"], shared, env)
    check("zex run in a folder that the group can write: a note, and it runs",
          code == 0 and said.endswith("chạy\n") and "chmod g-w" in said, said)


# What an example needs: arguments, input, and the expected exit code. The others need nothing.
INPUT = "một hai một\nba hai\n"
NEEDS = {
    "wordcount.zex": ([], INPUT, 0),
    "zgrep": (["-n", "hai"], INPUT, 0),
    # The same arguments and input as in `examples` in compiler/zex_cli/tests/suite.rs.
    "calc.zex": (["2 * (3 + 4) ^ 2"], "", 0),
    "convert.zex": (["10", "km", "mi"], "", 0),
    "csvshow.zex": ([], 'a,b\n1,"x, y"\n', 0),
    "duplicates.zex": (["todo"], "", 0),
    "hexdump.zex": ([], "Zex\n", 0),
    "jsonfmt.zex": (["-c"], '{"a": [1.10]}', 0),
    "largest.zex": (["todo"], "", 0),
    "linediff.zex": (["todo/zex.toml", "zgrep/zex.toml"], "", 1),
    "logsum.zex": (["status"], '::1 - - [22/Dec/2026:19:36:01 +0700] "GET /a HTTP/1.1" 404 5\n', 0),
    "renamer": (["tasks", "jobs", "todo/src"], "", 0),
    "settings.zex": (["/dev/null", "port"], "", 0),
    "stats.zex": ([], "1 2\n3 4\n", 0),
}
# These use the buffers of std.io, which need raw memory, or read directories, which needs C.
NOT_INTERP = {"zgrep", "duplicates.zex", "hexdump.zex", "largest.zex", "renamer"}


def with_c(name, zex, path, env, expected):
    """A package with C code: `zex run` and the release program print what the file `expected` has, and `zex run
    --interp` says that it has no C."""
    with open(os.path.join(path, expected)) as f:
        want = f.read()
    code, said = run([zex, "run"], path, env)
    if name == "sqlite_demo" and sys.platform != "darwin" and "error[E1102]" in said:
        # The library is not part of zex. If it is not installed, zex must say so.
        check(f"example {name}: zex says that the library is not there",
              code == 2 and "`sqlite3` was not found" in said and "= help: " in said, said)
        print(f"      no libsqlite3 here: {name} is not run")
    else:
        # Messages about the packages that zex fetches come before the output of the program.
        check(f"example {name}: zex run", code == 0 and said.endswith(want), f"exit {code}\n{said}")
        code, exe = run([zex, "build", "--release"], path, env)
        if check(f"example {name}: zex build --release", code == 0, exe):
            code, said = run([os.path.join(path, exe.strip().split("\n")[-1])], path, env)
            check(f"example {name}: the release program prints the same", code == 0 and said == want, said)
    code, said = run([zex, "run", "--interp"], path, env)
    check(f"example {name}: --interp says why it cannot", code == 2 and "error[E0909]" in said, said)


def pkg_demo(zex, path, env):
    """As its README.md says: the repositories are made on this machine."""
    made = os.path.join(env["TMPDIR"], "demo")
    code, said = run(["/bin/sh", "repos.sh", made], path, env)
    if check("example pkg_demo: repos.sh", code == 0, said):
        env = dict(env, GIT_CONFIG_GLOBAL=os.path.join(made, "gitconfig"), ZEX_HOME=os.path.join(made, "home"))
        with_c("pkg_demo", zex, os.path.join(path, "app"), env, "expected.txt")
        code, said = run([zex, "build", "--locked", "--offline"], os.path.join(path, "app"), env)
        check("example pkg_demo: zex build --locked --offline", code == 0, said)


def echo(zex, path, env):
    """A server, which ends only when it is told to: it says where it listens, sends back what it gets, and ends with
    0 on SIGTERM."""
    for how in ([], ["--release"]):
        code, exe = run([zex, "build", *how], path, env)
        if not check(f"example echo: {' '.join(['zex build', *how])}", code == 0, exe):
            continue
        server = subprocess.Popen([os.path.join(path, exe.strip().split("\n")[-1]), "127.0.0.1:0"], cwd=path, env=env,
                                  stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
        # Nothing below waits longer than this, whatever goes wrong.
        end = threading.Timer(60, server.kill)
        end.start()
        try:
            said = server.stdout.readline().decode("utf-8", "replace")
            port = re.fullmatch(r"listening at 127\.0\.0\.1:([0-9]+)\n", said)
            if check("example echo: it says where it listens", port, said):
                sent, got = "chào\n".encode() * 2000, b""
                with socket.create_connection(("127.0.0.1", int(port.group(1))), 30) as c:
                    c.sendall(sent)
                    c.shutdown(socket.SHUT_WR)
                    while piece := c.recv(65536):
                        got += piece
                check("example echo: it sends back what it gets", got == sent, f"{len(got)} of {len(sent)} bytes")
                server.terminate()
                said = server.stdout.read().decode("utf-8", "replace")
                want = "stopping, 0 open\nserved 1 connections, 0 closed while open\n"
                check("example echo: SIGTERM ends it with 0", server.wait() == 0 and said == want,
                      f"exit {server.returncode}\n{said}")
        except OSError as why:
            check("example echo: a connection", False, why)
        finally:
            server.kill()
            server.wait()
            end.cancel()


# Examples that need their own test: packages with C code, which the interpreter refuses, and a server.
OWN_WAY = {
    "echo": echo,
    "pkg_demo": pkg_demo,
    "sqlite_demo": lambda zex, path, env: with_c("sqlite_demo", zex, path, env, "expected.out"),
}


def examples(zex, folder, env):
    names = sorted(os.listdir(folder))
    check("there are at least 20 examples", len(names) >= 20, names)
    left = sorted(set(NEEDS) - set(names))
    check("every example that needs something is there", not left, left)
    for name in names:
        if name in OWN_WAY:
            OWN_WAY[name](zex, os.path.join(folder, name), env)
            continue
        args, stdin, want = NEEDS.get(name, ([], "", 0))
        path = os.path.join(folder, name)
        code, native = run([zex, "run", path, "--", *args], folder, env, stdin)
        check(f"example {name}: zex run", code == want and native, f"exit {code}\n{native}")
        code, said = run([zex, "run", "--interp", path, "--", *args], folder, env, stdin)
        if name in NOT_INTERP:
            clear = said.startswith("panic: the interpreter has no raw memory") and "without `--interp`" in said
            check(f"example {name}: --interp says why it cannot", code not in (0, want) and clear, said)
        else:
            check(f"example {name}: the same with --interp", code == want and said == native, said)
        code, exe = run([zex, "build", "--release", path], folder, env)
        if check(f"example {name}: zex build --release", code == 0, exe):
            code, said = run([os.path.join(folder, exe.strip()), *args], folder, env, stdin)
            check(f"example {name}: the release program prints the same", code == want and said == native, said)
        if os.path.isdir(path):
            code, said = run([zex, "test"], path, env)
            ok = re.search(r"^[1-9]\d* passed, 0 failed, 0 skipped$", said, re.M)
            check(f"example {name}: zex test", code == 0 and ok, said)


def no_compiler(zex, cwd, env):
    empty = os.path.join(cwd, "no programs")
    os.mkdir(empty)
    env = dict(env, PATH=empty)
    source = os.path.join(cwd, "a.zex")
    with open(source, "w") as f:
        f.write('fc main() {\n    print("chạy")\n}\n\ntest "một" {\n    assert_eq(1, 1)\n}\n')
    for args in (["run", source], ["build", source], ["test", source]):
        code, said = run([zex, *args], cwd, env)
        clear = said.startswith("error: no C compiler found") and "= help: " in said and "--interp" in said
        check(f"no C compiler: zex {args[0]} says so and what to do", code == 2 and clear, f"exit {code}\n{said}")
    code, said = run([zex, "doctor"], cwd, env)
    check("no C compiler: zex doctor ends with 1", code == 1 and said.startswith("C compiler        missing"), said)
    code, said = run([zex, "check", source], cwd, env)
    check("no C compiler: zex check works", code == 0, said)
    code, said = run([zex, "run", "--interp", source], cwd, env)
    check("no C compiler: zex run --interp works", code == 0 and said == "chạy\n", said)
    code, said = run([zex, "test", "--interp", source], cwd, env)
    check("no C compiler: zex test --interp works", code == 0 and "\n1 passed, 0 failed, 0 skipped\n" in said, said)


def end():
    print(f"test-package: {done} checks, {len(failed)} failed")
    for f in failed:
        print(f"  RED {f}")
    sys.exit(1 if failed else 0)


def main():
    if len(sys.argv) == 4 and sys.argv[1] == "--elf" and sys.argv[3] in ELF:
        with open(sys.argv[2], "rb") as f:
            linux_program(f.read(), sys.argv[3])
        end()
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    path = os.path.abspath(sys.argv[1])
    named = re.fullmatch(r"(zex-\S+-(macos|linux)-(arm64|x64))\.tar\.gz", os.path.basename(path))
    if not named:
        sys.exit("test-package: a package is named zex-<version>-<macos | linux>-<arm64 | x64>.tar.gz")
    top, system, cpu = named.groups()
    os.umask(0o022)  # with 002, as on Ubuntu, zex also prints a note: `commands` tries that
    if (system, cpu) != (HOST, CPU):
        archive(path, top, system, cpu)
        failed.append(f"nothing was run: the package is for {system}-{cpu}, this machine is {HOST}-{CPU}")
        end()
    work = os.path.realpath(tempfile.mkdtemp(prefix="thử gói "))
    try:
        env = {"PATH": PATH, "LANG": "en_US.UTF-8" if HOST == "macos" else "C.UTF-8"}
        for k, d in (("HOME", "nhà"), ("TMPDIR", "tmp")):
            env[k] = os.path.join(work, d)
            os.mkdir(env[k])
        archive(path, top, system, cpu)
        # The guide unpacks the archive itself; each language has a folder of its own.
        for name, folder in zip(GUIDES, ("tải về", "tải về 2")):
            first = os.path.join(work, folder)
            os.mkdir(first)
            for p in (path, path + ".sha256"):
                shutil.copy(p, first)
            if sys.platform == "darwin":
                # Mark it as downloaded, as a browser does. `tar` passes the mark on to the unpacked files.
                subprocess.run(["/usr/bin/xattr", "-w", "com.apple.quarantine", "0081;00000000;Safari;",
                                os.path.join(first, os.path.basename(path))], check=True)
            code, text = run(["tar", "-xzOf", path, f"{top}/{name}"], work, env)
            check(f"the guide {name} can be read from the archive", code == 0)
            guide(text, first, env)
        # Unpack a second copy for the other checks.
        second = os.path.join(work, "hai")
        os.mkdir(second)
        code, said = run(["tar", "-xzf", path], second, env)
        check("the archive unpacks", code == 0 and not said, said)
        zex = os.path.join(second, top, "zex")
        commands(zex, second, env)
        examples(zex, os.path.join(second, top, "examples"), env)
        no_compiler(zex, second, env)
        left = os.listdir(env["HOME"])
        # What zex keeps between builds (ZEX_HOME). Only this user may be able to write there.
        kept = os.path.join(env["HOME"], ".zex")
        check("zex wrote only .zex in HOME, which nobody else can write",
              left in ([], [".zex"]) and not (left and os.stat(kept).st_mode & 0o022), left)
    finally:
        shutil.rmtree(work, ignore_errors=True)
    if done < LEAST[HOST] + TRANSLATION[HOST] * (len(GUIDES) - 1):
        failed.append(f"only {done} checks ran")
    end()


main()
