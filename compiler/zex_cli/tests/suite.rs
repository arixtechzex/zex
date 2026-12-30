//! Runs the language test suite:
//!
//! - `tests/run/<name>.zex`: `zex run --interp` prints exactly `<name>.out`, exits with
//!   the code in `<name>.exit` (default 0), and stderr contains every line of
//!   `<name>.err` if present. `<name>.in` is fed to stdin; `<name>.args` (one per
//!   line) is passed after `--`.
//! - `tests/run/<name>/`: a package (`zex.toml`, `src/main.zex`); `zex run
//!   --interp <dir>` prints `expected.out`. With a `test.args` file (one argument per line),
//!   `zex <args>` runs inside the package instead, natively and with `--interp` (used for
//!   `zex test`); `expected.exit` gives the exit code.
//! - Every program in `tests/run` is also built to an executable, debug and release, and
//!   must behave exactly like the interpreter, byte for byte. Programs the native backend
//!   can't handle yet are listed in `tests/native-pending.txt`; that list may only shrink.
//! - `tests/late_drop/<name>.zex`: native output in `.out`, `--interp` output in `.interp`.
//! - `tests/native/<name>.zex`: native builds only, in every mode, for things the
//!   interpreter can't express (raw memory, C). `.out`, `.exit` and `.err` as in `tests/run`;
//!   a program with C files is a package, with `expected.out` and so on. `<name>.only`
//!   restricts the test to one build (`debug`). With `<name>.refused`, `zex build` must
//!   reject the program with that text. A package with a `test.args` runs as in
//!   `tests/run`, but only natively.
//! - `tests/fail/<name>.zex`: `zex check` reports exactly the errors listed in
//!   `<name>.err`, one `CODE line:col` per line (warnings listed there must appear
//!   too; other warnings are ignored). A line `> text` must appear in the diagnostics,
//!   and a line `! text` must not. `<name>_strict.zex` is
//!   checked with `--strict`.
//! - `tests/fail/<name>/`: a package checked with `zex check <dir>`; the expected
//!   diagnostics are in `expected.err`, in the same format (file names aren't compared).
//! - `tests/attack/<group>.zexs`: many small programs in one file, each trying to break
//!   memory safety. `//# name` starts a program. `//! CODE line:col` is an error it must
//!   give (lines count from the start of that program). Without one it must be accepted,
//!   print the `//> ` lines and exit with the code in `//exit`, under the interpreter
//!   as well unless it is marked `//native`. With `//refused <text>`, only the native
//!   build rejects it, with that text, like `<name>.refused` in `tests/native`. Errors
//!   from the checks on ZIR also come out of `zex check`, so those are written `//!`.
//!   Every E0439 that `zex check` reports here or in `tests/fail` must also come from
//!   `zex build`, at the same place.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use zex_guard::Guarded;

mod common;
#[path = "common/known.rs"]
mod known;
#[path = "common/programs.rs"]
mod programs;
use common::{filter, of_shard, rewrites, some_checked};
use programs::*;

#[test]
fn run_tests() {
    let dir = root().join("tests/run");
    let filt = filter();
    let mut jobs = Vec::new();
    for p in sorted_entries(&dir) {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let wanted = p.is_dir() || p.extension().is_some_and(|e| e == "zex");
        if wanted && filt.as_ref().is_none_or(|f| name.contains(f.as_str())) {
            let end = if p.is_dir() { "/" } else { ".zex" };
            jobs.push((format!("{name}{end}"), p));
        }
    }
    some_checked(filt.as_deref(), jobs.len(), jobs.len(), dir.display());
    let jobs = of_shard("run_tests", jobs, |x| &x.0);
    let count = jobs.len();
    let one = |p: &Path| match p.is_dir() {
        true => run_package(p, &[true, false]),
        false => run_file(p),
    };
    let failures: Vec<String> = parallel(&jobs, |_, p| one(p))
        .into_iter()
        .filter_map(|(n, r)| r.err().map(|e| format!("{n}: {e}")))
        .collect();
    if !failures.is_empty() {
        panic!(
            "{} of {count} run tests failed:\n\n{}",
            failures.len(),
            failures.join("\n\n")
        );
    }
}

fn run_file(p: &Path) -> Result<(), String> {
    let mut cmd = zex();
    cmd.args(["run", "--interp"]).arg(p);
    if let Some(args) = read(&p.with_extension("args")) {
        cmd.arg("--").args(args.lines().filter(|l| !l.is_empty()));
    }
    // Read as bytes: `.in` may not be valid UTF-8.
    let out = match fs::read(p.with_extension("in")) {
        Ok(input) => output_with(&mut cmd, &input)?,
        Err(_) => cmd.guarded().map_err(|e| e.to_string())?,
    };
    let expected = read(&p.with_extension("out")).ok_or("missing .out file")?;
    let code: i32 = read(&p.with_extension("exit"))
        .map(|s| s.trim().parse().unwrap_or(0))
        .unwrap_or(0);
    let err_sub = read(&p.with_extension("err"));
    check_output(&out, &expected, code, err_sub.as_deref())
}

/// `ways` holds one entry per run: `true` for `--interp`, `false` for native.
fn run_package(p: &Path, ways: &[bool]) -> Result<(), String> {
    let expected = read(&p.join("expected.out")).ok_or("missing expected.out")?;
    let code: i32 = read(&p.join("expected.exit"))
        .map(|s| s.trim().parse().unwrap_or(0))
        .unwrap_or(0);
    let err_sub = read(&p.join("expected.err"));
    let Some(args) = read(&p.join("test.args")) else {
        let out = zex()
            .args(["run", "--interp"])
            .arg(p)
            .guarded()
            .map_err(|e| e.to_string())?;
        return check_output(&out, &expected, code, err_sub.as_deref());
    };
    let args: Vec<&str> = args.lines().filter(|l| !l.is_empty()).collect();
    for &interp in ways {
        let out = zex()
            .args(&args[..1])
            .args(interp.then_some("--interp"))
            .args(&args[1..])
            .current_dir(p)
            .env("ZEX_TARGET_DIR", native_dir(p))
            .guarded()
            .map_err(|e| e.to_string())?;
        check_output(&out, &expected, code, err_sub.as_deref())
            .map_err(|e| format!("{}{e}", if interp { "--interp: " } else { "" }))?;
    }
    Ok(())
}

/// Build directory for program `p`, separate for each program name.
fn native_dir(p: &Path) -> PathBuf {
    let name = p.file_name().unwrap_or_default();
    root().join("target/native-run").join(name)
}

