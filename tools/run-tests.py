#!/usr/bin/env python3
"""tools/run-tests.py [options] [-- <arguments of cargo test>...]

What `cargo test --release --no-fail-fast` does, with several test files at a time.
Cargo builds them (`--no-run`) and says which there are; each is then started as cargo
starts it, in the folder of its crate. Without arguments of cargo: `--workspace`.

ZEX_TEST_FULL=1 in the environment leaves nothing out to save time, for the run of each night and
the last ones before a release: --known-runs and --cc-store do nothing, ZEX_TEST_BUILDS is not
passed on, `zex_cli/m5_lsp` builds and runs each program that it renames something in, and not one
in ten, and `zex_cli/order` runs both orders also when their C is the same. With ZEX_TEST_MEMO=write
beside it, --known-runs writes down what passed, for the runs after it; still every program is run.

  --jobs N       how many test files at a time (2)
  --threads N    tests at a time in one file (4)
  --free P       another file is started only with P % of the memory free (35)
  --logs DIR     one log for each file, and `test.log` with all of them in the order of
                 cargo (target/test-logs)
  --only A,B     only these files, as `zex_cli/suite` or `zex_zir/lib`
  --skip A,B     all but these files
  --exact A,B    only the tests with these names; red when there is no test of one of them
  --alone A,B    never at the same time as another file (besides ALONE below)
  --heavy N      how many of HEAVY below at a time (1)
  --two-rows     for macOS, which looks at each new program when it first runs, at one after the other:
                 the files of NEW_PROGRAMS below, that mostly wait for that, go in one row, and all
                 others, that use the cores, in a second one beside it, with 5 threads for programs.
                 It takes the place of --jobs and --heavy
  --known FILE   what may fail, as tests/known-red.txt says it: a line is a test that goes through
                 many programs, a code of error, a program. The test may fail when every program
                 that fails in it has such a line, and no other code than that one
  --cc-store DIR on macOS: the programs that STORED below link are kept in DIR, which has to be on
                 the disk of `target/`, and not linked again (compiler/zex_ccstore). Red when a
                 kept program is not as it was at the end
  --cc-most MB   what the kept programs may take after the run (4096)
  --known-runs DIR  on macOS: a program of zex_cli/suite that would be made of the same C, by the same
                 C compiler, as one that passed before is not made and not run. What passed is kept in
                 DIR, for all trees (compiler/zex_cli/tests/common/known.rs). The programs, with the
                 commit that each passed at, are in `known-runs.txt` of the logs. Never without a full
                 run beside it, each night and before a release
                 The suite then gets one PATH, language and time zone, whoever starts it
  --known-env    runs nothing: the environment of the suite with --known-runs, a NUL after each
  --debug        the build without `--release`
  --times        how long each test took, in the logs
  --shards DIR   runs nothing: whether the logs in DIR (and below it) are those of all parts of a
                 run in parts (ZEX_TEST_SHARD), and of each test in SHARDED the parts are apart and
                 together the whole; and whether each test file of the workspace ran once, and one in
                 SHARDED once in each part (`files.txt` of the logs). Exit 1 when not
  --ways A,B     runs nothing: whether zex would use what is in the folders A and B. Before the
                 tests this is asked of the build folder, ZEX_HOME and TMPDIR: below one that others
                 can write (umask 002 makes such) many tests are red. Exit 2 when it would not
  --list         only says which files there are

ZEX_TEST_SHARD=i/n runs part i (from 0) of n: a test in SHARDED takes its part of the programs,
and every other test runs in part 0 only.
ZEX_HOME, when it is set, has to be inside `target/` or CARGO_TARGET_DIR.
Exit 0: all passed. 1: a test failed, a file ended without its result, or no test ran. 2: wrong use,
a folder that others can write, or cargo did not build. 75: too little memory to start the first file.
"""

import json
import os
import pwd
import re
import shutil
import subprocess
import sys
import time

TESTS = os.path.join(os.path.dirname(os.path.dirname(os.path.realpath(__file__))), "tests")

