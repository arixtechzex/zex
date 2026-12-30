//! The `zex fmt` command.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

mod common;

fn root() -> PathBuf {
    let r = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    r.canonicalize().unwrap()
}

/// A fresh, empty directory for one test.
fn tmp(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("m5_fmt")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn zex(args: &[&str], dir: &Path) -> (i32, String, String) {
    let o = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(args)
        .current_dir(dir)
        .output();
    said(o.unwrap())
}

fn said(o: Output) -> (i32, String, String) {
    let text = |b: Vec<u8>| String::from_utf8(b).unwrap();
    (
        o.status.code().unwrap_or(-1),
        text(o.stdout),
        text(o.stderr),
    )
}

fn stdin(text: &str, args: &[&str]) -> (i32, String, String) {
    let mut c = Command::new(env!("CARGO_BIN_EXE_zex"));
    let c = c.args(["fmt", "--stdin"]).args(args);
    let c = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut c = c.spawn().unwrap();
    // It reads all of stdin before it prints anything.
    c.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    said(c.wait_with_output().unwrap())
}

/// Formatting `tests/fmt/x.zex` gives `x.fmt`, and formatting that again changes nothing.
#[test]
fn pairs() {
    let mut n = 0;
    for e in std::fs::read_dir(root().join("tests/fmt")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|x| x != "zex") {
            continue;
        }
        n += 1;
        let text = std::fs::read_to_string(&p).unwrap();
        let want = std::fs::read_to_string(p.with_extension("fmt")).unwrap();
        let (code, got, err) = stdin(&text, &[]);
        assert_eq!((code, err.as_str()), (0, ""), "{}", p.display());
        assert!(got == want, "{}: the result is\n{got}", p.display());
        assert_eq!(stdin(&text, &["--check"]).0, 1, "{}", p.display());
        assert_eq!(stdin(&want, &["--check"]).0, 0, "{}", p.display());
    }
    assert!(n >= 19, "{n} pairs");
}

/// Copies a directory recursively, leaving out build output.
fn copy_all(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap();
        if p.is_dir() && name != "target" {
            copy_all(&p, &to.join(name));
        } else if p.is_file() {
            std::fs::copy(&p, to.join(name)).unwrap();
        }
    }
}

/// The programs in `tests/run` behave the same after formatting.
#[test]
fn programs_do_the_same() {
    let dir = tmp("programs");
    copy_all(&root().join("tests/run"), &dir);
    let mut programs: Vec<PathBuf> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir() || p.extension().is_some_and(|x| x == "zex"))
        .collect();
    programs.sort();
    let names = programs.iter().map(|p| p.to_str().unwrap());
    let args: Vec<&str> = ["fmt"].into_iter().chain(names).collect();
    assert_eq!(zex(&args, &dir), (0, String::new(), String::new()));
    let next = std::sync::atomic::AtomicUsize::new(0);
    let work = || {
        let mut bad = Vec::new();
        while let Some(p) = programs.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            bad.extend(wrong(p).map(|w| format!("{}: {w}", p.display())));
        }
        bad
    };
    let bad: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(work)).collect();
        all.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert!(programs.len() > 190, "{} programs", programs.len());
    println!("{} programs", programs.len());
}

/// Writes the programs of `tests/attack`, which has many per file, and of
/// `tests/zir_borrow` as single files in `dir`.
fn attacks(dir: &Path) -> Vec<PathBuf> {
    let files = |d: &str| {
        let all = std::fs::read_dir(root().join("tests").join(d)).unwrap();
        all.map(|e| e.unwrap().path())
    };
    let mut all = Vec::new();
    for p in files("zir_borrow").filter(|p| p.extension().is_some_and(|x| x == "zex")) {
        let name = Path::new(p.file_name().unwrap()).to_path_buf();
        all.push((name, std::fs::read_to_string(&p).unwrap()));
    }
    for p in files("attack") {
        let text = std::fs::read_to_string(&p).unwrap();
        for part in text.split("//# ").skip(1) {
            let (name, text) = part.split_once('\n').unwrap();
            let group = p.file_stem().unwrap().to_str().unwrap();
            all.push((format!("{group}.{name}.zex").into(), text.to_string()));
        }
    }
    all.sort();
    let write = |(name, text): (PathBuf, String)| {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        p
    };
    all.into_iter().map(write).collect()
}

