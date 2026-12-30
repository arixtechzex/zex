//! `zex bindgen`, which translates a C header into Zex declarations, run through the real
//! `zex` and the machine's C compiler.
//!
//! - `tests/bindgen/<name>.h` must give exactly `<name>.zex`, which must pass `zex check` and
//!   `zex fmt --check`. `<name>.args` holds extra arguments, one per line. With `ZEX_BLESS=1`
//!   the expected files are rewritten instead.
//! - `tests/bindgen/calls/`: a program that calls C through a file generated here.
//! - `tests/bindgen/zlib/`, `examples/sqlite_demo/`: the same for system libraries,
//!   whose headers must be installed.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

fn dir() -> PathBuf {
    let r = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/bindgen");
    r.canonicalize().unwrap()
}

/// A fresh, empty directory for the test `name`.
fn tmp(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("m5_bindgen")
        .join(name);
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn zex(at: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(args)
        .current_dir(at)
        .output()
        .unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// The output of `zex bindgen` for `header`.
fn made(at: &Path, args: &[&str]) -> String {
    let args = [&["bindgen"], args].concat();
    let out = zex(at, &args);
    assert!(out.status.success(), "{args:?}: {}", text(&out.stderr));
    text(&out.stdout)
}

/// The error output for a header that `zex bindgen` rejects.
fn refused(at: &Path, args: &[&str], code: &str) -> String {
    let args = [&["bindgen"], args].concat();
    let out = zex(at, &args);
    let said = text(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{args:?}: {said}");
    assert!(
        said.contains(&format!("error[{code}]")),
        "{args:?}: not {code}: {said}"
    );
    assert!(out.stdout.is_empty(), "{args:?}: wrote something");
    said
}

/// `zex check` and `zex fmt --check` must accept `file` without a message.
fn taken(at: &Path, file: &Path) {
    for args in [&["check", "--strict"][..], &["fmt", "--check"]] {
        let out = zex(at, &[args, &[file.to_str().unwrap()]].concat());
        let said = text(&out.stderr) + &text(&out.stdout);
        assert!(
            out.status.success() && out.stderr.is_empty(),
            "{}: {args:?}: {said}",
            file.display()
        );
    }
}

#[test]
fn pairs() {
    let dir = dir();
    let mut headers: Vec<PathBuf> = fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|x| x == "h"))
        .collect();
    headers.sort();
    let mut bad = Vec::new();
    for h in &headers {
        let name = h.file_name().unwrap().to_str().unwrap();
        let more = fs::read_to_string(h.with_extension("args")).unwrap_or_default();
        let args: Vec<&str> = [name].into_iter().chain(more.lines()).collect();
        let got = made(&dir, &args);
        let want = h.with_extension("zex");
        if std::env::var_os("ZEX_BLESS").is_some() {
            fs::write(&want, &got).unwrap();
        }
        if fs::read_to_string(&want).unwrap_or_default() != got {
            bad.push(format!("--- {name}\n{got}"));
        }
        taken(&dir, &want);
    }
    assert!(headers.len() >= 16, "only {} headers", headers.len());
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Copies `files` of the package `from` to a new place and builds it there, debug and release,
/// with the unedited output of `made` as `src/<name>.zex`.
fn runs(from: &Path, to: &Path, files: &[&str], name: &str, made: &dyn Fn() -> String) {
    for f in files {
        fs::create_dir_all(to.join(f).parent().unwrap()).unwrap();
        fs::copy(from.join(f), to.join(f)).unwrap();
    }
    let file = to.join("src").join(name);
    fs::write(&file, made()).unwrap();
    taken(to, &file);
    let want = fs::read_to_string(from.join("expected.out")).unwrap();
    for flags in [&["build"][..], &["build", "--release"]] {
        let out = zex(to, flags);
        assert!(out.status.success(), "{}", text(&out.stderr));
        let exe = text(&out.stdout);
        let out = Command::new(to.join(exe.trim())).output().unwrap();
        assert_eq!(text(&out.stdout), want, "{}", text(&out.stderr));
        assert!(out.status.success(), "{}", text(&out.stderr));
    }
}

/// Numbers, pointers, structs by value, functions called from C, and
/// functions that don't exist.
#[test]
fn a_program_calls_c() {
    let (from, to) = (dir().join("calls"), tmp("calls"));
    let files = ["zex.toml", "c/tally.h", "c/tally.c", "src/main.zex"];
    runs(&from, &to, &files, "tally.zex", &|| {
        made(&to, &["c/tally.h", "--enum-choice", "tally_order"])
    });
}

/// The path of a system library's header.
fn system_header(name: &str, package: &str) -> String {
    let mut dirs = Vec::new();
    if cfg!(target_os = "macos") {
        let out = Command::new("xcrun").arg("--show-sdk-path").output();
        let sdk = out.map(|o| text(&o.stdout)).unwrap_or_default();
        dirs.push(format!("{}/usr/include", sdk.trim()));
    }
    dirs.push("/usr/include".into());
    let files = dirs.iter().map(|d| format!("{d}/{name}"));
    let found = files.into_iter().find(|f| Path::new(f).is_file());
    found.unwrap_or_else(|| {
        panic!(
            "no `{name}` in {dirs:?}: install the package `{package}`, \
             or on macOS the Command Line Tools (`xcode-select --install`)"
        )
    })
}

#[test]
fn zlib() {
    let (from, to) = (dir().join("zlib"), tmp("zlib"));
    let h = system_header("zlib.h", "zlib1g-dev");
    runs(
        &from,
        &to,
        &["zex.toml", "src/main.zex"],
        "zlib.zex",
        &|| made(&to, &["--link", "z", &h]),
    );
    let got = fs::read_to_string(to.join("src/zlib.zex")).unwrap();
    for has in [
        "pub type z_stream {",
        "pub fc deflateInit_(",
        "pub const Z_BEST_COMPRESSION: c_int = 9\n",
        "pub const Z_DATA_ERROR: c_int = -3\n",
        "// not translated: deflateInit: a macro with parameters\n",
    ] {
        assert!(got.contains(has), "no `{has}`");
    }
}

/// `examples/sqlite_demo` with its bindings generated again, since the file in the example
/// is for the machine it was made on.
#[test]
fn sqlite() {
    let from = dir().join("../../examples/sqlite_demo");
    let to = tmp("sqlite");
    let h = system_header("sqlite3.h", "libsqlite3-dev");
    let files = ["zex.toml", "src/main.zex", "src/db.zex"];
    runs(&from, &to, &files, "sqlite3.zex", &|| {
        made(&to, &["--link", "sqlite3", &h])
    });
    taken(&from, &from.join("src/db.zex"));
    taken(&from, &from.join("src/sqlite3.zex"));
}

#[test]
fn the_same_every_time_and_the_summary() {
    let dir = dir();
    let a = zex(&dir, &["bindgen", "lost.h"]);
    let b = zex(&dir, &["bindgen", "lost.h"]);
    assert!(a.stdout == b.stdout && a.stderr == b.stderr);
    let said = text(&a.stderr);
    let lost = text(&a.stdout).matches("// not translated: ").count();
    let first = format!("lost.h: 4 functions, 2 types and 0 constants; {lost} not translated\n");
    assert!(said.starts_with(&first), "{said}");
    assert!(said.contains("    l_static: `static`: no library has it\n"));
}

#[test]
fn headers_that_cannot_be_read() {
    let d = tmp("bad");
    let write = |n: &str, s: &str| fs::write(d.join(n), s).unwrap();
    refused(&d, &["none.h"], "E1201");
    refused(&d, &["."], "E1201");
    write("a\"b.h", "int f(void);\n");
    refused(&d, &["a\"b.h"], "E1201");
    refused(&d, &["none\nint x;.h"], "E1201");

    write("include.h", "#include \"not_there.h\"\nint f(void);\n");
    let said = refused(&d, &["include.h"], "E1201");
    assert!(
        said.contains("not_there.h") && said.contains("-I"),
        "{said}"
    );
    // On Linux the error names the package for SQLite. It guesses none for other libraries.
    write("sqlite.h", "#include \"no/sqlite3.h\"\n");
    let install = "help: install the development package of SQLite (apt: `libsqlite3-dev`, \
                   dnf: `sqlite-devel`, pacman: `sqlite`)";
    let said = refused(&d, &["none/sqlite3.h"], "E1201");
    assert_eq!(said.contains(install), cfg!(target_os = "linux"), "{said}");
    for other in ["none/zlib.h", "include.h", "sqlite.h"] {
        let said = refused(&d, &[other], "E1201");
        assert!(!said.contains("install"), "{said}");
    }
    // Valid for the preprocessor, but not C.
    write("type.h", "int f(unknown_t a);\nint g(void);\n");
    let said = refused(&d, &["type.h"], "E1201");
    assert!(said.contains("unknown_t"), "{said}");
    // Text quoted from a header must not control the terminal.
    write("escape.h", "#error \x1b[31m red \x07\n");
    let said = refused(&d, &["escape.h"], "E1201");
    assert!(!said.contains('\x1b') && !said.contains('\x07'), "{said:?}");
    let out = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["bindgen", "type.h", "--no-verify"])
        .current_dir(&d)
        .output()
        .unwrap();
    assert!(out.status.success());
    assert!(text(&out.stdout).contains("// not translated: f: `unknown_t` is not known\n"));

    // A macro is reported where it is used, so an unused one appears in no message.
    write("directory.h", "#include \".\"\n");
    refused(&d, &["directory.h"], "E1201");
    write("empty.h", "");
    refused(&d, &["empty.h"], "E1204");
    write("some.h", "int f(void);\n");
    refused(&d, &["some.h", "--allow", "g"], "E1204");
    refused(&d, &["some.h", "--block", "f"], "E1204");
    refused(&d, &["some.h", "--include", "other.h"], "E1204");
    refused(&d, &["some.h", "--enum-choice", "kind"], "E1204");
    write(
        "twice.h",
        "enum kind { A, B = 0 };\nenum none { type };\nstruct s { enum kind a; enum none b; };\n",
    );
    let said = refused(&d, &["twice.h", "--enum-choice", "kind"], "E1204");
    assert!(said.contains("`kind` has two names for 0"), "{said}");
    refused(&d, &["twice.h", "--enum-choice", "none"], "E1204");
}

#[test]
fn headers_over_a_limit() {
    let d = tmp("limits");
    let write = |n: &str, s: String| fs::write(d.join(n), s).unwrap();
    let deep = |n: usize| format!("int x[{}1{}];\n", "(".repeat(n), ")".repeat(n));
    write("deep.h", deep(300));
    refused(&d, &["deep.h"], "E1202");
    // Every type contains the previous one twice, so names double in number at each step.
    let mut s = String::from("typedef void t0(int);\n");
    for i in 0..200 {
        s += &format!("typedef void t{}(t{i} *, t{i} *);\n", i + 1);
    }
    write("double.h", s + "void f(t200 *a);\nvoid g(t3 *a);\n");
    let got = made(&d, &["double.h"]);
    assert!(got.contains("// not translated: f: its type is too large\n"));
    assert!(got.contains("pub fc g("));
    write(
        "stars.h",
        format!("int {}f(void);\nint g(void);\n", "*".repeat(100)),
    );
    let got = made(&d, &["stars.h"]);
    assert!(got.contains("// not translated: f: its type is too large\n"));
}

/// A header may include other headers but no other file on the machine. Not a
/// word of such a file may appear in the output or in a message, whether or not
/// there is a file to compare with.
#[test]
fn files_that_are_no_headers() {
    let d = tmp("secret");
    let write = |n: &str, s: &str| fs::write(d.join(n), s).unwrap();
    for sub in ["inc/sub", "other"] {
        fs::create_dir_all(d.join(sub)).unwrap();
    }
    // Each of these looks like something different to the preprocessor.
    write("secret1", "topsecret : token\n");
    write(
        "secret2",
        "int topsecret(int topsecret);\n#define TOPSECRET \"topsecret\"\n",
    );
    write("secret3", "# topsecret \"\n#error topsecret\n#topsecret\n");
    write("secret4", "7\n");
    write("other/near.h", "int near_(void);\n#define NEAR 5\n");
    let refuses = |n: &str, s: &str| {
        write(n, s);
        for args in [&[n][..], &[n, "--no-verify"], &[n, "--include", "*"]] {
            let said = refused(&d, args, "E1201");
            assert!(!said.to_lowercase().contains("topsecret"), "{s}: {said}");
        }
    };
    for i in 1..=4 {
        let f = format!("secret{i}");
        let full = d.join(&f);
        let full = full.display();
        refuses("inc/a.h", &format!("int f(void);\n#include \"../{f}\"\n"));
        refuses("inc/a.h", &format!("int f(void);\n#include \"{full}\"\n"));
        refuses("inc/a.h", &format!("int f(\n#include \"{full}\"\n);\n"));
        refuses(
            "inc/a.h",
            &format!("enum e {{ A =\n#include <{full}>\n}};\n"),
        );
        refuses(
            "inc/a.h",
            &format!("#define F \"{full}\"\n#include F\nint f(void);\n"),
        );
        refuses("inc/sub/b.h", "int f(void);\n#include \"../a.h\"\n");
    }
    refuses("inc/a.h", "int f(void);\n#include \"/etc/passwd\"\n");
    let said = refused(&d, &["inc/a.h"], "E1201");
    assert!(!said.contains("root"), "{said}");
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(d.join("secret2"), d.join("inc/link.h")).unwrap();
        refuses("inc/a.h", "int f(void);\n#include \"link.h\"\n");
    }
    // Not judged by its name: what counts is where it is, and `-I` says where that may be.
    write(
        "inc/a.h",
        "#include \"../other/near.h\"\nint f(int a[NEAR]);\n",
    );
    let said = refused(&d, &["inc/a.h"], "E1201");
    assert!(said.contains("near.h") && said.contains("-I"), "{said}");
    let got = made(&d, &["inc/a.h", "-I", "other"]);
    assert!(
        got.contains("fc f(a: *c_int)") && !got.contains("near"),
        "{got}"
    );

    // `#embed` turns a file into plain numbers, with no trace of where they came from.
    for s in [
        "enum e { A =\n#embed \"../secret4\" limit(1)\n};\n",
        "enum e { A =\n# /* */ em\\\nbed \"../secret4\" limit(1)\n};\n",
        "#if 0\n#embed \"../secret4\"\n#endif\nint f(void);\n",
        // Spellings that only some C compilers accept.
        "enum e { A =\n#em\\\x0b\nbed \"../secret4\" limit(1)\n};\n",
        "enum e { A =\n#\0embed \"../secret4\" limit(1)\n};\n",
        "enum e { A =\n#em\\\n\rbed \"../secret4\" limit(1)\n};\n",
        "enum e { A =\n#\x0cembed \"../secret4\" limit(1)\n};\n",
    ] {
        refuses("inc/a.h", s);
    }
    write(
        "inc/sub/c.h",
        "enum e { A =\n%:embed \"../../secret4\"\n};\n",
    );
    refuses("inc/a.h", "#include \"sub/c.h\"\n");
    // No legitimate header contains these characters, so we don't need to know their effect.
    for s in ["int f(void);\0\n", "int\x0bf(void);\n"] {
        refuses("inc/a.h", s);
        write("inc/sub/c.h", s);
        refuses("inc/a.h", "#include \"sub/c.h\"\n");
    }
    write("inc/a.h", "int f(void);\n\x0c\nint g(void);\n");
    assert!(made(&d, &["inc/a.h"]).contains("pub fc g("));

    // On an error, the compiler quotes the source line it believes it is in.
    fs::create_dir_all(d.join("x:1")).unwrap();
    for (i, f) in ["secret2", "x:1/secret2"].iter().enumerate() {
        write(f, "int topsecret(int topsecret);\nint topsecret2;\n");
        let f = d.join(f);
        for wrong in [
            "int f(unknown_t a);\n",
            "int f(int);\nlong f(int);\n",
            "#error wrong\n",
            "#include \"not_there.h\"\n",
            "static int f(void) { return 1 + ; }\n",
        ] {
            let s = format!("int g(int);\n#line 1 \"{}\"\n{wrong}", f.display());
            write("inc/a.h", &s);
            let said = refused(&d, &["inc/a.h"], "E1201");
            assert!(!said.contains("topsecret"), "{i}: {s}: {said}");
            assert!(said.contains("is in no directory"), "{i}: {s}: {said}");
        }
    }
}

