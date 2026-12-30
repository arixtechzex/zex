//! How programs are built: the library objects that all projects share, and
//! `zex build --release --pgo`.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ZEX: &str = env!("CARGO_BIN_EXE_zex");

/// A fresh, empty directory.
fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("m5_build/{name}"));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn write(p: impl AsRef<Path>, text: &str) {
    fs::create_dir_all(p.as_ref().parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

fn script(p: &Path, text: &str) {
    write(p, &format!("#!/bin/sh\n{text}\n"));
    fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
}

/// `zex` run in `d`, with `ZEX_HOME` set to `home` in it or next to it.
fn zex(d: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(ZEX);
    c.args(args).current_dir(d);
    for v in ["ZEX_TARGET_DIR", "ZEX_CFLAGS", "ZEX_LDFLAGS"] {
        c.env_remove(v);
    }
    c.env("ZEX_HOME", d.parent().unwrap().join("home"));
    c
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[track_caller]
fn ok(c: &mut Command) -> Output {
    let o = c.output().unwrap();
    assert!(o.status.success(), "{c:?}: {}", text(&o.stderr));
    o
}

#[track_caller]
fn fails(c: &mut Command, said: &[&str]) {
    let o = c.output().unwrap();
    let t = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{t}");
    for s in said {
        assert!(t.contains(s), "no `{s}` in:\n{t}");
    }
}

/// The C compiler to use inside wrapper scripts.
fn cc() -> String {
    std::env::var("CC").unwrap_or("cc".into())
}

/// A C compiler wrapper that logs what it compiles and adds arguments. It leaves out
/// `frame<size>.c`, which zex compiles once to check that the compiler adds stack probes.
fn counted(d: &Path, more: &str) -> (PathBuf, PathBuf) {
    let (cc_sh, log) = (d.join("cc.sh"), d.join("log"));
    let line = format!(
        "for a; do case $a in */frame*.c) ;; *.c) echo \"$(basename \"$a\")\" >> '{}';; esac; done\n\
         exec {} {more} \"$@\"",
        log.display(),
        cc()
    );
    script(&cc_sh, &line);
    (cc_sh, log)
}

/// The files compiled since the last call.
fn compiled(log: &Path) -> Vec<String> {
    let t = fs::read_to_string(log).unwrap_or_default();
    let _ = fs::remove_file(log);
    let mut all: Vec<_> = t.lines().map(String::from).collect();
    all.sort();
    all
}

const PROGRAM: &str = "\
fc main() {
    fix words = \"b a c\".split(\" \").to_list()
    print(\"{words.len()} {words}\")
}
";

fn project(d: &Path, name: &str) -> PathBuf {
    let p = d.join(name);
    write(p.join("a.zex"), PROGRAM);
    p
}

/// The runtime headers, which are stored with each shared object.
const HEADERS: [&str; 4] = ["zex_rt.h", "zex_ctx.h", "zex_wait.h", "zex_switch.h"];

fn kept(d: &Path) -> Vec<PathBuf> {
    let all = fs::read_dir(d.join("home/build")).into_iter().flatten();
    let mut all: Vec<_> = all.flatten().map(|f| f.path()).collect();
    all.sort();
    all
}

#[test]
fn the_library_is_compiled_once_for_all_projects() {
    let d = dir("once");
    let (cc, log) = counted(&d, "");
    let build = |p: &Path| ok(zex(p, &["run", "a.zex"]).env("CC", &cc)).stdout;
    let (one, two) = (project(&d, "one"), project(&d, "two"));
    let said = build(&one);
    let all = compiled(&log);
    let library = |f: &String| f.starts_with("m__") || f == "zex_rt.c";
    assert!(all.iter().filter(|f| library(f)).count() > 3, "{all:?}");
    assert_eq!(all.iter().filter(|f| library(f)).count(), kept(&d).len());
    assert_eq!(build(&two), said);
    let rest: Vec<_> = all.iter().filter(|f| !library(f)).cloned().collect();
    assert_eq!(compiled(&log), rest);
    assert!(rest
        .iter()
        .all(|f| f == "program.c" || f.starts_with("m_a_zex_")));
    // Shared objects contain nothing from a project, and nothing is left over.
    for k in kept(&d) {
        for f in fs::read_dir(&k).unwrap().flatten() {
            let (p, b) = (f.path(), fs::read(f.path()).unwrap());
            let name = one.to_str().unwrap().as_bytes();
            assert!(!b.windows(name.len()).any(|w| w == name), "{p:?}");
            let name = p.file_name().unwrap().to_str().unwrap();
            assert!(
                name == "object" || name.ends_with(".c") || HEADERS.contains(&name),
                "{name}"
            );
            // These belong to a single program.
            assert!(!["zex_set.c", "zex_active.c"].contains(&name), "{name}");
        }
    }
    // A different target, flag or compiler gives a different object.
    let n = kept(&d).len();
    let rebuilt = |c: &mut Command| {
        let _ = fs::remove_dir_all(two.join("target"));
        assert_eq!(ok(c.env("CC", &cc)).stdout, said);
        compiled(&log).len()
    };
    assert_eq!(
        rebuilt(zex(&two, &["run", "a.zex"]).env("ZEX_CFLAGS", "-O1")),
        all.len()
    );
    assert_eq!(kept(&d).len(), 2 * n);
    let n = kept(&d).len();
    // In a release build the library is compiled into the program, but the runtime isn't.
    for (compiles, keeps) in [(2, n + 1), (1, n + 1)] {
        let _ = fs::remove_dir_all(two.join("target"));
        ok(zex(&two, &["build", "--release", "a.zex"]).env("CC", &cc));
        assert_eq!(compiled(&log).len(), compiles);
        assert_eq!(kept(&d).len(), keeps);
    }
}

#[test]
fn what_is_kept_is_used_only_when_it_is_right() {
    let d = dir("right");
    // A system header that this test can change. It is backdated, because objects
    // aren't stored if a header changed just before compiling: it could have
    // changed while it was being read.
    let aged = |p: &Path| {
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        let f = fs::File::options().write(true).open(p).unwrap();
        f.set_modified(old).unwrap();
    };
    write(d.join("inc/math.h"), "#include_next <math.h>\n");
    aged(&d.join("inc/math.h"));
    let (cc, log) = counted(&d, &format!("-isystem '{}'", d.join("inc").display()));
    let p = project(&d, "p");
    let build = || {
        let _ = fs::remove_dir_all(p.join("target"));
        let o = ok(zex(&p, &["run", "a.zex"]).env("CC", &cc));
        assert!(text(&o.stdout).starts_with("3 "), "{}", text(&o.stdout));
        compiled(&log).len()
    };
    let all = build();
    let few = build();
    assert!(few < all && few > 0, "{few} of {all}");

    // Damaged objects are built again.
    let first = |f: &dyn Fn(Vec<u8>) -> Vec<u8>| {
        for k in kept(&d) {
            let o = k.join("object");
            fs::write(&o, f(fs::read(&o).unwrap())).unwrap();
        }
    };
    first(&|b| b[..b.len() - 1].to_vec());
    assert_eq!(build(), all);
    assert_eq!(build(), few);
    first(&|mut b| {
        let n = b.len();
        b[n / 2] ^= 1;
        b
    });
    assert_eq!(build(), all);
    first(&|_| Vec::new());
    assert_eq!(build(), all);
    first(&|_| b"zex object 1\n\n".to_vec());
    assert_eq!(build(), all);

    // The time of a header doesn't matter, only its contents.
    write(d.join("inc/math.h"), "#include_next <math.h>\n");
    assert_eq!(build(), few);
    write(
        d.join("inc/math.h"),
        "#include_next <math.h>\n#define Q 1\n",
    );
    aged(&d.join("inc/math.h"));
    assert_eq!(build(), all);
    assert_eq!(build(), few);
    // A stored source file that was altered is written again.
    for k in kept(&d) {
        fs::remove_file(k.join("object")).unwrap();
        fs::write(k.join("zex_rt.h"), "#error no\n").unwrap();
    }
    assert_eq!(build(), all);
    assert_eq!(build(), few);
}

#[test]
fn a_build_needs_no_place_to_keep_anything() {
    let d = dir("no_place");
    let p = project(&d, "p");
    let build = |home: &str| {
        let _ = fs::remove_dir_all(p.join("target"));
        let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_HOME", home));
        assert!(text(&o.stdout).starts_with("3 "), "{}", text(&o.stdout));
    };
    let s = |p: &Path| p.to_str().unwrap().to_string();
    // A relative path could point into the project, so it isn't used.
    build("home");
    assert!(!p.join("home").exists());
    // A regular file, and directories that aren't writable.
    write(d.join("file"), "");
    build(&s(&d.join("file")));
    let home = d.join("shut");
    fs::create_dir_all(home.join("build")).unwrap();
    fs::set_permissions(home.join("build"), fs::Permissions::from_mode(0o555)).unwrap();
    build(&s(&home));
    fs::set_permissions(home.join("build"), fs::Permissions::from_mode(0o755)).unwrap();
    // If others can write the directory, anybody could have planted an object.
    for (name, home_mode, build_mode) in [("all", 0o777, 0o755), ("group", 0o755, 0o775)] {
        let home = d.join(name);
        fs::create_dir_all(home.join("build")).unwrap();
        fs::set_permissions(home.join("build"), fs::Permissions::from_mode(build_mode)).unwrap();
        fs::set_permissions(&home, fs::Permissions::from_mode(home_mode)).unwrap();
        build(&s(&home));
        assert_eq!(
            fs::read_dir(home.join("build")).unwrap().count(),
            0,
            "{name}"
        );
    }
    // A link to another directory.
    let (home, out) = (d.join("link"), d.join("out"));
    fs::create_dir_all(&home).unwrap();
    fs::create_dir_all(&out).unwrap();
    symlink(&out, home.join("build")).unwrap();
    build(&s(&home));
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
}

#[test]
fn several_builds_at_once() {
    let d = dir("at_once");
    for round in 0..3 {
        let _ = fs::remove_dir_all(d.join("home"));
        std::thread::scope(|s| {
            for i in 0..8 {
                let d = &d;
                s.spawn(move || {
                    let p = project(d, &format!("p{round}_{i}"));
                    let o = ok(&mut zex(&p, &["run", "a.zex"]));
                    assert!(text(&o.stdout).starts_with("3 "));
                });
            }
        });
        for k in kept(&d) {
            let names = fs::read_dir(&k).unwrap().flatten().map(|f| f.file_name());
            let mut names: Vec<_> = names.map(|n| n.to_string_lossy().into_owned()).collect();
            names.sort();
            // The headers, the C file and its object, and nothing from another build.
            assert!(HEADERS.iter().all(|h| names.iter().any(|n| n == h)));
            assert_eq!(names.len(), HEADERS.len() + 2, "{names:?}");
        }
    }
}

const WORK: &str = "\
import std.env
fc work(n: int): int {
    var sum = 0
    loop i in 0..n {
        if i % 7 == 0 { sum += i } else { sum -= 1 }
    }
    sum
}
fc main() {
    fix n = env.args().len()
    print(\"{work(1000 * n)} of {n}\")
}
";

fn counting_works(d: &Path) -> bool {
    // With clang, profiling needs an LLVM tool that isn't installed everywhere.
    let p = d.join("try");
    write(p.join("a.zex"), PROGRAM);
    let exe = p.join("target/release/a");
    let args = [
        "build",
        "--release",
        "--pgo",
        exe.to_str().unwrap(),
        "a.zex",
    ];
    let o = zex(&p, &args).output().unwrap();
    let t = text(&o.stderr);
    if !o.status.success() {
        assert!(
            t.contains("llvm-profdata") || t.contains("cannot build a program that counts"),
            "{t}"
        );
        eprintln!("not tested, `--pgo` does not work here: {t}");
    }
    o.status.success()
}

#[test]
fn a_program_is_built_for_what_a_command_does() {
    let d = dir("pgo");
    if !counting_works(&d) {
        return;
    }
    let p = d.join("a place");
    write(p.join("a.zex"), WORK);
    let release = p.join("target/release");
    ok(&mut zex(&p, &["build", "--release", "a.zex"]));
    let plain = fs::read(release.join("a")).unwrap();
    let pgo = |cmd: &str| zex(&p, &["build", "--release", "--pgo", cmd, "a.zex"]);
    // The words are passed on as written, and the profile data stays where it is.
    let mut c = pgo("target/release/a 'x  y' \"$HOME\"");
    let o = ok(c
        .env("LLVM_PROFILE_FILE", p.join("out"))
        .env("GCOV_PREFIX", p.join("out")));
    assert_eq!(text(&o.stderr), "running target/release/a 'x  y' '$HOME'\n");
    let said = text(&o.stdout);
    let mut said = said.lines();
    assert!(said.next().unwrap().ends_with(" of 2"), "{said:?}");
    assert!(said.next().unwrap().ends_with("target/release/a"));
    let built = fs::read(release.join("a")).unwrap();
    assert!(built != plain, "what was counted changed nothing");
    // The profile itself made the difference, not just the flags for using one.
    ok(&mut pgo("target/release/a"));
    let other = fs::read(release.join("a")).unwrap();
    assert!(built != other, "another command gave the same program");
    ok(&mut pgo("target/release/a x y"));
    let built = fs::read(release.join("a")).unwrap();
    assert!(!built
        .windows(12)
        .any(|w| w == b"llvm_profile" || w == b"__gcov_merge"));
    let names = |d: &Path| {
        let all = fs::read_dir(d).unwrap().flatten().map(|f| f.file_name());
        let mut all: Vec<_> = all.map(|n| n.to_string_lossy().into_owned()).collect();
        all.sort();
        all
    };
    assert_eq!(names(&p), ["a.zex", "target"]);
    assert_eq!(names(&release), ["a", "gen.c", "gen.o"]);

    // If the training run doesn't end well, nothing is built and the old program stays.
    let dead = d.join("dead.sh");
    script(&dead, "target/release/a; kill -KILL $$");
    for (cmd, said) in [
        ("false", "so nothing was built"),
        (dead.to_str().unwrap(), "so nothing was built"),
        ("true", "did not run"),
        ("./nonesuch a", "cannot run `./nonesuch a`"),
        ("target/release/a | cat", "no shell runs it"),
        ("", "is empty"),
    ] {
        fails(&mut pgo(&cmd.replace("\\", "")), &[said]);
        assert_eq!(fs::read(release.join("a")).unwrap(), built, "{cmd}");
        assert_eq!(names(&release), ["a", "gen.c", "gen.o"]);
    }
    // A build without `--pgo` doesn't use the profile.
    ok(&mut zex(&p, &["build", "--release", "a.zex"]));
    assert_eq!(fs::read(release.join("a")).unwrap(), plain);
    for (args, said) in [
        (
            &["build", "--pgo", "a", "a.zex"][..],
            "goes with `--release`",
        ),
        (&["build", "--release", "--pgo"], "takes a command"),
        (
            &["build", "--release", "--emit", "zir", "--pgo", "a", "a.zex"],
            "goes with `--release`",
        ),
        (
            &[
                "build",
                "--release",
                "--target",
                "nowhere",
                "--pgo",
                "a",
                "a.zex",
            ],
            "this machine",
        ),
    ] {
        fails(&mut zex(&p, args), &[said]);
    }
}

#[test]
fn counting_with_c_and_with_every_way_to_end() {
    let d = dir("pgo_c");
    if !counting_works(&d) {
        return;
    }
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"p\"\nversion = \"1.0.0\"\nzex = \"0.2\"\n\
         [link]\nc_sources = [\"c/x.c\"]\nc_include = [\"c\"]\n",
    );
    write(p.join("c/x.h"), "long twice(long);\n");
    write(
        p.join("c/x.c"),
        "#include \"x.h\"\nlong twice(long x) { return x > 3 ? x * 2 : x + x; }\n",
    );
    write(
        p.join("src/main.zex"),
        "import std.proc\nextern \"C\" {\n    fc twice(x: i64): i64\n}\n\
         fc main() {\n    var sum = 0\n    loop i in 0..100 {\n\
         \x20       sum += (unsafe { twice(i.to_i64()) }).to_int()\n    }\n\
         \x20   print(sum)\n    proc.exit(0)\n}\n",
    );
    let build = ["build", "--release", "--pgo", "target/release/p"];
    let o = ok(&mut zex(&p, &build));
    assert!(text(&o.stdout).starts_with("9900\n"), "{}", text(&o.stdout));
    assert_eq!(
        ok(&mut Command::new(p.join("target/release/p"))).stdout,
        b"9900\n"
    );
    write(p.join("c/x.c"), "long twice(long x) { return x + }\n");
    fails(
        &mut zex(&p, &build),
        &["refused", "x.c, which `zex.toml` names"],
    );

    // A link that came with the project can't redirect the output.
    write(p.join("c/x.c"), "long twice(long x) { return x + x; }\n");
    let out = d.join("out");
    fs::create_dir_all(&out).unwrap();
    symlink(&out, p.join("target/release/pgo")).unwrap();
    fails(&mut zex(&p, &build), &["is a link that zex did not make"]);
    assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
}

#[test]
fn a_c_compiler_that_cannot_count_is_said() {
    let d = dir("pgo_cannot");
    let p = project(&d, "p");
    let build = ["build", "--release", "--pgo", "target/release/a", "a.zex"];
    let other = d.join("other.sh");
    script(
        &other,
        &format!(
            "[ \"$1\" = --version ] && {{ echo 'tinycc 1'; exit; }}\nexec {} \"$@\"",
            cc()
        ),
    );
    fails(
        zex(&p, &build).env("CC", &other),
        &["needs clang or gcc", "other.sh` is neither"],
    );
    // clang only. If `cc` is gcc (Linux), the script needs the real clang, because zex passes
    // `-mllvm` to a compiler that identifies as clang and gcc doesn't accept it.
    let cc_says = text(&Command::new(cc()).arg("--version").output().unwrap().stdout);
    let real = match cc_says.contains("clang") {
        true => cc(),
        false => "clang".into(),
    };
    let clang = d.join("clang.sh");
    script(
        &clang,
        &format!(
            "case $1 in --version) echo 'clang version 1'; exit;; \
             -print-prog-name*) echo llvm-profdata; exit;; esac\nexec {real} \"$@\""
        ),
    );
    let there = |tool: &str| Command::new(tool).arg("--version").output().is_ok();
    if !there(&real) {
        println!("not checked: clang without llvm-profdata, as there is no clang");
    } else if !there("llvm-profdata") {
        fails(
            zex(&p, &build).env("CC", &clang),
            &["needs `llvm-profdata`", "CC=gcc"],
        );
    }
    // If gcc finds no profile it only warns, and builds the program without it.
    let version = Command::new(cc()).arg("--version").output().unwrap();
    if text(&version.stdout).contains("Free Software Foundation") {
        let loses = d.join("loses.sh");
        let line = format!(
            "for a; do case $a in */done/*.o) rm -f \"${{a%.o}}.gcda\";; esac; done\nexec {} \"$@\"",
            cc()
        );
        script(&loses, &line);
        fails(
            zex(&p, &build).env("CC", &loses),
            &["did not find what the program counted"],
        );
    }
    assert!(!p.join("target/release/a").exists());
}

/// Two programs with the same name in one `target/`, built at the same time and one after the
/// other. Each run gets the right one, and neither causes the other to be rebuilt.
#[test]
fn two_programs_of_one_name() {
    let d = dir("names");
    let p = d.join("p");
    let text_of = |w: &str, n: usize| {
        format!("fc main() {{\n    fix all = [{n}, 1]\n    print(\"{w} {{all[0]}}\")\n}}\n")
    };
    let (cc_sh, log) = counted(&d, "");
    let run = |w: &str| {
        let f = format!("{w}/x.zex");
        let o = ok(zex(&p, &["run", &f]).env("CC", &cc_sh));
        text(&o.stdout)
    };
    for n in 0..12 {
        write(p.join("a/x.zex"), &text_of("a", n));
        write(p.join("b/x.zex"), &text_of("b", n));
        std::thread::scope(|s| {
            for w in ["a", "b", "a", "b"] {
                let run = &run;
                s.spawn(move || assert_eq!(run(w), format!("{w} {n}\n")));
            }
        });
    }
    compiled(&log);
    for w in ["a", "b", "a", "b"] {
        assert_eq!(run(w), format!("{w} 11\n"));
    }
    assert_eq!(compiled(&log), Vec::<String>::new());
    let gen = fs::read_dir(p.join("target/debug/gen.c"))
        .unwrap()
        .flatten();
    assert_eq!(gen.filter(|f| f.path().is_dir()).count(), 2);
    // The program that was built last is the one found there.
    let exe = p.join("target/debug/x");
    for w in ["a", "b", "a"] {
        ok(&mut zex(&p, &["build", &format!("{w}/x.zex")]));
        let o = ok(&mut Command::new(&exe));
        assert_eq!(text(&o.stdout), format!("{w} 11\n"));
    }
    let left = fs::read_dir(p.join("target/debug")).unwrap().flatten();
    let mut left: Vec<_> = left.map(|f| f.file_name()).collect();
    left.sort();
    assert_eq!(left, ["gen.c", "gen.o", "x"]);
}

/// `ZEX_ZIR_BORROW=off` and `report` accept programs that the second borrow check may reject.
/// Such a build is never cached and never uses a cached one.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn a_build_without_the_second_check_is_not_kept() {
    let d = dir("unchecked");
    let p = project(&d, "p");
    let (cc, log) = counted(&d, "");
    let build = |mode: Option<&str>| {
        let mut c = zex(&p, &["build", "a.zex"]);
        c.env("CC", &cc).env_remove("ZEX_ZIR_BORROW");
        if let Some(m) = mode {
            c.env("ZEX_ZIR_BORROW", m);
        }
        let o = ok(&mut c);
        (
            text(&o.stderr).contains("ZEX_ZIR_BORROW"),
            compiled(&log).len(),
        )
    };
    for mode in ["off", "report"] {
        let _ = fs::remove_dir_all(p.join("target"));
        // Not cached, so the message appears every time and the next build checks again.
        assert!(build(Some(mode)).0, "{mode}");
        assert!(build(Some(mode)).0, "{mode}");
        let front = fs::read_dir(p.join("target")).unwrap().flatten();
        assert!(!has_front(front.map(|e| e.path()).collect()), "{mode}");
        assert!(!build(None).0);
        // Now the build is cached, but not for a build with the variable set.
        assert_eq!(build(None), (false, 0));
        assert!(build(Some(mode)).0, "{mode}");
    }
}

/// Whether one of these paths, or anything inside them, is a build record.
fn has_front(mut todo: Vec<PathBuf>) -> bool {
    while let Some(p) = todo.pop() {
        if p.file_name().is_some_and(|n| n == "front.txt") {
            return true;
        }
        todo.extend(
            fs::read_dir(&p)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path()),
        );
    }
    false
}

/// One program that is edited between builds. A cached result for one version
/// is never used for the other.
#[test]
fn one_program_with_an_edit_in_between() {
    let d = dir("edit");
    let p = d.join("p");
    let write_n = |n: usize| {
        let t = format!("fc main() {{ print(\"n{{{n} + 0}}\") }}\n");
        write(p.join("x.zex"), &t);
    };
    // Slow enough for the other build to write in the meantime.
    let slow = d.join("slow.sh");
    script(
        &slow,
        &format!(
            "case \"$*\" in *' -c '*) sleep 0.2;; esac\nexec {} \"$@\"",
            cc()
        ),
    );
    let run = || {
        zex(&p, &["run", "x.zex"])
            .env("CC", &slow)
            .output()
            .unwrap()
    };
    for n in 0..6 {
        write_n(n);
        std::thread::scope(|s| {
            s.spawn(run);
            std::thread::sleep(std::time::Duration::from_millis(60));
            write_n(n + 100);
            s.spawn(run);
        });
        for n in [n, n + 100] {
            write_n(n);
            assert_eq!(text(&run().stdout), format!("n{n}\n"));
        }
    }
}

#[test]
fn a_c_compiler_that_was_asked_for_and_does_not_run() {
    let d = dir("cc");
    let p = project(&d, "p");
    let (gone, sick) = (d.join("gone"), d.join("sick.sh"));
    script(&sick, "echo no licence >&2; exit 3");
    let sick = sick.to_str().unwrap();
    for (cc, said) in [
        ("no-such-cc", "`no-such-cc`, does not run: "),
        (gone.to_str().unwrap(), "gone`, does not run: "),
        (sick, "--version`: exit status: 3"),
    ] {
        for args in [&["run"][..], &["build"], &["build", "--release"]] {
            let args = [args, &["a.zex"]].concat();
            fails(zex(&p, &args).env("CC", cc), &["variable `CC`", said]);
        }
        let o = zex(&p, &["doctor"]).env("CC", cc).output().unwrap();
        assert_eq!(o.status.code(), Some(1));
        assert!(text(&o.stdout).contains(said), "{}", text(&o.stdout));
        assert!(!p.join("target").exists());
    }
    // The interpreter needs no C compiler, and an empty variable counts as unset.
    ok(zex(&p, &["run", "--interp", "a.zex"]).env("CC", sick));
    ok(zex(&p, &["run", "a.zex"]).env("CC", ""));
    // `CC` has to be a single program without arguments.
    for cc in ["no-such-cc -m64", " "] {
        fails(zex(&p, &["run", "a.zex"]).env("CC", cc), &["E0805", "`CC`"]);
    }
}

#[test]
fn a_link_is_done_again_when_what_it_reads_changes() {
    let d = dir("link_inputs");
    let p = d.join("p");
    let toml = |libs: &str| {
        let t = "[package]\nname = \"l\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n[link]\n";
        write(p.join("zex.toml"), &format!("{t}libs = [{libs}]\n"));
    };
    toml("\"w\"");
    write(
        p.join("src/main.zex"),
        "extern \"C\" fc c_val(): i32\nfc main() { print(unsafe { c_val() }) }\n",
    );
    // A library that keeps its name while its contents change.
    let lib = d.join("lib/libw.a");
    fs::create_dir_all(lib.parent().unwrap()).unwrap();
    let make = |n: i32| {
        let (c, o) = (d.join("v.c"), d.join("w.o"));
        write(&c, &format!("int c_val(void) {{ return {n}; }}\n"));
        ok(Command::new(cc()).args(["-c", "-o"]).arg(&o).arg(&c));
        let _ = fs::remove_file(&lib);
        ok(Command::new("ar").arg("rcs").arg(&lib).arg(&o));
    };
    let run = || {
        let mut c = zex(&p, &["run"]);
        c.env("ZEX_LIB_DIRS", lib.parent().unwrap());
        c
    };
    for n in [1, 2, 3, 4, 5] {
        make(n);
        assert_eq!(text(&ok(&mut run()).stdout), format!("{n}\n"));
    }
    // `CC`, `ZEX_CFLAGS` and `[link] libs` are each part of the key of a link.
    let log = d.join("links");
    let wrap = |name: &str| {
        let p = d.join(name);
        let line = format!(
            "case \" $* \" in *' -c '* | *' -S '*) ;; *' -o '*) echo link >> '{}';; esac\nexec {} \"$@\"",
            log.display(),
            cc()
        );
        script(&p, &line);
        p
    };
    let (one, two) = (wrap("cc1.sh"), wrap("cc2.sh"));
    let links = |c: &Path, cflags: &str| {
        let _ = fs::remove_file(&log);
        let out = ok(run().env("CC", c).env("ZEX_CFLAGS", cflags)).stdout;
        assert_eq!(text(&out), "5\n");
        fs::read_to_string(&log).unwrap_or_default().lines().count()
    };
    // The stack probe check doesn't link a program, so it isn't counted.
    assert_eq!(links(&one, ""), 1);
    assert_eq!(links(&one, ""), 0);
    assert_eq!(links(&one, "-O1"), 1);
    toml("\"w\", \"z\"");
    fs::copy(&lib, d.join("lib/libz.a")).unwrap();
    assert_eq!(links(&one, "-O1"), 1);
    assert_eq!(links(&two, "-O1"), 1);
    assert_eq!(links(&two, "-O1"), 0);
}

/// On macOS zex directly starts the compiler that `/usr/bin/cc` would start
/// and records which one that is. If the recorded one has disappeared or
/// changed, zex looks it up again.
#[test]
#[cfg(target_os = "macos")]
fn the_c_compiler_is_started_without_xcrun() {
    let d = dir("real_cc");
    let p = project(&d, "p");
    let kept = d.join("home/cc/cc-cc.txt");
    let build = || {
        let _ = fs::remove_dir_all(p.join("target"));
        let out = ok(zex(&p, &["run", "a.zex"]).env_remove("CC")).stdout;
        assert!(text(&out).starts_with("3 "));
        let t = fs::read_to_string(&kept).unwrap();
        let lines: Vec<String> = t.lines().map(String::from).collect();
        let real = Path::new(&lines[3]);
        assert!(real.is_absolute() && real.is_file(), "{t}");
        assert!(!lines[3].starts_with("/usr/bin/"), "{t}");
        lines
    };
    let lines = build();
    let change = |n: usize, to: &str| {
        let mut l = lines.clone();
        l[n] = to.into();
        fs::write(&kept, l.join("\n") + "\n").unwrap();
    };
    // The path no longer exists, as after moving the developer tools.
    change(3, "/nowhere/clang");
    assert_eq!(build(), lines);
    // The path exists but the file is different, as after an update.
    change(4, "0 0 0");
    assert_eq!(build(), lines);
    // The SDK no longer exists.
    change(5, "SDKROOT /nowhere/MacOSX.sdk");
    assert_eq!(build(), lines);
    // The link key says which compiler was used.
    let stamp = fs::read_dir(p.join("target/debug/gen.c")).unwrap();
    let link = stamp
        .flatten()
        .find_map(|e| fs::read_to_string(e.path().join("link.txt")).ok())
        .unwrap();
    assert!(
        link.lines()
            .nth(1)
            .is_some_and(|l| l.starts_with(&lines[3])),
        "{link}"
    );
}

/// The machine's C compiler, except that while a file `sick` exists next to it,
/// it writes half of its output and then does what `sick` says. `at` selects
/// when: `compile`, `link`, `expand` (`-E`), or `probe` (the check that the
/// compiler adds stack probes).
fn sick_cc(d: &Path, at: &str) -> PathBuf {
    let cc_sh = d.join("cc.sh");
    let line = format!(
        "kind=link; out=\n\
         for a; do\n\
         \x20 [ \"$last\" = -o ] && out=$a\n\
         \x20 case $a in -c) kind=compile;; -E) kind=expand;; -S) kind=probe;; esac\n\
         \x20 last=$a\n\
         done\n\
         [ \"$1\" = --version ] && kind=asked\n\
         if [ -e '{0}/sick' ] && [ $kind = {at} ]; then\n\
         \x20 [ -n \"$out\" ] && printf half > \"$out\"\n\
         \x20 . '{0}/sick'\n\
         fi\n\
         exec {1} \"$@\"",
        d.display(),
        cc()
    );
    script(&cc_sh, &line);
    cc_sh
}

/// The ways a C compiler can be stopped, and what the error must say. A signal ends the
/// compiler itself, or a program it started, which it then reports (clang's messages are
/// copied from macOS, gcc's from its source). Or it can't start a program because the machine
/// has no room for another process.
const STOPS: [(&str, &[&str]); 9] = [
    ("kill -KILL $$", &["was stopped by SIGKILL", "memory"]),
    ("kill -SEGV $$", &["crashed with SIGSEGV", "fault in the C compiler"]),
    ("kill -TERM $$", &["was stopped by SIGTERM"]),
    (
        "echo 'gcc: fatal error: Killed signal terminated program cc1' >&2\n\
         echo 'compilation terminated.' >&2\nexit 1",
        &["`cc1`, which `", "was stopped by SIGKILL", "memory"],
    ),
    (
        "echo 'gcc: internal compiler error: Segmentation fault signal terminated program cc1' >&2\n\
         echo 'Please submit a full bug report, with preprocessed source.' >&2\nexit 4",
        &["`cc1`, which `", "crashed with SIGSEGV"],
    ),
    (
        "echo 'collect2: fatal error: ld terminated with signal 9 [Killed]' >&2\n\
         echo 'compilation terminated.' >&2\nexit 1",
        &["`ld`, which `", "was stopped by SIGKILL"],
    ),
    (
        "echo 'clang: error: unable to execute command: Killed: 9' >&2\n\
         echo 'clang: error: linker command failed due to signal (use -v to see invocation)' >&2\nexit 1",
        &["the linker, which `", "was stopped by SIGKILL"],
    ),
    (
        "echo 'clang: error: unable to execute command: Trace/BPT trap: 5' >&2\n\
         echo 'clang: error: clang frontend command failed due to signal (use -v to see invocation)' >&2\nexit 254",
        &["the clang frontend, which `", "crashed with SIGTRAP"],
    ),
    (
        "echo 'clang: error: unable to execute command: posix_spawn failed: Resource temporarily unavailable' >&2\nexit 1",
        &["could not start a program", "Resource temporarily unavailable", "too many processes"],
    ),
];

/// What must not be said about a C compiler that didn't finish.
const NOT_SAID: &[&str] = &[
    "bug in zex",
    "refused",
    "cannot guard the stack",
    "E1101",
    "E0805",
    "cannot be linked",
];

/// Builds with a [`sick_cc`] that stops in each of these ways. The error must be E1131 with
/// `doing` and claim nothing false. Once the compiler works again, the same build succeeds, so
/// nothing from the failed one was cached.
#[track_caller]
fn stops_and_is_well_again(d: &Path, at: &str, build: &[&str], doing: &str, says: &str) {
    let p = d.join("p");
    let cc = sick_cc(d, at);
    let zex_cc = |args: &[&str]| {
        let mut c = zex(&p, args);
        c.env("CC", &cc);
        c
    };
    for (how, said) in STOPS {
        let _ = fs::remove_dir_all(p.join("target"));
        fs::write(d.join("sick"), how).unwrap();
        let o = zex_cc(build).output().unwrap();
        let t = text(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{how}: {t}");
        assert!(t.contains("error[E1131]"), "{how}: {t}");
        assert!(t.contains(doing), "{how}: no `{doing}` in:\n{t}");
        for s in said {
            assert!(t.contains(s), "{how}: no `{s}` in:\n{t}");
        }
        for s in NOT_SAID {
            assert!(!t.contains(s), "{how}: `{s}` in:\n{t}");
        }
        fs::remove_file(d.join("sick")).unwrap();
        ok(&mut zex_cc(build));
        let exe = match build.contains(&"--release") {
            true => "target/release/p",
            false => "target/debug/p",
        };
        assert_eq!(text(&ok(&mut Command::new(p.join(exe))).stdout), says);
    }
}

/// A package with C code of its own.
fn with_c(d: &Path) {
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"p\"\nversion = \"1.0.0\"\nzex = \"0.2\"\n\
         [link]\nc_sources = [\"c/x.c\"]\n",
    );
    write(p.join("c/x.c"), "long twice(long x) { return x + x; }\n");
    write(
        p.join("src/main.zex"),
        "extern \"C\" {\n    fc twice(x: i64): i64\n}\n\
         fc main() {\n    print(unsafe { twice(21) })\n}\n",
    );
}

/// A package without C code.
fn without_c(d: &Path) {
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"p\"\nversion = \"1.0.0\"\nzex = \"0.2\"\n",
    );
    write(p.join("src/main.zex"), "fc main() {\n    print(42)\n}\n");
}