# These run with nothing beside them, because they have short time limits or
# need most of the memory.
ALONE = {"zex_cli/limits", "zex_cli/m5_trust", "zex_pkg/fuzz", "zex_pkg/git"}
# Only one of these runs at a time: each uses all cores or starts programs that need a lot of memory.
HEAVY = {"zex_cli/m5_fmt", "zex_cli/m5_lsp", "zex_cli/order", "zex_cli/suite", "zex_cli/switches"}

# These run many programs that were just built.
NEW_PROGRAMS = {
    "zex_ccstore/plan",
    "zex_ccstore/store",
    "zex_cli/known_runs",
    "zex_cli/m5_build",
    "zex_cli/m5_deps",
    "zex_cli/m5_pkg",
    "zex_cli/m5_trust",
    "zex_cli/m6_bundle",
    "zex_cli/m6_ui",
    "zex_cli/suite",
    "zex_cli/switches",
}

# These may take linked programs from a store: they only run what `zex` built and never change it.
# Tests about the C compiler or the files of a build must not use it: m5_build, m5_trust,
# m5_base, m5_bindgen, m6_bundle, and those of zex_build.
STORED = {"zex_cli/m5_fmt", "zex_cli/order", "zex_cli/suite", "zex_cli/switches", "zex_cli/zir_borrow"}

# Tests that run only a part of their programs with ZEX_TEST_SHARD. They call `of_shard` in
# compiler/zex_cli/tests/common; a test in tools.rs compares this list with those calls.
SHARDED = {
    "zex_cli/m5_fmt": ["attacks_do_the_same"],
    "zex_cli/order": ["declaration_order", "interface_list_order", "written_type_arguments"],
    "zex_cli/suite": [
        "attack_tests",
        "fail_tests",
        "generated_c_is_the_same",
        "native_only_tests",
        "native_tests",
        "run_tests",
        "zir_lowering",
    ],
}

# Measured times in seconds. They only decide the order: the longest file starts first.
LONG = {
    "zex_cli/suite": 1938,
    "zex_cli/m5_lsp": 504,
    "zex_cli/order": 340,
    "zex_cli/switches": 321,
    "zex_cli/m5_fmt": 291,
    "zex_cli/m5_trust": 203,
    "zex_lsp/fuzz": 156,
    "zex_cli/zir_borrow": 120,
    "zex_pkg/commands": 71,
    "zex_cli/m5_build": 53,
    "zex_fmt/lib": 53,
    "zex_lsp/lib": 50,
    "zex_lsp/threads": 40,
    "zex_pkg/fuzz": 32,
    "zex_cli/explain": 27,
    "zex_cli/m6_bundle": 23,
    "zex_pkg/git": 19,
}


def stop(code, text):
    print(f"run-tests: {text}", file=sys.stderr)
    sys.exit(code)


def free_memory():
    """How much of the memory is free, in %."""
    if sys.platform == "darwin":
        out = subprocess.run(["/usr/bin/memory_pressure"], capture_output=True, text=True).stdout
        found = re.search(r"free percentage: (\d+)%", out)
        return int(found.group(1)) if found else 0
    of = {}
    for line in open("/proc/meminfo"):
        name, _, value = line.partition(":")
        of[name] = int(value.split()[0])
    return 100 * of["MemAvailable"] // of["MemTotal"]


# With this PATH, `cc` is the compiler of the system, the same one that `cc-store plan` looks at.
KNOWN_ENV = {"PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LC_ALL": "C", "TZ": "UTC"}


def below(path, top):
    return os.path.commonpath([path, top]) == top


def test_home(root):
    """The ZEX_HOME of the tests: `target/zex-home`, as .cargo/config.toml says it, or the one
    that is set. It has to be inside the build folder, and never the folder of a user."""
    home = os.environ.get("ZEX_HOME") or os.path.join(root, "target", "zex-home")
    tops = [os.path.join(root, "target"), os.environ.get("CARGO_TARGET_DIR")]
    real = os.path.realpath(home)
    tops = [os.path.realpath(t) for t in tops if t]
    own = {pwd.getpwuid(os.getuid()).pw_dir, os.path.expanduser("~")}
    if any(below(real, os.path.realpath(os.path.join(d, ".zex"))) for d in own):
        stop(2, f"ZEX_HOME is {home}, the folder of the user: the tests would write there")
    if not any(below(real, t) and real != t for t in tops):
        stop(2, f"ZEX_HOME is {home}, which is not inside {' or '.join(tops)}")
    return real