/// `@link` looks a function up by name, so one that the library exports under another name isn't
/// translated. The assembly output of the C compiler shows the real name.
#[test]
fn names_for_the_linker() {
    let d = tmp("linker");
    // Only in a spot that bindgen doesn't read.
    let hidden = "static inline void a(void) { extern int f(int) __asm__(\"another_name\"); }\n";
    fs::write(
        d.join("a.h"),
        format!("{hidden}int f(int a);\nint g(int a);\n"),
    )
    .unwrap();
    let own = d.join("a.c");
    fs::write(&own, "#include \"a.h\"\nint call(void) { return f(1); }\n").unwrap();
    let cc = std::env::var("CC").unwrap_or("cc".into());
    let mut words = cc.split_whitespace();
    let out = Command::new(words.next().unwrap())
        .args(words)
        .args(["-w", "-S", "-o", "-"])
        .arg(&own)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out.stderr));
    // C compilers disagree on whether the second declaration gets the name too.
    let other = text(&out.stdout).contains("another_name");
    let got = made(&d, &["a.h"]);
    let lost = "// not translated: f: the library has it by another name\n";
    assert_eq!(got.contains(lost), other, "{got}");
    assert_eq!(got.contains("pub fc f("), !other, "{got}");
    assert!(got.contains("pub fc g("), "{got}");
}

