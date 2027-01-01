#!/usr/bin/env python3
"""tools/test-package.py <archive.tar.gz>: tries a package as someone who has just got it.
tools/test-package.py --elf <program> <arm64 | x64>: only looks at a program for Linux, as tools/package.sh does.
tools/test-package.py --macho <program> arm64: the same for macOS, and at each function it takes from the system.
tools/test-package.py --pkg <installer.pkg> <archive.tar.gz>: only compares the installer of macOS with the package.

Everything runs in a new folder (its name has a space and letters with marks), with an empty HOME, a cleared
environment and only the system's PATH. It checks the archive, every block of GETTING-STARTED.md and of GETTING-STARTED.vi.md, `zex new`,
`run`, `test` and `build --release`, every example, and a machine with no C compiler. It downloads nothing.
Of a package for another system it looks at the archive and, when that is Linux, at `zex`, and runs nothing.
Exit code 1 when a check fails, when nothing was run or when fewer checks ran than there must be.

Blocks of GETTING-STARTED.md: ```zex <file>``` is written to that file; ```bash [exit=N | os=macos | os=linux]```
runs, all in one shell session; ```text``` is all that the command before it must print. Any other block is an error.
"""
import gzip
import hashlib
import json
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
import xml.etree.ElementTree

PATH = "/usr/bin:/bin:/usr/sbin:/sbin"
HOST = "macos" if sys.platform == "darwin" else sys.platform
CPU = {"aarch64": "arm64", "x86_64": "x64"}.get(os.uname().machine, os.uname().machine)
# How many checks a whole run has at least; on Linux, without the development package of SQLite. A translation of the
# guide adds its own: each block that runs here, each file and output it shows, and 3 about the guide as a whole.
LEAST = {"macos": 182, "linux": 186}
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
# The oldest macOS that the programs are for: MACOSX_DEPLOYMENT_TARGET in tools/package.sh, and the guide names it.
MACOS_MIN = "11.0"
# The processor number in a Mach-O file.
MACHO = {"arm64": 0x0100000C, "x64": 0x01000007}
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


# The programs, and their other names, under which they are what was a program of its own, see selfhost/cmd/whole.
PROGRAMS = ("zex", "zex-lsp")
LINKS = {"zex-interp": "zex", "zex-fmt": "zex", "zex-pkg": "zex", "zex-bindgen": "zex-lsp"}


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


def linux_program(zex, data, cpu):
    """Whether the program `zex` starts on the systems that the guide names. It is only read, so this works everywhere."""
    machine, loader = ELF[cpu]
    try:
        e = elf(data)
    except (ValueError, OverflowError, struct.error) as why:
        check(f"{zex} is a program for Linux", False, why)
        return
    check(f"{zex} is a program for Linux on {cpu}", e["machine"] == machine, f"it is for the processor {e['machine']}")
    check(f"{zex} starts with {loader}", e["loader"] == loader, e["loader"])
    needed = set(e["needed"])
    check(f"{zex} needs glibc, and no library but those of glibc and gcc",
          "libc.so.6" in needed and needed <= LIBRARIES | {os.path.basename(loader)}, e["needed"])
    check(f"{zex} names no folder to look for libraries in", not e["paths"], e["paths"])

    def number(version):
        return tuple(int(n) for n in version.split("."))

    versions = [v[len("GLIBC_"):] for v in e["versions"] if v.startswith("GLIBC_")]
    odd = [v for v in versions if not re.fullmatch(r"[0-9]+(\.[0-9]+)+", v)]  # such as GLIBC_PRIVATE
    top = "?" if odd or not versions else max(versions, key=number)
    if check(f"{zex} needs no newer glibc than {GLIBC_MAX}", top != "?" and number(top) <= number(GLIBC_MAX),
             f"it needs {top}, {sorted(e['versions'])}\nbuild it on a system with glibc {GLIBC_MAX} or older"):
        print(f"      it needs glibc {top}")
    # As on macOS, function names stay in the binary, but debug information does not.
    debug = [s for s in e["sections"] if s.startswith((".debug", ".zdebug"))]
    check(f"{zex} has no debug information", not debug, debug)