def ways(folders, release):
    """Whether zex would use these folders, by its own rule (compiler/zex_ccstore/src/ways.rs)."""
    cmd = ["cargo", "run", "-q", *release, "-p", "zex_ccstore", "--", "ways", *folders]
    code = subprocess.run(cmd).returncode
    if code not in (0, 1):
        stop(2, f"cc-store ways: exit {code}")
    if code == 1:
        stop(2, "zex keeps nothing below such a folder, and about 140 tests are red for that alone:"
            " take a build folder, ZEX_HOME and TMPDIR that only you can write, all the way up")


def store(opt, *words):
    """One call of the tool that keeps the programs. What it printed, or nothing."""
    cmd = ["cargo", "run", "-q", "--release", "-p", "zex_ccstore", "--", words[0], opt["cc-store"]]
    done = subprocess.run([*cmd, *words[1:]], stdout=subprocess.PIPE, text=True)
    print(f"cc-store {words[0]}: {done.stdout.strip()}", flush=True)
    return done.stdout.strip() if done.returncode == 0 else None


def shard():
    """ZEX_TEST_SHARD as (i, n), or nothing."""
    said = os.environ.get("ZEX_TEST_SHARD")
    if not said:
        return None
    m = re.fullmatch(r"(\d+)/(\d+)", said)
    if not m or int(m[1]) >= int(m[2]):
        stop(2, f"ZEX_TEST_SHARD is {said}, not i/n with i below n")
    return int(m[1]), int(m[2])


def shards(top):
    """Whether the parts that the logs below `top` tell of are the whole, for each test. The line
    is that of `of_shard`: the part, how many programs, and the sums of the hashes of their names."""
    line = r"^shard (\d+)/(\d+): (\d+) of (\d+) programs, ([0-9a-f]{16}) of ([0-9a-f]{16}), (\w+)$"
    seen = {}
    for d, _, names in sorted(os.walk(top)):
        for name in sorted(names):
            # `test.log` repeats all the other logs.
            if name.endswith(".log") and name != "test.log":
                text = open(os.path.join(d, name), encoding="utf-8", errors="replace").read()
                for m in re.findall(line, text, re.M):
                    i, n, k, of = map(int, m[:4])
                    seen.setdefault(m[6], []).append((i, n, k, of, int(m[4], 16), int(m[5], 16)))
    good = True
    known = {t for tests in SHARDED.values() for t in tests}
    for test in sorted(known | set(seen)):
        parts = sorted(seen.get(test, []))
        why = None
        if test not in known:
            why = "it is not in SHARDED"
        elif not parts:
            why = "no log has it"
        elif len({(n, of, whole) for _, n, _, of, _, whole in parts}) != 1:
            why = "the parts are not of the same programs"
        else:
            _, n, _, of, _, whole = parts[0]
            if [p[0] for p in parts] != list(range(n)):
                why = f"there are the parts {[p[0] for p in parts]} of {n}"
            elif sum(p[2] for p in parts) != of or sum(p[4] for p in parts) % 2**64 != whole:
                why = "the parts are not apart, or not the whole"
            elif of == 0 or of >= n and any(p[2] == 0 for p in parts):
                why = "a part has no program"
        counts = " + ".join(str(p[2]) for p in parts)
        of = parts[0][3] if parts else 0
        print(f"RED shards {test}: {why}: {counts} of {of}" if why else f"shards {test}: {counts} = {of}")
        good = good and not why
    return files_once(top) and good