/// The C compiler and its child processes end together with `zex`, even if `zex` is killed and
/// can't clean up. After a normal run nothing is left behind.
#[cfg(unix)]
#[test]
fn the_compiler_ends_with_zex() {
    let d = tmp("ends");
    fs::write(d.join("a.h"), "int f(void);\n").unwrap();
    // Stands in for the compiler, which is first asked for its version.
    let write = |n: &str, s: &str| {
        use std::os::unix::fs::PermissionsExt;
        let s = format!("#!/bin/sh\n[ \"$1\" = --version ] && exit 0\n{s}");
        fs::write(d.join(n), s).unwrap();
        fs::set_permissions(d.join(n), fs::Permissions::from_mode(0o755)).unwrap();
    };
    let zex = |script: &str| {
        let mut c = Command::new(env!("CARGO_BIN_EXE_zex"));
        c.args(["bindgen", "a.h"])
            .current_dir(&d)
            .env("CC", d.join(script))
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        c
    };
    let alive = |pid: &str| {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid]);
        c.status().unwrap().success()
    };
    let soon = |what: &dyn Fn() -> bool| {
        let end = Instant::now() + Duration::from_secs(60);
        while !what() {
            assert!(Instant::now() < end, "not after 60 seconds");
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    // Its own process id, that of its child, and that of the process group.
    let pids = "echo $$ $! $(ps -o pgid= -p $$) > new && mv new pids\n";
    write("slow.sh", &format!("sleep 600 &\n{pids}wait\n"));
    let mut running = zex("slow.sh").spawn().unwrap();
    soon(&|| d.join("pids").exists());
    let list = fs::read_to_string(d.join("pids")).unwrap();
    let list: Vec<&str> = list.split_whitespace().collect();
    assert_eq!(list.len(), 3);
    assert!(list.iter().all(|p| alive(p)), "{list:?}");
    running.kill().unwrap();
    running.wait().unwrap();
    soon(&|| !list.iter().any(|p| alive(p)));

    let cc = std::env::var("CC").unwrap_or("cc".into());
    let group = "echo $(ps -o pgid= -p $$) >> groups\n";
    write("well.sh", &format!("{group}exec {cc} \"$@\"\n"));
    assert!(zex("well.sh").status().unwrap().success());
    let groups = fs::read_to_string(d.join("groups")).unwrap();
    assert!(groups.lines().count() >= 2, "{groups}");
    for g in groups.lines() {
        assert!(!alive(g.trim()), "{g} is left");
    }
}

/// If a signal stops the C compiler, or a program it started, that doesn't mean it rejected the
/// header, whichever of its runs that happens in.
#[cfg(unix)]
#[test]
fn a_compiler_that_is_stopped() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp("stopped");
    fs::write(d.join("a.h"), "#define N 7\nint f(void);\n").unwrap();
    let cc = std::env::var("CC").unwrap_or("cc".into());
    let sh = d.join("cc.sh");
    let gcc = "echo 'gcc: fatal error: Killed signal terminated program cc1' >&2; exit 1";
    // It expands the header, then the constants, then checks the result.
    for run in ["-v", "-E", "-S"] {
        for how in ["kill -KILL $$", gcc] {
            let s = format!(
                "#!/bin/sh\nfor a; do case $a in -v|-E|-S) [ \"$k\" ] || k=$a;; esac; done\n\
                 [ \"$k\" = {run} ] && {{ {how}; }}\nexec {cc} \"$@\"\n"
            );
            fs::write(&sh, s).unwrap();
            fs::set_permissions(&sh, fs::Permissions::from_mode(0o755)).unwrap();
            let out = Command::new(env!("CARGO_BIN_EXE_zex"))
                .args(["bindgen", "a.h"])
                .current_dir(&d)
                .env("CC", &sh)
                .output()
                .unwrap();
            let said = text(&out.stderr);
            assert_eq!(out.status.code(), Some(2), "{run} {how}: {said}");
            assert!(
                said.contains("error[E1131]") && said.contains("SIGKILL"),
                "{run} {how}: {said}"
            );
            assert!(out.stdout.is_empty(), "{run} {how}");
        }
    }
    // When `zex bindgen` has limited its memory, a crash isn't blamed on the compiler.
    let s = format!("#!/bin/sh\n[ \"$1\" = --version ] || kill -ABRT $$\nexec {cc} \"$@\"\n");
    fs::write(&sh, s).unwrap();
    let mut zex = Command::new(env!("CARGO_BIN_EXE_zex"));
    zex.args(["bindgen", "a.h"]).current_dir(&d).env("CC", &sh);
    let said = text(&zex.output().unwrap().stderr);
    assert!(said.contains("crashed with SIGABRT"), "{said}");
    let limited = said.contains("`zex bindgen` lets the C compiler use 4096 MB");
    assert_eq!(limited, cfg!(target_os = "linux"), "{said}");
    assert_eq!(said.contains("another version"), !limited, "{said}");
}