/// They must give the same errors after formatting, or behave the same if they have none.
#[test]
fn attacks_do_the_same() {
    let dir = tmp("attacks");
    let all = attacks(&dir);
    assert!(all.len() > 1200, "{} programs", all.len());
    let all = common::of_shard("attacks_do_the_same", all, |p| {
        p.file_name().unwrap().to_str().unwrap()
    });
    let next = std::sync::atomic::AtomicUsize::new(0);
    let does = |p: &Path, text: &str| {
        let p = p.to_str().unwrap();
        // What these do to memory only shows in a compiled program.
        let (code, out, err) = match text.contains("//native\n") {
            true => zex(&["run", p], &dir),
            false => zex(&["run", "--interp", p], &dir),
        };
        // A message can contain `]: ` as well.
        let heads = err
            .lines()
            .filter(|l| l.starts_with("error[") || l.starts_with("warning["));
        let codes = heads.filter_map(|l| l.split_once("]: "));
        let mut codes: Vec<String> = codes.map(|l| l.0.to_string()).collect();
        codes.sort();
        (code, no_places(&out), codes)
    };
    let work = || {
        let mut bad = Vec::new();
        while let Some(p) = all.get(next.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) {
            let text = std::fs::read_to_string(p).unwrap();
            let before = does(p, &text);
            let (code, _, err) = zex(&["fmt", p.to_str().unwrap()], &dir);
            if code != 0 {
                // It has a syntax error.
                if before.0 == 0 || err.contains("internal") {
                    bad.push(format!("{}: {err}", p.display()));
                }
                continue;
            }
            let after = does(p, &text);
            if before != after {
                bad.push(format!("{}: {before:?}, then {after:?}", p.display()));
            }
        }
        bad
    };
    let bad: Vec<String> = std::thread::scope(|s| {
        let all: Vec<_> = (0..common::jobs().min(8)).map(|_| s.spawn(work)).collect();
        all.into_iter().flat_map(|t| t.join().unwrap()).collect()
    });
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// How the result of a program from `tests/run` differs from its expected files, by the same
/// rules as in `suite.rs`, or `None`.
fn wrong(p: &Path) -> Option<String> {
    let of = |x: &str| match p.is_dir() {
        true => p.join(format!("expected.{x}")),
        false => p.with_extension(x),
    };
    let read = |p: PathBuf| std::fs::read_to_string(p).ok();
    let lines = |s: Option<String>| -> Vec<String> {
        let s = s.unwrap_or_default();
        s.lines()
            .filter(|l| !l.is_empty())
            .map(Into::into)
            .collect()
    };
    let mut c = Command::new(env!("CARGO_BIN_EXE_zex"));
    let args = lines(read(p.join("test.args")));
    if let Some((first, rest)) = args.split_first() {
        c.arg(first).arg("--interp").args(rest).current_dir(p);
    } else {
        c.args(["run", "--interp"]).arg(p).arg("--");
        c.args(lines(read(p.with_extension("args"))));
    }
    c.env(
        "ZEX_TARGET_DIR",
        p.parent()?.join("target").join(p.file_name()?),
    );
    let c = c
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut c = c.spawn().unwrap();
    // Read as bytes, since one of them isn't valid UTF-8.
    let given = std::fs::read(p.with_extension("in")).unwrap_or_default();
    // The program may exit before it has read everything.
    let _ = c.stdin.take().unwrap().write_all(&given);
    let (code, out, err) = said(c.wait_with_output().unwrap());
    let want = read(of("exit")).map_or(0, |s| s.trim().parse().unwrap());
    if code != want {
        return Some(format!("exit {code}, not {want}\n{err}"));
    }
    if Some(no_places(&out)) != read(of("out")).map(|s| no_places(&s)) {
        return Some(format!("prints something else:\n{out}"));
    }
    let err = no_places(&err);
    let parts = no_places(&read(of("err")).unwrap_or_default());
    let missing = parts.lines().find(|l| !err.contains(l));
    missing.map(|l| format!("says\n{err}and not\n{l}"))
}

/// Removes the line and column after file names, which formatting can
/// change, and any durations.
fn no_places(s: &str) -> String {
    let number = |s: &'static str| move |c: char| c.is_ascii_digit() || s.contains(c);
    let mut parts = s.split(".zex:");
    let mut out = String::from(parts.next().unwrap_or_default());
    for p in parts {
        out += ".zex:";
        out += p.trim_start_matches(number(":"));
    }
    let lines = out.lines().map(|l| match l.strip_suffix("ms)") {
        Some(l) => l.trim_end_matches(number("")),
        None => l,
    });
    lines.map(|l| format!("{l}\n")).collect()
}

/// Copies the `.zex` files of a directory in the repository to another one.
fn copy(from: &Path, to: &Path) -> usize {
    let mut n = 0;
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let p = e.unwrap().path();
        let name = p.file_name().unwrap();
        if p.is_dir() && name != "target" {
            n += copy(&p, &to.join(name));
        } else if p.extension().is_some_and(|x| x == "zex") {
            std::fs::copy(&p, to.join(name)).unwrap();
            n += 1;
        }
    }
    n
}