#[test]
fn a_c_compiler_that_is_stopped_at_generated_code() {
    let d = dir("stopped_generated");
    without_c(&d);
    stops_and_is_well_again(&d, "compile", &["build"], ".c`", "42\n");
}

#[test]
fn a_c_compiler_that_is_stopped_at_c_of_a_package() {
    let d = dir("stopped_own");
    with_c(&d);
    stops_and_is_well_again(&d, "expand", &["build"], "c/x.c`", "42\n");
    stops_and_is_well_again(&d, "compile", &["build"], "c/x.c`", "42\n");
}

#[test]
fn a_c_compiler_that_is_stopped_at_the_link() {
    let d = dir("stopped_link");
    without_c(&d);
    let build = ["build", "--release"];
    stops_and_is_well_again(&d, "link", &build, "while it linked the program", "42\n");
}

/// If the compiler is stopped during the stack probe check, that says nothing about its probes.
/// Neither a build nor `zex doctor` may claim so or blame a flag of the user.
#[test]
fn a_c_compiler_that_is_stopped_at_the_check_of_the_stack() {
    let d = dir("stopped_probe");
    without_c(&d);
    let doing = "while it checked that the stack can be guarded";
    stops_and_is_well_again(&d, "probe", &["build"], doing, "42\n");
    let (p, cc) = (d.join("p"), d.join("cc.sh"));
    let _ = fs::remove_dir_all(p.join("target"));
    fs::write(d.join("sick"), STOPS[0].0).unwrap();
    let o = zex(&p, &["build"])
        .env("CC", &cc)
        .env("ZEX_CFLAGS", "-O1")
        .output()
        .unwrap();
    let t = text(&o.stderr);
    assert!(t.contains("error[E1131]") && !t.contains("E0805"), "{t}");
    let all = fs::read_dir(p.join("target/debug/gen.o"))
        .unwrap()
        .flatten();
    let all: Vec<_> = all.map(|f| f.file_name()).collect();
    assert!(all.is_empty(), "{all:?}");
    let o = zex(&p, &["doctor"]).env("CC", &cc).output().unwrap();
    let t = text(&o.stdout);
    let line = t.lines().find(|l| l.starts_with("stack probes")).unwrap();
    assert!(
        line.contains(" stopped ") && line.contains(doing) && line.contains("SIGKILL"),
        "{line}"
    );
    assert!(
        !line.contains("missing") && !line.contains("E1101"),
        "{line}"
    );
    assert_eq!(o.status.code(), Some(1), "{t}");
}

/// C code can't speak for the compiler: text from the source quoted in an error isn't taken for
/// a message about the compiler itself.
#[test]
fn c_code_that_says_that_the_compiler_was_stopped() {
    let d = dir("stopped_spoof");
    with_c(&d);
    let p = d.join("p");
    for c in [
        "#error gcc: fatal error: Killed signal terminated program cc1\n",
        "gcc: fatal error: Killed signal terminated program cc1\n",
        "_Static_assert(0, \"a\\nclang: error: unable to execute command: Killed: 9\\n\
         clang: error: clang frontend command failed due to signal\");\n",
        "_Static_assert(0, \"a\\nclang: error: unable to execute command: x\");\n",
        "#line 1 \"gcc: fatal error: cannot execute 'x': y\"\nint f(void) { return x; }\n",
        "#line 1 \"clang: error: unable to execute command: x\"\nint f(void) { return x; }\n",
    ] {
        write(p.join("c/x.c"), c);
        let o = zex(&p, &["build"]).output().unwrap();
        let t = text(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{t}");
        assert!(t.contains("error: the C compiler refused "), "{t}");
        assert!(!t.contains("E1131"), "{t}");
    }
}