def files_once(top):
    """Whether each test file ran in one of the runs whose logs are below `top`, and one in SHARDED once
    in each part. `files.txt` of a run says which files cargo built there, `is`, and which ended with
    their result, `ran`; `whole` stands in that of a run that built the workspace."""
    there, ran, whole = set(), {}, False
    for d, _, names in sorted(os.walk(top)):
        if "files.txt" in names:
            for line in open(os.path.join(d, "files.txt"), encoding="utf-8").read().splitlines():
                word, *of = line.split()
                whole |= word == "whole"
                if word == "is":
                    there.add(of[0])
                elif word == "ran":
                    ran.setdefault(of[0], []).append(tuple(map(int, of[1].split("/"))))
    bad = [] if whole else ["no run built the workspace, so a file can be missing here"]
    for name in sorted(there | set(ran)):
        parts = sorted(ran.get(name, []))
        n = parts[0][1] if parts and name in SHARDED else 1
        if not parts:
            bad.append(f"{name} ran nowhere")
        elif name in SHARDED and parts != [(i, n) for i in range(n)] or len(parts) != n:
            bad.append(f"{name} ran {len(parts)} times: {' '.join(f'{i}/{k}' for i, k in parts)}")
    for why in bad:
        print(f"RED files: {why}")
    if not bad:
        print(f"files: {len(there)}, each ran once, those in parts once in each part")
    return not bad


def known_env(env):
    """The environment of the tests with --known-runs, the same for whoever starts them: what is known
    of a program holds for one environment (compiler/zex_cli/tests/common/known.rs), and a session has
    a PATH, a language and a time zone of its own. A variable that is not here stays, and is in the
    key: then the programs are run again."""
    gone = lambda k: k in ("LANG", "MallocNanoZone") or k.startswith("LC_")
    return {**{k: v for k, v in env.items() if not gone(k)}, **KNOWN_ENV}


def known_runs(opt):
    """Makes the folder of --known-runs ready, and says with what variables the tests use it."""
    top = os.path.abspath(opt["known-runs"])
    cmd = ["cargo", "run", "-q", "--release", "-p", "zex_ccstore", "--", "plan", top]
    if os.environ.get("CC"):
        cmd.append(os.environ["CC"])
    print("known runs: zex_cli/suite with " + " ".join(f"{k}={v}" for k, v in KNOWN_ENV.items())
        + ", and without LANG, other LC_* and MallocNanoZone")
    made = subprocess.run(cmd, stdout=subprocess.PIPE, text=True)
    if made.returncode != 0:
        stop(2, "no folder for --known-runs")
    plan = os.path.dirname(made.stdout.strip())
    os.utime(plan)  # in use: see below
    git = lambda *a: subprocess.run(["git", *a], stdout=subprocess.PIPE, text=True).stdout.strip()
    commit = git("rev-parse", "--short=8", "HEAD") + ("+" if git("status", "--porcelain") else "")
    log = os.path.join(opt["logs"], "known-runs.txt")
    open(log, "w").close()
    old = time.time() - 30 * 86400
    for d, _, names in os.walk(os.path.join(top, "passed")):
        for p in (os.path.join(d, x) for x in names):
            if os.lstat(p).st_mtime < old:
                os.remove(p)
    for e in os.scandir(os.path.dirname(plan)):
        if e.is_dir(follow_symlinks=False) and e.stat().st_mtime < old:
            shutil.rmtree(e.path)
    return {"ZEX_TEST_KNOWN": top, "ZEX_TEST_KNOWN_PLAN": plan, "ZEX_TEST_KNOWN_LOG": log,
        "ZEX_TEST_KNOWN_COMMIT": commit}


def tell_known(log):
    said = [x.split(" ", 1) for x in open(log, encoding="utf-8").read().splitlines()]
    n = {w: sum(x[0] == w for x in said) for w in ("same", "new", "not")}
    print(
        f"known runs: {n['same']} programs not run, the same as before; {n['new']} new that passed;"
        f" {n['not']} that are always run (a program is counted once for each build)"
    )
    for word, of in (("same", r": (same as \S+)$"), ("not", r": (.*)$")):
        why = {}
        for x in said:
            if x[0] == word:
                w = re.search(of, x[1]).group(1)
                why[w] = why.get(w, 0) + 1
        for w, k in sorted(why.items(), key=lambda t: -t[1])[:12]:
            print(f"  {k:5} {w}")