/// Formats a copy of all Zex code in the repository. The formatter checks its own result for
/// each file, so success means those checks passed.
#[test]
fn the_repository() {
    let dir = tmp("repository");
    let (mut n, dirs) = (
        0,
        ["lib", "tests/run", "tests/native", "bench/zex", "examples"],
    );
    for d in dirs {
        n += copy(&root().join(d), &dir.join(d));
    }
    assert!(n > 300, "{n} files");
    let args: Vec<&str> = ["fmt"].into_iter().chain(dirs).collect();
    assert_eq!(zex(&args, &dir), (0, String::new(), String::new()));
    let args: Vec<&str> = ["fmt", "--check"].into_iter().chain(dirs).collect();
    assert_eq!(zex(&args, &dir), (0, String::new(), String::new()));
    println!("{n} of {n} files");
}

#[test]
fn check_writes_nothing() {
    let dir = tmp("check");
    std::fs::write(dir.join("a.zex"), "fc  a( ) { }\n").unwrap();
    std::fs::write(dir.join("b.zex"), "fc b() {}\n").unwrap();
    let (code, out, err) = zex(&["fmt", "--check", "a.zex", "b.zex"], &dir);
    assert_eq!((code, out.as_str(), err.as_str()), (1, "a.zex\n", ""));
    let text = std::fs::read_to_string(dir.join("a.zex")).unwrap();
    assert_eq!(text, "fc  a( ) { }\n");
    assert_eq!(zex(&["fmt", "a.zex"], &dir).0, 0);
    let text = std::fs::read_to_string(dir.join("a.zex")).unwrap();
    assert_eq!(text, "fc a() {}\n");
}

#[test]
fn a_file_with_an_error_stays() {
    let dir = tmp("error");
    std::fs::write(dir.join("a.zex"), "fc a( {\n").unwrap();
    std::fs::write(dir.join("b.zex"), "fc  b() { }\n").unwrap();
    let (code, _, err) = zex(&["fmt", "a.zex", "b.zex"], &dir);
    assert_eq!(code, 2);
    assert!(
        err.contains("error[E0201]") && err.contains("a.zex:1:"),
        "{err}"
    );
    let read = |f: &str| std::fs::read_to_string(dir.join(f)).unwrap();
    assert_eq!(
        (read("a.zex").as_str(), read("b.zex").as_str()),
        ("fc a( {\n", "fc b() {}\n")
    );
}

/// Creates badly formatted files with the given names.
fn ugly(dir: &Path, names: &[&str]) {
    for n in names {
        let p = dir.join(n);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, "fc  a( ) { }\n").unwrap();
    }
}