def macho(data):
    """What the loader of macOS reads in a program. An error of Python when it is none."""
    magic, processor, _, _, count = struct.unpack_from("<5I", data)
    if magic != 0xFEEDFACF:
        raise ValueError("no Mach-O file of 64 bits for one processor")
    found = {"machine": processor, "from": [], "needed": [], "paths": []}
    at = 32
    for _ in range(count):
        kind, size = struct.unpack_from("<II", data, at)
        kind &= 0x7FFFFFFF
        if kind == 0x32:  # BUILD_VERSION: the platform, and the oldest version of it
            platform, least = struct.unpack_from("<II", data, at + 8)
            found["from"].append((platform, f"{least >> 16}.{least >> 8 & 255}"))
        elif kind == 0x24:  # VERSION_MIN_MACOSX, of older linkers
            least = struct.unpack_from("<I", data, at + 8)[0]
            found["from"].append((1, f"{least >> 16}.{least >> 8 & 255}"))
        elif kind in (0xC, 0x18, 0x1F, 0x1C):  # a library, in three ways, and RPATH
            start = at + struct.unpack_from("<I", data, at + 8)[0]
            name = data[start:data.index(b"\0", start)].decode()
            found["paths" if kind == 0x1C else "needed"].append(name)
        at += size
    return found


def macos_program(zex, data, cpu):
    """Whether the program `zex` starts on the systems that the guide names. It is only read, so this works everywhere."""
    try:
        m = macho(data)
    except (ValueError, struct.error) as why:
        check(f"{zex} is a program for macOS", False, why)
        return
    check(f"{zex} is a program for macOS on {cpu}", m["machine"] == MACHO[cpu], f"it is for the processor {m['machine']:#x}")
    check(f"{zex} is built for macOS {MACOS_MIN} or newer", m["from"] == [(1, MACOS_MIN)], m["from"])
    check(f"{zex} needs no library but those of macOS, and names no folder to look for others in",
          m["needed"] and all(n.startswith(("/usr/lib/", "/System/Library/")) for n in m["needed"]) and not m["paths"],
          (m["needed"], m["paths"]))


# The headers that declare what zex takes from the system. A function that is in none of them makes the check fail.
HEADERS = """arpa/inet.h copyfile.h crt_externs.h dirent.h errno.h fcntl.h ftw.h libproc.h limits.h mach-o/dyld.h math.h netdb.h
netinet/in.h netinet/tcp.h poll.h pthread.h pwd.h sched.h setjmp.h signal.h spawn.h stdio.h stdlib.h string.h strings.h
sys/attr.h sys/clonefile.h sys/event.h sys/file.h sys/mman.h sys/random.h sys/resource.h sys/socket.h sys/stat.h sys/time.h
sys/types.h sys/uio.h sys/un.h sys/wait.h time.h unistd.h unwind.h""".split()
# These are in no header, or under another name. The C compiler itself calls them in code for macOS 11, or they are older.
HELPERS = {"__chkstk_darwin", "__gcc_personality_v0", "__memcpy_chk", "__memmove_chk", "__stack_chk_fail",
           "__stack_chk_guard", "__tolower", "dyld_stub_binder", "environ"}


def macos_functions(name, program):
    """Whether the system had every function that the program takes from it when MACOS_MIN came out. Zex declares most of
    them itself, where the C compiler can't know when they came, so this asks the headers of the system."""
    said = subprocess.run(["/usr/bin/nm", "-u", program], stdout=subprocess.PIPE, check=True).stdout.decode()
    wanted = sorted({re.sub(r"^_|\$.*", "", line.strip()) for line in said.split("\n") if line.strip()} - HELPERS)
    source = "#define _DARWIN_C_SOURCE 1\n" + "".join(f"#include <{h}>\n" for h in HEADERS) + "".join(
        f"#undef {f}\nvoid *p{i}(void) {{ return (void *)&{f}; }}\n" for i, f in enumerate(wanted))

    def ask(version):
        p = subprocess.run(["/usr/bin/clang", "-fsyntax-only", "-ferror-limit=0", "-std=gnu11", "-Wno-everything",
                            "-Werror=unguarded-availability", "-Werror=unguarded-availability-new",
                            f"-mmacosx-version-min={version}", "-xc", "-"], input=source.encode(), stderr=subprocess.PIPE)
        errors = [e for e in p.stderr.decode("utf-8", "replace").split("\n") if "error:" in e]
        return p.returncode, "\n".join(errors)

    code, errors = ask(MACOS_MIN)
    check(f"{name} takes {len(wanted)} functions from the system, all of macOS {MACOS_MIN} or older", code == 0 and len(wanted) > 50, errors)
    # The same question about a system that is too old has to fail, or it would say nothing.
    code, errors = ask("10.9")
    check("and the headers do say when a function came", code != 0 and "only available on macOS" in errors, errors)