/// Programs that only make sense natively (see the top of this file).
#[test]
fn native_only_tests() {
    let filt = filter();
    let mut jobs = Vec::new();
    for p in sorted_entries(&root().join("tests/native")) {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let program = name.ends_with(".zex") || p.is_dir();
        if program && filt.as_ref().is_none_or(|f| name.contains(f.as_str())) {
            jobs.push((name, p));
        }
    }
    some_checked(filt.as_deref(), jobs.len(), jobs.len(), "tests/native");
    let jobs = of_shard("native_only_tests", jobs, |x| &x.0);
    let dir = root().join("target/native-only");
    // Without `test.args`, a package is built and run in every mode, like a single file.
    let one = |p: &Path| match p.join("test.args").exists() {
        true => run_package(p, &[false]),
        false => native_only(p, &dir),
    };
    let bad: Vec<String> = parallel(&jobs, |_, p| one(p))
        .into_iter()
        .filter_map(|(n, r)| r.err().map(|e| format!("{n}: {e}")))
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// Programs that use files, sockets and child processes must behave the same when run
/// inside a task, where those functions suspend instead of blocking the thread.
#[test]
fn system_in_a_task() {
    let dir = root().join("target/in-a-task");
    fs::create_dir_all(&dir).unwrap();
    let filt = filter();
    let mut jobs = Vec::new();
    for name in ["env", "fs", "io", "liars", "net", "path", "proc", "stdin"] {
        let from = root().join(format!("tests/native/37_5_{name}.zex"));
        // The name makes `task_runs` run it with one, two and eight workers.
        let to = dir.join(format!("37_5_{name}_tasks.zex"));
        if filt
            .as_ref()
            .is_some_and(|f| !"system_in_a_task".contains(f.as_str()))
        {
            continue;
        }
        let text = fs::read_to_string(&from).unwrap();
        assert_eq!(text.matches("\nfc main()").count(), 1, "{name}");
        let text = text.replace("\nfc main()", "\nfc all_of_it()");
        let main = "\nfc main() ! {\n    fix t = spawn all_of_it()\n    try t.wait()\n}\n";
        fs::write(&to, text + main).unwrap();
        for e in ["out", "in", "exit"] {
            let _ = fs::copy(from.with_extension(e), to.with_extension(e));
        }
        jobs.push((name.to_string(), to));
    }
    let bad: Vec<String> = parallel(&jobs, |_, p| native_only(p, &dir))
        .into_iter()
        .filter_map(|(n, r)| r.err().map(|e| format!("{n}: {e}")))
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// `--interp` drops an owner that a view borrowed later than a native program does. For
/// the programs in `tests/late_drop`, `.out` holds the correct output and `.interp` what
/// `--interp` prints today, so a change in either one fails here.
#[test]
fn late_drops() {
    let dir = root().join("target/late-drop");
    let mut count = 0;
    for p in sorted_entries(&root().join("tests/late_drop")) {
        if p.extension().is_none_or(|e| e != "zex") {
            continue;
        }
        count += 1;
        native_only(&p, &dir).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let out = zex().args(["run", "--interp"]).arg(&p).guarded().unwrap();
        let want = read(&p.with_extension("interp")).expect("missing .interp file");
        check_output(&out, &want, 0, None)
            .unwrap_or_else(|e| panic!("--interp: {}: {e}", p.display()));
    }
    assert!(count > 0, "no program in tests/late_drop");
}

/// clang must vectorize the loop in the function `kernel` of every
/// `tests/native/vectorize_*` program.
#[test]
fn vectorized() {
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let version = Command::new(&cc).arg("--version").guarded().unwrap();
    if !String::from_utf8_lossy(&version.stdout).contains("clang") {
        return;
    }
    let dir = root().join("target/vectorized");
    for p in sorted_entries(&root().join("tests/native")) {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        if !name.starts_with("vectorize_") || p.extension().is_none_or(|x| x != "zex") {
            continue;
        }
        let built = zex()
            .args(["build", "--release"])
            .arg(&p)
            .env("ZEX_TARGET_DIR", &dir)
            .guarded()
            .unwrap();
        assert!(built.status.success(), "{name} does not build");
        let exe = PathBuf::from(String::from_utf8_lossy(&built.stdout).trim());
        let c = gen_dir(&exe).join("program.c");
        let out = Command::new(&cc)
            .args(["-std=c11", "-O3", "-fexceptions", "-fno-strict-aliasing"])
            .args(["-mllvm", "-unroll-threshold=400"])
            .args(["-DZX_RELEASE", "-Rpass=loop-vectorize", "-c", "-o"])
            .arg(dir.join("vectorized.o"))
            .arg(&c)
            .guarded()
            .unwrap();
        let remarks = String::from_utf8_lossy(&out.stderr);
        let text = read(&c).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        let start = lines
            .iter()
            .position(|l| l.contains("_kernel(") && l.ends_with('{'))
            .expect("a function named `kernel`");
        let end = start + lines[start..].iter().position(|l| *l == "}").unwrap();
        let found = remarks
            .lines()
            .filter(|l| l.contains("vectorized loop"))
            .filter_map(|l| l.split(':').nth(1)?.parse::<usize>().ok())
            .any(|n| start < n && n <= end);
        assert!(found, "{name}: the loop is not vectorised\n{remarks}");
    }
}

/// A small number for the current thread, assigned from 0 on first use.
fn thread_number() -> usize {
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    thread_local!(static MINE: usize = NEXT.fetch_add(1, Ordering::Relaxed));
    MINE.with(|m| *m)
}

/// Runs `f` on every job, `common::jobs()` at a time.
fn parallel<T: Send>(
    jobs: &[(String, PathBuf)],
    f: impl Fn(&str, &Path) -> T + Sync,
) -> Vec<(String, T)> {
    let next = std::sync::atomic::AtomicUsize::new(0);
    let done = std::sync::Mutex::new(Vec::new());
    std::thread::scope(|s| {
        for _ in 0..common::jobs() {
            s.spawn(|| loop {
                let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                let Some((n, p)) = jobs.get(i) else { break };
                let r = f(n, p);
                done.lock().unwrap().push((i, n.clone(), r));
            });
        }
    });
    let mut v = done.into_inner().unwrap();
    v.sort_by_key(|x| x.0);
    v.into_iter().map(|(_, n, r)| (n, r)).collect()
}

/// `tests/native-pending.txt`: program names, each with what is wrong. An entry
/// without a reason must be a program the compiler says it can't build yet, not
/// one that builds and misbehaves.
fn native_pending() -> BTreeMap<String, String> {
    read(&root().join("tests/native-pending.txt"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(|l| l.split_once(": ").unwrap_or((l, "")))
        .map(|(n, why)| (n.to_string(), why.to_string()))
        .collect()
}

/// Every program in `tests/run`, natively (see the top of this file).
#[test]
fn native_tests() {
    let filt = filter();
    let mut jobs = Vec::new();
    for p in sorted_entries(&root().join("tests/run")) {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        let wanted = p.extension().is_some_and(|e| e == "zex")
            || (p.is_dir() && !p.join("test.args").exists());
        if wanted && filt.as_ref().is_none_or(|f| name.contains(f.as_str())) {
            jobs.push((name, p));
        }
    }
    let jobs = of_shard("native_tests", jobs, |x| &x.0);
    let dir = root().join("target/native-tests");
    // Run one build per directory alone first. If `target/` was left by an
    // older zex, the first build clears it while the others wait and print
    // "zex waits: …" on stderr. That is correct behaviour, but here the extra
    // line would count as a difference from the interpreter. `m5_trust.rs`
    // tests the message itself. The result of this build is ignored, because
    // the program is built again below.
    for (name, flags, _) in BUILDS {
        if let Some((_, p)) = jobs.iter().find(|(_, p)| wanted_build(name, p)) {
            let first = zex()
                .arg("build")
                .args(*flags)
                .arg(p)
                .env("ZEX_TARGET_DIR", dir.join(name))
                .output();
            assert!(first.is_ok(), "{first:?}");
        }
    }
    let results = parallel(&jobs, |_, p| native_program(p, &dir));
    // `Ok(false)`: nothing to build, so nothing was checked.
    let checked = results
        .iter()
        .filter(|(_, r)| !matches!(r, Ok(false)))
        .count();
    some_checked(filt.as_deref(), jobs.len(), checked, "tests/run");
    let pending = native_pending();
    let mut bad = Vec::new();
    for (name, r) in &results {
        match (r, pending.get(name).map(|r| !r.is_empty())) {
            (Err(_), Some(true)) | (Ok(_), None) => {}
            (Err(e), Some(false)) if e.contains("unsupported: ") => {}
            (Err(e), _) => bad.push(format!("{name}: {e}")),
            (Ok(_), Some(_)) => bad.push(format!(
                "{name}: passes now; take it off tests/native-pending.txt"
            )),
        }
    }
    for n in pending.keys() {
        if !root().join("tests/run").join(n).exists() {
            bad.push(format!(
                "{n}: in tests/native-pending.txt but not in tests/run"
            ));
        }
    }
    assert!(
        bad.is_empty(),
        "{} of {} native programs:\n\n{}",
        bad.len(),
        results.len(),
        bad.join("\n\n")
    );
}

/// Building a package writes to its `target/`; `zex clean` removes that
/// and only what zex made; `zex doctor` recognizes the machine the
/// tests run on. An unchanged program isn't compiled again, and every
/// kind of change is noticed.
#[test]
fn unchanged() {
    let dir = std::env::temp_dir().join(format!("zex-unchanged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("p/src")).unwrap();
    let src = |name: &str, text: &str| std::fs::write(dir.join("p").join(name), text).unwrap();
    src("zex.toml", "[package]\nname = \"p\"\n");
    src(
        "src/main.zex",
        "import app.m\nfc main() {\n    fix unused = 1\n    print(m.f())\n}\n",
    );
    src(
        "src/m.zex",
        "pub fc f(): int { 1 }\ntest \"tab\\t\" { assert(f() > 0) }\n",
    );
    let go = |args: &[&str]| {
        let o = zex()
            .current_dir(&dir)
            .env_remove("ZEX_TARGET_DIR")
            .args(args)
            .guarded()
            .unwrap();
        let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
        (text(&o.stdout), text(&o.stderr))
    };
    let first = go(&["run", "p"]);
    let gen = gen_dir(&dir.join("p/target/debug/p"));
    let (front, c) = (gen.join("front.txt"), gen.join("program.c"));
    assert_eq!(first.0, "1\n");
    assert!(first.1.contains("W0002"), "{}", first.1);
    assert!(front.is_file());

    // With the generated C deleted, only a real build would bring it back.
    std::fs::remove_file(&c).unwrap();
    assert_eq!(go(&["run", "p"]), first);
    assert!(!c.exists());

    src(
        "src/m.zex",
        "pub fc f(): int { 2 }\ntest \"tab\\t\" { assert(f() > 0) }\n",
    );
    assert_eq!(go(&["run", "p"]).0, "2\n");
    assert!(c.exists());

    // Replace the executable, then change the manifest.
    std::fs::write(dir.join("p/target/debug/p"), "#!/bin/sh\necho other\n").unwrap();
    assert_eq!(go(&["run", "p"]).0, "2\n");
    std::fs::remove_file(&c).unwrap();
    src("zex.toml", "[package]\nname = \"p\"\nunsafe = \"deny\"\n");
    assert_eq!(go(&["run", "p"]).0, "2\n");
    assert!(c.exists());

    // Test names survive a cached build, and a new file adds its own tests.
    let one = go(&["test", "p"]).0;
    assert!(one.contains("m :: tab"), "{one}");
    assert!(go(&["test", "p"]).0.contains("1 passed"));
    src("src/n.zex", "test \"new\" { assert(false) }\n");
    let two = go(&["test", "p"]).0;
    assert!(two.contains("1 passed, 1 failed"), "{two}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A program that starts no thread and no task must pay nothing for them. The C
/// generated for every program in `tests/run` and `bench/zex`, always for the
/// same target regardless of the host, must match the hash in
/// `tests/generated-c.txt`. After an intended change to the C, `ZEX_UPDATE_C=1`
/// rewrites that file; say why in the commit.
#[test]
fn generated_c_is_the_same() {
    let list = root().join("tests/generated-c.txt");
    let mut jobs = Vec::new();
    for dir in ["tests/run", "bench/zex"] {
        for p in sorted_entries(&root().join(dir)) {
            if p.extension().is_some_and(|x| x == "zex") {
                let name = format!("{dir}/{}", p.file_name().unwrap().to_string_lossy());
                for mode in ["debug", "release"] {
                    jobs.push((format!("{mode} {name}"), PathBuf::from(&name)));
                }
            }
        }
    }
    let jobs = of_shard("generated_c_is_the_same", jobs, |x| &x.0);
    let hashes = parallel(&jobs, |id, p| {
        let mut cmd = zex();
        cmd.args(["build", "--emit", "c", "--target", "linux-arm64"]);
        if id.starts_with("release") {
            cmd.arg("--release");
        }
        let out = cmd.arg(p).current_dir(root()).guarded().unwrap();
        // Drop positions inside `lib/`, such as `"<alloc.block>:202:5"` and `#line 202
        // "<alloc.block>"`: an extra line there doesn't change the program.
        let text = String::from_utf8_lossy(&out.stdout);
        let mut c = String::with_capacity(text.len());
        for l in text.lines() {
            if l.starts_with("#line ") && l.contains("\"<") {
                continue;
            }
            for (i, part) in l.split(">:").enumerate() {
                if i == 0 {
                    c.push_str(part);
                    continue;
                }
                c.push('>');
                c.push_str(part.trim_start_matches(|x: char| x.is_ascii_digit() || x == ':'));
            }
            c.push('\n');
        }
        // FNV-1a is enough: we only need to notice a change.
        let hash = c.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        });
        assert!(out.status.success() || out.stdout.is_empty(), "{id}");
        (out.status.success(), hash)
    });
    let now: String = hashes
        .iter()
        .filter(|(_, (ok, _))| *ok)
        .map(|(id, (_, h))| format!("{h:016x} {id}\n"))
        .collect();
    let part = common::shard();
    if common::rewrites("ZEX_UPDATE_C") {
        assert!(part.1 == 1, "ZEX_UPDATE_C needs all programs");
        assert!(now.lines().count() > 700, "{}", now.lines().count());
        std::fs::write(&list, now).unwrap();
        return;
    }
    let was = read(&list).unwrap_or_default();
    assert!(was.lines().count() > 700, "{}", was.lines().count());
    // Each line is a hash and a name. Keep the ones recorded for this shard.
    let was: Vec<&str> = (was.lines())
        .filter(|l| {
            let name = l.split_once(' ').map_or("", |l| l.1);
            common::in_shard(name, part)
        })
        .collect();
    let is: std::collections::BTreeSet<_> = now.lines().collect();
    let changed: Vec<_> = was.iter().copied().filter(|l| !is.contains(l)).collect();
    assert!(
        changed.is_empty() && was.len() == is.len(),
        "the C of {} programs changed ({} recorded, {} now):\n{}",
        changed.len(),
        was.len(),
        is.len(),
        changed.join("\n")
    );
}

#[test]
fn build_clean_doctor() {
    let dir = std::env::temp_dir().join(format!("zex_build_{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let run = |args: &[&str]| {
        let out = zex()
            .args(args)
            .current_dir(&dir)
            .env_remove("ZEX_TARGET_DIR")
            .guarded()
            .unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).into_owned(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    assert_eq!(run(&["new", "app"]).0, Some(2));
    assert_eq!(run(&["new", "shop"]).0, Some(0));
    let (code, exe, err) = run(&["build", "shop"]);
    assert_eq!(
        (code, exe.as_str()),
        (Some(0), "shop/target/debug/shop\n"),
        "{err}"
    );
    let out = Command::new(dir.join(exe.trim())).guarded().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "Hello, Zex!\n");

    let (code, out, err) = run(&["build", "--target", "toaster", "shop"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert!(err.contains("unknown target `toaster`"), "{err}");

    assert_eq!(run(&["clean", "shop"]).0, Some(0));
    assert!(!dir.join("shop/target").exists() && dir.join("shop/src").exists());
    assert_eq!(run(&["clean", "shop"]).1, "nothing to remove\n");
    fs::create_dir_all(dir.join("shop/target/mine")).unwrap();
    assert_eq!(run(&["build", "shop"]).0, Some(0));
    let (code, out, err) = run(&["clean", "shop"]);
    assert_eq!(code, Some(0), "{err}");
    assert!(out.contains("stays: zex did not make it"), "{out}");
    assert!(dir.join("shop/target/mine").exists());
    assert!(!dir.join("shop/target/debug").exists());

    // Several programs, then a package with only a library.
    let src = dir.join("shop/src");
    fs::create_dir_all(src.join("bin")).unwrap();
    fs::write(src.join("bin/pay.zex"), "fc main() { print(\"paid\") }\n").unwrap();
    let exes = "shop/target/debug/shop\nshop/target/debug/pay\n";
    assert_eq!(run(&["build", "shop"]).1, exes);
    assert_eq!(run(&["run", "shop"]).1, "Hello, Zex!\n");
    assert_eq!(run(&["run", "--bin", "pay", "shop"]).1, "paid\n");
    let (code, _, err) = run(&["run", "--bin", "sell", "shop"]);
    assert_eq!(code, Some(2));
    assert!(err.contains("there are `shop`, `pay`"), "{err}");
    assert_eq!(run(&["new", "--lib", "parts"]).0, Some(0));
    let (code, out, _) = run(&["build", "parts"]);
    assert_eq!((code, out.as_str()), (Some(0), ""));
    assert_eq!(run(&["run", "parts"]).0, Some(2));
    assert!(run(&["test", "parts"])
        .1
        .ends_with("1 passed, 0 failed, 0 skipped\n"));

    let (code, out, _) = run(&["doctor"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.lines().next().unwrap().contains(" ok "), "{out}");
    // Building for this machine needs only its C compiler.
    let here = out.lines().find(|l| l.contains("this machine"));
    assert!(here.is_some_and(|l| l.contains(" ok ")), "{out}");
    assert!(!dir.join("target").exists());
    let _ = fs::remove_dir_all(&dir);
}

/// A test that fails because no port is free reports how many sockets were in use.
#[test]
fn no_port_tells_the_sockets() {
    // Keep one open so the count isn't zero.
    let _open = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let failed = |err: &str| {
        let out = std::process::Output {
            status: Default::default(),
            stdout: Vec::new(),
            stderr: err.into(),
        };
        check_output(&out, "ok\n", 0, None).unwrap_err()
    };
    for m in [
        "Can't assign requested address (os error 49)",
        "Cannot assign requested address",
        "Address already in use",
    ] {
        let e = failed(m);
        let n = e.split("the machine has ").nth(1);
        let n = n.and_then(|t| t.split(' ').next()?.parse::<i32>().ok());
        assert!(n > Some(0), "{e}");
    }
    assert!(!failed("connection refused").contains("TIME_WAIT"));
}

#[test]
fn fail_tests() {
    let dir = root().join("tests/fail");
    let filt = filter();
    let mut jobs = Vec::new();
    for p in sorted_entries(&dir) {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let wanted = p.is_dir() || p.extension().is_some_and(|e| e == "zex");
        if wanted && filt.as_ref().is_none_or(|f| name.contains(f.as_str())) {
            let end = if p.is_dir() { "/" } else { ".zex" };
            jobs.push((format!("{name}{end}"), p));
        }
    }
    some_checked(filt.as_deref(), jobs.len(), jobs.len(), dir.display());
    let jobs = of_shard("fail_tests", jobs, |x| &x.0);
    let count = jobs.len();
    let failures: Vec<String> = parallel(&jobs, |_, p| fail_file(p))
        .into_iter()
        .filter_map(|(n, r)| r.err().map(|e| format!("{n}: {e}")))
        .collect();
    if !failures.is_empty() {
        panic!(
            "{} of {count} fail tests failed:\n\n{}",
            failures.len(),
            failures.join("\n\n")
        );
    }
}

/// The programs in `tests/attack` (see the top of this file).
#[test]
fn attack_tests() {
    let filt = filter();
    let dir = root().join("target/attack");
    let mut jobs = Vec::new();
    for p in sorted_entries(&root().join("tests/attack")) {
        let group = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        let dir = dir.join(&group);
        fs::create_dir_all(&dir).unwrap();
        for part in text.split("//# ").skip(1) {
            let (name, rest) = part.split_once('\n').unwrap_or((part, ""));
            let full = format!("{group}/{name}");
            if filt.as_ref().is_some_and(|f| !full.contains(f.as_str())) {
                continue;
            }
            let (mut src, mut out, mut err) = (String::new(), String::new(), String::new());
            let (mut exit, mut native, mut refused) = ("0", false, None);
            for l in rest.lines() {
                if let Some(l) = l.strip_prefix("//refused ") {
                    refused = Some(l);
                } else if let Some(l) = l.strip_prefix("//! ") {
                    err += &format!("{l}\n");
                } else if let Some(l) = l.strip_prefix("//> ") {
                    out += &format!("{l}\n");
                } else if let Some(l) = l.strip_prefix("//exit ") {
                    exit = l;
                } else if l == "//native" {
                    native = true;
                } else {
                    src += &format!("{l}\n");
                }
            }
            let at = dir.join(name);
            let put = |ext: &str, s: &str| fs::write(at.with_extension(ext), s).unwrap();
            for ext in ["err", "out", "exit", "native", "refused"] {
                let _ = fs::remove_file(at.with_extension(ext));
            }
            put("zex", &src);
            if err.is_empty() {
                put("out", &out);
                put("exit", exit);
                if native {
                    put("native", "");
                }
                if let Some(r) = refused {
                    put("refused", r);
                }
            } else {
                put("err", &err);
            }
            jobs.push((full, at.with_extension("zex")));
        }
    }
    some_checked(filt.as_deref(), jobs.len(), jobs.len(), "tests/attack");
    let jobs = of_shard("attack_tests", jobs, |x| &x.0);
    let one = |p: &Path| {
        if p.with_extension("err").exists() {
            return fail_file(p);
        }
        if !p.with_extension("native").exists() {
            run_file(p)?;
        }
        // One folder per thread. A folder per program would recompile the runtime and
        // repeat the stack probe checks every time; a single shared folder would make
        // the threads wait for each other.
        let built = dir.join("built").join(thread_number().to_string());
        native_only_in(p, &built, attack_builds())
    };
    let bad: Vec<String> = parallel(&jobs, |_, p| one(p))
        .into_iter()
        .filter_map(|(n, r)| r.err().map(|e| format!("{n}: {e}")))
        .collect();
    assert!(
        bad.is_empty(),
        "{} of {}:\n\n{}",
        bad.len(),
        jobs.len(),
        bad.join("\n\n")
    );
}

/// `(code, "line:col", is_error)` of every diagnostic in rendered output.
fn parse_diags(stderr: &str) -> Vec<(String, String, bool)> {
    let mut v = Vec::new();
    let mut pending: Option<(String, bool)> = None;
    for line in stderr.lines() {
        let (is_err, rest) = if let Some(r) = line.strip_prefix("error[") {
            (true, r)
        } else if let Some(r) = line.strip_prefix("warning[") {
            (false, r)
        } else {
            if let Some((code, is_err)) = pending.take() {
                let t = line.trim_start();
                if let Some(loc) = t.strip_prefix("--> ") {
                    let mut parts = loc.rsplitn(3, ':');
                    let col = parts.next().unwrap_or("");
                    let ln = parts.next().unwrap_or("");
                    v.push((code, format!("{ln}:{col}"), is_err));
                } else {
                    pending = Some((code, is_err));
                }
            }
            continue;
        };
        if let Some(end) = rest.find(']') {
            pending = Some((rest[..end].to_string(), is_err));
        }
    }
    v
}

fn fail_file(p: &Path) -> Result<(), String> {
    let spec_path = if p.is_dir() {
        p.join("expected.err")
    } else {
        p.with_extension("err")
    };
    let spec = read(&spec_path).ok_or("missing expected errors file")?;
    let expected: BTreeSet<(String, String)> = spec
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#') && !l.starts_with("> "))
        .filter(|l| !l.starts_with("! "))
        .map(|l| {
            let mut it = l.split_whitespace();
            (
                it.next().unwrap_or("").to_string(),
                it.next().unwrap_or("").to_string(),
            )
        })
        .collect();
    let strict = p.to_string_lossy().ends_with("_strict.zex");
    let out = zex()
        .arg("check")
        .args(strict.then_some("--strict"))
        .arg(p)
        .guarded()
        .map_err(|e| e.to_string())?;
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let got = parse_diags(&stderr);
    let mut problems = Vec::new();
    for text in spec.lines().filter_map(|l| l.strip_prefix("> ")) {
        if !stderr.contains(text) {
            problems.push(format!("does not say: {text}"));
        }
    }
    for text in spec.lines().filter_map(|l| l.strip_prefix("! ")) {
        if stderr.contains(text) {
            problems.push(format!("says: {text}"));
        }
    }
    for (c, l) in &expected {
        if !got.iter().any(|(gc, gl, _)| gc == c && gl == l) {
            problems.push(format!("missing {c} {l}"));
        }
    }
    // An empty spec (not even a `#` line) means the program is clean: no
    // errors, no warnings and nothing else on stderr.
    let clean = spec.trim().is_empty();
    for (c, l, is_err) in &got {
        if (*is_err || clean) && !expected.contains(&(c.clone(), l.clone())) {
            problems.push(format!("unexpected {c} {l}"));
        }
    }
    let code = out.status.code().unwrap_or(-1);
    let any_err = expected.iter().any(|(c, _)| c.starts_with('E'));
    if any_err && code != 2 {
        problems.push(format!("exit code {code}, expected 2"));
    }
    if clean && code != 0 {
        problems.push(format!("exit code {code}, expected 0"));
    }
    if clean && !stderr.trim().is_empty() {
        problems.push("the spec is empty, but zex wrote to stderr".to_string());
    }
    if stderr.contains("panicked at") {
        problems.push("zex itself panicked".to_string());
    }
    // `zex build` must report the same E0439 as
    // `zex check`, at the same place.
    let limits: Vec<&(String, String)> = expected.iter().filter(|(c, _)| c == "E0439").collect();
    if problems.is_empty() && !limits.is_empty() && !p.is_dir() {
        let built = zex()
            .arg("build")
            .arg(p)
            .env("ZEX_TARGET_DIR", root().join("target/limit-build"))
            .guarded()
            .map_err(|e| e.to_string())?;
        let berr = String::from_utf8_lossy(&built.stderr).to_string();
        let bgot = parse_diags(&berr);
        for (c, l) in limits {
            if !bgot.iter().any(|(gc, gl, _)| gc == c && gl == l) {
                problems.push(format!("`zex build` does not say {c} {l}\n{berr}"));
            }
        }
        if built.status.code() != Some(2) {
            problems.push(format!("`zex build` exit {:?}", built.status.code()));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!("{}\n--- stderr\n{stderr}", problems.join("\n")))
    }
}

/// The compiler must never panic: odd, empty, truncated and deeply nested
/// inputs give diagnostics (exit 2) or run normally (exit 0).
#[test]
fn robustness() {
    let dir = std::env::temp_dir().join(format!("zex_robust_{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let nest = |open: &str, mid: &str, close: &str, n: usize| {
        format!(
            "fc main() {{ print({}{mid}{}) }}\n",
            open.repeat(n),
            close.repeat(n)
        )
    };
    let mut cases: Vec<(String, Vec<u8>)> = vec![
        ("empty".into(), Vec::new()),
        ("newline".into(), b"\n".to_vec()),
        ("bom".into(), b"\xef\xbb\xbf".to_vec()),
        ("nul".into(), b"\x00fn\x00".to_vec()),
        (
            "invalid utf8".into(),
            b"fc main() { print(\"\xff\xfe\") }".to_vec(),
        ),
        ("parens".into(), nest("(", "1", ")", 1000).into_bytes()),
        (
            "open parens".into(),
            format!("fc main() {{ print({}", "(".repeat(1000)).into_bytes(),
        ),
        ("lists".into(), nest("[", "1", "]", 1000).into_bytes()),
        ("negations".into(), nest("-", "1", "", 2000).into_bytes()),
        (
            "long sum".into(),
            format!("fc main() {{ print(1{}) }}\n", " + 1".repeat(5000)).into_bytes(),
        ),
        (
            "blocks".into(),
            format!(
                "fc main() {}{{}}{}\n",
                "{ if true ".repeat(500),
                "}".repeat(500)
            )
            .into_bytes(),
        ),
        (
            "nested types".into(),
            format!(
                "fc f(x: {}int{}) {{}}\nfc main() {{}}\n",
                "List<".repeat(1000),
                ">".repeat(1000)
            )
            .into_bytes(),
        ),
        (
            "strings".into(),
            format!(
                "fc main() {{ print({}1{}) }}\n",
                "\"{".repeat(500),
                "}\"".repeat(500)
            )
            .into_bytes(),
        ),
        ("unterminated".into(), b"fc main() { print(\"{{{{".to_vec()),
        (
            "bidi".into(),
            "fc main() { fix x = 1 \u{202e} }\n".as_bytes().to_vec(),
        ),
        (
            "emoji".into(),
            "fc main() { fix 🙂 = 1 }\n".as_bytes().to_vec(),
        ),
    ];
    let sample = "type P {\n    x: int\n}\nfc main() ! {\n    fix p = P(x: 1)\n    match p.x { 1 -> print(\"{p.x:>4}\"), _ -> {} }\n    fix v = \"chào\".len()\n    print(v)\n}\n";
    // Every prefix of a real program, including ones that split a character.
    for i in 0..=sample.len() {
        cases.push((format!("prefix {i}"), sample.as_bytes()[..i].to_vec()));
    }
    let mut bad = Vec::new();
    for (name, src) in &cases {
        let f = dir.join("case.zex");
        fs::write(&f, src).unwrap();
        let mut runs = true;
        for cmd in [&["check"][..], &["run", "--interp"], &["run"]] {
            // Building every broken input again would test nothing new.
            if !runs && cmd.len() == 1 && cmd[0] == "run" {
                continue;
            }
            let out = zex()
                .args(cmd)
                .arg(&f)
                .env("ZEX_TARGET_DIR", dir.join("target"))
                .guarded()
                .unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            let code = out.status.code();
            runs = code == Some(0);
            if !matches!(code, Some(0) | Some(2))
                || err.contains("panicked")
                || err.contains("internal error")
            {
                bad.push(format!("{name} ({cmd:?}): exit {code:?}\n{err}"));
            }
        }
    }
    let _ = fs::remove_dir_all(&dir);
    assert!(bad.is_empty(), "zex misbehaved on:\n{}", bad.join("\n"));
}

/// Overflow checks. A debug build has them everywhere. A release build
/// omits them in `lib/` functions marked `@no_overflow`. Arithmetic
/// written in the program itself keeps its check, even where the library
/// calls that code, unless the compiler has proven that it can't
/// overflow. Such a proof only removes the check; it is never passed on
/// to the C compiler as an assumption.
#[test]
fn overflow_tests() {
    let dir = std::env::temp_dir().join(format!("zex-overflow-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("sums.zex");
    std::fs::write(
        &src,
        "fc main() {
    var xs: List<int> = []
    loop i in 0..9 {
        xs.push(
            i * 5)
    }
    xs.sort_by(fc(a, b) {
        b - a
    })
    fix m = {\"a\": xs.len()}
    fix ys = xs.map(fc(x) {
        x + 7
    })
    print(\"{m} {ys}\".split(\",\").map(fc(p) { p.trim() }).to_list())
}
",
    )
    .unwrap();
    for (flags, release) in [(&["build"][..], false), (&["build", "--release"], true)] {
        let o = zex()
            .args(flags)
            .arg(&src)
            .env("ZEX_TARGET_DIR", &dir)
            .guarded()
            .unwrap();
        assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
        let exe = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
        let c: String = sorted_entries(&gen_dir(&exe))
            .iter()
            .filter(|p| p.extension().is_some_and(|x| x == "c" || x == "h"))
            .filter_map(|p| read(p))
            .collect();
        // Our own range proofs must not be handed to the C compiler as assumptions.
        let told = c.lines().filter(|l| l.contains("__builtin_unreachable"));
        assert_eq!(told.count(), 1, "more than in `zx_count` of the runtime");
        let (mut own, mut marked) = (Vec::new(), 0);
        for at in c.split("zx_panic_overflow(\"").skip(1) {
            let mut at = at.split(['"', ':']);
            let (file, line) = (at.next().unwrap(), at.next().unwrap());
            let line: usize = line.parse().unwrap();
            let Some(module) = file.strip_prefix('<') else {
                own.push(line);
                continue;
            };
            let path = format!("lib/{}.zex", module.trim_end_matches('>').replace('.', "/"));
            let Some(text) = read(&root().join(path)) else {
                continue;
            };
            let lines: Vec<&str> = text.lines().collect();
            let is_fn = |l: &&str| l.trim_start().starts_with("fc ") || l.contains(" fc ");
            let f = (0..line).rev().find(|i| is_fn(&lines[*i])).unwrap();
            let notes = lines[..f].iter().rev();
            if notes
                .take_while(|l| l.trim_start().starts_with('@'))
                .any(|l| l.trim() == "@no_overflow")
            {
                assert!(!release, "{file}:{line} has a test");
                marked += 1;
            }
        }
        own.sort();
        own.dedup();
        // `i * 5` is at most 40.
        assert_eq!(own, if release { &[8, 12][..] } else { &[5, 8, 12] });
        assert!(release || marked > 20, "{marked}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Which overflow checks a release build removes because they can never fire,
/// and which similar-looking ones it must keep. Each line with arithmetic
/// states how many of its checks remain.
#[test]
fn overflow_proofs() {
    let dir = std::env::temp_dir().join(format!("zex-proofs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("proofs.zex");
    let text = "import std.env

fc place(i: int, j: int): int {
    fix a = (i + j) *                          // 1
        (i + j + 1)                            // 0
    a / 2 + i + 1                              // 0
}

fc sums(xs: List<int>, n: int): int {
    var s = 0
    loop i in 0..xs.len() { s = s ^ (i + 1) }  // 0
    loop i in 0..n { s = s ^ (i + 1) }         // 0
    loop i in 0..=n { s = s ^ (i + 1) }        // 1
    loop i in 0..n { s = s ^ (i + 2) }         // 1
    loop i in 0..n { s += i }                  // 1
    loop i in 0..xs.len() {
        loop j in 0..i { s = s ^ place(i, j) }
    }
    s
}

fc counts(xs: List<int>, k: u8, w: i32): int {
    var (i, j) = (0, xs.len() - 1)             // 0
    loop i < j {
        i += 1                                 // 0
        j -= 1                                 // 0
    }
    var r = 0
    loop x in xs { r = (r * 31 + x % 100) % 1_000_003 }  // 0
    fix b = k.to_int() * 1000 + 7              // 0
    fix c = k + 1                              // 1
    if k < 255 && w > 0 {
        r = r ^ (k + 1).to_int()               // 0
        r = r ^ (w - 1).to_int()               // 0
        r = r ^ (w + 1).to_int()               // 1
    }
    fix d = w.to_int() * w.to_int() - w.to_int()         // 0
    fix e = match i { 3 -> i * 5, 4..=9 -> i * 7, _ -> 0 }  // 0
    if j > 0 || b < d { r = r ^ (j + 1) }      // 1
    r ^ b ^ c.to_int() ^ d ^ e
}

fc main() ! {
    fix n = try env.args()[0].to_int()
    fix xs = [n, 2, 3]
    fix w = (try env.args()[1].to_int()).to_i32()        // 2
    print(sums(xs, n) + counts(xs, n.to_u8(), w))        // 3
}
";
    std::fs::write(&src, text).unwrap();
    let o = zex()
        .args(["build", "--release"])
        .arg(&src)
        .env("ZEX_TARGET_DIR", &dir)
        .guarded()
        .unwrap();
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let exe = PathBuf::from(String::from_utf8_lossy(&o.stdout).trim());
    let c: String = sorted_entries(&gen_dir(&exe))
        .iter()
        .filter(|p| p.extension().is_some_and(|x| x == "c"))
        .filter_map(|p| read(p))
        .collect();
    let mut wrong = Vec::new();
    for (i, l) in text.lines().enumerate() {
        let want = l.rsplit_once("// ").map_or(0, |x| x.1.parse().unwrap());
        let at = format!("proofs.zex:{}:", i + 1);
        let calls = c.lines().filter(|l| l.contains("zx_panic_overflow(\""));
        let left = calls.filter(|l| l.contains(&at)).count();
        if left != want {
            wrong.push(format!("{left} tests are left in line {}: {l}", i + 1));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn main_only_for_run() {
    let file = root().join("tests/run/s09_no_main.zex");
    let mut failures = Vec::new();
    for cmd in ["check", "test"] {
        let out = zex().arg(cmd).arg(&file).guarded().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        if out.status.code() != Some(0) || err.contains("error") {
            failures.push(format!("zex {cmd}: exit {:?}\n{err}", out.status.code()));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// A test that ends the program counts as failed, and the remaining tests still
/// run. The interpreter rejects what it can't execute.
#[test]
fn tests_that_stop() {
    let dir = native_dir(Path::new("stops"));
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("stops.zex");
    let src = r#"
type Loud: Drop {
    n: int

    fc drop(mut self) { panic("in drop {self.n}") }
}
extern "C" { fc exit(code: i32): never }
fc deep(n: int): int { if n == 0 { 0 } else { deep(n + 1) + 1 } }

test "one" { print("1") }
test "deep" { print(deep(1)) }
test "two panics" {
    fix _a = Loud(n: 1)
    fix _b = Loud(n: 2)
}
test "ends" { unsafe { exit(3) } }
test "last" { print("2") }
"#;
    fs::write(&file, src).unwrap();
    let run = |args: &[&str]| {
        let out = zex()
            .args(args)
            .arg("stops.zex")
            .current_dir(&dir)
            .env("ZEX_TARGET_DIR", "target")
            .guarded()
            .unwrap();
        (
            out.status.code(),
            normalize(&String::from_utf8_lossy(&out.stdout)),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let (code, out, err) = run(&["test"]);
    let want = "\
1
ok    stops :: one (3ms)
FAIL  stops :: deep
      stack overflow
      at stops.zex:11:6
FAIL  stops :: two panics
      in drop 2
      at stops.zex:5:25
FAIL  stops :: ends
      the test ended the program (exit status: 3)
      at stops.zex:16:6
2
ok    stops :: last (3ms)
2 passed, 3 failed, 0 skipped
";
    assert_eq!((code, out.as_str()), (Some(1), want), "{err}");
    assert!(err.contains("panic while unwinding: in drop 1"), "{err}");
    let (code, out, err) = run(&["test", "--interp"]);
    assert_eq!((code, out.as_str()), (Some(2), ""));
    assert_eq!(err.matches("error[E0909]").count(), 2, "{err}");
}

/// Tasks whose regions stay alive report at the same moment: every report must be whole and
/// none may be lost. Their order isn't fixed, so we count lines.
#[test]
fn reports_of_many_tasks() {
    const TASKS: usize = 8;
    let dir = native_dir(Path::new("reports"));
    fs::create_dir_all(&dir).unwrap();
    let mut src = String::from(
        "import std.mem\nimport std.rt\nimport std.sync.{Atomic}\n\nfc main() {}\n\n\
         fc meet(here: shared Atomic<int>) {\n    here.add(1)\n    \
         loop here.load() < 8 { rt.yield_now() }\n}\n",
    );
    let mut places = Vec::new();
    for k in 0..TASKS {
        src += &format!(
            "fc keeps_{k}(here: shared Atomic<int>): int {{\n    var xs: [str] = []\n    {{\n        \
             fix a = mem.Arena(mem.heap())\n        \
             with allocator(a) {{ xs.push(\"y{{here.load()}}\") }}\n        meet(here)\n    }}\n    \
             xs.len()\n}}\n"
        );
        places.push(
            src[..src.find(&format!("fc keeps_{k}(")).unwrap()]
                .lines()
                .count()
                + 5,
        );
    }
    let rounds = 5;
    for i in 0..rounds {
        src += &format!(
            "test \"together {i}\" {{\n    fix here = shared Atomic(0)\n    var ts: [Task<int>] = []\n"
        );
        for k in 0..TASKS {
            src +=
                &format!("    fix h{k} = here.clone()\n    ts.push(spawn {{ keeps_{k}(h{k}) }})\n");
        }
        src += "    var n = 0\n    loop t in own ts { n += t.wait() else 0 }\n    assert_eq(n, 8)\n}\n";
    }
    fs::write(dir.join("reports.zex"), src).unwrap();
    let out = zex()
        .args(["test", "reports.zex"])
        .current_dir(&dir)
        .env("ZEX_TARGET_DIR", "target")
        .guarded()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), Some(1), "{text}");
    assert!(text.ends_with("0 passed, 5 failed, 0 skipped\n"), "{text}");
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    let head = "values outlive the region they are in, so it stays in memory: 2 blocks";
    for at in places {
        let place = format!("made at reports.zex:{at}");
        let whole = lines
            .windows(3)
            .filter(|w| w[0] == head && w[1].ends_with(&place) && w[2].starts_with("= help: "))
            .count();
        assert_eq!(whole, rounds, "{place}\n{text}");
    }
}

/// C helper: a detached thread that calls `f` after `ns` nanoseconds.
const LEFT_C: &str = r#"#define _POSIX_C_SOURCE 200809L
#include <fcntl.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#include <sys/stat.h>

typedef struct later {
    void (*f)(void);
    int64_t ns;
} later;

static int64_t now(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (int64_t)t.tv_sec * 1000000000 + t.tv_nsec;
}

static void *run(void *p) {
    later l = *(later *)p;
    for (int64_t at = now() + l.ns; now() < at;) {
    }
    l.f();
    return 0;
}

/* The same, and it has the lock of stdout from before `left_holding` returns until `f` did. */
static int has;

static void *hold(void *p) {
    flockfile(stdout);
    __atomic_store_n(&has, 1, __ATOMIC_SEQ_CST);
    run(p);
    funlockfile(stdout);
    return 0;
}

void left_holding(void (*f)(void), int64_t ns);
void left_holding(void (*f)(void), int64_t ns) {
    static later l;
    pthread_t t;
    l = (later){f, ns};
    if (pthread_create(&t, 0, hold, &l) == 0) {
        pthread_detach(t);
        while (!__atomic_load_n(&has, __ATOMIC_SEQ_CST)) {
        }
    }
}

static int left;

void left_call(void (*f)(void), int64_t ns);
void left_call(void (*f)(void), int64_t ns) {
    static later all[1000];
    static int n;
    pthread_t t;
    later *l = &all[n++];
    *l = (later){f, ns};
    if (pthread_create(&t, 0, run, l) == 0) {
        pthread_detach(t);
        left += 1;
    }
}

/* With LEFT_WAITS set: waits for the end of the program, when a thread of `left_call` is there
 * to end it. Without one, the program before this one was ended by such a thread. */
void left_wait(void);
void left_wait(void) {
    while (left > 0 && getenv("LEFT_WAITS") != NULL) {
        nanosleep(&(struct timespec){.tv_nsec = 1000000}, 0);
    }
}

/* The size of the log of `zex test`: the only file that is open for writing at its end. */
static off_t log_size(void) {
    struct stat s;
    for (int fd = 3; fd < 64; fd += 1) {
        int how = fcntl(fd, F_GETFL);
        if (how != -1 && (how & O_APPEND) && fstat(fd, &s) == 0 && S_ISREG(s.st_mode)) {
            return s.st_size;
        }
    }
    abort();
}

void left_here(void (*f)(void));
void left_here(void (*f)(void)) { f(); }

/* This thread has the lock of stdout from now on. Another one calls `f`, which ends the
 * program; comes back when the log tells of that, or after a second. */
void left_first(void (*f)(void));
void left_first(void (*f)(void)) {
    flockfile(stdout);
    off_t size = log_size();
    left_call(f, 0);
    for (int64_t until = now() + 1000000000; log_size() == size && now() < until;) {
        nanosleep(&(struct timespec){.tv_nsec = 1000000}, 0);
    }
}
"#;

/// A package that contains `LEFT_C`.
fn left_package(name: &str) -> PathBuf {
    let dir = native_dir(Path::new(name));
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::create_dir_all(dir.join("c")).unwrap();
    fs::write(dir.join("c/left.c"), LEFT_C).unwrap();
    let toml = format!(
        "[package]\nname = \"{name}\"\nversion = \"0.1.0\"\n\n[link]\nc_sources = [\"c/left.c\"]\n"
    );
    fs::write(dir.join("zex.toml"), toml).unwrap();
    dir
}

/// Runs `zex test` in `dir`. The tests leave threads behind that end the program, the last one
/// through `left_wait`. The program doesn't wait for such threads, so on a busy machine it can
/// finish with 0 before any of them has run. In the first `round` the last test therefore waits,
/// and `zex test` must exit with 1. In later rounds the program may end at any moment, and
/// `zex test` must exit with 1 exactly when a test failed or it reports that the program ended.
fn left_round(dir: &Path, round: usize) -> (String, String) {
    let mut cmd = zex();
    cmd.arg("test")
        .current_dir(dir)
        .env("ZEX_TARGET_DIR", "target")
        .env_remove("LEFT_WAITS");
    if round == 0 {
        cmd.env("LEFT_WAITS", "1");
    }
    let out = cmd.guarded().unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    let ended = !text.ends_with(" passed, 0 failed, 0 skipped\n")
        || err.contains("error: the program ended after `");
    assert!(round > 0 || ended, "{text}{err}");
    assert_eq!(out.status.code(), Some(i32::from(ended)), "{text}{err}");
    (text, err)
}

/// Each test leaves a thread that ends the program slightly later: by a panic, a stack overflow
/// or `proc.exit`. That can hit the same test, a later one, the gap between two, or the main
/// thread while it writes a result. Every test must still get exactly one result, and no message
/// may be cut off. The delays spread over all these moments; timing varies, so we run it often.
#[test]
fn threads_that_tests_left() {
    const TESTS: usize = 120;
    let dir = left_package("left");
    let mut src = String::from(
        r#"import std.proc
import std.thread
import std.time

extern "C" {
    fc left_call(f: extern fc(), ns: i64)
    fc left_wait()
}

extern "C" fc fails() { panic("left") }
extern "C" fc fails_in_time() { time.timeout(1h, fc() ! { panic("left") }) else {} }
extern "C" fc ends() { proc.exit(5) }
extern "C" fc overflows() {
    fix t = thread.spawn(own fc(): int { deep(1) })
    print(t.join() else 0)
}

fc deep(n: int): int { if n == 0 { 0 } else { deep(n + 1) + 1 } }

fc main() {}
"#,
    );
    for i in 0..TESTS {
        let what = ["fails", "overflows", "ends", "fails_in_time"][i % 4];
        src += &format!(
            "test \"t{i}\" {{ unsafe {{ left_call({what}, {}) }} }}\n",
            i / 4 * 1600
        );
    }
    src += "test \"last\" { unsafe { left_wait() } }\n";
    fs::write(dir.join("src/main.zex"), src).unwrap();
    for round in 0..5 {
        let (text, err) = left_round(&dir, round);
        assert!(!err.contains("Sanitizer"), "{err}");
        let lines: Vec<&str> = text.lines().collect();
        let (mut passed, mut failed) = (0, 0);
        for name in (0..TESTS).map(|i| format!("t{i}")).chain(["last".into()]) {
            let of = |l: &&&str| {
                l.split_once(" main :: ")
                    .and_then(|(_, r)| r.split(' ').next())
                    .is_some_and(|r| r == name)
            };
            let mine: Vec<_> = lines.iter().filter(of).collect();
            assert_eq!(mine.len(), 1, "{name}: {mine:?}\n{text}{err}");
            match mine[0].starts_with("ok ") {
                true => passed += 1,
                false => failed += 1,
            }
        }
        let sum = format!("{passed} passed, {failed} failed, 0 skipped");
        assert_eq!(lines.last(), Some(&sum.as_str()), "{text}{err}");
        for w in lines.windows(2).filter(|w| w[0].starts_with("FAIL ")) {
            let why = w[1].trim();
            assert!(
                why == "left"
                    || why == "stack overflow"
                    || why == "the test ended the program (exit status: 5)"
                    // From a thread of an earlier test that is still running.
                    || why.starts_with("memory is still in use at the end of the test: "),
                "{why:?}\n{text}{err}"
            );
        }
    }
}

/// The same with C's `_exit`, which the runtime can't intercept. No test may have two results,
/// and the totals must add up. A counted result may lack its line, which is a known limit.
#[test]
fn c_ends_the_program_of_tests() {
    const TESTS: usize = 120;
    let dir = left_package("cends");
    let mut src = String::from(
        r#"extern "C" {
    fc left_call(f: extern fc(), ns: i64)
    fc left_wait()
    fc _exit(code: i32): never
}
extern "C" fc ends() { unsafe { _exit(7) } }

fc main() {}
"#,
    );
    for i in 0..TESTS {
        src += &format!(
            "test \"t{i}\" {{ unsafe {{ left_call(ends, {}) }} }}\n",
            i * 400
        );
    }
    src += "test \"last\" { unsafe { left_wait() } }\n";
    fs::write(dir.join("src/main.zex"), src).unwrap();
    for round in 0..5 {
        let (text, err) = left_round(&dir, round);
        let mut seen = BTreeSet::new();
        for (_, rest) in text.lines().filter_map(|l| l.split_once(" main :: ")) {
            let name = rest.split(' ').next().unwrap();
            assert!(seen.insert(name), "{name} twice\n{text}{err}");
        }
        let sum: Vec<usize> = text
            .lines()
            .last()
            .unwrap()
            .split(' ')
            .filter_map(|w| w.parse().ok())
            .collect();
        assert_eq!(sum.len(), 3, "{text}{err}");
        assert_eq!(sum.iter().sum::<usize>(), TESTS + 1, "{text}{err}");
    }
}

/// C holds the stdout lock while it calls into the program, which then ends: by a panic, by
/// `proc.exit`, or by C's `_exit`. The main thread is waiting for that lock to print its result,
/// so nothing may wait forever for the main thread. The results are counted, but their lines
/// are missing because they were about to be printed: a known limit.
#[test]
fn the_program_ends_while_c_has_stdout() {
    let dir = left_package("holds");
    let src = r#"import std.proc

extern "C" {
    fc left_holding(f: extern fc(), ns: i64)
    fc _exit(code: i32): never
}
extern "C" fc fails() { panic("left") }
extern "C" fc quits() { proc.exit(5) }
extern "C" fc ends() { unsafe { _exit(7) } }

fc main() {}
test "panics" { unsafe { left_holding(fails, 200000000) } }
test "quits" { unsafe { left_holding(quits, 200000000) } }
test "ends" { unsafe { left_holding(ends, 200000000) } }
test "last" { print("2") }
"#;
    fs::write(dir.join("src/main.zex"), src).unwrap();
    let out = zex()
        .arg("test")
        .current_dir(&dir)
        .env("ZEX_TARGET_DIR", "target")
        .guarded()
        .unwrap();
    let text = normalize(&String::from_utf8_lossy(&out.stdout));
    let err = String::from_utf8_lossy(&out.stderr);
    let want = "2\nok    main :: last (3ms)\n4 passed, 0 failed, 0 skipped\n";
    assert_eq!((out.status.code(), text.as_str()), (Some(1), want), "{err}");
    assert!(
        err.contains("panic: left\n  at src/main.zex:7:25\n"),
        "{err}"
    );
    for (test, code) in [("panics", 101), ("quits", 5), ("ends", 7)] {
        let said = format!(
            "the program ended after `main :: {test}`, while no test ran (exit status: {code})"
        );
        assert!(err.contains(&said), "{said}\n{err}");
    }
}

/// Two threads end the program, and the first can't reach its `_exit` because the second holds
/// the stdout lock. The reported reason must still be the first one's, with nothing from the
/// second after it. `left_first` makes the second arrive after the first, but waits for less
/// time than the first spends waiting for stdout.
#[test]
fn the_first_who_ends_a_test_is_told() {
    let dir = left_package("first");
    let src = r#"import std.proc
import std.thread

extern "C" {
    fc left_first(f: extern fc())
    fc left_here(f: extern fc())
}
extern "C" fc quits() { proc.exit(300) }
extern "C" fc quits_well() { proc.exit(0) }
extern "C" fc fails() { panic("left") }

fc deep(n: int): int { if n == 0 { 0 } else { deep(n + 1) + 1 } }

fc main() {}
test "overflows" {
    fix t = thread.spawn(own fc() {
        unsafe { left_first(quits) }
        print(deep(1))
    })
    t.join() else {}
}
test "quits" {
    fix t = thread.spawn(own fc() {
        unsafe { left_first(quits_well) }
        proc.exit(7)
    })
    t.join() else {}
}
test "panics in C" {
    fix t = thread.spawn(own fc() {
        unsafe {
            left_first(quits)
            left_here(fails)
        }
    })
    t.join() else {}
}
"#;
    fs::write(dir.join("src/main.zex"), src).unwrap();
    let out = zex()
        .arg("test")
        .current_dir(&dir)
        .env("ZEX_TARGET_DIR", "target")
        .guarded()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    let want = "\
FAIL  main :: overflows
      the test ended the program (exit status: 44)
      at src/main.zex:15:6
FAIL  main :: quits
      the test ended the program (exit status: 0)
      at src/main.zex:22:6
FAIL  main :: panics in C
      the test ended the program (exit status: 44)
      at src/main.zex:29:6
0 passed, 3 failed, 0 skipped
";
    assert_eq!((out.status.code(), &*text), (Some(1), want), "{err}");
}

/// Outside `zex test`, a panic that ends the program waits for stdout as long as it takes:
/// another thread may hold the lock because the reader is slow, and printed output must not be
/// lost. Here C holds it for 7 s, longer than the limit that applies under `zex test`.
#[test]
fn a_panic_waits_for_stdout() {
    let dir = left_package("waits");
    let src = r#"extern "C" { fc left_holding(f: extern fc(), ns: i64) }
extern "C" fc nothing() {}

type Bad: Drop {
    n: int

    fc drop(mut self) { panic("second") }
}

fc main() {
    fix _b = Bad(n: 1)
    print("printed before")
    unsafe { left_holding(nothing, 7000000000) }
    panic("first")
}
"#;
    fs::write(dir.join("src/main.zex"), src).unwrap();
    let built = zex()
        .arg("build")
        .current_dir(&dir)
        .env("ZEX_TARGET_DIR", "target")
        .guarded()
        .unwrap();
    let err = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{err}");
    let mut run = Command::new(dir.join("target/debug/waits"));
    let limits = zex_guard::Limits { secs: 40, mb: 2048 };
    let out = zex_guard::output(&mut run, None, limits).unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(
        (out.status.code(), &*text),
        (Some(101), "printed before\n"),
        "{err}"
    );
    assert!(err.contains("panic while unwinding: second\n"), "{err}");
}

/// The program ends with an error after its last test, through C's `_exit` or `proc.exit`.
/// `zex test` must fail too, and say so.
#[test]
fn the_program_ends_after_the_last_test() {
    let dir = native_dir(Path::new("after"));
    fs::create_dir_all(&dir).unwrap();
    for (end, code) in [("unsafe { _exit(7) }", 7), ("proc.exit(8)", 8)] {
        let src = format!(
            r#"import std.proc

extern "C" {{
    fc atexit(f: extern fc()): i32
    fc _exit(code: i32): never
}}
extern "C" fc bye() {{ {end} }}

test "one" {{ assert_eq(unsafe {{ atexit(bye) }}, 0) }}
"#
        );
        fs::write(dir.join("after.zex"), src).unwrap();
        let out = zex()
            .args(["test", "after.zex"])
            .current_dir(&dir)
            .env("ZEX_TARGET_DIR", "target")
            .guarded()
            .unwrap();
        let text = normalize(&String::from_utf8_lossy(&out.stdout));
        let err = String::from_utf8_lossy(&out.stderr);
        let want = "ok    after :: one (3ms)\n1 passed, 0 failed, 0 skipped\n";
        assert_eq!((out.status.code(), text.as_str()), (Some(1), want), "{err}");
        let said = format!(
            "error: the program ended after `after :: one`, while no test ran (exit status: {code})"
        );
        assert!(err.contains(&said), "{said}\n{err}");
    }
}

/// Ending a program must not wait for a lock that user code can run under. Here an allocator
/// ends it while `env.get` holds the environment lock. Scheduler counters are turned on because
/// they are written at exit and read their settings from the environment.
#[test]
fn a_program_ends_inside_of_env_get() {
    let dir = native_dir(Path::new("inside"));
    fs::create_dir_all(&dir).unwrap();
    let src = r#"
import std.env
import std.mem
import std.mem.{Allocator}
import std.proc

type Ends: unsafe Allocator {
    heap: mem.Heap
    left: Cell<int>

    fc alloc(self, size: usize, align: usize): *u8 {
        if self.left.get() == 0 { proc.exit(3) }
        self.left.set(self.left.get() - 1)
        self.heap.alloc(size, align)
    }
    unsafe fc resize(self, ptr: *u8, old: usize, new: usize, align: usize): bool { false }
    unsafe fc free(self, ptr: *u8, size: usize, align: usize) { self.heap.free(ptr, size, align) }
}

fc main() {
    fix t = spawn { 1 }
    print(t.wait() else 0)
    fix a = Ends(heap: mem.heap(), left: Cell(1))
    with allocator(a) { print(env.get("PATH") != none) }
}
"#;
    fs::write(dir.join("inside.zex"), src).unwrap();
    let counts = dir.join("counts.txt");
    let _ = fs::remove_file(&counts);
    let built = zex()
        .args(["build", "inside.zex"])
        .current_dir(&dir)
        .env("ZEX_TARGET_DIR", "target")
        .guarded()
        .unwrap();
    let err = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{err}");
    let mut run = Command::new(dir.join("target/debug/inside"));
    run.env("ZEX_RT_CHAOS", "7")
        .env("ZEX_WORKERS", "2")
        .env("ZEX_RT_COUNTS", &counts);
    let limits = zex_guard::Limits { secs: 20, mb: 2048 };
    let out = zex_guard::output(&mut run, None, limits).unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let text = String::from_utf8_lossy(&out.stdout);
    assert_eq!((out.status.code(), &*text), (Some(3), "1\n"), "{err}");
    let line = fs::read_to_string(&counts).unwrap();
    let words: Vec<&str> = line.split(' ').collect();
    assert_eq!(words[10..12], ["2", "7"], "{line}");
}

/// Every example runs cleanly; `examples/todo` and the tools also pass `zex test`.
#[test]
fn examples() {
    let dir = root().join("examples");
    let mut failures = Vec::new();
    for (name, input) in [
        ("hello.zex", ""),
        ("fizzbuzz.zex", ""),
        ("shapes.zex", ""),
        ("bank.zex", ""),
        ("wordcount.zex", "một hai một\nba hai\n"),
        ("todo", ""),
    ] {
        let out = zex()
            .arg("run")
            .arg(dir.join(name))
            .env("ZEX_TARGET_DIR", native_dir(Path::new(name)))
            .guarded_with(input.as_bytes())
            .unwrap();
        if out.status.code() != Some(0) || out.stdout.is_empty() || !out.stderr.is_empty() {
            failures.push(format!(
                "{name}: exit {:?}\n{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
    }
    let out = zex()
        .arg("test")
        .current_dir(dir.join("todo"))
        .env("ZEX_TARGET_DIR", native_dir(Path::new("todo")))
        .guarded()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    if out.status.code() != Some(0) || !text.contains(" passed, 0 failed, 0 skipped") {
        failures.push(format!("todo: zex test\n{text}"));
    }

    // The command-line tools: arguments separated by `|`, input, exit code, and part of the
    // expected output. They run in `examples/`.
    let log = "::1 - - [22/Dec/2026:19:36:01 +0700] \"GET /a HTTP/1.1\" 404 5\n";
    for (name, args, input, code, want) in [
        ("calc.zex", "2 * (3 + 4) ^ 2", "", 0, "98\n"),
        ("convert.zex", "10|km|mi", "", 0, "10 km = 6.2137 mi\n"),
        (
            "csvshow.zex",
            "",
            "a,b\n1,\"x, y\"\n",
            0,
            "a  b   \n-  ----\n1  x, y\n",
        ),
        ("duplicates.zex", "todo", "", 0, "0 bytes to save in "),
        ("hexdump.zex", "", "Zex\n", 0, "00000000  5a 65 78 0a  "),
        (
            "jsonfmt.zex",
            "-c",
            "{\"a\": [1.10]}",
            0,
            "{\"a\":[1.10]}\n",
        ),
        ("largest.zex", "todo", "", 0, "todo/zex.toml\n"),
        (
            "linediff.zex",
            "todo/zex.toml|zgrep/zex.toml",
            "",
            1,
            "-name = \"todo\"\n",
        ),
        (
            "logsum.zex",
            "status",
            log,
            0,
            "       1         0 KiB  404 ",
        ),
        (
            "renamer",
            "tasks|jobs|todo/src",
            "",
            0,
            "tasks.zex -> jobs.zex\n",
        ),
        ("settings.zex", "/dev/null|port", "", 0, "8080\n"),
        ("stats.zex", "", "1 2\n3 4\n", 0, "mean    2.500\n"),
    ] {
        let out = zex()
            .args(["run", name, "--"])
            .args(args.split('|').filter(|a| !a.is_empty()))
            .current_dir(&dir)
            .env("ZEX_TARGET_DIR", native_dir(Path::new(name)))
            .guarded_with(input.as_bytes())
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        if out.status.code() != Some(code) || !text.contains(want) || !out.stderr.is_empty() {
            failures.push(format!(
                "{name}: exit {:?}\n{text}{}",
                out.status.code(),
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        for interp in [false, true] {
            let mut cmd = zex();
            cmd.arg("test")
                .env("ZEX_TARGET_DIR", native_dir(Path::new(name)));
            if interp {
                cmd.arg("--interp");
            }
            if name.ends_with(".zex") {
                cmd.arg(name).current_dir(&dir);
            } else {
                cmd.current_dir(dir.join(name));
            }
            let out = cmd.guarded().unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            if out.status.code() != Some(0) || !text.contains(" passed, 0 failed, 0 skipped") {
                failures.push(format!("{name}: zex test, interp: {interp}\n{text}"));
            }
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Builds a program or package for release into `target/echo` and returns its path.
#[cfg(unix)]
fn release_exe(p: &Path) -> String {
    let out = zex()
        .args(["build", "--release"])
        .arg(p)
        .env("ZEX_TARGET_DIR", root().join("target/echo"))
        .guarded()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[cfg(unix)]
thread_local! {
    /// Process id of the server started by [`with_echo`], for its `clients`.
    static ECHO_PID: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// Starts the echo server under `ulimit -n files`, passes its address to `clients`, asks it
/// to stop, and returns its last line. The server must exit with 0.
#[cfg(unix)]
fn with_echo(workers: &str, files: u32, clients: impl Fn(&str)) -> String {
    use std::io::{BufRead, BufReader};
    let server = release_exe(&root().join("examples/echo"));
    let mut s = Command::new("sh")
        .args(["-c", &format!("ulimit -n {files}; exec \"$0\" 127.0.0.1:0")])
        .arg(&server)
        .env("ZEX_WORKERS", workers)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    ECHO_PID.with(|p| p.set(s.id()));
    let mut said = BufReader::new(s.stdout.take().unwrap());
    let mut line = String::new();
    said.read_line(&mut line).unwrap();
    let addr = line.trim().trim_start_matches("listening at ").to_string();
    let went = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| clients(&addr)));
    // Signal only our own child, by pid.
    let pid = s.id().to_string();
    Command::new("kill").args(["-TERM", &pid]).status().unwrap();
    let code = s.wait().unwrap().code();
    if let Err(e) = went {
        std::panic::resume_unwind(e);
    }
    let rest: Vec<String> = said.lines().map(Result::unwrap).collect();
    assert_eq!(code, Some(0), "{rest:?}");
    rest.last().cloned().unwrap_or_default()
}

/// The echo server in `examples/` serves many connections at once and
/// shuts down cleanly when asked.
#[test]
#[cfg(unix)]
fn echo_under_load() {
    let load = release_exe(&root().join("bench/net/load.zex"));
    for workers in ["1", "4"] {
        let last = with_echo(workers, 256, |addr| {
            let out = Command::new(&load)
                .args([addr, "100", "1"])
                .guarded()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            assert!(
                out.status.success() && text.starts_with("100 of 100 connections, 0 failed"),
                "{workers} workers: {text}{}",
                String::from_utf8_lossy(&out.stderr)
            );
        });
        assert_eq!(last, "served 100 connections, 0 closed while open");
    }
}

/// More connections than the server may have open files. It must keep running, and serve
/// new connections normally once some are closed.
#[test]
#[cfg(unix)]
fn echo_without_files() {
    let load = release_exe(&root().join("bench/net/load.zex"));
    for workers in ["1", "4"] {
        with_echo(workers, 40, |addr| {
            let go = |n: &str| {
                let out = Command::new(&load).args([addr, n, "1"]).guarded().unwrap();
                String::from_utf8_lossy(&out.stdout).to_string()
            };
            // Linux queues connections the server can't accept yet; macOS doesn't.
            go("120");
            let few = go("10");
            assert!(
                few.starts_with("10 of 10 connections, 0 failed"),
                "{workers} workers: {few}"
            );
        });
    }
}

/// Clients that send and never read must not cost the server more memory than the one
/// buffer each connection has.
#[test]
#[cfg(unix)]
fn echo_to_who_does_not_read() {
    use std::io::Write;
    with_echo("2", 256, |addr| {
        let pid = format!("{}", ECHO_PID.with(|p| p.get()));
        let memory = || {
            let out = Command::new("ps").args(["-o", "rss=", "-p", &pid]).output();
            let text = String::from_utf8_lossy(&out.unwrap().stdout).to_string();
            text.trim().parse::<u64>().unwrap()
        };
        let mut clients: Vec<_> = (0..50)
            .map(|_| {
                let c = std::net::TcpStream::connect(addr).unwrap();
                c.set_nonblocking(true).unwrap();
                c
            })
            .collect();
        let before = memory();
        let mut sent = 0;
        for _ in 0..50 {
            for c in &mut clients {
                while let Ok(n) = c.write(&[7; 65536]) {
                    sent += n;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let after = memory();
        assert!(sent > 1 << 20, "{sent}");
        assert!(after < before + (16 << 10), "{before} KB, then {after} KB");
    });
}

/// A machine that refuses new threads, or memory for stacks. The program must behave
/// as usual or end with a message.
#[test]
#[cfg(target_os = "linux")]
fn short_of_threads_and_memory() {
    let dir = root().join("target/echo");
    let built = |p: &str| {
        let out = zex()
            .arg("build")
            .arg(root().join(p))
            .env("ZEX_TARGET_DIR", &dir)
            .guarded()
            .unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let go = |limit: &str, exe: &str| {
        let sh = format!("ulimit {limit}; exec \"$0\"");
        let mut c = Command::new("sh");
        c.args(["-c", &sh, exe]).env("ZEX_WORKERS", "8");
        let out = c.guarded().unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
        )
    };
    for t in [
        "28_spawn",
        "29_channel",
        "30_1_group",
        "37_5_wait_tasks",
        "32_1_blocking",
    ] {
        let exe = built(&format!("tests/native/{t}.zex"));
        let want = std::fs::read_to_string(root().join(format!("tests/native/{t}.out"))).unwrap();
        let (code, out, err) = go("-u 1", &exe);
        assert_eq!((code, out), (Some(0), want), "{t} without threads: {err}");
    }
    let many = root().join("target/echo/many.zex");
    std::fs::write(
        &many,
        "import std.time\nfc main() ! {\n    var ts: [Task<void>] = []\n    \
         loop _ in 0..100000 { ts.push(spawn { time.sleep(1h) }) }\n    \
         print(ts.len())\n}\n",
    )
    .unwrap();
    let exe = built("target/echo/many.zex");
    let (code, out, err) = go("-v 1000000", &exe);
    assert_eq!((code, out.as_str()), (Some(101), ""), "{err}");
    assert!(err.contains("memory"), "{err}");
}

/// Every key of `[runtime]` in `zex.toml` has an effect.
#[test]
#[cfg(unix)]
fn runtime_settings() {
    let dir = root().join("target/runtime-settings");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let main = r#"import std.env
import std.fs
import std.rt
import std.time

fc deep(n: int): int {
    var a: [int; 64] = [n; 64]
    if n > 0 { a[n % 64] = deep(n - 1) + 1 }
    a[n % 64]
}

fc main() ! {
    fix a = env.args()
    if a[0] == "workers" { print(spawn { rt.workers() }.wait() else 0) }
    if a[0] == "deep" { print(try spawn { deep(1000) }.wait()) }
    if a[0] == "full" {
        fix t = spawn { rt.blocking(fc() { time.sleep(20ms); fs.exists("/") }) }
        fix u = spawn { fs.exists("/") }
        print(try t.wait() && try u.wait())
    }
    if a[0] == "late" {
        fix t = spawn { defer print("cleaned"); defer rt.blocking(fc() { time.sleep(100s) }); time.sleep(1h) }
        time.sleep(5ms)
        print(t.is_done())
    }
}
"#;
    std::fs::write(dir.join("src/main.zex"), main).unwrap();
    let go = |runtime: &str, what: &str, workers: Option<&str>| {
        let toml = format!("[package]\nname = \"settings\"\n[runtime]\n{runtime}\n");
        std::fs::write(dir.join("zex.toml"), toml).unwrap();
        let exe = release_exe(&dir);
        let mut c = Command::new(exe);
        c.arg(what).env_remove("ZEX_WORKERS");
        if let Some(n) = workers {
            c.env("ZEX_WORKERS", n);
        }
        let from = std::time::Instant::now();
        let out = c.guarded().unwrap();
        (
            out.status.code(),
            String::from_utf8_lossy(&out.stdout).trim().to_string(),
            String::from_utf8_lossy(&out.stderr).to_string(),
            from.elapsed(),
        )
    };
    assert_eq!(go("workers = 3", "workers", None).1, "3");
    assert_eq!(go("workers = 3", "workers", Some("2")).1, "2");
    let small = go("stack = \"64kb\"", "deep", None);
    assert_eq!(small.0, Some(101), "{}", small.1);
    assert!(small.2.contains("raise [runtime] stack"), "{}", small.2);
    assert_eq!(go("stack = \"2mb\"", "deep", None).1, "1000");
    assert_eq!(go("blocking_threads = 1", "full", None).1, "true");
    let late = go("exit_grace = \"100ms\"", "late", None);
    assert_eq!((late.0, late.1.as_str()), (Some(0), "false"), "{}", late.2);
    assert!(late.3 < std::time::Duration::from_secs(50), "{:?}", late.3);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every thread that runs C has a 128 KiB guard below its stack. zex compiles a program's own
/// C with stack probes, which need less, but a third-party library may have none, and then a
/// 100 KiB frame would jump over the default guard of the system.
#[test]
#[cfg(unix)]
fn stack_of_c_has_a_guard() {
    let dir = root().join("target/c-stack");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("lib")).unwrap();
    let from = root().join("tests/c_stack");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let object = dir.join("deep.o");
    let no_probes = match cfg!(target_os = "macos") {
        true => "-fno-stack-check",
        false => "-fno-stack-clash-protection",
    };
    let mut made = Command::new(cc);
    made.args(["-O2", "-fPIC", no_probes, "-c", "-o"]);
    made.arg(&object).arg(from.join("c/deep.c"));
    assert!(made.guarded().unwrap().status.success());
    let mut ar = Command::new("ar");
    ar.arg("rcs").arg(dir.join("lib/libdeep.a")).arg(&object);
    assert!(ar.guarded().unwrap().status.success());
    let mut bad = Vec::new();
    for flags in [&[][..], &["--release"]] {
        let built = zex()
            .arg("build")
            .args(flags)
            .arg(&from)
            .env("ZEX_TARGET_DIR", &dir)
            .env("ZEX_LIB_DIRS", dir.join("lib"))
            .guarded()
            .unwrap();
        let said = String::from_utf8_lossy(&built.stderr);
        assert!(built.status.success(), "{said}");
        let exe = String::from_utf8_lossy(&built.stdout).trim().to_string();
        // A worker, an `rt.blocking` thread, and a `std.thread` thread.
        for what in ["task", "blocking", "thread"] {
            let mut c = Command::new(&exe);
            c.arg(what).env("ZEX_WORKERS", "2");
            let out = c.guarded().unwrap();
            let (o, e) = (&out.stdout, &out.stderr);
            let (o, e) = (String::from_utf8_lossy(o), String::from_utf8_lossy(e));
            if out.status.code() != Some(101)
                || !o.is_empty()
                || !e.contains("panic: stack overflow")
            {
                bad.push(format!("{what} {flags:?}: {:?} {o}{e}", out.status));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    let _ = fs::remove_dir_all(&dir);
}

/// Three servers compete for one `unix:` address, in the orders that could let two of them
/// have it. The program supplies its own `unlinkat`, `bind` and so on to force each order;
/// see tests/unix_order/c/order.c.
#[test]
fn unix_servers_in_order() {
    let dir = root().join("target/unix-order");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let mut built = zex();
    built.arg("build").arg(root().join("tests/unix_order"));
    let built = built.env("ZEX_TARGET_DIR", &dir).guarded().unwrap();
    let said = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{said}");
    let exe = String::from_utf8_lossy(&built.stdout).trim().to_string();
    let mut bad = Vec::new();
    // The first server holds the lock and pauses, for less and for more than the second the others
    // wait. Nobody may get in, or touch the socket file while its server is inside `bind`.
    for (gap, second) in [
        ("300", "address already in use"),
        (
            "1500",
            "(another program is starting there, or keeps the folder locked; try again)",
        ),
    ] {
        let mut c = Command::new(&exe);
        c.env("ORDER_GAP", gap).env("ORDER_MOMENT", "300");
        let out = c.guarded().unwrap();
        let (o, e) = (&out.stdout, &out.stderr);
        let (o, e) = (String::from_utf8_lossy(o), String::from_utf8_lossy(e));
        let says =
            |who: &str, what: &str| o.lines().any(|l| l.starts_with(who) && l.contains(what));
        if !out.status.success()
            || !o.ends_with("1 of 3 listen\n")
            || !says("second: ", second)
            || !says("third: ", "cannot listen at unix:D/s")
            || e != "gap: nobody came\n"
        {
            bad.push(format!("{gap} ms: {:?} {o}{e}", out.status));
        }
    }
    let mut c = Command::new(&exe);
    let out = c.arg("alone").env("ORDER_NO_LOCKS", "1").guarded().unwrap();
    let o = String::from_utf8_lossy(&out.stdout);
    let expected = "dead: cannot listen at unix:D/s (the file seems to be of a program that is \
                    gone; it was not removed because its file system has no locks): address \
                    already in use\n\
                    the dead file is there: true\n\
                    free: it listens; a second one: cannot listen at unix:D/free: address \
                    already in use\n";
    if o != expected {
        bad.push(format!("no locks: {:?} {o}", out.status));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    let _ = fs::remove_dir_all(&dir);
}

/// Only the library's own tasks bring in the scheduler. A program's own `Task`, `Group`, `Sender`
/// or `signals`, or a type parameter with such a name, adds no scheduler and no lock.
#[test]
fn own_names_bring_no_tasks() {
    let dir = root().join("target/own-names");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    fs::write(dir.join("zex.toml"), "[package]\nname = \"names\"\n").unwrap();
    let types = "pub type Task { pub n: int }\npub interface Receiver { fc get(self): int }\n";
    let main = r#"import std.proc
import app.types.{Task, Receiver}

type Group { tasks: [Task] }
type Channel: Receiver {
    signals: int
    fc get(self): int { self.signals }
}
type Pair<Sender> { a: Sender; b: Sender }

fc group(n: int): Group { Group(tasks: [Task(n: n), Task(n: 2)]) }
fc select(r: Receiver): int { r.get() }
fc last<Sender: Clone>(p: Pair<Sender>): Sender { p.b.clone() }

fc main() {
    fix signals = Channel(signals: 3)
    print("{group(1).tasks.len()} {select(signals)} {last(Pair(a: 1, b: 4))} {signals.signals}")
    if signals.get() == 0 { proc.exit(1) }
}
"#;
    fs::write(dir.join("src/types.zex"), types).unwrap();
    let c_of = |main: &str| {
        fs::write(dir.join("src/main.zex"), main).unwrap();
        let mut c = zex();
        c.args(["build", "--emit", "c"]).arg(&dir);
        let out = c.guarded().unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let tasks = |c: &str| ["zx_task_", "zx_wait_", "zx_job_", "zx_chan_"].map(|n| c.contains(n));
    assert_eq!(tasks(&c_of(main)), [false; 4]);
    // The same program with one real task: the names above aren't what decides.
    let one = main.replace(
        "fix signals =",
        "spawn { print(0) }.wait() else {}\n    fix signals =",
    );
    assert_ne!(tasks(&c_of(&one)), [false; 4]);
    let out = zex().arg("run").arg(&dir).guarded().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "0\n2 3 4 3\n");
    let _ = fs::remove_dir_all(&dir);
}

/// `panic = "abort"` together with tasks or threads is rejected (E0859), even when only `std`
/// starts them. A lock alone starts none.
#[test]
fn abort_starts_nothing() {
    let dir = root().join("target/abort-tasks");
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("src")).unwrap();
    let toml = "[package]\nname = \"quick\"\npanic = \"abort\"\n";
    fs::write(dir.join("zex.toml"), toml).unwrap();
    let go = |main: &str| {
        fs::write(dir.join("src/main.zex"), main).unwrap();
        let out = zex().arg("run").current_dir(&dir).guarded().unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        (out.status.code(), err)
    };
    let spawn = "fc main() { spawn { print(1) }.wait() else { print(2) } }\n";
    let thread =
        "import std.thread\nfc main() { thread.spawn(own fc() { print(1) }).join() else { print(2) } }\n";
    let par = "import std.par\nfc main() { print(par.map([1, 2], fc(x) { x * 2 })) }\n";
    for (main, what) in [(spawn, "tasks"), (thread, "threads"), (par, "tasks")] {
        let (code, err) = go(main);
        assert_eq!(code, Some(2), "{err}");
        assert!(
            err.contains("error[E0859]") && err.contains(&format!("starts {what},")),
            "{err}"
        );
    }
    let lock = "import std.sync.{Mutex}\nfc main() { fix m = Mutex(1); with n = m.lock() { n += 1 }; print(1) }\n";
    let (code, err) = go(lock);
    assert_eq!(code, Some(0), "{err}");
    fs::write(dir.join("zex.toml"), toml.replace("abort", "unwind")).unwrap();
    let (code, err) = go(spawn);
    assert_eq!(code, Some(0), "{err}");
    let _ = fs::remove_dir_all(&dir);
}

/// `docs/ERRORS.md` matches the code table, and `zex explain`
/// knows every code in it.
#[test]
fn errors_md() {
    let md = fs::read_to_string(root().join("docs/ERRORS.md")).unwrap();
    let gen = zex().args(["explain", "--markdown"]).guarded().unwrap();
    assert_eq!(
        md,
        String::from_utf8_lossy(&gen.stdout),
        "docs/ERRORS.md is stale: run `zex explain --markdown > docs/ERRORS.md`"
    );
    let codes: Vec<&str> = md
        .lines()
        .filter_map(|l| l.strip_prefix("## "))
        .filter_map(|l| l.split(':').next())
        .collect();
    assert!(codes.len() > 50);
    for code in codes {
        let out = zex().args(["explain", code]).guarded().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert_eq!(out.status.code(), Some(0), "zex explain {code}");
        assert!(
            text.starts_with(&format!("## {code}:")),
            "zex explain {code}"
        );
        assert!(
            !text.contains("\n## "),
            "zex explain {code} ran past its section"
        );
    }
    let out = zex().args(["explain", "E9999"]).guarded().unwrap();
    assert_eq!(out.status.code(), Some(2));
}

/// Every `tests/run` program lowers to ZIR, the compiler's intermediate
/// representation, and the verifier accepts it.
#[test]
fn zir_lowering() {
    let dir = root().join("tests/run");
    let filt = filter();
    let mut jobs = Vec::new();
    for p in sorted_entries(&dir) {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if let Some(f) = &filt {
            if !name.contains(f.as_str()) {
                continue;
            }
        }
        if p.is_dir() {
            jobs.push((format!("{name}/"), p));
        } else if p.extension().is_some_and(|e| e == "zex") {
            jobs.push((name, p));
        }
    }
    let jobs = of_shard("zir_lowering", jobs, |x| &x.0);
    let results: Vec<(String, Result<bool, String>)> = std::thread::scope(|s| {
        let chunks: Vec<_> = jobs
            .chunks(jobs.len().div_ceil(common::jobs()).max(1))
            .collect();
        let hs: Vec<_> = chunks
            .into_iter()
            .map(|c| {
                s.spawn(move || {
                    c.iter()
                        .map(|(n, p)| (n.clone(), lower_zir(p)))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    // `Ok(false)`: rejected before ZIR, so nothing was lowered.
    let checked = results
        .iter()
        .filter(|(_, r)| !matches!(r, Ok(false)))
        .count();
    some_checked(filt.as_deref(), jobs.len(), checked, dir.display());
    let pending = native_pending();
    let failures: Vec<String> = results
        .into_iter()
        .filter_map(|(name, r)| {
            let gap = pending.get(&name).is_some_and(|w| w.starts_with("no ZIR"));
            match r {
                Ok(_) if gap => Some(format!("{name}: lowers now; see native-pending.txt")),
                Err(e) if !(gap && e.contains("unsupported: ")) => Some(format!("{name}: {e}")),
                _ => None,
            }
        })
        .collect();
    assert!(
        failures.is_empty(),
        "{} programs do not lower to verified ZIR:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

/// Lowers a program the way `zex run` does, and also the way `zex test` does
/// if it has test blocks. A program that `zex run` rejects with a compile
/// error (an `E` code in its `.err` file) has nothing to lower: `Ok(false)`.
fn lower_zir(p: &Path) -> Result<bool, String> {
    let exit = read(&p.with_extension("exit")).unwrap_or_default();
    let err = read(&p.with_extension("err")).unwrap_or_default();
    if exit.trim() == "2" && err.starts_with('E') {
        return Ok(false);
    }
    let src = if p.is_dir() {
        sorted_entries(&p.join("src"))
            .iter()
            .filter_map(|f| read(f))
            .collect::<String>()
    } else {
        read(p).unwrap_or_default()
    };
    let has_tests = src.lines().any(|l| l.starts_with("test \""));
    let modes: &[&[&str]] = if has_tests {
        &[&[], &["--tests"]]
    } else {
        &[&[]]
    };
    for extra in modes {
        let out = zex()
            .args(["build", "--emit", "zir"])
            .args(*extra)
            .arg(p)
            .guarded()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let lines: Vec<&str> = err.lines().take(6).collect();
            return Err(format!("{}{}", extra.join(" "), lines.join("\n")));
        }
    }
    Ok(true)
}

/// `tests/zir/<name>.zex` lowers to exactly `<name>.zir`. After an
/// intended change, `ZEX_UPDATE_ZIR=1 cargo test` rewrites the files; read
/// the diff before committing it.
#[test]
fn zir_golden() {
    let update = rewrites("ZEX_UPDATE_ZIR");
    let filt = filter();
    let mut failures = Vec::new();
    let mut count = 0;
    for p in sorted_entries(&root().join("tests/zir")) {
        let name = p.file_name().unwrap().to_string_lossy().to_string();
        if !name.ends_with(".zex") || filt.as_ref().is_some_and(|f| !name.contains(f.as_str())) {
            continue;
        }
        count += 1;
        let out = zex()
            .args(["build", "--emit", "zir"])
            .arg(format!("tests/zir/{name}"))
            .current_dir(root())
            .guarded()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            failures.push(format!("{name}: {err}"));
            continue;
        }
        let golden = p.with_extension("zir");
        if update {
            std::fs::write(&golden, &text).unwrap();
            continue;
        }
        let want = std::fs::read_to_string(&golden).unwrap_or_default();
        if want != text {
            let line = want
                .lines()
                .zip(text.lines())
                .position(|(a, b)| a != b)
                .unwrap_or_else(|| want.lines().count().min(text.lines().count()));
            failures.push(format!(
                "{name}: line {}\n  expected {}\n  got      {}",
                line + 1,
                want.lines().nth(line).unwrap_or("<end>"),
                text.lines().nth(line).unwrap_or("<end>"),
            ));
        }
    }
    some_checked(filt.as_deref(), count, count, "tests/zir");
    assert!(
        failures.is_empty(),
        "{} ZIR files differ:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}

/// Whether code belongs to the library is a flag set by the loader, not a matter
/// of names. A package whose directory and modules are named like library ones is
/// an ordinary program: the interpreter and both builds call its own functions,
/// and its panics show their position.
#[test]
fn library_by_flag_not_by_name() {
    let files: &[(&str, &str)] = &[
        ("zex.toml", "[package]\nname = \"lists\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n"),
        (
            "src/alloc/list.zex",
            "pub fc zeros(n: int): int { n + 100 }\npub fc with_room(n: int): int { n * 2 }\n",
        ),
        ("src/alloc/region.zex", "pub fc allocator(): int { 7 }\n"),
        (
            "src/alloc/block.zex",
            "pub interface Rooted {\n    fc root(self): int\n}\npub type R: Rooted {\n    pub n: int\n    fc root(self): int { self.n }\n}\npub fc stop() { panic(\"from the program\") }\n",
        ),
        ("src/alloc/map.zex", "pub fc get(xs: List<int>, i: int): int { xs[i] }\n"),
        (
            "src/std/collections.zex",
            "pub type Heap {\n    pub xs: List<int>\n    pub fc swap(mut self, i: int, j: int) {\n        fix a = self.xs[i]\n        self.xs[i] = self.xs[j] + 1000\n        self.xs[j] = a + 1000\n    }\n    pub fc less(self, i: int, j: int): bool { self.xs[i] > self.xs[j] }\n}\n",
        ),
        ("src/std/test.zex", "pub fc expect_panic(n: int): int { n + 1 }\n"),
        (
            "src/std/hash.zex",
            "pub type Hasher {\n    pub s: int\n    pub fc add(mut self, x: int) { self.s += x * 3 }\n    pub fc finish(self): int { self.s }\n}\n",
        ),
        ("src/core/ops.zex", "pub interface Add {\n    fc add(self, o: Self): Self\n}\n"),
        (
            "src/main.zex",
            "import app.alloc.list\nimport app.alloc.region\nimport app.alloc.block\nimport app.alloc.map\nimport app.std.collections\nimport app.std.test\nimport app.std.hash\nimport app.core.ops\n\ntype V: ops.Add {\n    n: int\n    fc add(self, o: V): V { V(n: self.n * 10 + o.n) }\n}\n\nfc main() {\n    print(list.zeros(3))\n    print(list.with_room(4))\n    print(region.allocator())\n    print(block.R(n: 5).root())\n    print(map.get([1, 2, 3], 2))\n    var h = collections.Heap(xs: [1, 2])\n    h.swap(0, 1)\n    print(\"{h.xs[0]} {h.xs[1]} {h.less(0, 1)}\")\n    print(test.expect_panic(41))\n    var s = hash.Hasher(s: 0)\n    s.add(2)\n    print(s.finish())\n    fix v = V(n: 1).add(V(n: 2))\n    print(v.n)\n    block.stop()\n}\n",
        ),
    ];
    let want = "103\n8\n7\n5\n3\n1002 1001 true\n42\n6\n12\n";
    let base = root().join("target/lib-flag");
    let mut bad = Vec::new();
    for dir in ["<alloc.list>", "<alloc.block>"] {
        let pkg = base.join(dir);
        for (f, text) in files {
            let p = pkg.join(f);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, text).unwrap();
        }
        let place = format!("at {dir}/src/alloc/block.zex:8:17");
        let mut ways: Vec<(String, std::process::Output)> = Vec::new();
        let run = |args: &[&str]| {
            zex()
                .args(args)
                .arg(dir)
                .current_dir(&base)
                .env("ZEX_TARGET_DIR", base.join("target"))
                .guarded()
                .unwrap()
        };
        ways.push(("interp".into(), run(&["run", "--interp"])));
        for flags in [&["build"][..], &["build", "--release"]] {
            let built = run(flags);
            if !built.status.success() {
                ways.push((flags.join(" "), built));
                continue;
            }
            let exe = String::from_utf8_lossy(&built.stdout).trim().to_string();
            let out = Command::new(&exe).current_dir(&base).guarded().unwrap();
            ways.push((flags.join(" "), out));
        }
        for (how, out) in ways {
            let (stdout, stderr) = (
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            if out.status.code() != Some(101) || stdout != want || !stderr.contains(&place) {
                bad.push(format!(
                    "{dir} {how}: exit {:?}\n{stdout}{stderr}",
                    out.status.code()
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// A native program never writes outside its own stack. Every program
/// `<kind>_<size>` in `tests/stack` has a frame of that size: a fixed array in a
/// plain function, in a recursive one, in a closure, in a branch that isn't taken
/// (next to a small array that is written), or forty arrays of 8 MB. It writes the
/// first element, the last, and one at an index read from the command line. In
/// every build mode it must print the right number or stop with "panic: stack
/// overflow", never die from a bare signal. A non-recursive 1 MB frame fits the
/// stack and must run; `rec_1mb` may stop, since recursion multiplies its frame.
/// The machine code must touch the pages of a large frame in order, so that none
/// of them skips the guard page.
/// `wild` writes through a pointer in `unsafe` code to unmapped memory. That must
/// stay a plain fault signal, not a stack overflow, even just below the stack.
/// `overwrite_320mb` corrupts memory if the probes are missing (see [`overwrite`]).
#[test]
fn stack_probes() {
    let jobs: Vec<(String, PathBuf)> = sorted_entries(&root().join("tests/stack"))
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .map(|p| (p.file_stem().unwrap().to_string_lossy().into_owned(), p))
        .collect();
    assert!(jobs.len() >= 17, "tests/stack is not all there");
    let dir = root().join("target/stack");
    let bad: Vec<String> = parallel(&jobs, |n, p| stack_program(n, p, &dir))
        .into_iter()
        .filter_map(|(n, r)| r.err().map(|e| format!("{n}: {e}")))
        .collect();
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

fn stack_program(name: &str, p: &Path, dir: &Path) -> Result<(), String> {
    for (mode, flags, _) in BUILDS.iter().filter(|b| b.0 != "O2") {
        let built = zex()
            .arg("build")
            .args(*flags)
            .arg(p)
            .env("ZEX_TARGET_DIR", dir.join(mode))
            .guarded()
            .map_err(|e| e.to_string())?;
        if !built.status.success() {
            return Err(format!(
                "{mode}: {}",
                String::from_utf8_lossy(&built.stderr)
            ));
        }
        let exe = String::from_utf8_lossy(&built.stdout).trim().to_string();
        let r = match name {
            "wild" => wild_faults(&exe),
            "overwrite_320mb" => overwrite(&exe),
            _ => big_frames(name, p, &exe),
        };
        r.map_err(|e| format!("{mode}: {e}"))?;
    }
    Ok(())
}

/// Runs a program with a large frame three ways.
fn big_frames(name: &str, p: &Path, exe: &str) -> Result<(), String> {
    let text = read(p).unwrap_or_default();
    let n: i64 = text
        .split("[int; ")
        .nth(1)
        .and_then(|s| s.split(']').next()?.parse().ok())
        .ok_or("no `[int; N]`")?;
    // Expected output when the frame fits. It matches the interpreter and is
    // the same for every size.
    let want: [&str; 3] = match name.split('_').next() {
        Some("plain") => ["23", "23", "14"],
        Some("rec") => ["12", "12", "6"],
        Some("clo") => ["7", "7", "4"],
        Some("branch") => ["10", "5", "5"],
        Some("many") => ["40", "40", "0"],
        _ => return Err("not a kind of tests/stack".into()),
    };
    let ways = [
        ("first", 0, 0),
        ("last", n - 1, n - 1),
        ("index", n / 2, n / 3),
    ];
    for ((way, i, j), want) in ways.into_iter().zip(want) {
        let out = Command::new(exe)
            .args([i.to_string(), j.to_string()])
            .guarded()
            .map_err(|e| e.to_string())?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        let ran = out.status.code() == Some(0) && stdout == format!("{want}\n");
        let stopped = out.status.code() == Some(101)
            && stdout.is_empty()
            && stderr == "panic: stack overflow\n";
        let must_run = name == "plain_1mb" || name == "clo_1mb";
        if !(ran || stopped && !must_run) {
            return Err(format!(
                "{way}: {:?}\n--- stdout\n{stdout}--- stderr\n{stderr}",
                out.status
            ));
        }
    }
    let sites = probe_sites(exe)?;
    if sites == 0 {
        return Err("no stack probe in the machine code".into());
    }
    Ok(())
}

/// Counts the places in the machine code of `exe` that touch the pages of a large
/// frame in order. On macOS these are loads of the address of `___chkstk_darwin`; elsewhere,
/// moving the stack pointer by a page (gcc on arm64: 64 KiB) and storing at the new top.
fn probe_sites(exe: &str) -> Result<usize, String> {
    let mac = cfg!(target_os = "macos");
    let (tool, args): (&str, &[&str]) = match mac {
        true => ("otool", &["-tV"]),
        false => ("objdump", &["-d", "--no-show-raw-insn"]),
    };
    let out = Command::new(tool)
        .args(args)
        .arg(exe)
        .guarded()
        .map_err(|e| format!("{tool}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{tool} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let lines: Vec<String> = text
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect();
    if mac {
        return Ok(lines
            .iter()
            .filter(|l| l.contains("___chkstk_darwin"))
            .count());
    }
    let step = |l: &str| {
        l.contains("sub sp, sp, #0x1, lsl #12")
            || l.contains("sub sp, sp, #0x10, lsl #12")
            || l.contains("sub $0x1000,%rsp")
    };
    let touch = |l: &str| l.contains("str xzr, [sp") || l.contains("$0x0,(%rsp)");
    Ok((0..lines.len())
        .filter(|&i| step(&lines[i]) && lines[i + 1..].iter().take(3).any(|l| touch(l)))
        .count())
}

/// `tests/stack/overwrite_320mb.zex` shows what goes wrong without probes: built with
/// clang on Linux and run without address randomization, it overwrote 25 numbers of its
/// own List and carried on. On Linux we run it that way with a 1.2 GB List, elsewhere
/// with a small one. It must stop with a stack overflow or give the right result.
fn overwrite(exe: &str) -> Result<(), String> {
    let linux = cfg!(target_os = "linux");
    let fixed = linux
        && Command::new("setarch")
            .arg("--version")
            .guarded()
            .is_ok_and(|o| o.status.success());
    let mut cmd = match fixed {
        true => {
            let mut c = Command::new("setarch");
            c.args([std::env::consts::ARCH, "-R", exe]);
            c
        }
        false => Command::new(exe),
    };
    let n = if linux { "150000000" } else { "1000" };
    let out = cmd
        .args([n, "0", "2"])
        .guarded()
        .map_err(|e| e.to_string())?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let ran = out.status.code() == Some(0) && stdout == "frame: 99\nchanged: 0, the first at -1\n";
    let stopped =
        out.status.code() == Some(101) && stdout.is_empty() && stderr == "panic: stack overflow\n";
    match ran || stopped {
        true => Ok(()),
        false => Err(format!(
            "{:?}\n--- stdout\n{stdout}--- stderr\n{stderr}",
            out.status
        )),
    }
}

/// The stack size limit in bytes, as the shell reports it; `None` if unlimited.
fn stack_limit() -> Option<u64> {
    let out = Command::new("sh")
        .args(["-c", "ulimit -s"])
        .guarded()
        .ok()?;
    let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some(kb * 1024)
}

/// Runs `wild` with writes to null, to the top of memory, and to addresses below
/// the stack limit that only a raw pointer reaches: 4, 32 and 64 KiB past it
/// (within reach of one probe, where only the pc tells a write in `unsafe` code
/// from one in `___chkstk_darwin`), and further. Each must give the plain fault
/// signal, never "stack overflow".
fn wild_faults(exe: &str) -> Result<(), String> {
    let mut wheres = vec!["null".to_string(), "top".to_string()];
    if let Some(size) = stack_limit() {
        for past in [4 << 10, 32 << 10, 64 << 10, 256 << 10, 1 << 20, 4 << 20] {
            wheres.push((size + past).to_string());
        }
    }
    for at in &wheres {
        let out = Command::new(exe)
            .arg(at)
            .guarded()
            .map_err(|e| e.to_string())?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        #[cfg(unix)]
        let sig = std::os::unix::process::ExitStatusExt::signal(&out.status);
        #[cfg(not(unix))]
        let sig: Option<i32> = None;
        // SIGBUS or SIGSEGV.
        if !matches!(sig, Some(7 | 10 | 11)) || stderr.contains("stack overflow") {
            return Err(format!(
                "a write to {at}: {:?}\n--- stdout\n{}--- stderr\n{stderr}",
                out.status,
                String::from_utf8_lossy(&out.stdout)
            ));
        }
    }
    Ok(())
}

/// A C compiler that rejects the stack probe flag, or accepts it but
/// generates the same code as without it, must not build programs (E1101),
/// and `zex doctor` reports it.
#[test]
fn stack_probe_refusal() {
    let dir = std::env::temp_dir().join(format!("zex-probes-refused-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let flags =
        "-fstack-check|-fno-stack-check|-fstack-clash-protection|-fno-stack-clash-protection";
    // One compiler rejects the flags, the other silently drops them.
    let says = format!(
        "#!/bin/sh\nfor a in \"$@\"; do\n  case \"$a\" in {flags}) echo \"cc: error: unrecognized command-line option '$a'\" >&2; exit 1;; esac\ndone\nexec cc \"$@\"\n"
    );
    let drops = format!(
        "#!/bin/sh\nfor a in \"$@\"; do\n  shift\n  case \"$a\" in {flags}) ;; *) set -- \"$@\" \"$a\";; esac\ndone\nexec cc \"$@\"\n"
    );
    // This one keeps the flag but appends another that disables the probes. The user can't
    // pass such a flag (E0805), so it has to come from the compiler. On macOS clang then
    // generates code without probes; a compiler that doesn't know the flag fails.
    let removes = "#!/bin/sh\nexec cc \"$@\" -mstack-probe-size=1073741824\n".to_string();
    let src = dir.join("hello.zex");
    fs::write(&src, "fc main() { print(\"hello\") }\n").unwrap();
    for (name, script, said) in [
        ("says", says, &["does not take"][..]),
        ("drops", drops, &["makes the same code"]),
        (
            "removes",
            removes,
            &["makes the same code", "does not take"],
        ),
    ] {
        let said_it = |s: &str| said.iter().any(|w| s.contains(w));
        let cc = dir.join(name);
        fs::write(&cc, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&cc, fs::Permissions::from_mode(0o755)).unwrap();
        }
        for release in [false, true] {
            let out = zex()
                .arg("build")
                .args(release.then_some("--release"))
                .arg(&src)
                .env("CC", &cc)
                .env("ZEX_TARGET_DIR", dir.join(format!("t-{name}")))
                .guarded()
                .unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{name}: {err}");
            assert!(
                err.contains("error[E1101]") && said_it(&err),
                "{name}: {err}"
            );
            assert!(out.stdout.is_empty(), "{name}");
        }
        let out = zex()
            .arg("doctor")
            .current_dir(&dir)
            .env("CC", &cc)
            .env_remove("ZEX_TARGET_DIR")
            .guarded()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        let line = text.lines().find(|l| l.starts_with("stack probes"));
        assert!(
            line.is_some_and(|l| l.contains(" missing ") && said_it(l)),
            "{name}: {text}"
        );
        assert_eq!(out.status.code(), Some(1), "{name}: {text}");
    }
    let _ = fs::remove_dir_all(&dir);
}
