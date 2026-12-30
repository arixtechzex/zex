//! Tests the store of linked programs (`src/main.rs`) with the machine's C compiler. The store
//! exists only on macOS, and so do these tests.
#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

const C: &str = "#include <stdio.h>\nint main(void) { printf(\"one\\n\"); return 0; }\n";

struct Store {
    dir: PathBuf,
}

impl Store {
    /// A new store, with `a.c` and `a.o` next to it.
    fn new(name: &str) -> Store {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("ccstore-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let s = Store { dir };
        let out = s.tool(&["set-up", "store"]);
        assert!(out.status.success(), "{out:?}");
        s.object("a", C, &["-O0"]);
        s
    }

    fn tool(&self, args: &[&str]) -> Output {
        let mut c = Command::new(env!("CARGO_BIN_EXE_cc-store"));
        c.args(args).current_dir(&self.dir).output().unwrap()
    }

    fn cc(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
        let mut c = Command::new(self.dir.join("store/bin/cc"));
        c.args(args).current_dir(&self.dir).env_clear();
        c.env("PATH", "/usr/bin:/bin").envs(env.iter().copied());
        c.output().unwrap()
    }

    fn object(&self, name: &str, text: &str, flags: &[&str]) {
        let (c, o) = (format!("{name}.c"), format!("{name}.o"));
        fs::write(self.dir.join(&c), text).unwrap();
        let out = self.cc(&[flags, &["-c", &c, "-o", &o]].concat(), &[]);
        assert!(out.status.success(), "{out:?}");
    }

    /// Links, and returns what the store did, from the last line of its log.
    fn link(&self, args: &[&str], env: &[(&str, &str)]) -> String {
        let out = self.cc(args, env);
        assert!(out.status.success(), "{args:?} {out:?}");
        self.last()
    }

    fn last(&self) -> String {
        let log = fs::read_to_string(self.dir.join("store/log")).unwrap_or_default();
        let line = log.lines().last().unwrap_or_default();
        line.split(' ').next().unwrap_or_default().to_string()
    }

    fn says(&self, program: &str) -> String {
        let out = Command::new(self.dir.join(program)).output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    }

    fn inode(&self, program: &str) -> u64 {
        fs::metadata(self.dir.join(program)).unwrap().ino()
    }

    fn kept(&self) -> Vec<PathBuf> {
        let dirs = |p: PathBuf| {
            fs::read_dir(p)
                .into_iter()
                .flatten()
                .map(|e| e.unwrap().path())
        };
        dirs(self.dir.join("store/programs"))
            .flat_map(dirs)
            .collect()
    }
}

#[test]
fn the_same_program_is_the_same_file() {
    let s = Store::new("same");
    fs::create_dir(s.dir.join("other")).unwrap();
    assert_eq!(s.link(&["a.o", "-o", "x"], &[]), "new");
    // `zex` does this after linking.
    fs::set_permissions(s.dir.join("x"), fs::Permissions::from_mode(0o755)).unwrap();
    // Different folders for the object and the program.
    fs::copy(s.dir.join("a.o"), s.dir.join("other/b.o")).unwrap();
    assert_eq!(s.link(&["other/b.o", "-o", "other/x"], &[]), "hit");
    assert_eq!(s.inode("x"), s.inode("other/x"));
    assert_eq!(s.says("other/x"), "one\n");
    // A program already there is replaced, not overwritten: its other name keeps the old one.
    fs::write(s.dir.join("y"), "old").unwrap();
    fs::hard_link(s.dir.join("y"), s.dir.join("z")).unwrap();
    fs::rename(s.dir.join("other/x"), s.dir.join("w")).unwrap();
    fs::rename(s.dir.join("y"), s.dir.join("other/x")).unwrap();
    assert_eq!(s.link(&["a.o", "-o", "other/x"], &[]), "hit");
    assert_eq!(fs::read_to_string(s.dir.join("z")).unwrap(), "old");
    assert_eq!(s.kept().len(), 1);
    assert!(s.tool(&["check", "store"]).status.success());
}

/// Any difference in the input gives a different key: one byte of the C, any compiler or linker
/// flag, their order, an environment variable, the name.
#[test]
fn another_program_is_not_taken() {
    let s = Store::new("other");
    let base = ["a.o", "-o", "x"];
    assert_eq!(s.link(&base, &[]), "new");
    s.object("a", &C.replace("one", "onf"), &["-O0"]);
    assert_eq!(s.link(&base, &[]), "new");
    assert_eq!(s.says("x"), "onf\n");
    let flags = [
        "-O1",
        "-O2",
        "-O3",
        "-g",
        "-DZX_RELEASE",
        // `-fstack-check` is on by default on macOS.
        "-fno-stack-check",
        "-fwrapv",
        "-ftrapv",
        "-fno-builtin",
        "-mcpu=generic",
        "-ffp-contract=fast",
    ];
    // C code for which each of these flags changes the object.
    let more = format!(
        "#include <string.h>\n{C}{}",
        "double f(double a, double b, double c) { char x[70000]; x[(int)a] = 1; return a * b + c + x[(int)b]; }
double h(double a, double b, double c) { double p = a * b; return p + c; }
int g(int a) { return a + 1 > a; }
int k(int a) { return a * 7 + 1; }
unsigned long m(const char *s) { return strlen(\"four\") + strlen(s); }
long t(const long *p, long n) { long s = 0; for (long i = 0; i < n; i++) s += p[i] * 3; return s; }
#ifdef ZX_RELEASE
int r;
#endif
"
    );
    let object = || fs::read(s.dir.join("a.o")).unwrap();
    let mut linked: Vec<Vec<u8>> = Vec::new();
    for f in flags {
        // Combined with -O1, because some of them have no effect at -O0.
        let level = if f.starts_with("-O") { "-O0" } else { "-O1" };
        s.object("a", &more, &[level]);
        let plain = object();
        for with in [&[level][..], &[level, f]] {
            s.object("a", &more, with);
            let now = object();
            let want = if linked.contains(&now) { "hit" } else { "new" };
            assert_eq!(s.link(&base, &[]), want, "{with:?} for the object");
            linked.push(now);
        }
        assert!(
            object() != plain,
            "{f} is not seen in the object: a poor test"
        );
    }
    s.object("a", C, &["-O0"]);
    s.object("b", "int b;\n", &["-O0"]);
    assert_eq!(s.link(&base, &[]), "hit");
    // Everything that `zex` passes when linking.
    let arch = std::env::consts::ARCH.replace("aarch64", "arm64");
    for more in [
        &["-fstack-check"][..],
        &["-arch", &arch],
        &["-arch", &arch, "-fstack-check"],
    ] {
        let args = [&base[..], more].concat();
        assert_eq!(s.link(&args, &[]), "new", "{more:?}");
        assert_eq!(s.link(&args, &[]), "hit", "{more:?}");
    }
    assert_eq!(s.link(&["a.o", "-o", "x2"], &[]), "new");
    let named = |n| ["a.o", "-o", "x", "-Xlinker", "-final_output", "-Xlinker", n];
    assert_eq!(s.link(&named("n"), &[]), "new");
    assert_eq!(s.link(&named("m"), &[]), "new");
    assert_eq!(s.link(&named("n"), &[]), "hit");
    assert_eq!(s.link(&["a.o", "b.o", "-o", "x"], &[]), "new");
    assert_eq!(s.link(&["b.o", "a.o", "-o", "x"], &[]), "new");
    assert_eq!(
        s.link(&base, &[("MACOSX_DEPLOYMENT_TARGET", "26.0")]),
        "new"
    );
    assert_eq!(s.link(&base, &[("LANG", "C")]), "new");
    assert_eq!(s.link(&base, &[("TMPDIR", "/tmp"), ("HOME", "/")]), "hit");
    // A different C compiler, linker or SDK changes the hash in `config`.
    let config = s.dir.join("store/bin/config");
    let text = fs::read_to_string(&config).unwrap();
    let last = text.trim_end().len() - 1;
    let digit = if text.as_bytes()[last] == b'0' {
        "1"
    } else {
        "0"
    };
    fs::write(&config, format!("{}{digit}\n", &text[..last])).unwrap();
    assert_eq!(s.link(&base, &[]), "new");
}

/// The linker writes into an existing file, which must never be one from the store.
#[test]
fn a_kept_program_is_not_written_to() {
    let s = Store::new("written");
    s.object("b", &C.replace("one", "two"), &["-O0"]);
    assert_eq!(s.link(&["a.o", "-o", "x"], &[]), "new");
    fs::set_permissions(s.dir.join("x"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::hard_link(s.dir.join("x"), s.dir.join("y")).unwrap();
    for (args, want) in [
        (&["b.o", "-o", "x"][..], "new"),
        (&["b.o", "-o", "x", "-Wl,-dead_strip"], "other"),
    ] {
        assert_eq!(s.link(args, &[]), want);
        assert_eq!((s.says("x"), s.says("y")), ("two\n".into(), "one\n".into()));
        assert!(s.tool(&["check", "store"]).status.success());
    }
    // Compiling, the short form `-oq`, and linking without `-o` don't write to it either.
    for (name, args) in [
        ("p", &["-c", "b.c", "-o", "p"][..]),
        ("q", &["b.o", "-oq"]),
        ("a.out", &["b.o"]),
    ] {
        fs::hard_link(s.dir.join("y"), s.dir.join(name)).unwrap();
        assert!(s.cc(args, &[]).status.success(), "{args:?}");
        assert_ne!(s.inode(name), s.inode("y"), "{args:?}");
        assert_eq!(s.says("y"), "one\n");
        assert!(s.tool(&["check", "store"]).status.success());
    }
}

/// A call affects other files exactly as the C compiler would without the store, and never
/// changes the content of a file through one of its other names.
#[test]
fn files_of_others_stay() {
    let s = Store::new("others");
    fs::write(s.dir.join("bad.c"), "int x = y;\n").unwrap();
    s.object("u", "int f(void); int main(void) { return f(); }\n", &[]);
    let files = ["a.out", "x", "r"];
    let fresh = || {
        for f in files {
            let (one, two) = (s.dir.join(f), s.dir.join(format!("{f}.2")));
            let _ = fs::remove_file(&one);
            let _ = fs::remove_file(&two);
            fs::write(&one, "mine").unwrap();
            // The last one has no second name and is read-only.
            match f {
                "r" => fs::set_permissions(&one, fs::Permissions::from_mode(0o444)),
                _ => fs::hard_link(&one, &two),
            }
            .unwrap();
        }
    };
    let left = || files.map(|f| fs::read(s.dir.join(f)).ok());
    let real = |args: &[&str]| {
        let mut c = Command::new("/usr/bin/cc");
        c.args(args).current_dir(&s.dir).output().unwrap()
    };
    // Calls that create none of these files.
    for args in [
        &["--version"][..],
        &["--version", "-o", "x"],
        &["-print-prog-name=ld"],
        &["-v"],
        &["-c", "a.c"],
        &["-c", "a.c", "-o", "a.o"],
        &["-E", "a.c"],
        &["-fsyntax-only", "a.c", "-o", "x"],
    ] {
        fresh();
        let before = files.map(|f| s.inode(f));
        assert!(s.cc(args, &[]).status.success(), "{args:?}");
        assert_eq!(files.map(|f| s.inode(f)), before, "{args:?}");
        assert_eq!(left(), [(); 3].map(|()| Some(b"mine".to_vec())), "{args:?}");
    }
    // Calls that fail, and may remove the file they were supposed to create.
    for args in [
        &["-c", "bad.c", "-o", "x"][..],
        &["-c", "bad.c", "-o", "r"],
        &["bad.c"],
        &["u.o", "-o", "x"],
        &["u.o", "-o", "r"],
        &["u.o"],
        &["none.o", "-o", "x"],
    ] {
        fresh();
        assert!(!real(args).status.success(), "{args:?}");
        let want = left();
        fresh();
        assert!(!s.cc(args, &[]).status.success(), "{args:?}");
        assert_eq!(left(), want, "{args:?}");
        for f in ["a.out.2", "x.2"] {
            assert_eq!(fs::read(s.dir.join(f)).unwrap(), b"mine", "{args:?} {f}");
        }
    }
    let all = fs::read_dir(&s.dir).unwrap();
    let all = all.map(|e| e.unwrap().file_name().into_string().unwrap());
    let all: Vec<_> = all.filter(|n| n.starts_with(".cc-store")).collect();
    assert!(all.is_empty(), "{all:?}");
}

/// A link reads its input as it would without the store. If a signal ends the C compiler, the
/// same signal ends the store's `cc`.
#[test]
fn a_link_is_like_that_of_the_compiler() {
    let s = Store::new("like");
    fs::write(s.dir.join("in.c"), C).unwrap();
    let mut c = Command::new(s.dir.join("store/bin/cc"));
    c.args(["-x", "c", "-", "-o", "x"]).current_dir(&s.dir);
    c.stdin(fs::File::open(s.dir.join("in.c")).unwrap());
    let out = c.stderr(Stdio::piped()).output().unwrap();
    assert!(out.status.success(), "{out:?}");
    assert_eq!(s.says("x"), "one\n");
    // A compiler that is killed by a signal when linking, after printing something.
    let real = s.dir.join("real");
    let text = "#!/bin/sh\nfor a; do [ \"$a\" = -o ] && link=1; [ \"$a\" = -c ] && c=1; done\n\
                [ \"$link\" ] && [ ! \"$c\" ] && { echo ill >&2; kill -\"$(cat sick)\" $$; }\n\
                exec \"$(/usr/bin/xcrun -f clang)\" \"$@\"\n";
    fs::write(&real, text).unwrap();
    fs::set_permissions(&real, fs::Permissions::from_mode(0o755)).unwrap();
    let out = s.tool(&["set-up", "store", real.to_str().unwrap()]);
    assert!(out.status.success(), "{out:?}");
    for n in [9, 11, 6, 15, 5] {
        fs::write(s.dir.join("sick"), n.to_string()).unwrap();
        let out = s.cc(&["a.o", "-o", "x"], &[]);
        assert_eq!(out.status.signal(), Some(n), "{out:?}");
        assert_eq!(String::from_utf8_lossy(&out.stderr), "ill\n");
        assert_eq!(s.last(), "other");
    }
    assert!(s.kept().is_empty());
}

/// Anything that could depend on something outside the key is linked without the store.
#[test]
fn what_is_not_known_is_not_kept() {
    let s = Store::new("unknown");
    fs::write(s.dir.join("words"), "-O0").unwrap();
    fs::write(s.dir.join("e.c"), C).unwrap();
    let base = ["a.o", "-o", "x"];
    for more in [
        &["-lz"][..],
        &["-L."],
        &["-L", "."],
        &["-framework", "CoreFoundation"],
        &["@words"],
        &["-fsanitize=undefined"],
        &["-fwrapv"],
        &["-O1"],
        &["-pthread"],
        &["-mcpu=generic"],
        &["-Wall"],
        &["-DX"],
        &["-g"],
        &["-O3"],
        &["-lm"],
        &["-fno-stack-check"],
        &["-mllvm", "-global-isel=0"],
        &["-fprofile-generate"],
        &["-Wl,-dead_strip"],
        &["-Xlinker", "-dead_strip", "-Xlinker", "-dead_strip"],
    ] {
        for _ in 0..2 {
            assert_eq!(
                s.link(&[&base[..], more].concat(), &[]),
                "other",
                "{more:?}"
            );
        }
    }
    assert_eq!(s.link(&["e.c", "-o", "x"], &[]), "other");
    // The compiler was replaced after `set-up`.
    let config = s.dir.join("store/bin/config");
    let text = fs::read_to_string(&config).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines[1] = "1 1.1";
    fs::write(&config, lines.join("\n")).unwrap();
    assert_eq!(s.link(&base, &[]), "other");
    assert!(s.kept().is_empty());
}

#[test]
fn a_link_that_fails_or_warns_says_so_each_time() {
    let s = Store::new("fails");
    s.object("u", "int f(void); int main(void) { return f(); }\n", &[]);
    for _ in 0..2 {
        let out = s.cc(&["u.o", "-o", "x"], &[]);
        assert_eq!(out.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&out.stderr).contains("_f"),
            "{out:?}"
        );
        assert_eq!(s.last(), "other");
    }
    // The object is for a newer system version than the program.
    s.object("a", C, &["-mmacosx-version-min=15.0"]);
    for _ in 0..2 {
        let out = s.cc(&["a.o", "-o", "x", "-mmacosx-version-min=13.0"], &[]);
        assert!(out.status.success() && !out.stderr.is_empty(), "{out:?}");
        assert_eq!(s.last(), "other");
    }
    assert!(s.kept().is_empty());
}

/// Something wrote to a program in the store, through any of its names.
#[test]
fn a_damaged_program_is_not_used() {
    let s = Store::new("damaged");
    let base = ["a.o", "-o", "x"];
    for grow in [false, true] {
        s.link(&base, &[]);
        fs::set_permissions(s.dir.join("x"), fs::Permissions::from_mode(0o755)).unwrap();
        let mut b = fs::read(s.dir.join("x")).unwrap();
        let at = b.windows(4).position(|w| w == b"one\n").unwrap();
        b[at] = b'O';
        b.extend(grow.then_some(0));
        fs::write(s.dir.join("x"), &b).unwrap();
        let said = s.tool(&["check", "store"]);
        assert_eq!(said.status.code(), Some(1));
        assert!(
            String::from_utf8_lossy(&said.stdout).contains("1 programs, 0 MB, 1 damaged"),
            "{said:?}"
        );
        let before = fs::read_to_string(s.dir.join("store/log"))
            .unwrap()
            .lines()
            .count();
        assert_eq!(s.link(&base, &[]), "new");
        let log = fs::read_to_string(s.dir.join("store/log")).unwrap();
        assert!(
            log.lines().nth(before).unwrap().starts_with("damaged "),
            "{log}"
        );
        assert_eq!(s.says("x"), "one\n");
        fs::remove_dir_all(s.dir.join("store/programs")).unwrap();
    }
}

#[test]
fn the_oldest_go_first() {
    let s = Store::new("clean");
    // One megabyte each.
    for i in 0..4 {
        s.object("a", &format!("char x[1 << 20] = {{{}}};\n{C}", i + 1), &[]);
        assert_eq!(s.link(&["a.o", "-o", &format!("x{i}")], &[]), "new");
        std::thread::sleep(std::time::Duration::from_millis(20));
        if i == 2 {
            // The first one is used again.
            s.object("a", &format!("char x[1 << 20] = {{1}};\n{C}"), &[]);
            assert_eq!(s.link(&["a.o", "-o", "x0"], &[]), "hit");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }
    fs::create_dir_all(s.dir.join("store/programs/00/tmp-1")).unwrap();
    let said = s.tool(&["clean", "store", "2"]);
    let text = String::from_utf8_lossy(&said.stdout).into_owned();
    assert!(said.status.success(), "{said:?}");
    let left: Vec<u64> = s
        .kept()
        .iter()
        .map(|p| fs::metadata(p.join("program")).unwrap().ino())
        .collect();
    assert_eq!(left.len(), 1, "{text}");
    assert_eq!(left, [s.inode("x3")]);
    // The programs that came from it still work.
    assert_eq!(s.says("x1"), "one\n");
}

#[test]
fn set_up_again_changes_nothing() {
    let s = Store::new("again");
    let of = |n: &str| {
        let m = fs::metadata(s.dir.join("store/bin").join(n)).unwrap();
        (m.ino(), m.mtime_nsec())
    };
    let before = (of("cc"), of("config"));
    assert!(s.tool(&["set-up", "store"]).status.success());
    assert_eq!(before, (of("cc"), of("config")));
    assert_eq!(s.tool(&["set-up"]).status.code(), Some(2));
}