def cpio(data):
    """The entries of an archive of the kind `odc`: name → (mode, owner, group, content)."""
    found, at = {}, 0
    while True:
        if data[at:at + 6] != b"070707":
            raise ValueError(f"no entry at {at}")
        mode, uid, gid = (int(data[at + k:at + k + 6], 8) for k in (18, 24, 30))
        names, size = int(data[at + 59:at + 65], 8), int(data[at + 65:at + 76], 8)
        name = data[at + 76:at + 75 + names].decode()
        body = data[at + 76 + names:at + 76 + names + size]
        at += 76 + names + size
        if name == "TRAILER!!!":
            return found
        if name in found:
            raise ValueError(f"{name} is there twice")
        found[name] = (mode, uid, gid, body)


def installer(path, package):
    """Compares the installer with the archive that it was made from. It installs nothing."""
    name, top = os.path.basename(path), os.path.basename(package)[:-len(".tar.gz")]
    version = top.split("-", 1)[1][:-len("-macos-arm64")]
    with open(path, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    with open(path + ".sha256") as f:
        check("the .sha256 file names the installer and its sum", f.read().split() == [digest, name], digest)
    check("the installer has the name of the package", name == top + ".pkg", name)

    want = {"usr": "dir", "usr/local": "dir", "usr/local/bin": "dir", "usr/local/bin/zex": "../zex/zex"}
    with tarfile.open(package) as t:
        for m in t.getmembers():
            to = "usr/local/zex" + m.name[len(top):]
            want[to] = m.linkname if m.issym() else "dir" if m.isdir() else (m.mode & 0o7777, t.extractfile(m).read())
    work = tempfile.mkdtemp()
    try:
        opened = os.path.join(work, "opened")
        code, said = run(["/usr/sbin/pkgutil", "--expand", os.path.abspath(path), opened], work, {"PATH": PATH})
        if not check("the system can open the installer", code == 0, said):
            return
        files = sorted(os.path.relpath(os.path.join(d, f), opened) for d, _, fs in os.walk(opened) for f in fs)
        known = ["Distribution", *(f"Resources/{f}" for f in ("LICENSE.txt", "conclusion.html", "welcome.html")),
                 *(f"zex.pkg/{f}" for f in ("Bom", "PackageInfo", "Payload"))]
        check("in it: the texts and one part, and no script", files == known, files)

        def read(*names):
            with open(os.path.join(opened, *names), "rb") as f:
                return f.read()

        try:
            payload = cpio(gzip.decompress(read("zex.pkg", "Payload")))
        except (ValueError, OSError, IndexError) as why:
            check("the files in it can be read", False, why)
            return
        check("root owns every file in it", all(e[1:3] == (0, 0) for e in payload.values()))
        have, odd = {}, []
        for n, (mode, _, _, body) in payload.items():
            kind = mode & 0o170000
            if kind == 0o040000:
                have[n.lstrip("./")] = "dir"
            elif kind == 0o120000:
                have[n.lstrip("./")] = body.decode()
            else:
                have[n.lstrip("./")] = (mode & 0o7777, body)
            if kind not in (0o040000, 0o100000, 0o120000) or kind != 0o120000 and mode & 0o022 or "/._" in n:
                odd.append(n)
        have.pop("", None)
        check("no `._` file, and only root can write", not odd, odd)
        differ = sorted(n for n in have.keys() | want.keys() if have.get(n) != want.get(n))
        check(f"its {len(have)} files and folders are those of the package, and the link to zex", not differ, differ)
        code, said = run(["/usr/bin/lsbom", os.path.join(opened, "zex.pkg/Bom")], work, {"PATH": PATH})
        listed = [line.split("\t") for line in said.splitlines()]
        check("the list that the system keeps has the same names, and root as the owner",
              code == 0 and {e[0] for e in listed} == set(payload) and all(e[2] == "0/0" for e in listed), said)
        info = xml.etree.ElementTree.fromstring(read("zex.pkg", "PackageInfo"))
        check("it has the version of the package, and no right to change folders that are there",
              dict(info.attrib) == {"format-version": "2", "identifier": "com.zex-lang.zex", "version": version,
                                    "install-location": "/", "auth": "root"} and [e.tag for e in info] == ["payload"], info.attrib)
        plan = xml.etree.ElementTree.fromstring(read("Distribution"))
        check(f"it refuses a macOS older than {MACOS_MIN}", [e.attrib for e in plan.iter("os-version")] == [{"min": MACOS_MIN}])
        check("it is for Apple silicon", [e.get("hostArchitectures") for e in plan.iter("options")] == ["arm64"])
        check("it runs no code of its own", not any(e.tag in ("script", "installation-check") or "script" in e.attrib for e in plan.iter()))
        texts = [read("Resources", f).decode() for f in ("welcome.html", "conclusion.html")] + [read("Distribution").decode()]
        check("its texts are filled in and name the version and the oldest macOS",
              not any(re.search("@[A-Z]+@", x) for x in texts) and f"Zex {version}<" in texts[0]
              and f"built for macOS {MACOS_MIN} or newer" in texts[0], texts[0])
        check("the license in it is that of the package", read("Resources", "LICENSE.txt") == want["usr/local/zex/LICENSE"][1])
    finally:
        shutil.rmtree(work, ignore_errors=True)


def archive(path, top, system, cpu):
    name = os.path.basename(path)
    with open(path, "rb") as f:
        digest = hashlib.sha256(f.read()).hexdigest()
    with open(path + ".sha256") as f:
        check("the .sha256 file names the archive and its sum", f.read().split() == [digest, name], digest)
    with tarfile.open(path) as t:
        members = t.getmembers()

    def is_link(m):
        return m.issym() and (m.name, m.linkname) in {(f"{top}/{n}", to) for n, to in LINKS.items()}

    bad = [m.name for m in members
           if not (m.isfile() or m.isdir() or is_link(m)) or m.uid or m.gid or m.uname or m.gname or not is_link(m) and m.mode & 0o022
           or ".." in m.name.split("/") or not (m.name == top or m.name.startswith(top + "/"))
           or os.path.basename(m.name).startswith("._") or "target" in m.name.split("/")]
    check("the archive: one folder, the other names as links to zex and zex-lsp, plain files that only the owner can write, no owner, nothing built", not bad, bad)
    names = {m.name for m in members}
    need = {f"{top}/{n}" for n in (*PROGRAMS, *LINKS, *GUIDES, "examples/hello.zex", "LICENSE", "THIRD-PARTY.md")}
    check("the archive has zex, zex-lsp, the other names, the guide, examples/ and the licenses", need <= names, need - names)
    with tarfile.open(path) as t:
        def read(n):
            return t.extractfile(f"{top}/{n}").read() if f"{top}/{n}" in names else b""

        texts = [read(n).decode() for n in ("LICENSE", "THIRD-PARTY.md")]
        guides = [read(n).decode() for n in GUIDES]
        programs = {n: read(n) for n in PROGRAMS}
        # Every file that the loader of macOS would take, by its first four bytes, in both byte orders.
        magics = {bytes.fromhex(m) for m in ("cffaedfe", "cefaedfe", "feedfacf", "feedface", "cafebabe", "cafebabf")}
        loads = {m.name for m in members if m.isfile() and t.extractfile(m).read(4) in magics}
    marks = ["MIT License", "UNICODE LICENSE V3"]
    check("the licenses say what they must", all(m in x for m, x in zip(marks, texts)), marks)
    # The notices name no library that is inside these programs, so none may be: a program made by Rust says so in many places.
    for n, program in programs.items():
        check(f"{n} does not hold the library of Rust", not any(m in program for m in (b"/rustc/", b"rust_panic", b"library/std/src")))
    check(f"the guide says that Linux needs glibc {GLIBC_MAX}", all(f"glibc {GLIBC_MAX} " in g for g in guides))
    if system == "linux":
        for n, program in programs.items():
            linux_program(n, program, cpu)
    else:
        check("zex and zex-lsp are the only programs for macOS in it", loads == {f"{top}/{n}" for n in PROGRAMS}, loads)
        for n, program in programs.items():
            macos_program(n, program, cpu)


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
    check("zex doctor", code == 0 and said.startswith("C compiler        ok") and "other names" not in said, said)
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
    programs(zex, demo, env)
    # The guide says this about Ubuntu, where mkdir creates such folders.
    shared = os.path.join(cwd, "shared")
    os.mkdir(shared)
    os.chmod(shared, 0o775)
    with open(os.path.join(shared, "a.zex"), "w") as f:
        f.write('fc main() {\n    print("chạy")\n}\n')
    code, said = run([zex, "run", "a.zex"], shared, env)
    check("zex run in a folder that the group can write: a note, and it runs",
          code == 0 and said.endswith("chạy\n") and "chmod g-w" in said, said)


def programs(zex, demo, env):
    """The commands that have a name of their own too: with `zex`, through a link to it, and under that name."""
    link = os.path.join(env["TMPDIR"], "zex")
    os.symlink(zex, link)
    source = os.path.join(demo, "src/main.zex")
    for way, z in (("", zex), (", through a link", link)):
        code, said = run([z, "fmt", "--check", source], demo, env)
        check(f"zex fmt{way}", code == 0 and not said, f"exit {code}\n{said}")
        code, said = run([z, "update"], demo, env)
        check(f"zex update{way}", code == 0, f"exit {code}\n{said}")
        code, said = run([z, "run", "--interp"], demo, env)
        check(f"zex run --interp{way}", code == 0 and said, f"exit {code}\n{said}")
        header = os.path.join(env["TMPDIR"], "add.h")
        with open(header, "w") as f:
            f.write("int add(int a, int b);\n")
        code, said = run([z, "bindgen", header], demo, env)
        check(f"zex bindgen{way}", code == 0 and "fc add(a: c_int, b: c_int): c_int" in said, f"exit {code}\n{said}")
        asks = [{"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"capabilities": {}}},
                {"jsonrpc": "2.0", "id": 2, "method": "shutdown"}, {"jsonrpc": "2.0", "method": "exit"}]
        sent = "".join(f"Content-Length: {len(m)}\r\n\r\n{m}" for m in map(json.dumps, asks))
        code, said = run([z, "lsp"], demo, env, sent)
        check(f"zex lsp{way}", code == 0 and '"capabilities"' in said and '"id":2' in said.replace(" ", ""),
              f"exit {code}\n{said}")
    beside = os.path.dirname(zex)
    for name, args, sent, want in (
            ("zex-interp", ["run"], "", ""), ("zex-lsp", [], sent, '"capabilities"'), ("zex-fmt", ["--check", source], "", ""),
            ("zex-pkg", ["update"], "", ""), ("zex-bindgen", [header], "", "fc add(a: c_int, b: c_int): c_int")):
        code, said = run([os.path.join(beside, name), *args], demo, env, sent)
        check(name, code == 0 and want in said, f"exit {code}\n{said}")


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
            linux_program(os.path.basename(sys.argv[2]), f.read(), sys.argv[3])
        end()
    if len(sys.argv) == 4 and sys.argv[1] == "--macho" and sys.argv[3] in MACHO:
        name = os.path.basename(sys.argv[2])
        with open(sys.argv[2], "rb") as f:
            macos_program(name, f.read(), sys.argv[3])
        macos_functions(name, sys.argv[2])
        end()
    if len(sys.argv) == 4 and sys.argv[1] == "--pkg" and re.fullmatch(r"zex-\S+-macos-arm64\.tar\.gz", os.path.basename(sys.argv[3])):
        installer(sys.argv[2], sys.argv[3])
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