fn is_pretty(p: &Path) -> bool {
    std::fs::read(p).unwrap() == b"fc a() {}\n"
}

fn names(dir: &Path) -> Vec<String> {
    let all = std::fs::read_dir(dir).unwrap();
    let name = |e: std::io::Result<std::fs::DirEntry>| e.unwrap().file_name();
    let mut all: Vec<_> = all.map(|e| name(e).into_string().unwrap()).collect();
    all.sort();
    all
}

#[test]
fn a_package_is_src_tests_and_benches() {
    let dir = tmp("package");
    let inside = [
        "src/main.zex",
        "src/a/b.zex",
        "tests/t.zex",
        "benches/b.zex",
    ];
    let outside = [
        "x.zex",
        "src/target/x.zex",
        "src/.x.zex",
        "src/.git/x.zex",
        "src/x.txt",
        "other/x.zex",
    ];
    ugly(&dir, &inside);
    ugly(&dir, &outside);
    let nothing = "fmt: there is no package here";
    let (code, _, err) = zex(&["fmt"], &dir);
    assert!(code == 2 && err.contains(&nothing[5..]), "{err}");
    std::fs::write(
        dir.join("zex.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\n",
    )
    .unwrap();
    let (code, out, _) = zex(&["fmt", "--check"], &dir);
    assert_eq!(code, 1);
    let mut said: Vec<&str> = out.lines().collect();
    said.sort_unstable();
    assert_eq!(
        said,
        [
            "benches/b.zex",
            "src/a/b.zex",
            "src/main.zex",
            "tests/t.zex"
        ]
    );
    assert_eq!(zex(&["fmt"], &dir), (0, String::new(), String::new()));
    assert!(inside.iter().all(|n| is_pretty(&dir.join(n))));
    assert!(!outside.iter().any(|n| is_pretty(&dir.join(n))));
}

#[test]
fn what_is_not_there_is_an_error() {
    let dir = tmp("nothing");
    ugly(&dir, &["a.zex"]);
    let (code, _, err) = zex(&["fmt", "a.zex", "b.zex"], &dir);
    assert_eq!((code, err.as_str()), (2, "error: `b.zex` does not exist\n"));
    assert!(!is_pretty(&dir.join("a.zex")));
    assert_eq!(zex(&["fmt", "--wrong"], &dir).0, 2);
    assert_eq!(zex(&["fmt", "--stdin", "a.zex"], &dir).0, 2);
}

/// `zex fmt` on a directory changes nothing outside it.
#[cfg(unix)]
#[test]
fn links_are_not_followed_out_of_a_directory() {
    use std::os::unix::fs::symlink;
    let dir = tmp("links");
    ugly(
        &dir,
        &["out/a.zex", "out/d/b.zex", "in/c.zex", "p/zex.toml"],
    );
    symlink("../out/a.zex", dir.join("in/a.zex")).unwrap();
    symlink("../out/d", dir.join("in/d")).unwrap();
    symlink(".", dir.join("in/again")).unwrap();
    symlink("nowhere", dir.join("in/n.zex")).unwrap();
    symlink("../out", dir.join("p/src")).unwrap();
    assert_eq!(
        zex(&["fmt", "in", "p"], &dir),
        (0, String::new(), String::new())
    );
    assert!(is_pretty(&dir.join("in/c.zex")));
    assert!(!is_pretty(&dir.join("out/a.zex")));
    assert!(!is_pretty(&dir.join("out/d/b.zex")));
    // A link named explicitly stands for the file it points to, and remains a link.
    let (code, _, err) = zex(&["fmt", "in/a.zex", "out/a.zex"], &dir);
    assert_eq!((code, err.as_str()), (0, ""));
    assert!(is_pretty(&dir.join("out/a.zex")));
    assert!(dir.join("in/a.zex").is_symlink());
    assert_eq!(names(&dir.join("out")), ["a.zex", "d"]);
}

/// The result goes into a new file, which must not be more accessible than the old one.
#[cfg(unix)]
#[test]
fn the_mode_of_a_file_stays() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tmp("mode");
    let mode = |n: &str| dir.join(n).metadata().unwrap().permissions().mode() & 0o7777;
    let set = |n: &str, m| {
        std::fs::set_permissions(dir.join(n), std::fs::Permissions::from_mode(m)).unwrap()
    };
    for m in [0o600, 0o644, 0o755, 0o640, 0o666] {
        ugly(&dir, &["a.zex"]);
        set("a.zex", m);
        assert_eq!(zex(&["fmt", "a.zex"], &dir).0, 0);
        assert!(is_pretty(&dir.join("a.zex")));
        assert_eq!(mode("a.zex"), m);
    }
    // Read-only, although a new file could replace it.
    ugly(&dir, &["b.zex", "d/c.zex"]);
    set("b.zex", 0o444);
    set("d", 0o555);
    let write = |p| std::fs::OpenOptions::new().write(true).open(dir.join(p));
    if write("b.zex").is_ok() {
        // We are root, who can write anything.
        return;
    }
    let (code, _, err) = zex(&["fmt", "b.zex", "d"], &dir);
    let told = err.contains("cannot write `b.zex`") && err.contains("cannot write `d/c.zex`");
    let stayed = !is_pretty(&dir.join("b.zex")) && !is_pretty(&dir.join("d/c.zex"));
    let left = (names(&dir), names(&dir.join("d")));
    let checked = zex(&["fmt", "--check", "b.zex"], &dir).0;
    set("d", 0o755);
    set("d/c.zex", 0o000);
    let unread = zex(&["fmt", "d"], &dir);
    set("d/c.zex", 0o644);
    assert!(code == 2 && told && stayed, "{err}");
    assert_eq!(left.0, ["a.zex", "b.zex", "d"]);
    assert_eq!(left.1, ["c.zex"]);
    assert_eq!(checked, 1);
    assert!(
        unread.0 == 2 && unread.2.contains("cannot read `d/c.zex`"),
        "{}",
        unread.2
    );
}