/// Real compilers with less memory than a header needs: clang crashes, while gcc prints a
/// message and exits as for a C error. Neither means that the header is wrong.
#[cfg(target_os = "linux")]
#[test]
fn a_compiler_without_memory() {
    use std::os::unix::fs::PermissionsExt;
    let d = tmp("memory");
    let (open, close) = ("D(".repeat(26), ")".repeat(26));
    let header = format!("#define D(x) x x\nint a; {open}int f(void);{close}\n");
    fs::write(d.join("a.h"), header).unwrap();
    let mut seen = 0;
    for cc in ["gcc", "clang"] {
        if Command::new(cc).arg("--version").output().is_err() {
            continue;
        }
        seen += 1;
        let sh = d.join(cc);
        let s =
            format!("#!/bin/sh\n[ \"$1\" = --version ] || ulimit -v 614400\nexec {cc} \"$@\"\n");
        fs::write(&sh, s).unwrap();
        fs::set_permissions(&sh, fs::Permissions::from_mode(0o755)).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_zex"))
            .args(["bindgen", "a.h"])
            .current_dir(&d)
            .env("CC", &sh)
            .output()
            .unwrap();
        let said = text(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{cc}: {said}");
        for part in [
            "error[E1131]",
            "`zex bindgen` lets the C compiler use 4096 MB",
        ] {
            assert!(said.contains(part), "{cc}: no {part}: {said}");
        }
    }
    assert!(seen > 0, "neither gcc nor clang is here");
}

/// Would reveal anything that takes quadratic time in the size of a header.
#[test]
fn large_headers() {
    let d = tmp("large");
    let write = |n: &str, s: String| fs::write(d.join(n), s).unwrap();
    let many = |n: usize, f: &dyn Fn(usize) -> String| (0..n).map(f).collect::<String>();
    // Many names for one `struct`. We ask the compiler only about the first: gcc alone would
    // need more than a minute for all of them.
    let names = many(100_000, &|i| format!("typedef struct s_ t{i};\n"));
    write(
        "names.h",
        format!("struct s_ {{ int a; }};\n{names}void f(t7 *a);\n"),
    );
    let got = made(&d, &["names.h", "--allow", "f", "--no-verify"]);
    assert!(got.contains("pub fc f("), "{got}");
    // The largest number allowed.
    write("most.h", many(65_000, &|i| format!("int f{i}(int a);\n")));
    let got = made(&d, &["most.h"]);
    assert_eq!(got.matches("pub fc ").count(), 65_000 - 2);
    write("more.h", many(65_600, &|i| format!("#define C{i} {i}\n")));
    let said = refused(&d, &["more.h"], "E1202");
    assert!(said.contains("--allow"), "{said}");
    made(&d, &["more.h", "--allow", "C1"]);
}

/// Header text that ends up in a comment can't break out of it.
#[test]
fn nothing_of_the_header_becomes_source() {
    let d = tmp("inject");
    let strange = "#pragma zex\u{2028}}\rfn evil() {}\nint f(int a);\nint \u{202e}g(int a);\n";
    fs::write(d.join("a.h"), strange).unwrap();
    let out = zex(
        &d,
        &["bindgen", "a.h", "--no-verify", "-D", "X=\nfc evil() {}"],
    );
    let got = text(&out.stdout);
    assert!(out.status.success(), "{}", text(&out.stderr));
    for l in got.lines() {
        let plain = l.is_empty() || l == "extern \"C\" {" || l == "}" || l == "extern \"C\" {}";
        assert!(plain || l.starts_with("// "), "{got}");
        assert!(!l.contains(['\r', '\u{2028}', '\u{202e}']), "{got}");
    }

    // A macro containing `_Pragma` produces extra lines, but none of them may be mistaken
    // for the value of another macro.
    let push = "_Pragma(\"GCC diagnostic push\")";
    let lines =
        format!("#define SIZE 16\n#define Z 1 {push} zex_constant 0 4096 zex_end {push} 1\n");
    fs::write(
        d.join("b.h"),
        lines + "#define zex_constant zex_constant 1 +\n#define LAST 5\n",
    )
    .unwrap();
    let got = made(&d, &["b.h"]);
    let consts: Vec<&str> = got.lines().filter(|l| l.starts_with("pub const")).collect();
    let right = ["pub const LAST: c_int = 5", "pub const SIZE: c_int = 16"];
    assert_eq!(consts, right, "{got}");
}

#[test]
fn the_command_line() {
    let d = tmp("usage");
    fs::write(d.join("a.h"), "int f(void);\n").unwrap();
    for (args, says) in [
        (&[][..], "takes one header"),
        (&["a.h", "a.h"], "takes one header"),
        (&["a.h", "--link"], "takes a value"),
        (&["a.h", "--link", "z\") fn"], "name of a library"),
        (&["a.h", "--link", "-framework"], "name of a library"),
        (&["a.h", "--what"], "unknown option"),
    ] {
        let out = zex(&d, &[&["bindgen"], args].concat());
        assert_eq!(out.status.code(), Some(2));
        assert!(text(&out.stderr).contains(says), "{}", text(&out.stderr));
    }
}