def built(args, release):
    """The test programs that cargo makes for `args`, in the order it runs them."""
    cmd = ["cargo", "test", *release, "--no-run", "--message-format=json-render-diagnostics"]
    made = subprocess.run(cmd + args, stdout=subprocess.PIPE, text=True)
    if made.returncode != 0:
        stop(2, "cargo did not build the tests")
    files = []
    for line in made.stdout.splitlines():
        m = json.loads(line)
        if m.get("reason") != "compiler-artifact" or not m["profile"]["test"] or not m["executable"]:
            continue
        crate = os.path.basename(os.path.dirname(m["manifest_path"]))
        kind = m["target"]["kind"][0]
        place = {"bin": 1, "test": 2}.get(kind, 0)
        name = {0: "lib", 1: "main", 2: m["target"]["name"]}[place]
        src = os.path.relpath(m["target"]["src_path"], os.path.dirname(m["manifest_path"]))
        files.append(
            {
                "name": f"{crate}/{name}",
                "order": (crate, place, name),
                "exe": m["executable"],
                "dir": os.path.dirname(m["manifest_path"]),
                "crate": crate,
                "says": src if place == 2 else f"unittests {src}",
            }
        )
    files.sort(key=lambda f: f["order"])
    names = [f["name"] for f in files]
    if not files or len(set(names)) != len(names):
        stop(2, f"the test files are not clear: {names}")
    return files


def start(f, opt):
    env = dict(os.environ, CARGO_MANIFEST_DIR=f["dir"], CARGO_PKG_NAME=f["crate"])
    env.setdefault("CARGO", "cargo")
    env["ZEX_HOME"] = opt["home"]
    env["ZEX_TEST_NOTES"] = opt["notes"]
    if opt["cc"] and f["name"] in STORED:
        env["CC"] = opt["cc"]
    if opt["two-rows"] and f["name"] not in NEW_PROGRAMS:
        env.setdefault("ZEX_TEST_JOBS", "5")
    args = [f["exe"], "--test-threads", str(opt["threads"])]
    if opt["times"]:
        env["RUSTC_BOOTSTRAP"] = "1"
        args += ["-Zunstable-options", "--report-time"]
    if f["name"] == "zex_cli/suite":
        if opt["known env"]:
            env = known_env(env)
        env.update(opt["known env"], ZEX_TEST_FIRST_LOG=opt["first log"])
    names = opt["exact"]
    f["least"] = 0
    if opt["shard"]:
        # Show the output of tests that pass too: `--shards` reads it.
        args += ["--show-output"]
        if opt["shard"][0] > 0:
            names = SHARDED[f["name"]]
            f["least"] = len(names)
    if names:
        args += ["--exact", *names]
    f["log"] = os.path.join(opt["logs"], f["name"].replace("/", "-") + ".log")
    out = open(f["log"], "wb")
    f["began"] = time.monotonic()
    # Keep the object. Python reaps a child that nothing refers to, and `run` would never see it end.
    f["held"] = subprocess.Popen(
        args, cwd=f["dir"], env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=out
    )
    f["pid"] = f["held"].pid
    out.close()


def all_known(name, text, known):
    """Whether what the test says it failed for is in `known`, all of it. What is not understood
    is not known: then the test is red."""
    said = re.findall(
        r"^---- " + re.escape(name.split("::", 1)[1]) + r" stdout ----\n(.*?)(?=^---- \S+ stdout ----$|^failures:$|\Z)",
        text,
        re.M | re.S,
    )
    programs = {p for t, p in known if t == name}
    if len(said) != 1 or not programs:
        return False
    # A failure starts with `<program>: ` or `<path of the program>: `.
    every = {e for d in ("run", "native") for e in os.listdir(os.path.join(TESTS, d))}
    parts, before = [], []
    for line in said[0].split("\n"):
        head = re.match(r"(\S+): ", line)
        program = head and os.path.basename(head.group(1).rstrip("/"))
        if program in every or program in programs:
            parts.append((program, []))
        (parts[-1][1] if parts else before).append(line)
    # Lines that a test may print first: its shard, its batches, and the summary of the failure.
    usual = r"(shard \d+/\d+|batches): .*|thread '\S+' .*panicked at .*|\d+ of \d+ run tests failed:|\d+ programs do not lower to verified ZIR:|"
    return (
        bool(parts)
        and all(re.fullmatch(usual, line) for line in before)
        and all(
            set(re.findall(r"error\[(E\d+)\]", "\n".join(lines))) == {known.get((name, program))}
            for program, lines in parts
        )
    )