/// A pipe may never end, so it must not be read.
#[cfg(unix)]
#[test]
fn only_files_are_read() {
    let dir = tmp("pipe");
    ugly(&dir, &["a.zex"]);
    let made = Command::new("mkfifo").arg(dir.join("p.zex")).status();
    assert!(made.unwrap().success());
    assert_eq!(zex(&["fmt", "."], &dir), (0, String::new(), String::new()));
    assert!(is_pretty(&dir.join("a.zex")));
    let (code, _, err) = zex(&["fmt", "p.zex"], &dir);
    assert_eq!(
        (code, err.as_str()),
        (2, "error: `p.zex` is not a file and not a directory\n")
    );
}

/// If somebody saves a file while it is being formatted, that change isn't lost: the file always
/// holds either the one text or the other.
#[test]
fn a_file_that_changes_is_not_written_over() {
    let dir = tmp("changes");
    let p = dir.join("a.zex");
    // Large enough for formatting to take a while.
    let text = |n: usize| format!("const  A = {n}\n{}", "fc  a( ) { }\n".repeat(20_000));
    let (mut refused, mut done) = (0, 0);
    for n in 0..20 {
        std::fs::write(&p, text(0)).unwrap();
        let mut c = Command::new(env!("CARGO_BIN_EXE_zex"));
        let c = c.arg("fmt").arg(&p).stderr(Stdio::piped()).spawn().unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5 * n));
        // Replace the file the way an editor does.
        std::fs::write(dir.join("new"), text(1)).unwrap();
        std::fs::rename(dir.join("new"), &p).unwrap();
        let (code, _, err) = said(c.wait_with_output().unwrap());
        let now = std::fs::read_to_string(&p).unwrap();
        // Either it read and formatted the new text, or it had finished before the save.
        assert!(now == text(1) || now.starts_with("const A = 1\n"), "{n}");
        match err.contains("it was changed at the same time") {
            true => refused += 1,
            false => assert_eq!((code, err.as_str()), (0, "")),
        }
        done += 1;
        assert_eq!(names(&dir), ["a.zex"]);
    }
    println!("{refused} of {done} refused");
}