def ended(f, status, used, known):
    f["real"] = time.monotonic() - f["began"]
    f["cpu"] = used.ru_utime + used.ru_stime
    # The Python of macOS is too old for `os.waitstatus_to_exitcode`.
    f["code"] = os.WEXITSTATUS(status) if os.WIFEXITED(status) else -os.WTERMSIG(status)
    f["held"].returncode = f["code"]
    text = open(f["log"], encoding="utf-8", errors="replace").read()
    runs = [int(n) for n in re.findall(r"^running (\d+) tests?$", text, re.M)]
    of = re.findall(r"^test result: \S+ (\d+) passed; (\d+) failed; (\d+) ignored", text, re.M)
    f["ran"] = sum(runs)
    f["passed"], f["failed"], f["ignored"] = (sum(int(r[i]) for r in of) for i in range(3))
    # At least one result: a test that starts the test program again prints more.
    f["whole"] = len(of) >= 1 and f["passed"] + f["failed"] + f["ignored"] == f["ran"]
    f["names"] = set(re.findall(r"^test (\S+) \.\.\. (?!ignored)", text, re.M))
    f["red"] = set(re.findall(r"^test (.+?) \.\.\. FAILED", text, re.M))
    if f["code"] == -9 or f["red"] and re.search(r"unix_wait_status\(9\)|signal: 9\b|by signal 9\b", text):
        print(f"{f['name']}: a process was killed by signal 9; when that was as it started, macOS may have"
            " refused it: look for `Security policy would not allow process` in `log show --last 10m`")
    # `least` catches a name in SHARDED that no test has any more.
    f["ok"] = f["whole"] and f["passed"] + f["failed"] >= f["least"] and (
        f["code"] == 0
        or f["code"] == 101
        and bool(f["red"])
        and all(all_known(f"{f['name']}::{t}", text, known) for t in f["red"])
    )


def run(files, opt):
    """Runs them; the longest first, those of `alone` when no other one runs."""
    left = sorted(files, key=lambda f: -LONG.get(f["name"], 0))
    going = {}
    while left or going:
        while left and len(going) < (2 if opt["two-rows"] else opt["jobs"]):
            if any(f["name"] in opt["alone"] for f in going.values()):
                break
            full = sum(f["name"] in HEAVY for f in going.values()) >= opt["heavy"]
            rows = [f["name"] in NEW_PROGRAMS for f in going.values()]
            fits = [
                f
                for f in left
                if f["name"] not in opt["alone"]
                and not (
                    (f["name"] in NEW_PROGRAMS) in rows
                    if opt["two-rows"]
                    else full and f["name"] in HEAVY
                )
            ]
            if not fits and going:
                break
            free = free_memory()
            if free < opt["free"]:
                if not going:
                    names = " ".join(f["name"] for f in left)
                    print(f"run-tests: {free} % of the memory is free, not started: {names}")
                    return False
                break
            f = (fits or left)[0]
            left.remove(f)
            start(f, opt)
            going[f["pid"]] = f
        pid, status, used = os.wait4(-1, 0)
        f = going.pop(pid, None)
        if f:
            ended(f, status, used, opt["known"])
            word = "RED" if not f["ok"] else "ok" if f["code"] == 0 else "known"
            print(
                f"{word:5} {f['name']:24} {f['real']:7.1f} s, {f['cpu']:7.1f} s of the cores,"
                f" {f['cpu'] / max(f['real'], 0.01):4.1f} at work; {f['passed']} passed,"
                f" {f['failed']} failed, {f['ignored']} ignored",
                flush=True,
            )
    return True


TEXTS = {"logs", "known", "cc-store", "known-runs", "shards"}