#[test]
fn what_is_in_a_file() {
    let dir = tmp("bytes");
    let write = |n: &str, b: &[u8]| std::fs::write(dir.join(n), b).unwrap();
    let read = |n: &str| std::fs::read(dir.join(n)).unwrap();
    write("empty.zex", b"");
    write("lines.zex", b"\n\n");
    write("crlf.zex", b"\xef\xbb\xbf// a\r\nfc a() {\r\n}\r\n");
    write("bad.zex", b"fc  a() {\n}\n// \xff\n");
    write("zero.zex", b"fc  a() {}\n\0");
    let (code, _, err) = zex(&["fmt", "."], &dir);
    assert_eq!(code, 2);
    assert!(err.contains("`./bad.zex` is not UTF-8: line 3 "), "{err}");
    assert!(err.contains("./zero.zex:2:1"), "{err}");
    assert_eq!(read("empty.zex"), b"");
    assert_eq!(read("lines.zex"), b"");
    assert_eq!(read("crlf.zex"), b"// a\nfc a() {}\n");
    assert_eq!(read("bad.zex"), b"fc  a() {\n}\n// \xff\n");
    assert_eq!(read("zero.zex"), b"fc  a() {}\n\0");
}

/// The output is complete or empty.
#[test]
fn stdin_with_an_error_gives_nothing() {
    assert_eq!(
        stdin("fc  a( ) { }", &[]),
        (0, "fc a() {}\n".into(), String::new())
    );
    assert_eq!(stdin("", &[]), (0, String::new(), String::new()));
    let (code, out, err) = stdin("fc  a( ) { }\nfc", &[]);
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.contains("<stdin>:2:3"), "{err}");
}

/// Every error quotes its source line, and here that line is as long as the file.
#[test]
fn many_errors_do_not_fill_the_memory() {
    let (code, out, err) = stdin(&format!("const A = {}", "$ ".repeat(100_000)), &[]);
    assert_eq!((code, out.as_str()), (2, ""));
    assert!(err.len() < 4 << 20, "{} bytes", err.len());
    assert!(err.contains("  = note: the first 100 of 10000 are shown\n"));
    let end = "error: 90001 more errors are not shown\nerror: could not compile: 100001 errors\n";
    assert!(err.ends_with(end), "{}", &err[err.len() - 200..]);
    let (_, _, err) = stdin(&format!("const A = {}", "$ ".repeat(200)), &[]);
    assert!(err.contains("  = note: the first 100 of 200 are shown\n"));
}

/// At any moment, each file is either entirely old or entirely new.
#[test]
fn a_run_that_is_killed_leaves_whole_files() {
    let dir = tmp("killed");
    let old = "fc  a( ) { }\n".repeat(500);
    let new = "fc a() {}\n".repeat(500);
    let files: Vec<PathBuf> = (0..100).map(|n| dir.join(format!("{n}.zex"))).collect();
    let fmt = || {
        files.iter().for_each(|f| std::fs::write(f, &old).unwrap());
        let mut c = Command::new(env!("CARGO_BIN_EXE_zex"));
        c.arg("fmt").arg(&dir).spawn().unwrap()
    };
    let start = std::time::Instant::now();
    assert!(fmt().wait().unwrap().success());
    let whole = start.elapsed();
    let mut partly = 0;
    for n in 0..20 {
        let mut c = fmt();
        std::thread::sleep(whole * n / 20);
        c.kill().unwrap();
        c.wait().unwrap();
        let mut done = 0;
        for f in &files {
            let now = std::fs::read_to_string(f).unwrap();
            assert!(now == old || now == new, "{}", f.display());
            done += usize::from(now == new);
        }
        partly += usize::from(0 < done && done < files.len());
    }
    // Leftover temporary files don't get in the way.
    assert!(fmt().wait().unwrap().success());
    for f in &files {
        assert!(std::fs::read_to_string(f).unwrap() == new);
    }
    println!("{partly} of 20 were killed in the middle");
}