def main():
    opt = {"jobs": 2, "threads": 4, "free": 35, "heavy": 1, "logs": "target/test-logs", "known": ""}
    opt.update({"cc-store": "", "cc-most": 4096, "known-runs": "", "shards": ""})
    lists = {"only": [], "skip": [], "exact": [], "alone": [], "ways": []}
    flags = {"times": False, "list": False, "debug": False, "two-rows": False, "known-env": False}
    args = sys.argv[1:]
    cargo = ["--workspace"]
    if "--" in args:
        cargo = args[args.index("--") + 1 :] or cargo
        args = args[: args.index("--")]
    while args:
        name = args.pop(0)[2:]
        if name in flags:
            flags[name] = True
        elif name in opt and args:
            opt[name] = args.pop(0) if name in TEXTS else int(args.pop(0))
        elif name in lists and args:
            lists[name] = [x for x in args.pop(0).split(",") if x]
        else:
            stop(2, __doc__)
    if flags["known-env"]:
        print("".join(f"{k}={v}\0" for k, v in known_env(dict(os.environ)).items()), end="")
        return 0
    if opt["shards"]:
        return 0 if shards(opt["shards"]) else 1
    opt["shard"] = shard()
    if opt["shard"] and lists["exact"]:
        stop(2, "--exact and ZEX_TEST_SHARD: one of them")
    opt.update(flags, exact=lists["exact"], alone=ALONE | set(lists["alone"]))
    opt["logs"] = os.path.abspath(opt["logs"])
    opt["home"] = test_home(os.path.dirname(os.path.dirname(os.path.realpath(__file__))))
    lines = open(opt["known"], encoding="utf-8").read().split("\n") if opt["known"] else []
    lines = [x.split() for x in lines if x.strip() and not x.startswith("#")]
    if any(len(x) != 3 or "::" not in x[0] for x in lines):
        stop(2, "a line of --known is `<file>::<test> <code> <program>`")
    opt["known"] = {(test, program): code for test, code, program in lines}
    if os.environ.get("ZEX_TEST_FULL", "") not in ("", "1"):
        stop(2, "ZEX_TEST_FULL is 1 or not set")
    cc = os.environ.get("CC", "")
    if os.environ.get("ZEX_TEST_FULL") and os.path.isabs(cc) and os.path.isfile(os.path.join(os.path.dirname(cc), "config")):
        stop(2, f"ZEX_TEST_FULL=1, and CC is {cc}, the C compiler of cc-store")
    memo = os.environ.get("ZEX_TEST_MEMO", "")
    if memo not in ("", "write") or memo and not (os.environ.get("ZEX_TEST_FULL") and opt["known-runs"]):
        stop(2, "ZEX_TEST_MEMO is `write`, with ZEX_TEST_FULL=1 and --known-runs, or not set")
    if min(opt["jobs"], opt["threads"], opt["heavy"]) < 1:
        stop(2, "--jobs, --threads and --heavy are 1 or more")

    began = time.monotonic()
    release = [] if opt["debug"] else ["--release"]
    if lists["ways"]:
        ways(lists["ways"], release)
        return 0
    if not opt["list"]:
        root = os.path.dirname(os.path.dirname(os.path.realpath(__file__)))
        build = os.environ.get("CARGO_TARGET_DIR") or os.path.join(root, "target")
        ways([os.path.join(build, "tmp"), opt["home"], os.environ.get("TMPDIR") or "/tmp"], release)
    files = built(cargo, release)
    told = ["whole"] if cargo == ["--workspace"] else []
    told += [f"is {f['name']}" for f in files]
    if opt["list"]:
        print("\n".join(f["name"] for f in files))
        return 0
    if lists["only"] or lists["skip"]:
        unknown = set(lists["only"] + lists["skip"]) - {f["name"] for f in files}
        if unknown:
            stop(2, f"no such test file: {' '.join(sorted(unknown))}")
        files = [f for f in files if f["name"] in lists["only"] or not lists["only"]]
        files = [f for f in files if f["name"] not in lists["skip"]]
    if opt["shard"] and opt["shard"][0] > 0:
        files = [f for f in files if f["name"] in SHARDED]
        if not files:
            stop(2, "none of these files has a test that is run in parts")
        cargo = []  # and not the tests in the documentation, below
    if os.environ.get("ZEX_TEST_FULL"):
        off = [w for w in ("cc-store", "known-runs") if opt[w] and not (memo and w == "known-runs")]
        off += [w for w in ("ZEX_TEST_BUILDS",) if os.environ.pop(w, "")]
        opt.update({w: "" for w in off})
        print(f"ZEX_TEST_FULL: nothing is left out{'; turned off: ' if off else ''}{' '.join(off)}"
            f"{'; what passes is written down' if memo else ''}")
    os.makedirs(opt["logs"], exist_ok=True)
    print(f"built in {time.monotonic() - began:.1f} s; {len(files)} test files")
    opt["first log"] = os.path.join(opt["logs"], "first-runs.txt")
    open(opt["first log"], "w").close()
    # Notes from tests that passed, such as how much they checked.
    opt["notes"] = os.path.join(opt["logs"], "notes.txt")
    open(opt["notes"], "w").close()
    opt["known env"] = known_runs(opt) if opt["known-runs"] else {}
    opt["cc"] = None
    if opt["cc-store"]:
        opt["cc-store"] = os.path.abspath(opt["cc-store"])
        if "CC" in os.environ:
            stop(2, "--cc-store and CC: one of them")
        opt["cc"] = store(opt, "set-up")
        log = os.path.join(opt["cc-store"], "log")
        if not opt["cc"]:
            stop(2, "no store")
        open(log, "w").close()
    began = time.monotonic()
    whole = run(files, opt)
    real = time.monotonic() - began
    sound = True
    if opt["cc"]:
        said = [x.split(" ") for x in open(log, encoding="utf-8").read().splitlines()]
        n = {w: sum(x[0] == w for x in said) for w in ("new", "hit", "other", "damaged")}
        new = {x[1] for x in said if x[0] == "new"}
        again = sum(x[0] == "hit" and x[1] in new for x in said)
        print(
            f"cc-store: {n['hit']} programs taken, {again} of them made in this run;"
            f" {n['new']} new, {n['other']} not to be kept, {n['damaged']} damaged"
        )
        sound = store(opt, "check") is not None and n["damaged"] == 0
        store(opt, "clean", str(opt["cc-most"]))
        if not sound:
            print("RED cc-store: something wrote to a kept program, so other tests ran it too")

    if any(f["name"] == "zex_cli/suite" for f in files):
        with open(opt["first log"], encoding="utf-8") as log:
            print(f"zex_cli/suite: {len(log.readlines())} new programs of tests/{{run,native,attack}} were run")
    print(open(opt["notes"], encoding="utf-8").read(), end="")
    if opt["known env"]:
        tell_known(opt["known env"]["ZEX_TEST_KNOWN_LOG"])
    done = [f for f in files if "code" in f]
    # Read by `--shards`.
    told += [f"ran {f['name']} {'{}/{}'.format(*opt['shard'] or (0, 1))}" for f in done if f["whole"]]
    with open(os.path.join(opt["logs"], "files.txt"), "w", encoding="utf-8") as out:
        out.write("\n".join(told) + "\n")
    with open(os.path.join(opt["logs"], "test.log"), "wb") as out:
        for f in done:
            out.write(f"     Running {f['says']} ({f['exe']})\n".encode())
            out.write(open(f["log"], "rb").read())
    of = {k: sum(f[k] for f in done) for k in ("ran", "passed", "failed", "ignored", "cpu")}
    print(
        f"{len(done)} of {len(files)} files, {of['ran']} tests: {of['passed']} passed,"
        f" {of['failed']} failed, {of['ignored']} ignored; {real:.1f} s,"
        f" {sum(f['real'] for f in done):.1f} s one after the other,"
        f" {of['cpu'] / max(real, 0.01):.1f} cores at work"
    )
    for f in done:
        if f["red"]:
            print(f"failed in {f['name']}: {' '.join(sorted(f['red']))}")
        if not f["ok"]:
            print(f"RED {f['name']}: exit {f['code']}, see {f['log']}")
    if not whole:
        return 75
    good = sound and all(f["ok"] for f in done)
    # Cargo prints `ok. 0 passed` for a name that no test has.
    missing = [] if not lists["exact"] else set(lists["exact"]) - set().union(*(f["names"] for f in done))
    for name in sorted(missing):
        print(f"RED: no test {name} ran")
    if of["passed"] + of["failed"] == 0:
        print("RED: no test ran")
    good &= not missing and of["passed"] + of["failed"] > 0
    if not lists["only"] and cargo == ["--workspace"]:
        good &= subprocess.run(["cargo", "test", *release, "--doc", "-q", *cargo]).returncode == 0
    return 0 if good else 1


if __name__ == "__main__":
    sys.exit(main())
