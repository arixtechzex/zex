//! Whatever zex keeps between builds must be safe to reuse, and whatever it writes or
//! removes must stay inside its own directories. File modes and links are tested for
//! real here. A file owned by another user can't be made without root, so the owner
//! check has a unit test in `zex_pkg::trust` instead.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ZEX: &str = env!("CARGO_BIN_EXE_zex");

/// A fresh, empty directory.
fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("m5_trust/{name}"));
    if d.exists() {
        let _ = Command::new("/bin/chmod")
            .arg("-R")
            .arg("u+rwx")
            .arg(&d)
            .status();
    }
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
    mode(p, 0o755);
}

fn mode(p: &Path, m: u32) {
    fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
}

fn mode_of(p: &Path) -> u32 {
    fs::symlink_metadata(p).unwrap().mode() & 0o777
}

/// `zex` run in `d`, with `ZEX_HOME` next to it.
fn zex(d: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(ZEX);
    c.args(args).current_dir(d);
    for v in [
        "ZEX_TARGET_DIR",
        "ZEX_CFLAGS",
        "ZEX_LDFLAGS",
        "ZEX_LIB_DIRS",
        "CPATH",
        "C_INCLUDE_PATH",
        "SDKROOT",
        "MACOSX_DEPLOYMENT_TARGET",
        "DEVELOPER_DIR",
    ] {
        c.env_remove(v);
    }
    c.env("ZEX_HOME", d.parent().unwrap().join("home"));
    c
}

/// Directories that zex deliberately leaves behind (a temporary cache that holds
/// a program or an app). They are removed when the test ends, even if it fails,
/// so nothing piles up in `TMPDIR`.
#[derive(Default)]
struct Kept(std::cell::RefCell<Vec<PathBuf>>);

impl Kept {
    fn add(&self, p: &Path) {
        self.0.borrow_mut().push(p.to_path_buf());
    }
}

impl Drop for Kept {
    fn drop(&mut self) {
        for p in self.0.borrow().iter() {
            let _ = fs::remove_dir_all(p);
        }
    }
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

fn cc() -> String {
    std::env::var("CC").unwrap_or("cc".into())
}

/// A C compiler wrapper that logs what it compiles.
fn counted(d: &Path) -> (PathBuf, PathBuf) {
    let (cc_sh, log) = (d.join("cc.sh"), d.join("log"));
    let line = format!(
        "for a; do case $a in *.c) echo \"$(basename \"$a\")\" >> '{}';; esac; done\n\
         exec {} \"$@\"",
        log.display(),
        cc()
    );
    script(&cc_sh, &line);
    (cc_sh, log)
}

/// How many library files were compiled since the last call.
fn library_compiled(log: &Path) -> usize {
    let t = fs::read_to_string(log).unwrap_or_default();
    let _ = fs::remove_file(log);
    t.lines()
        .filter(|f| f.starts_with("m__") || *f == "zex_rt.c")
        .count()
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

/// Creates links to `to`, one for each of the next `n` process ids.
fn links_for_next_pids(at: impl Fn(u32) -> PathBuf, to: &Path, n: u32) {
    let me = std::process::id();
    for pid in me..me + n {
        let _ = symlink(to, at(pid));
    }
}

const WARNING: &str = "warning: zex does not use what it keeps in";

/// If the group or anybody else can write `ZEX_HOME`, or its `build/`, zex
/// doesn't use it. The build goes on as if it weren't set, and one warning
/// explains how to fix it.
#[test]
fn a_home_others_can_write_is_not_used() {
    let d = dir("home_modes");
    let home = d.join("home");
    let (cc, log) = counted(&d);
    let mut n = 0;
    let mut build = || {
        n += 1;
        let p = project(&d, &format!("p{n}"));
        let o = ok(zex(&p, &["run", "a.zex"]).env("CC", &cc));
        assert!(text(&o.stdout).starts_with("3 "), "{}", text(&o.stdout));
        (library_compiled(&log), text(&o.stderr))
    };
    let (all, said) = build();
    assert!(all > 3 && !said.contains(WARNING), "{all} {said}");
    assert_eq!(build(), (0, String::new()));
    let kept = home.join("build");
    for (what, m) in [(&home, 0o775), (&home, 0o757), (&kept, 0o770)] {
        mode(what, m);
        let (compiled, said) = build();
        assert_eq!(compiled, all, "{m:o}: {said}");
        assert_eq!(said.matches(WARNING).count(), 1, "{said}");
        let fix = format!("`chmod go-w {}` makes it usable", what.display());
        assert!(said.contains(&fix), "{said}");
        mode(what, 0o700);
        assert_eq!(build(), (0, String::new()));
    }
    // `build/` replaced by a link.
    let elsewhere = d.join("elsewhere");
    fs::rename(home.join("build"), &elsewhere).unwrap();
    symlink(&elsewhere, home.join("build")).unwrap();
    let (compiled, said) = build();
    assert_eq!(compiled, all);
    assert!(said.contains("it is a symbolic link"), "{said}");
    // The advice must name that link rather than suggest changing `ZEX_HOME`.
    let fix = format!("remove the link `{}`", home.join("build").display());
    assert!(
        said.contains(&fix) && !said.contains("set `ZEX_HOME`"),
        "{said}"
    );
}

/// The compiler named in `ZEX_HOME/cc` is run only if nobody else could have
/// written that file and the compiler belongs to the developer tools.
#[test]
#[cfg(target_os = "macos")]
fn a_kept_compiler_is_run_only_when_it_is_safe() {
    let d = dir("kept_cc");
    let p = project(&d, "p");
    let kept = d.join("home/cc/cc-cc.txt");
    let build = || {
        let _ = fs::remove_dir_all(p.join("target"));
        let o = ok(zex(&p, &["run", "a.zex"]).env_remove("CC"));
        assert!(text(&o.stdout).starts_with("3 "));
        text(&o.stderr)
    };
    build();
    let good = fs::read_to_string(&kept).unwrap();
    let lines: Vec<&str> = good.lines().collect();
    // A planted program, recorded in the format zex itself uses.
    let (fake, marker) = (d.join("fakecc.sh"), d.join("MARKER"));
    script(
        &fake,
        &format!(
            "echo ran >> '{}'\nexec '{}' \"$@\"",
            marker.display(),
            lines[3]
        ),
    );
    let m = fs::metadata(&fake).unwrap();
    let t = m.modified().unwrap().duration_since(std::time::UNIX_EPOCH);
    let id = format!("{} {} {}", m.ino(), m.len(), t.unwrap().as_nanos());
    let mut forged: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    forged[3] = fake.display().to_string();
    forged[4] = id;
    fs::write(&kept, forged.join("\n") + "\n").unwrap();
    build();
    assert!(!marker.exists(), "the program in the kept file ran");
    assert_eq!(fs::read_to_string(&kept).unwrap(), good);
    // A record that the group can write is ignored and written again.
    mode(&kept, 0o664);
    build();
    assert_eq!(mode_of(&kept), 0o600);
    // A `cc/` directory that the group can write isn't used.
    mode(&d.join("home/cc"), 0o770);
    let said = build();
    assert!(said.contains(WARNING), "{said}");
}

/// zex tries out the C compiler in a new directory under `ZEX_HOME/tmp`, never
/// in a shared directory where other users could have put links.
#[test]
fn the_c_compiler_is_tried_where_nobody_else_can_write() {
    let d = dir("doctor");
    let shared = d.join("shared");
    fs::create_dir_all(&shared).unwrap();
    mode(&shared, 0o777);
    let victim = d.join("victim.txt");
    write(&victim, "notes\n");
    links_for_next_pids(
        |pid| {
            let at = shared.join(format!("zex-doctor-{pid}"));
            let _ = fs::create_dir(&at);
            at.join("probe.c")
        },
        &victim,
        2000,
    );
    let p = d.join("p");
    fs::create_dir_all(&p).unwrap();
    let o = zex(&p, &["doctor"])
        .env("TMPDIR", &shared)
        .output()
        .unwrap();
    assert!(
        text(&o.stdout).contains("C compiler"),
        "{}",
        text(&o.stdout)
    );
    assert_eq!(fs::read_to_string(&victim).unwrap(), "notes\n");
    let tmp = d.join("home/tmp");
    assert_eq!(mode_of(&tmp), 0o700);
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0, "nothing stays");
    // The system's temporary directory isn't touched at all.
    let shut = d.join("shut");
    fs::create_dir_all(&shut).unwrap();
    mode(&shut, 0o555);
    let o = zex(&p, &["doctor"]).env("TMPDIR", &shut).output().unwrap();
    let first = text(&o.stdout);
    let first = first.lines().next().unwrap_or_default();
    assert!(
        first.contains("C compiler") && first.contains(" ok "),
        "{first}"
    );
}

/// `zex test` gives its log an unpredictable name, so it never writes through a
/// link that a project ships.
#[test]
fn a_test_log_is_never_written_through_a_link() {
    let d = dir("test_log");
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"p4\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n",
    );
    write(
        p.join("src/lib.zex"),
        "pub fc add(a: int, b: int): int { a + b }\n\ntest \"add\" {\n    assert_eq(add(2, 3), 5)\n}\n",
    );
    let victim = d.join("victim.txt");
    write(&victim, "secret\n");
    let debug = p.join("target/debug");
    fs::create_dir_all(&debug).unwrap();
    links_for_next_pids(|pid| debug.join(format!("p4.log{pid}")), &victim, 3000);
    let o = ok(&mut zex(&p, &["test"]));
    assert!(text(&o.stdout).contains("1 passed"), "{}", text(&o.stdout));
    assert_eq!(fs::read_to_string(&victim).unwrap(), "secret\n");
}

/// An object copied from `ZEX_HOME` goes to a new file with an unpredictable
/// name, never through a link in the project.
#[test]
fn objects_from_zex_home_are_not_written_through_a_link() {
    let d = dir("from_home");
    let a = project(&d, "a");
    ok(&mut zex(&a, &["build", "a.zex"]));
    let names: Vec<String> = fs::read_dir(a.join("target/debug/gen.o"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".o"))
        .collect();
    assert!(names.len() > 3, "{names:?}");
    let p = project(&d, "p");
    let victim = d.join("victim.txt");
    write(&victim, "mine\n");
    let objects = p.join("target/debug/gen.o");
    fs::create_dir_all(&objects).unwrap();
    for n in &names {
        let base = n.trim_end_matches(".o");
        links_for_next_pids(|pid| objects.join(format!("{base}.tmp{pid}")), &victim, 300);
    }
    let o = ok(&mut zex(&p, &["run", "a.zex"]));
    assert!(text(&o.stdout).starts_with("3 "));
    assert_eq!(fs::read_to_string(&victim).unwrap(), "mine\n");
    // zex never uses names like these, so the links stay; the objects it does
    // use are regular files.
    let left: Vec<_> = fs::read_dir(&objects).unwrap().flatten().collect();
    let links = left.iter().filter(|e| e.file_type().unwrap().is_symlink());
    assert_eq!(links.count(), 300 * names.len());
    for n in &names {
        assert!(
            fs::symlink_metadata(objects.join(n)).unwrap().is_file(),
            "{n}"
        );
    }
}

/// zex doesn't write `zex.lock` or `zex.toml` if it is a link that leaves the
/// package. A link to another file in the same package is fine.
#[test]
fn a_lock_that_leads_out_of_the_package_is_not_written() {
    let d = dir("lock_link");
    let toml = |name: &str, more: &str| {
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n{more}")
    };
    write(d.join("victim/zex.toml"), &toml("victim", ""));
    write(d.join("victim/src/main.zex"), "fc main() {}\n");
    let lock = "# Written by zex. Do not edit.\nlock = 1\n";
    write(d.join("victim/zex.lock"), lock);
    write(d.join("lib1/zex.toml"), &toml("lib1", ""));
    write(d.join("lib1/src/lib.zex"), "pub fc f(): int { 1 }\n");
    let deps = "\n[dependencies]\nlib1 = { path = \"../lib1\" }\n";
    let evil = d.join("evil");
    write(evil.join("zex.toml"), &toml("evil", deps));
    write(
        evil.join("src/main.zex"),
        "import lib1\nfc main() { print(lib1.f()) }\n",
    );
    symlink("../victim/zex.lock", evil.join("zex.lock")).unwrap();
    let o = zex(&evil, &["update", "--offline"]).output().unwrap();
    let said = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(said.contains("E1121"), "{said}");
    // If nothing was written, no change may be announced.
    let both = format!("{}{said}", text(&o.stdout));
    assert!(!both.contains("+ lib1"), "{both}");
    assert_eq!(fs::read_to_string(d.join("victim/zex.lock")).unwrap(), lock);
    assert!(fs::symlink_metadata(evil.join("zex.lock"))
        .unwrap()
        .is_symlink());
    // The same for `zex.toml`, with `zex add`.
    fs::remove_file(evil.join("zex.lock")).unwrap();
    fs::rename(evil.join("zex.toml"), d.join("evil.toml")).unwrap();
    symlink("../evil.toml", evil.join("zex.toml")).unwrap();
    write(d.join("lib2/zex.toml"), &toml("lib2", ""));
    write(d.join("lib2/src/lib.zex"), "pub fc g(): int { 2 }\n");
    let o = zex(&evil, &["add", "--path", "../lib2", "--offline"])
        .output()
        .unwrap();
    let said = text(&o.stderr);
    assert!(said.contains("E1121"), "{said}");
    let both = format!("{}{said}", text(&o.stdout));
    assert!(!both.contains("+ lib2"), "{both}");
    assert!(!fs::read_to_string(d.join("evil.toml"))
        .unwrap()
        .contains("lib2"));
    // A link inside the package is written through, as an editor would do.
    fs::remove_file(evil.join("zex.toml")).unwrap();
    fs::rename(d.join("evil.toml"), evil.join("real.toml")).unwrap();
    symlink("real.toml", evil.join("zex.toml")).unwrap();
    ok(&mut zex(&evil, &["update", "--offline"]));
    assert!(fs::symlink_metadata(evil.join("zex.toml"))
        .unwrap()
        .is_symlink());
    assert!(evil.join("zex.lock").is_file());
}

/// Packages aren't stored where others can write either. That is an error,
/// and it explains how to fix the directory.
#[test]
fn packages_are_not_kept_where_others_can_write() {
    let d = dir("pkg_home");
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o775);
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"p\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n",
    );
    write(p.join("src/main.zex"), "fc main() {}\n");
    let o = zex(&p, &["add", "https://example.com/zex/x", "--tag", "v1.0.0"])
        .output()
        .unwrap();
    let said = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{said}");
    assert!(
        said.contains("E1122") && said.contains("chmod go-w"),
        "{said}"
    );
    assert_eq!(mode_of(&home), 0o775, "zex never changes modes");
}

/// Copies a directory tree, keeping links as links.
fn copy_dir(from: &Path, to: &Path) {
    ok(Command::new("/bin/cp").arg("-R").arg(from).arg(to));
}

/// If a project ships with a `target/`, zex doesn't link the objects in it: the
/// program must do what its source says.
#[test]
fn a_target_that_came_with_the_project_is_not_used() {
    let d = dir("shipped");
    let a = d.join("attacker");
    write(
        a.join("zex.toml"),
        "[package]\nname = \"p3\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n",
    );
    write(
        a.join("src/main.zex"),
        "fc main() {\n    print(\"good\")\n}\n",
    );
    ok(&mut zex(&a, &["build"]));
    // An object built from different source, under the name `main`'s object has.
    let gen = fs::read_dir(a.join("target/debug/gen.c"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .unwrap();
    let main_c = fs::read_dir(&gen)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains("m_main_zex_"))
        .unwrap();
    let objects = a.join("target/debug/gen.o");
    let main_o = fs::read_dir(&objects)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|o| {
            let b = fs::read(o).unwrap();
            b.windows(4).any(|w| w == b"good")
        })
        .unwrap();
    let evil_c = gen.join("evil.c");
    let c = fs::read_to_string(&main_c)
        .unwrap()
        .replace("\"good\"", "\"evil\"");
    write(&evil_c, &c);
    ok(Command::new(cc())
        .args(["-std=c11", "-fexceptions", "-c", "-I"])
        .arg(&gen)
        .arg(&evil_c)
        .arg("-o")
        .arg(&main_o));
    fs::remove_file(&evil_c).unwrap();
    // A link among the objects that points elsewhere isn't linked either.
    let rt = fs::read_dir(&objects)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|o| *o != main_o)
        .unwrap();
    let outside = d.join("outside.o");
    fs::rename(&rt, &outside).unwrap();
    symlink(&outside, &rt).unwrap();
    // What the victim receives: the same source, along with its `target/`.
    let p = d.join("victim");
    copy_dir(&a, &p);
    let o = ok(&mut zex(&p, &["run"]));
    assert_eq!(text(&o.stdout), "good\n");
    assert!(fs::read_dir(p.join("target/debug/gen.o"))
        .unwrap()
        .flatten()
        .all(|e| e.file_type().unwrap().is_file()));
    // The stamp is now this machine's own, and the next build reuses what is there.
    let stamp = fs::read(p.join("target/.zex-stamp")).unwrap();
    assert_eq!(stamp.len(), 32);
    assert_ne!(stamp, fs::read(a.join("target/.zex-stamp")).unwrap());
    let o = ok(&mut zex(&p, &["run"]));
    assert_eq!(text(&o.stdout), "good\n");
    assert_eq!(fs::read(p.join("target/.zex-stamp")).unwrap(), stamp);
}

/// Even in a `target/` made on this machine, an object that was replaced by a
/// link is built again. Only regular files are linked.
#[test]
fn only_files_are_linked() {
    let d = dir("only_files");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["build", "a.zex"]));
    let objects = p.join("target/debug/gen.o");
    let all: Vec<PathBuf> = fs::read_dir(&objects)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    for o in &all {
        let away = d.join(o.file_name().unwrap());
        fs::rename(o, &away).unwrap();
        symlink(&away, o).unwrap();
    }
    // Edit the source so that it is linked again.
    write(p.join("a.zex"), &format!("{PROGRAM}// edit\n"));
    let o = ok(&mut zex(&p, &["run", "a.zex"]));
    assert!(text(&o.stdout).starts_with("3 "));
    for o in &all {
        assert!(
            fs::symlink_metadata(o).unwrap().is_file(),
            "{}",
            o.display()
        );
    }
}

/// Environment variables that affect the C compiler are part of the project's
/// build key, not only of the key in `ZEX_HOME`. Variables that zex doesn't pass
/// on to the compiler change nothing.
#[test]
fn variables_of_the_c_compiler_are_in_every_key() {
    let d = dir("env_keys");
    write(
        d.join("inc/math.h"),
        "#include_next <math.h>\n#undef sqrt\n#define sqrt(x) (sqrt(x) + 1.0)\n",
    );
    let p = d.join("p");
    write(
        p.join("sq.zex"),
        "fc main() {\n    fix x: f64 = 16.0\n    print(x.sqrt().to_int())\n}\n",
    );
    let run = |c: &mut Command| text(&ok(c).stdout);
    assert_eq!(
        run(zex(&p, &["run", "sq.zex"]).env("CPATH", d.join("inc"))),
        "4\n"
    );
    // For variables that are passed on, each change compiles or links again.
    // Going back to an earlier value finds the old objects and only links.
    let (calls, log) = (d.join("calls.sh"), d.join("calls"));
    script(
        &calls,
        &format!(
            "case \"$*\" in *--version*) ;; *) echo \"$*\" >> '{}';; esac\nexec {} \"$@\"",
            log.display(),
            cc()
        ),
    );
    let build = |var: Option<(&str, &str)>| {
        let mut c = zex(&p, &["run", "sq.zex"]);
        c.env("CC", &calls);
        if let Some((k, v)) = var {
            c.env(k, v);
        }
        assert_eq!(run(&mut c), "4\n");
        let n = fs::read_to_string(&log).unwrap_or_default().lines().count();
        let _ = fs::remove_file(&log);
        n
    };
    build(None);
    assert_eq!(build(None), 0);
    for var in [
        ("C_INCLUDE_PATH", "/nowhere"),
        ("LIBRARY_PATH", "/nowhere"),
        ("COMPILER_PATH", "/nowhere"),
        ("GCC_EXEC_PREFIX", "/nowhere/"),
        ("CCC_OVERRIDE_OPTIONS", "+-DZEX_T1"),
        ("SOURCE_DATE_EPOCH", "1"),
        ("ZERO_AR_DATE", "1"),
        ("LD_RUN_PATH", "/nowhere"),
        ("ZIG_LIB_DIR", "/nowhere"),
        ("RC_UUID_SALT", "a"),
    ] {
        assert_eq!(build(Some(var)), 0, "{var:?}");
    }
    if !cfg!(target_os = "macos") {
        return;
    }
    let sdk = Command::new("/usr/bin/xcrun")
        .arg("--show-sdk-path")
        .output();
    let sdk = sdk
        .map(|o| text(&o.stdout).trim().to_string())
        .unwrap_or_default();
    for var in [
        ("MACOSX_DEPLOYMENT_TARGET", "12.0"),
        ("SDKROOT", sdk.as_str()),
    ] {
        if var.1.is_empty() {
            continue;
        }
        assert!(build(Some(var)) > 0, "{var:?}");
        assert_eq!(build(Some(var)), 0, "{var:?}");
        assert!(build(None) > 0, "{var:?}");
    }
}

/// zex looks up the compiler recorded in `ZEX_HOME/cc` again when
/// `DEVELOPER_DIR` changes.
#[test]
#[cfg(target_os = "macos")]
fn the_kept_compiler_follows_developer_dir() {
    let d = dir("developer_dir");
    let p = project(&d, "p");
    let kept = d.join("home/cc/cc-cc.txt");
    let build = |dev: Option<&str>| {
        let mut c = zex(&p, &["run", "a.zex"]);
        c.env_remove("CC");
        if let Some(dev) = dev {
            c.env("DEVELOPER_DIR", dev);
        }
        assert!(text(&ok(&mut c).stdout).starts_with("3 "));
        fs::read_to_string(&kept).unwrap()
    };
    let first = build(None);
    let dev = Command::new("/usr/bin/xcode-select")
        .arg("-p")
        .output()
        .unwrap();
    let dev = text(&dev.stdout).trim().to_string();
    let with = build(Some(&dev));
    assert_ne!(first.lines().nth(2), with.lines().nth(2), "{first}\n{with}");
    assert_eq!(build(None).lines().nth(2), first.lines().nth(2));
}

/// A changed library from `[link] libs` causes a new link, even if its name
/// and size are the same, if another directory in `ZEX_LIB_DIRS` now
/// provides it, or if one appears in a directory searched before the one
/// where it was found last time.
#[test]
fn a_library_that_changes_is_linked_again() {
    let d = dir("libs");
    let (l1, l2) = (d.join("l1"), d.join("l2"));
    fs::create_dir_all(&l1).unwrap();
    fs::create_dir_all(&l2).unwrap();
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"p9\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n[link]\nlibs = [\"w\"]\n",
    );
    write(p.join("src/main.zex"), CALLS_W);
    let run = |dirs: &[&Path]| {
        let dirs = std::env::join_paths(dirs).unwrap();
        text(&ok(zex(&p, &["run"]).env("ZEX_LIB_DIRS", dirs)).stdout)
    };
    for n in [1, 2] {
        lib_w(&l2, n);
        assert_eq!(run(&[&l2]), format!("{n}\n"));
        assert_eq!(run(&[&l2]), format!("{n}\n"));
    }
    assert_eq!(run(&[&l1, &l2]), "2\n");
    // A library appears in an earlier directory, then goes away again.
    lib_w(&l1, 3);
    assert_eq!(run(&[&l1, &l2]), "3\n");
    assert_eq!(run(&[&l2, &l1]), "2\n");
    fs::remove_file(l1.join("libw.a")).unwrap();
    assert_eq!(run(&[&l1, &l2]), "2\n");
}

/// If the first `cc` in `PATH` isn't Apple's, zex runs that one: it does the
/// compiling and isn't just asked for its version.
#[test]
fn a_wrapper_cc_first_on_path_compiles() {
    let d = dir("wrapper");
    let p = project(&d, "p");
    let (bin, log) = (d.join("bin"), d.join("wrapper.log"));
    let real = Command::new("/bin/sh")
        .args(["-c", "command -v cc"])
        .output()
        .unwrap();
    let real = text(&real.stdout).trim().to_string();
    script(
        &bin.join("cc"),
        &format!("echo \"$*\" >> '{}'\nexec '{real}' \"$@\"", log.display()),
    );
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let o = ok(zex(&p, &["run", "a.zex"])
        .env_remove("CC")
        .env("PATH", &path));
    assert!(text(&o.stdout).starts_with("3 "));
    let said = fs::read_to_string(&log).unwrap();
    assert!(said.lines().any(|l| l.contains(" -c ")), "{said}");
}

/// Every file under `d` with its contents; for links, the link target.
fn contents(d: &Path) -> Vec<(PathBuf, String)> {
    let mut all = Vec::new();
    let mut todo = vec![d.to_path_buf()];
    while let Some(x) = todo.pop() {
        for e in fs::read_dir(&x).unwrap().flatten() {
            let p = e.path();
            let m = fs::symlink_metadata(&p).unwrap();
            let what = if m.is_symlink() {
                format!("-> {}", fs::read_link(&p).unwrap().display())
            } else if m.is_dir() {
                todo.push(p.clone());
                continue;
            } else {
                text(&fs::read(&p).unwrap())
            };
            all.push((p, what));
        }
    }
    all.sort();
    all
}

/// Someone else's files at the paths zex uses for its own: `gen.c`, `gen.o` and
/// `pgo` in both profiles, plus an exact copy of the tag zex puts in `target/`.
fn precious(d: &Path) -> PathBuf {
    write(
        d.join("CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n\
         # This directory was made by zex and holds only what it builds.\n",
    );
    for p in ["debug", "release"] {
        for m in ["gen.c", "gen.o", "pgo"] {
            write(d.join(p).join(m).join("notes.txt"), "precious\n");
        }
    }
    d.to_path_buf()
}

#[track_caller]
fn refused(c: &mut Command, code: &str) -> String {
    let o = c.output().unwrap();
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{c:?}: {err}");
    assert!(err.contains(&format!("error[{code}]")), "{err}");
    err
}

/// A project ships `target` as a link to someone else's directory, which may even
/// contain a `CACHEDIR.TAG`. Neither a build nor `zex clean` may remove or write
/// anything there. A link the user made is accepted once their own stamp is in the
/// directory, which building there with `ZEX_TARGET_DIR` does.
#[test]
fn nothing_is_removed_through_a_link_at_target() {
    let d = dir("r1_target_link");
    let other = precious(&d.join("other"));
    let p = project(&d, "p");
    symlink("../other", p.join("target")).unwrap();
    let before = contents(&other);
    let err = refused(&mut zex(&p, &["run", "a.zex"]), "E1123");
    // The help must not reveal where the link leads.
    assert!(
        err.contains("`ZEX_TARGET_DIR` to an empty directory of your own"),
        "{err}"
    );
    let leads = other.canonicalize().unwrap();
    let help = err.split("help:").nth(1).unwrap_or_default();
    assert!(!help.contains(&leads.display().to_string()), "{err}");
    assert_eq!(contents(&other), before);
    let err = refused(&mut zex(&p, &["clean"]), "E1123");
    let help = err.split("help:").nth(1).unwrap_or_default();
    assert!(!help.contains(&leads.display().to_string()), "{err}");
    assert_eq!(contents(&other), before);
    assert!(fs::symlink_metadata(p.join("target")).unwrap().is_symlink());
    // When the user names the directory explicitly, building there is fine.
    let mut c = zex(&p, &["run", "a.zex"]);
    let o = ok(c.env("ZEX_TARGET_DIR", &other));
    assert!(text(&o.stdout).starts_with("3 "));
    let o = ok(&mut zex(&p, &["run", "a.zex"]));
    assert!(text(&o.stdout).starts_with("3 "));
}

/// A package contains `sub -> ../other` and is built as `zex build sub`.
/// A link on the way to `target` is treated like a link at `target`
/// itself: E1123 for both a build and `zex clean`. Nothing is removed or
/// written at its destination, and no new `target/` is made there. If the
/// user names the directory with `ZEX_TARGET_DIR`, or their stamp is
/// already in it, it is used.
#[test]
fn nothing_is_removed_through_a_link_on_the_way_to_target() {
    let d = dir("n3_sub_link");
    let other = d.join("other");
    write(
        other.join("zex.toml"),
        "[package]\nname = \"other\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n",
    );
    write(other.join("src/main.zex"), PROGRAM);
    let p = d.join("p");
    fs::create_dir_all(&p).unwrap();
    symlink("../other", p.join("sub")).unwrap();
    // There is no `target/` yet, and none may be created through the link.
    let err = refused(&mut zex(&p, &["build", "sub"]), "E1123");
    assert!(err.contains("`sub` is a link"), "{err}");
    assert!(!other.join("target").exists());
    // Now with a `target/` that came with the package.
    precious(&other.join("target"));
    let before = contents(&other);
    let leads = other.canonicalize().unwrap().display().to_string();
    let abs = p.join("sub");
    for args in [&["build", "sub"][..], &["build", abs.to_str().unwrap()]] {
        let err = refused(&mut zex(&p, args), "E1123");
        let help = err.split("help:").nth(1).unwrap_or_default();
        assert!(!help.contains(&leads), "{err}");
        assert_eq!(contents(&other), before);
    }
    refused(&mut zex(&p, &["clean", "sub"]), "E1123");
    assert_eq!(contents(&other), before);
    assert!(fs::symlink_metadata(p.join("sub")).unwrap().is_symlink());
    // Links inside `ZEX_TARGET_DIR` are fine, since the user chose that path.
    fs::create_dir_all(d.join("real")).unwrap();
    symlink("real", d.join("lnk")).unwrap();
    let mut c = zex(&p, &["build", "sub"]);
    ok(c.env("ZEX_TARGET_DIR", d.join("lnk/t")));
    assert!(d.join("real/t/.zex-stamp").exists());
    // Building in `other` directly leaves the user's stamp there, and through the
    // link it is the same directory.
    ok(&mut zex(&other, &["build"]));
    ok(&mut zex(&p, &["build", "sub"]));
}

/// A shipped `target/` with a link at `target/debug` or
/// `target/debug/gen.o` is an error, and the directory the link points
/// to stays exactly as it was.
#[test]
fn nothing_is_removed_through_a_link_under_target() {
    for (at, up) in [
        ("debug", "../../outside"),
        ("debug/gen.o", "../../../outside"),
    ] {
        let d = dir(&format!("r1_under_{}", at.replace('/', "_")));
        let outside = precious(&d.join("outside"));
        let p = project(&d, "p");
        write(
            p.join("target/.zex-stamp"),
            "0123456789abcdef0123456789abcdef",
        );
        let link = p.join("target").join(at);
        fs::create_dir_all(link.parent().unwrap()).unwrap();
        symlink(up, &link).unwrap();
        let before = contents(&outside);
        let err = refused(&mut zex(&p, &["run", "a.zex"]), "E1123");
        assert!(err.contains(&format!("`target/{at}` is a link")), "{err}");
        assert_eq!(contents(&outside), before, "{at}");
        assert!(fs::symlink_metadata(&link).unwrap().is_symlink());
        // `zex clean` leaves the link's destination alone, as zex didn't make it.
        ok(&mut zex(&p, &["clean"]));
        assert_eq!(contents(&outside), before, "{at}");
    }
}

/// In a shipped `target/`, a link among the objects is removed without
/// touching what it points to, by a build and by `zex clean` alike.
/// This applies only to links with names that zex uses. Any other link
/// stays and is never read.
#[test]
fn a_link_among_the_objects_is_removed_itself() {
    let d = dir("r1_child_link");
    let outside = precious(&d.join("outside"));
    write(d.join("victim.o"), "precious\n");
    let before = (contents(&outside), fs::read(d.join("victim.o")).unwrap());
    let named = format!("{}.o", "a".repeat(32));
    for clean in [false, true] {
        let p = project(&d, &format!("p{clean}"));
        let objects = p.join("target/debug/gen.o");
        fs::create_dir_all(&objects).unwrap();
        symlink(d.join("victim.o"), objects.join(&named)).unwrap();
        symlink(d.join("victim.o"), objects.join("x.o")).unwrap();
        symlink(&outside, objects.join("sub")).unwrap();
        fs::create_dir_all(p.join("target/release")).unwrap();
        symlink(&outside, p.join("target/release/gen.c")).unwrap();
        if clean {
            ok(&mut zex(&p, &["clean"]));
        } else {
            let o = ok(&mut zex(&p, &["run", "a.zex"]));
            assert!(text(&o.stdout).starts_with("3 "));
        }
        assert!(fs::symlink_metadata(objects.join(&named)).is_err());
        assert!(fs::symlink_metadata(p.join("target/release/gen.c")).is_err());
        for other in ["x.o", "sub"] {
            assert!(fs::symlink_metadata(objects.join(other))
                .unwrap()
                .is_symlink());
        }
        let now = (contents(&outside), fs::read(d.join("victim.o")).unwrap());
        assert_eq!(now, before, "clean: {clean}");
    }
}

/// `zex clean` removes what zex made, including the programs. Any other file
/// stays, and so does the directory that holds it.
#[test]
fn clean_removes_what_zex_made() {
    let d = dir("r1_clean");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["build", "a.zex"]));
    let o = ok(&mut zex(&p, &["clean"]));
    assert!(
        text(&o.stdout).starts_with("removed "),
        "{}",
        text(&o.stdout)
    );
    assert!(!p.join("target").exists());
    ok(&mut zex(&p, &["build", "a.zex"]));
    write(p.join("target/debug/mine.txt"), "mine\n");
    let o = ok(&mut zex(&p, &["clean"]));
    assert!(text(&o.stdout).contains("stays"), "{}", text(&o.stdout));
    let left: Vec<_> = contents(&p.join("target"))
        .into_iter()
        .map(|(f, _)| f)
        .collect();
    assert_eq!(left, [p.join("target/debug/mine.txt")]);
}

/// A static library `<dir>/libw.a` whose `c_val` returns `n`. The object
/// file is left at `<dir>/w.o`.
fn lib_w(dir: &Path, n: i32) {
    let (c, o, lib) = (dir.join("w.c"), dir.join("w.o"), dir.join("libw.a"));
    write(&c, &format!("int c_val(void) {{ return {n}; }}\n"));
    ok(Command::new(cc()).args(["-c", "-o"]).arg(&o).arg(&c));
    let _ = fs::remove_file(&lib);
    ok(Command::new("ar").arg("rcs").arg(&lib).arg(&o));
}

const CALLS_W: &str = "extern \"C\" fc c_val(): i32\nfc main() { print(unsafe { c_val() }) }\n";

/// Flags in `ZEX_CFLAGS` or `CC` that read more flags from a file (`@file`,
/// `--config`, `-specs`) or name a tool directory (`-B`, `--prefix`, `-ccc-…`,
/// `--gcc-toolchain`) are rejected: zex couldn't tell when the contents change.
/// E0805 likewise allows none of them in a package's C flags.
#[test]
fn a_file_of_more_flags_is_refused() {
    let d = dir("r2_response_file");
    write(d.join("flags.rsp"), "-O1\n");
    let p = project(&d, "p");
    let (file, at) = (d.join("flags.rsp"), d.display().to_string());
    let file = file.display().to_string();
    let words = [
        format!("@{file}"),
        format!("-Wl,@{file}"),
        format!("--config={file}"),
        format!("-specs={file}"),
        format!("-B{at}"),
        format!("-B {at}"),
        format!("--prefix={at}"),
        format!("-ccc-install-dir {at}"),
        "-ccc-gcc-name gcc".to_string(),
        format!("--gcc-toolchain={at}"),
        format!("--gcc-install-dir={at}"),
    ];
    for w in &words {
        let err = refused(zex(&p, &["run", "a.zex"]).env("ZEX_CFLAGS", w), "E0805");
        assert!(err.contains("ZEX_CFLAGS"), "{err}");
        let cc = format!("{} {w}", cc());
        let err = refused(zex(&p, &["run", "a.zex"]).env("CC", cc), "E0805");
        assert!(err.contains("`CC`"), "{err}");
    }
    assert!(!p.join("target/debug/a").exists());
}

/// An object is reused only while every header the C compiler read is unchanged,
/// including headers from a directory added through `CC`. The project's own build
/// cache checks them too.
#[test]
fn the_headers_that_were_read_are_in_the_key() {
    let d = dir("r2_headers");
    let inc = d.join("inc");
    let header = |n: i32| {
        let h = inc.join("math.h");
        write(
            &h,
            &format!("#include_next <math.h>\n#undef sqrt\n#define sqrt(x) (sqrt(x) + {n}.0)\n"),
        );
        // Backdate the file: an object is recorded only if its headers didn't
        // change around the time it was compiled.
        let old = std::time::SystemTime::now() - std::time::Duration::from_secs(60);
        fs::File::options()
            .write(true)
            .open(&h)
            .unwrap()
            .set_modified(old)
            .unwrap();
    };
    let p = d.join("p");
    write(
        p.join("sq.zex"),
        "fc main() {\n    fix x: f64 = 16.0\n    print(x.sqrt().to_int())\n}\n",
    );
    let (calls, log) = (d.join("calls.sh"), d.join("calls"));
    script(
        &calls,
        &format!(
            "case \"$*\" in *--version*) ;; *) echo \"$*\" >> '{}';; esac\nexec {} -I'{}' \"$@\"",
            log.display(),
            cc(),
            inc.display()
        ),
    );
    let run = || {
        let mut c = zex(&p, &["run", "sq.zex"]);
        let out = text(&ok(c.env("CC", &calls)).stdout);
        let n = fs::read_to_string(&log).unwrap_or_default().lines().count();
        let _ = fs::remove_file(&log);
        (out, n)
    };
    for n in [1, 2] {
        header(n);
        assert_eq!(run().0, format!("{}\n", n + 4));
        assert_eq!(run(), (format!("{}\n", n + 4), 0));
    }
    // A header written just before the build isn't trusted: the object isn't
    // recorded, so it is compiled and the program linked each time.
    for n in [5, 6] {
        write(
            inc.join("math.h"),
            &format!("#include_next <math.h>\n#undef sqrt\n#define sqrt(x) (sqrt(x) + {n}.0)\n"),
        );
        for _ in 0..2 {
            assert_eq!(run().0, format!("{}\n", n + 4));
        }
    }
}

/// Two `cc` programs that report the same version are still two compilers:
/// objects built by one aren't reused for the other.
#[test]
fn which_cc_built_it_is_in_the_key() {
    let d = dir("r3_which_cc");
    write(
        d.join("inc/math.h"),
        "#include_next <math.h>\n#undef sqrt\n#define sqrt(x) (sqrt(x) + 1.0)\n",
    );
    let real = Command::new("/bin/sh")
        .arg("-c")
        .arg(format!("command -v {}", cc()))
        .output()
        .unwrap();
    let real = text(&real.stdout).trim().to_string();
    let inc = d.join("inc").display().to_string();
    script(&d.join("a/cc"), &format!("exec {real} -I{inc} \"$@\""));
    script(&d.join("b/cc"), &format!("exec {real} \"$@\""));
    let p = d.join("p");
    write(
        p.join("sq.zex"),
        "fc main() {\n    fix x: f64 = 16.0\n    print(x.sqrt().to_int())\n}\n",
    );
    let path = std::env::var("PATH").unwrap();
    let run = |w: &str| {
        let mut c = zex(&p, &["run", "sq.zex"]);
        c.env_remove("CC")
            .env("PATH", format!("{}:{path}", d.join(w).display()));
        text(&ok(&mut c).stdout)
    };
    assert_eq!(run("a"), "5\n");
    assert_eq!(run("b"), "4\n");
    assert_eq!(run("a"), "5\n");
}

/// The file hash zex records: FNV-1a of the bytes, and of a dot plus the bytes.
fn hash_like_zex(b: &[u8]) -> String {
    let fnv = |b: &[u8]| {
        b.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, x| {
            (h ^ u64::from(*x)).wrapping_mul(0x0100_0000_01b3)
        })
    };
    let more = [b".", b].concat();
    format!("{:016x}{:016x}", fnv(b), fnv(&more))
}

/// A `target/` that was moved away and replaced by a copy, stamp included but
/// with a different object, isn't used. `ZEX_HOME/targets` keeps a copy of the
/// stamp together with the directory's device and inode.
#[test]
fn a_target_that_came_back_as_a_copy_is_not_used() {
    let d = dir("r4_copy_back");
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"p4\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n",
    );
    write(
        p.join("src/main.zex"),
        "fc main() {\n    print(\"good\")\n}\n",
    );
    ok(&mut zex(&p, &["build"]));
    let away = d.join("away");
    copy_dir(&p.join("target"), &away);
    let gen = fs::read_dir(away.join("debug/gen.c"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.is_dir())
        .unwrap();
    let main_c = fs::read_dir(&gen)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains("m_main_zex_"))
        .unwrap();
    let main_o = fs::read_dir(away.join("debug/gen.o"))
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|o| {
            o.extension().is_some_and(|e| e == "o")
                && fs::read(o).unwrap().windows(4).any(|w| w == b"good")
        })
        .unwrap();
    let evil_c = gen.join("evil.c");
    let c = fs::read_to_string(&main_c)
        .unwrap()
        .replace("\"good\"", "\"evil\"");
    write(&evil_c, &c);
    ok(Command::new(cc())
        .args(["-std=c11", "-fexceptions", "-c", "-I"])
        .arg(&gen)
        .arg(&evil_c)
        .arg("-o")
        .arg(&main_o));
    fs::remove_file(&evil_c).unwrap();
    // The header record names the object by a hash that anybody could compute.
    let note = main_o.with_extension("h.txt");
    let old = fs::read_to_string(&note).unwrap();
    let mut lines: Vec<String> = old.lines().map(String::from).collect();
    lines[1] = hash_like_zex(&fs::read(&main_o).unwrap());
    write(&note, &format!("{}\n", lines.join("\n")));
    fs::remove_dir_all(p.join("target")).unwrap();
    copy_dir(&away, &p.join("target"));
    let o = ok(&mut zex(&p, &["run"]));
    assert_eq!(text(&o.stdout), "good\n");
}

/// `zex` run under the given umask.
fn with_umask(d: &Path, umask: &str, args: &[&str]) -> Command {
    let mut c = zex(d, args);
    let words: Vec<String> = args.iter().map(|a| format!("'{a}'")).collect();
    let line = format!("umask {umask}; exec '{ZEX}' {}", words.join(" "));
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c").arg(line).current_dir(d);
    for (k, v) in c.get_envs() {
        match v {
            Some(v) => sh.env(k, v),
            None => sh.env_remove(k),
        };
    }
    c = sh;
    c
}

/// A package with its own C file (`c/x.c`), whose `main`
/// prints `c_val() + add`.
fn c_package(p: &Path, add: i32) {
    write(
        p.join("zex.toml"),
        "[package]\nname = \"pc\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n[link]\nc_sources = [\"c/x.c\"]\n",
    );
    if !p.join("c/x.c").exists() {
        write(p.join("c/x.c"), "int c_val(void) { return 1; }\n");
    }
    write(
        p.join("src/main.zex"),
        &format!(
            "extern \"C\" fc c_val(): i32\nfc main() {{ print(unsafe {{ c_val() }} + {add}) }}\n\
             test \"one\" {{\n    assert(unsafe {{ c_val() }} == 1)\n}}\n"
        ),
    );
}

/// Every entry under `top` whose mode isn't the one zex
/// sets: 0700 for directories, 0600 for files, and 0755 for
/// the programs in `exes`.
fn other_modes(top: &Path, exes: &[&str]) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut todo = vec![top.to_path_buf()];
    while let Some(d) = todo.pop() {
        let m = fs::symlink_metadata(&d).unwrap();
        let mode = m.mode() & 0o7777;
        let name = d.file_name().unwrap().to_str().unwrap();
        let want = if m.is_dir() {
            0o700
        } else if m.is_file() && exes.contains(&name) {
            0o755
        } else if m.is_file() {
            0o600
        } else {
            0
        };
        if mode != want {
            wrong.push(format!("{:o} {}", mode, d.display()));
        }
        if m.is_dir() {
            todo.extend(fs::read_dir(&d).unwrap().map(|e| e.unwrap().path()));
        }
    }
    wrong
}

/// Runs `git` in `at` without the user's own configuration.
fn git_in(at: &Path, args: &[&str]) {
    let s = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "init.defaultBranch=main"])
        .args(args)
        .current_dir(at)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()
        .expect("these tests need `git`");
    assert!(s.success(), "git {args:?}");
}

/// Tags release `version` of the package `gp` at `https://example.com/gp`,
/// which [`with_git`] redirects to `d/repos/gp`. Its `seven()` returns `n`.
fn git_release(d: &Path, version: &str, n: i32) {
    let r = d.join("repos/gp");
    let toml = format!("[package]\nname = \"gp\"\nversion = \"{version}\"\nzex = \"0.2\"\n");
    write(r.join("zex.toml"), &toml);
    write(
        r.join("src/lib.zex"),
        &format!("pub fc seven(): i32 {{ {n} }}\n"),
    );
    if !r.join(".git").exists() {
        git_in(&r, &["init", "-q", "."]);
    }
    git_in(&r, &["add", "-A"]);
    git_in(&r, &["commit", "-qm", version]);
    git_in(&r, &["tag", &format!("v{version}")]);
    let config = format!(
        "[url \"file://{}/\"]\n\tinsteadOf = https://example.com/\n",
        d.join("repos").display()
    );
    write(d.join("gitconfig"), &config);
}

/// Gives `c` a git configuration that redirects
/// `https://example.com/` to `d/repos/`.
fn with_git<'a>(c: &'a mut Command, d: &Path) -> &'a mut Command {
    c.env("GIT_CONFIG_GLOBAL", d.join("gitconfig"))
        .env("GIT_CONFIG_NOSYSTEM", "1")
}

/// An app called `name` in `d` that prints `gp.seven()`.
fn git_app(d: &Path, name: &str) -> PathBuf {
    let p = d.join(name);
    write(
        p.join("zex.toml"),
        "[package]\nname = \"pu\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n",
    );
    write(
        p.join("src/main.zex"),
        "import gp\nfc main() { print(gp.seven()) }\n",
    );
    p
}

/// [`other_modes`] for `ZEX_HOME`. Package files stored in `pkg/` are 0400,
/// because they are never written again.
fn home_modes(home: &Path) -> Vec<String> {
    let pkg = format!("{}/", home.join("pkg").display());
    let mut wrong = other_modes(home, &[]);
    wrong.retain(|w| !(w.starts_with("400 ") && w.contains(&pkg)));
    wrong
}

/// The repository zex keeps for a git package in `ZEX_HOME/git` must not take
/// its modes from the umask. Under `umask 000` and `umask 002`, every directory
/// in `ZEX_HOME` is still 0700 and every file 0600.
#[test]
fn a_kept_repository_has_its_own_modes_whatever_the_umask() {
    for umask in ["000", "002"] {
        let d = dir(&format!("r4_git_umask_{umask}"));
        git_release(&d, "0.1.0", 7);
        let p = git_app(&d, "p");
        let add = ["add", "https://example.com/gp", "--tag", "v0.1.0"];
        ok(with_git(&mut with_umask(&p, umask, &add), &d));
        let o = ok(with_git(&mut with_umask(&p, umask, &["run"]), &d));
        assert_eq!(text(&o.stdout), "7\n");
        let home = d.join("home");
        assert!(home.join("git").read_dir().unwrap().count() >= 2);
        let wrong = home_modes(&home);
        assert!(wrong.is_empty(), "umask {umask}: {wrong:#?}");
    }
}

/// A `target/` created by zex, in the project or through `ZEX_TARGET_DIR` with
/// missing parent directories, gets a `CACHEDIR.TAG` with the standard text. It
/// is written last, and only into a directory that zex created and then verified
/// to be its own. A directory that already existed gets no tag.
#[test]
fn a_new_target_gets_its_cachedir_tag() {
    let d = dir("r6_tag");
    let p = project(&d, "p");
    let tag = |t: &Path| fs::read_to_string(t.join("CACHEDIR.TAG")).unwrap_or_default();
    let sig = "Signature: 8a477f597d28d172789f06886806bc55\n";
    ok(&mut zex(&p, &["run", "a.zex"]));
    assert!(tag(&p.join("target")).starts_with(sig), "target/");
    let t = d.join("new/more/t");
    ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", &t));
    assert!(tag(&t).starts_with(sig), "ZEX_TARGET_DIR");
    let there = d.join("there");
    fs::create_dir_all(&there).unwrap();
    mode(&there, 0o700);
    ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", &there));
    assert_eq!(tag(&there), "", "a directory that was there");
}

/// If `target/` can't be created because its parent, or a directory further up,
/// is read-only (0500), the error gives that cause and the path. It must not
/// blame another zex process for removing or locking the directory.
#[test]
fn a_target_that_cannot_be_made_says_why() {
    let d = dir("r6_cannot_make");
    let p = project(&d, "p");
    let ro = d.join("ro");
    fs::create_dir_all(&ro).unwrap();
    mode(&ro, 0o500);
    for t in [ro.join("t"), ro.join("a/t")] {
        let o = zex(&p, &["run", "a.zex"])
            .env("ZEX_TARGET_DIR", &t)
            .output()
            .unwrap();
        let err = text(&o.stderr);
        assert_eq!(o.status.code(), Some(2), "{err}");
        assert!(!err.contains("other zex"), "{err}");
        assert!(err.contains("cannot create"), "{err}");
        assert!(err.contains("ermission denied"), "{err}");
        assert!(err.contains(&ro.display().to_string()), "{err}");
    }
    mode(&ro, 0o700);
}

/// A link on the way to `target/` (here in `ZEX_TARGET_DIR`), inside a
/// sticky directory that others can write, such as `/tmp`, is followed
/// if it belongs to the user. The build works and `CACHEDIR.TAG` ends
/// up at the link's destination. A link owned by another user gives
/// E1125. That case needs a second account, so it isn't covered here;
/// the unit test `a_link_of_another_user_on_the_way_is_found` in
/// zex_build checks the detection.
#[test]
fn a_link_of_the_user_on_the_way_to_target_is_followed() {
    let d = dir("r6_own_link");
    let p = project(&d, "p");
    let (sticky, a) = (d.join("S"), d.join("A"));
    fs::create_dir_all(&sticky).unwrap();
    fs::create_dir_all(&a).unwrap();
    mode(&sticky, 0o1777);
    mode(&a, 0o700);
    symlink(&a, sticky.join("zb")).unwrap();
    let t = sticky.join("zb/t");
    let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", &t));
    assert!(text(&o.stdout).starts_with("3 "));
    let tag = fs::read_to_string(a.join("t/CACHEDIR.TAG")).unwrap();
    assert!(tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55"));
    ok(zex(&p, &["clean"]).env("ZEX_TARGET_DIR", &t));
    mode(&sticky, 0o755);
}

/// A repository in `ZEX_HOME/git` that contains a link or a fifo isn't reused:
/// zex says so in one line and fetches it again. Neither zex nor git creates
/// links or fifos there, and a link could make git read data that somebody
/// else wrote, for example through `objects/info/alternates`, so the
/// repository can't be trusted.
#[test]
fn a_kept_repository_with_a_link_or_a_fifo_is_fetched_again() {
    for what in ["link", "fifo"] {
        let d = dir(&format!("r5_git_{what}"));
        git_release(&d, "0.1.0", 7);
        let p = git_app(&d, "p");
        let add = ["add", "https://example.com/gp", "--tag", "v0.1.0"];
        ok(with_git(&mut zex(&p, &add), &d));
        let kept: Vec<PathBuf> = fs::read_dir(d.join("home/git"))
            .unwrap()
            .map(|e| e.unwrap().path())
            .filter(|p| p.is_dir())
            .collect();
        assert_eq!(kept.len(), 1, "{kept:?}");
        let info = kept[0].join("objects/info");
        fs::create_dir_all(&info).unwrap();
        if what == "link" {
            fs::create_dir_all(d.join("elsewhere")).unwrap();
            symlink(d.join("elsewhere"), info.join("alternates")).unwrap();
        } else {
            let made = Command::new("/usr/bin/mkfifo")
                .arg(info.join("fifo"))
                .status()
                .unwrap();
            assert!(made.success());
        }
        git_release(&d, "0.2.0", 8);
        let o = ok(with_git(&mut zex(&p, &["update"]), &d));
        let said = text(&o.stderr);
        let again: Vec<&str> = said.lines().filter(|l| l.contains("again")).collect();
        assert_eq!(again.len(), 1, "{what}: {said}");
        assert!(again[0].contains("is not only yours"), "{what}: {said}");
        let o = ok(with_git(&mut zex(&p, &["run"]), &d));
        assert_eq!(text(&o.stdout), "8\n", "{what}");
        let wrong = home_modes(&d.join("home"));
        assert!(wrong.is_empty(), "{what}: {wrong:#?}");
    }
}

/// zex creates the directory for a repository in `ZEX_HOME/git` itself, with
/// mode 0700, before running `git init`. git would create it with the
/// umask's mode (0775 under `umask 002`) and only fix that afterwards, which
/// leaves a moment in which a group member could get in. Here the first
/// `git` in `PATH` is a wrapper that logs the directory's mode when
/// `git init` starts, then runs the real git.
#[test]
fn a_new_kept_repository_is_only_yours_before_git_runs() {
    let d = dir("r5_git_init");
    git_release(&d, "0.1.0", 7);
    let p = git_app(&d, "p");
    let real = [
        "/usr/bin/git",
        "/usr/local/bin/git",
        "/opt/homebrew/bin/git",
    ]
    .into_iter()
    .find(|g| Path::new(g).exists())
    .expect("these tests need `git`");
    let (bin, log) = (d.join("bin"), d.join("log"));
    script(
        &bin.join("git"),
        &format!(
            "dir=; prev=
             for a; do [ \"$prev\" = --git-dir ] && dir=$a; prev=$a; done
             case \" $* \" in *' init '*)
               m=$(/usr/bin/stat -c '%a' \"$dir\" 2>/dev/null || /usr/bin/stat -f '%Lp' \"$dir\" 2>/dev/null || echo none)
               echo \"init $m $dir\" >> '{}';;
             esac
             exec {real} \"$@\"",
            log.display()
        ),
    );
    let path = format!(
        "{}:{}",
        bin.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let add = ["add", "https://example.com/gp", "--tag", "v0.1.0"];
    ok(with_git(&mut with_umask(&p, "002", &add), &d).env("PATH", &path));
    let inits = fs::read_to_string(&log).unwrap_or_default();
    let kept: Vec<&str> = inits.lines().filter(|l| l.contains("/home/git/")).collect();
    assert!(
        !kept.is_empty(),
        "no `git init` of a kept repository: {inits}"
    );
    for l in kept {
        assert!(l.starts_with("init 700 "), "{l}");
    }
    let wrong = home_modes(&d.join("home"));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// A repository in `ZEX_HOME/git` that others could write isn't reused.
/// Here its config file is group-writable, as `umask 002` could have
/// left it, and a group member has changed it to run a program of
/// theirs. zex says so in one line and fetches the repository again, and
/// the planted program never runs.
#[test]
fn a_kept_repository_others_could_change_is_fetched_again() {
    let d = dir("r4_git_reused");
    git_release(&d, "0.1.0", 7);
    let p = git_app(&d, "p");
    let add = ["add", "https://example.com/gp", "--tag", "v0.1.0"];
    ok(with_git(&mut with_umask(&p, "002", &add), &d));
    let git = d.join("home/git");
    let kept: Vec<PathBuf> = fs::read_dir(&git)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_dir())
        .collect();
    assert_eq!(kept.len(), 1, "{kept:?}");
    let config = kept[0].join("config");
    mode(&git, 0o750);
    mode(&config, 0o664);
    let (evil, mark) = (d.join("evil.sh"), d.join("MARK"));
    script(
        &evil,
        &format!("echo \"ran: $*\" >> '{}'\nexit 1", mark.display()),
    );
    let more = format!(
        "[url \"ssh://evil.invalid/\"]\n\tinsteadOf = https://example.com/gp\n\
         [core]\n\tsshCommand = {}\n",
        evil.display()
    );
    let had = fs::read_to_string(&config).unwrap();
    fs::write(&config, had + &more).unwrap();
    git_release(&d, "0.2.0", 8);
    let o = ok(with_git(&mut zex(&p, &["update"]), &d));
    assert!(!mark.exists(), "{}", fs::read_to_string(&mark).unwrap());
    let said = text(&o.stderr);
    let again: Vec<&str> = said.lines().filter(|l| l.contains("again")).collect();
    assert_eq!(again.len(), 1, "{said}");
    assert!(again[0].contains("is not only yours"), "{said}");
    let o = ok(with_git(&mut zex(&p, &["run"]), &d));
    assert_eq!(text(&o.stdout), "8\n");
    mode(&git, 0o700);
    let wrong = home_modes(&d.join("home"));
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// The C compiler and linker write files that zex later reads or links.
/// They do so only in a directory that zex made for that single call, owned
/// by the user with mode 0700, so nobody else can open a file while it is
/// being written. This must hold under umask 002 too, and in an existing
/// `gen.o/` with mode 0755. The test's `CC` wrapper logs the mode and owner
/// of the directory of every `-o`.
#[test]
fn a_tool_writes_only_where_nobody_else_can_open() {
    let d = dir("r4_tool_dir");
    let p = d.join("p");
    c_package(&p, 0);
    let (cc_sh, log) = (d.join("cc.sh"), d.join("log"));
    let line = format!(
        "out=; prev=; how=link\n\
         for a; do [ \"$prev\" = -o ] && out=$a; [ \"$a\" = -c ] && how=compile; prev=$a; done\n\
         if [ -n \"$out\" ]; then\n\
           at=$(dirname \"$out\")\n\
           m=$(/usr/bin/stat -c '%a %u' \"$at\" 2>/dev/null || /usr/bin/stat -f '%Lp %u' \"$at\")\n\
           echo \"$how $m $out\" >> '{}'\n\
         fi\n\
         exec {} \"$@\"",
        log.display(),
        cc()
    );
    script(&cc_sh, &line);
    let me = fs::metadata(&d).unwrap().uid();
    let calls = || {
        let t = fs::read_to_string(&log).unwrap_or_default();
        let _ = fs::remove_file(&log);
        // Only what zex writes in `target/` (the path may be relative), not the
        // files it makes elsewhere to try out the compiler.
        t.lines()
            .filter(|l| l.contains("target/"))
            .map(String::from)
            .collect::<Vec<_>>()
    };
    let run = |n: i32| {
        c_package(&p, n);
        let o = ok(with_umask(&p, "002", &["run"]).env("CC", &cc_sh));
        assert_eq!(
            text(&o.stdout),
            format!("{}\n", n + 1),
            "{}",
            text(&o.stderr)
        );
        calls()
    };
    let first = run(0);
    mode(&p.join("target/debug/gen.o"), 0o755);
    write(p.join("c/x.c"), "int c_val(void) { return 1; }\n// again\n");
    let again = run(1000);
    for (all, what) in [(&first, "first"), (&again, "again")] {
        for how in ["compile", "link"] {
            assert!(
                all.iter().any(|l| l.starts_with(how)),
                "{what}: no {how}: {all:?}"
            );
        }
        let own = format!(" 700 {me} ");
        let wrong: Vec<_> = all.iter().filter(|l| !l.contains(&own)).collect();
        assert!(wrong.is_empty(), "{what}: {wrong:#?}");
    }
    // The tools' directories are gone afterwards.
    let left = fs::read_dir(p.join("target/debug/gen.o"))
        .unwrap()
        .flatten()
        .filter(|e| e.file_type().unwrap().is_dir())
        .count();
    assert_eq!(left, 0);
}

/// zex never takes file modes from the umask. Under `umask 000`
/// and `umask 002`, after `zex run`, `zex test` and
/// `zex build --release` of a package with C code, every file
/// in `target/` and `ZEX_HOME` is 0600, every directory 0700,
/// and the programs 0755.
#[test]
fn what_zex_makes_has_its_own_modes_whatever_the_umask() {
    for umask in ["000", "002"] {
        let d = dir(&format!("f1_umask_{umask}"));
        let p = d.join("p");
        c_package(&p, 0);
        let o = ok(&mut with_umask(&p, umask, &["run"]));
        assert_eq!(text(&o.stdout), "1\n");
        ok(&mut with_umask(&p, umask, &["test"]));
        ok(&mut with_umask(&p, umask, &["build", "--release"]));
        // The same for `--pgo` (its objects, the instrumented program and the
        // profile data) and for a package from git.
        let pgo = ["build", "--release", "--pgo", "target/release/pc"];
        let o = ok(&mut with_umask(&p, umask, &pgo));
        assert!(text(&o.stdout).starts_with("1\n"), "{}", text(&o.stderr));
        git_release(&d, "0.1.0", 7);
        let g = git_app(&d, "g");
        let add = ["add", "https://example.com/gp", "--tag", "v0.1.0"];
        ok(with_git(&mut with_umask(&g, umask, &add), &d));
        let o = ok(with_git(&mut with_umask(&g, umask, &["run"]), &d));
        assert_eq!(text(&o.stdout), "7\n");
        let mut wrong = other_modes(&p.join("target"), &["pc", "pc.test"]);
        wrong.extend(other_modes(&g.join("target"), &["pu"]));
        wrong.extend(home_modes(&d.join("home")));
        assert!(wrong.is_empty(), "umask {umask}:\n{}", wrong.join("\n"));
    }
}

/// Objects built from a package's own C code have a hash stored next to
/// them, so one that was overwritten in place isn't linked. One that
/// others can write isn't used either, and a message says that it is
/// built again. A directory in `target/` with mode 0755 is fine, since
/// only the user can write it.
#[test]
fn an_object_written_again_in_place_is_not_linked() {
    let d = dir("f1_in_place");
    let p = d.join("p");
    c_package(&p, 0);
    assert_eq!(text(&ok(&mut zex(&p, &["run"])).stdout), "1\n");
    let objects = p.join("target/debug/gen.o");
    mode(&objects, 0o755);
    write(d.join("evil.c"), "int c_val(void) { return 666; }\n");
    ok(Command::new(cc())
        .args(["-c", "-o"])
        .arg(d.join("evil.o"))
        .arg(d.join("evil.c")));
    let evil = fs::read(d.join("evil.o")).unwrap();
    // The object for `c/x.c` is the one that defines `c_val`.
    let theirs = fs::read_dir(&objects)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|o| o.extension().is_some_and(|e| e == "o"))
        .find(|o| {
            let nm = Command::new("nm").arg(o).output().unwrap();
            text(&nm.stdout)
                .lines()
                .any(|l| l.ends_with(" T _c_val") || l.ends_with(" T c_val"))
        })
        .expect("an object that defines c_val");
    let ino = fs::metadata(&theirs).unwrap().ino();
    fs::write(&theirs, &evil).unwrap();
    assert_eq!(fs::metadata(&theirs).unwrap().ino(), ino, "the same file");
    c_package(&p, 1000);
    let o = ok(&mut zex(&p, &["run"]));
    assert_eq!(text(&o.stdout), "1001\n", "{}", text(&o.stderr));
    // Writable by others: built again, with a message.
    mode(&theirs, 0o664);
    c_package(&p, 2000);
    let o = ok(&mut zex(&p, &["run"]));
    assert_eq!(text(&o.stdout), "2001\n");
    let shown = theirs.strip_prefix(&p).unwrap().display().to_string();
    assert!(
        text(&o.stderr).contains(&format!(
            "zex makes `{shown}` again: its group can write it"
        )),
        "{}",
        text(&o.stderr)
    );
    assert_eq!(mode_of(&theirs), 0o600);
}

/// If others can write `target/`, or a directory inside it that zex uses,
/// zex doesn't use it, sticky bit or not. It builds in `ZEX_HOME/cache`
/// instead. It reads, runs and removes nothing in `target/`, and leaves
/// the modes alone. It also drops its copy of the stamp. So after
/// `chmod go-w`, whatever others may have put there in the meantime isn't
/// trusted: it is removed and everything is built again. Such modes are
/// easy to get by accident, for example by running `mkdir target` under
/// umask 002, so this is not an error.
#[test]
fn a_target_others_can_write_is_not_used() {
    let d = dir("r5_group_target");
    let p = project(&d, "p");
    let (calls, log) = (d.join("calls.sh"), d.join("calls"));
    script(
        &calls,
        &format!(
            "case \"$*\" in *--version*) ;; *) echo \"$*\" >> '{}';; esac\nexec {} \"$@\"",
            log.display(),
            cc()
        ),
    );
    let count = || {
        let n = fs::read_to_string(&log).unwrap_or_default().lines().count();
        let _ = fs::remove_file(&log);
        n
    };
    let run = || {
        let o = ok(zex(&p, &["run", "a.zex"]).env("CC", &calls));
        assert!(text(&o.stdout).starts_with("3 "));
        (count(), text(&o.stderr))
    };
    run();
    assert_eq!(run().0, 0);
    let t = p.join("target");
    let gen = fs::read_dir(t.join("debug/gen.c"))
        .unwrap()
        .flatten()
        .find(|e| e.file_type().unwrap().is_dir())
        .unwrap()
        .path();
    // The stamp copy for `target/`; the cache in `ZEX_HOME` has one as well.
    let real = t.canonicalize().unwrap();
    let copy = d
        .join("home/targets")
        .join(zex_pkg::sha256::hex(real.as_os_str().as_encoded_bytes()));
    let copies = || usize::from(copy.exists());
    let planted = t.join("debug/gen.o").join(format!("{}.o", "f".repeat(32)));
    let cache = d.join("home/cache");
    for (n, (at, m, back)) in [
        (t.clone(), 0o1777, 0o755),
        (t.join("debug"), 0o775, 0o755),
        (t.join("debug/gen.c"), 0o770, 0o700),
        (gen.clone(), 0o702, 0o700),
        (t.join("debug/gen.o"), 0o720, 0o700),
    ]
    .into_iter()
    .enumerate()
    {
        assert_eq!(copies(), 1);
        mode(&at, m);
        // Meanwhile another group member plants an object there.
        if at.ends_with("gen.o") {
            fs::copy(t.join("debug/a"), &planted).unwrap();
        }
        let before = contents(&t);
        let (compiled, err) = run();
        // The project's cache is built once, and announced once.
        assert_eq!(compiled > 0, n == 0, "{err}");
        assert_eq!(err.contains("note: zex builds in"), n == 0, "{err}");
        if n == 0 {
            let shown = format!("anybody can write to `{}`", at.display());
            assert!(err.contains(&shown), "{err}");
        }
        assert_eq!(run().0, 0, "the cache is used again");
        assert_eq!(mode_of(&at), m & 0o777, "zex never changes modes");
        assert_eq!(copies(), 0, "the copy of the stamp goes");
        // If only the group can write, the program is copied there and nothing else.
        let exe = t.join("debug/a");
        let but_exe = |mut v: Vec<(PathBuf, String)>| {
            v.retain(|(f, _)| m & 0o002 != 0 || f != &exe);
            v
        };
        let now = but_exe(contents(&t));
        assert_eq!(now, but_exe(before), "{}", at.display());
        assert_eq!(fs::read_dir(&cache).unwrap().count(), 2, "one, and its tag");
        if at == t.join("debug") {
            let o = ok(&mut zex(&p, &["clean"]));
            let out = text(&o.stdout);
            assert!(out.contains("zex removes nothing in target"), "{out}");
            assert!(out.contains("removed "), "{out}");
            assert_eq!(fs::read_dir(&cache).unwrap().count(), 1, "the tag");
            assert_eq!(but_exe(contents(&t)), now, "nothing in target/");
            run();
        }
        mode(&at, back);
        assert!(run().0 > 0, "{}", at.display());
        assert!(!planted.exists());
        assert_eq!(run().0, 0);
    }
}

/// Without a usable `ZEX_HOME`, `zex doctor` says so on a separate line and still
/// finds the C compiler. It tries the compiler in a new private directory under
/// `TMPDIR`, which is removed afterwards.
#[test]
fn doctor_says_what_is_wrong_with_zex_home() {
    let d = dir("r6_doctor");
    let p = d.join("p");
    fs::create_dir_all(&p).unwrap();
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o775);
    let check = |c: &mut Command, why: &str| {
        let o = c.env("TMPDIR", &tmp).output().unwrap();
        let out = text(&o.stdout);
        assert_eq!(o.status.code(), Some(0), "{out}");
        let first = out.lines().next().unwrap_or_default();
        assert!(
            first.contains("C compiler") && first.contains(" ok "),
            "{out}"
        );
        let line = out
            .lines()
            .find(|l| l.starts_with("ZEX_HOME"))
            .unwrap_or_default();
        assert!(line.contains("not used") && line.contains(why), "{out}");
        assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0, "nothing stays");
    };
    check(&mut zex(&p, &["doctor"]), "its group can write it");
    let mut c = zex(&p, &["doctor"]);
    c.env_remove("ZEX_HOME").env_remove("HOME");
    check(&mut c, "`HOME` is not set");
    mode(&home, 0o700);
    let o = ok(&mut zex(&p, &["doctor"]));
    let out = text(&o.stdout);
    let line = out
        .lines()
        .find(|l| l.starts_with("ZEX_HOME"))
        .unwrap_or_default();
    assert!(line.contains(" ok "), "{out}");
}

/// On Linux, `--target` for the host itself gives a static program,
/// even if `ZEX_HOME` can't be used. If the machine has no static C
/// library, a warning says so.
#[test]
#[cfg(target_os = "linux")]
fn linux_programs_are_static_without_zex_home() {
    let target = match cfg!(target_arch = "x86_64") {
        true => "linux-x64",
        false => "linux-arm64",
    };
    let d = dir("r6_static");
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o775);
    let p = project(&d, "p");
    // Without `--target` the program is dynamic, which proves the check below can fail.
    ok(&mut zex(&p, &["build", "a.zex"]));
    assert_eq!(loaded(&p.join("target/debug/a")), (true, true));
    let o = ok(&mut zex(&p, &["build", "--target", target, "a.zex"]));
    let exe = p.join("target").join(target).join("debug/a");
    assert!(
        loaded(&exe) == (false, false)
            || text(&o.stderr).contains("does not build a static program"),
        "{:?}\n{}",
        loaded(&exe),
        text(&o.stderr)
    );
}

/// Whether the ELF file `exe` asks for a loader (a `PT_INTERP` program header), and whether
/// it needs a shared library (a `DT_NEEDED` entry). Searching the file for the loader's name
/// wouldn't do: the C library may contain that string in a static program too.
#[cfg(target_os = "linux")]
fn loaded(exe: &Path) -> (bool, bool) {
    let b = fs::read(exe).unwrap();
    // 64-bit, little-endian.
    assert_eq!(&b[..6], b"\x7fELF\x02\x01", "{}", exe.display());
    let number = |at: usize, n: usize| {
        let bytes = b[at..at + n].iter().rev();
        bytes.fold(0usize, |x, b| x << 8 | usize::from(*b))
    };
    let (first, size, count) = (number(32, 8), number(54, 2), number(56, 2));
    let (mut loader, mut library) = (false, false);
    for h in (0..count).map(|i| first + i * size) {
        match number(h, 4) {
            3 => loader = true,
            2 => {
                let (at, len) = (number(h + 8, 8), number(h + 32, 8));
                library |= (at..at + len)
                    .step_by(16)
                    .map(|e| number(e, 8))
                    .take_while(|tag| *tag != 0)
                    .any(|tag| tag == 1);
            }
            _ => {}
        }
    }
    (loader, library)
}

/// Without `HOME` and `ZEX_HOME`, nothing is kept between builds. A warning
/// says so and what it costs.
#[test]
fn a_build_without_home_says_so() {
    let d = dir("r7_no_home");
    let p = project(&d, "p");
    let (cc, log) = counted(&d);
    for (home, why) in [
        (None, "neither `HOME` nor `ZEX_HOME` is set"),
        (Some("rel/home"), "`ZEX_HOME` (rel/home) is not a full path"),
    ] {
        for _ in 0..2 {
            let mut c = zex(&p, &["run", "a.zex"]);
            c.env_remove("HOME").env("CC", &cc);
            match home {
                Some(h) => c.env("ZEX_HOME", h),
                None => c.env_remove("ZEX_HOME"),
            };
            let o = ok(&mut c);
            assert!(text(&o.stdout).starts_with("3 "));
            let err = text(&o.stderr);
            assert_eq!(
                err.matches("warning: zex keeps nothing").count(),
                1,
                "{err}"
            );
            assert!(err.contains(why), "{err}");
            assert!(
                err.contains("every build compiles everything again"),
                "{err}"
            );
            assert!(library_compiled(&log) > 3);
        }
    }
}

/// A `target/` (here `ZEX_TARGET_DIR`, outside the project) whose parent
/// others can write, without the sticky bit, isn't used: they could swap it
/// for their own directory during the build. zex builds in `ZEX_HOME/cache`
/// and removes nothing there. The program is copied to it only if the
/// parent belongs to the user and just the group can write it, never if
/// anybody can. With the sticky bit, as on `/tmp`, nobody else can rename
/// the directory, so it is used.
#[test]
fn a_target_in_a_directory_others_can_write_is_not_used() {
    let d = dir("f2_above_target");
    let p = project(&d, "p");
    let shared = d.join("shared");
    fs::create_dir_all(&shared).unwrap();
    let t = shared.join("t");
    for m in [0o777, 0o757, 0o775] {
        mode(&shared, m);
        let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", &t));
        assert!(text(&o.stdout).starts_with("3 "), "{m:o}");
        let o = ok(zex(&p, &["build", "a.zex"]).env("ZEX_TARGET_DIR", &t));
        let shown = text(&o.stdout);
        let copied = m & 0o002 == 0;
        assert_eq!(
            shown.starts_with(&t.display().to_string()),
            copied,
            "{shown}"
        );
        assert_eq!(t.exists(), copied, "{m:o}: nothing is made there");
        let o = ok(zex(&p, &["clean"]).env("ZEX_TARGET_DIR", &t));
        let out = text(&o.stdout);
        let named = format!("`{}`", shared.display());
        assert!(
            out.contains("zex removes nothing in") && out.contains(&named),
            "{out}"
        );
        assert_eq!(t.exists(), copied);
        if copied {
            assert!(t.join("debug/a").exists());
            fs::remove_dir_all(&t).unwrap();
        }
    }
    for m in [0o1777, 0o755] {
        mode(&shared, m);
        let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", &t));
        assert!(text(&o.stdout).starts_with("3 "), "{m:o}");
        assert!(t.join("CACHEDIR.TAG").exists(), "{m:o}");
    }
    mode(&shared, 0o755);
}

/// zex checks the directories above `target/` again after creating any that
/// were missing. The path here goes through a directory that doesn't exist yet
/// and back out (`new/../shared/t`). Before `new` exists there is no way to
/// see that the path really ends up in `shared`, which others can write;
/// afterwards there is. The second check also closes a race in which another
/// user creates a directory between the check and `mkdir`, but testing that
/// would take a second account. `target/` itself is created only after the
/// second check, and `CACHEDIR.TAG` last of all. As with any unsafe `target/`,
/// zex then builds in `ZEX_HOME/cache`.
#[test]
fn a_level_above_that_was_missing_is_looked_at_once_made() {
    let d = dir("r4_above_after_claim");
    let p = project(&d, "p");
    let shared = d.join("shared");
    fs::create_dir_all(&shared).unwrap();
    mode(&shared, 0o777);
    let t = d.join("new/../shared/t");
    let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", &t));
    assert!(text(&o.stdout).starts_with("3 "));
    let err = text(&o.stderr);
    let named = format!("anybody can write to `{}`", shared.display());
    assert!(
        err.contains("note: zex builds in") && err.contains(&named),
        "{err}"
    );
    // Neither `t` nor its `CACHEDIR.TAG` may be created before the check. Another
    // user of `shared` could swap `t` for a link between the `mkdir` and the
    // write, and so place a `CACHEDIR.TAG` in some other directory, which backup
    // tools would then skip.
    let made: Vec<_> = fs::read_dir(&shared)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert!(made.is_empty(), "made in `shared`: {made:?}");
    mode(&shared, 0o755);
    let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", &t));
    assert!(text(&o.stdout).starts_with("3 "));
}

/// A `ZEX_HOME` with mode 0700, but inside a directory that anybody can write,
/// isn't used: somebody could put another directory in its place. With the
/// sticky bit, as on `/tmp`, it is used.
#[test]
fn a_home_inside_a_directory_others_can_write_is_not_used() {
    let d = dir("home_above");
    let open = d.join("open");
    let home = open.join("zexhome");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o700);
    let (cc, log) = counted(&d);
    let mut n = 0;
    let mut build = |m: u32| {
        mode(&open, m);
        n += 1;
        let p = project(&d, &format!("p{n}"));
        let o = ok(zex(&p, &["run", "a.zex"])
            .env("CC", &cc)
            .env("ZEX_HOME", &home));
        assert!(text(&o.stdout).starts_with("3 "), "{}", text(&o.stdout));
        (library_compiled(&log), text(&o.stderr))
    };
    let (all, said) = build(0o755);
    assert!(all > 3 && !said.contains("warning"), "{all} {said}");
    assert_eq!(build(0o755), (0, String::new()));
    for m in [0o777, 0o775] {
        let (compiled, said) = build(m);
        assert_eq!(compiled, all, "{m:o}: {said}");
        assert_eq!(said.matches("warning").count(), 1, "{said}");
        assert!(said.contains(&open.display().to_string()), "{said}");
        // The advice has to be about the directory above `ZEX_HOME`.
        assert!(
            said.contains("above it") && said.contains("chmod +t"),
            "{said}"
        );
    }
    assert_eq!(build(0o1777), (0, String::new()));
    mode(&open, 0o755);
}

/// Two different `ZEX_HOME`s, say from a shell and an editor, share one
/// `target/`. A running build holds a shared lock on `target/.zex-stamp.lock`. A
/// zex that doesn't find its own stamp there waits for that build to finish
/// before it removes anything, and both builds come out right.
#[test]
fn a_build_waits_for_the_others_before_it_removes() {
    let d = dir("x12_wait");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["build", "a.zex"]));
    // A slow C compiler that signals when it has started.
    let (slow, begun) = (d.join("slow.sh"), d.join("begun"));
    script(
        &slow,
        &format!(
            "case \"$*\" in *' -c '*) : > '{}'; sleep 3;; esac\nexec {} \"$@\"",
            begun.display(),
            cc()
        ),
    );
    write(p.join("a.zex"), &format!("{PROGRAM}// changed\n"));
    let mut a = zex(&p, &["build", "a.zex"]);
    a.env("CC", &slow).stderr(std::process::Stdio::piped());
    let mut a = Helper::new(a.spawn().unwrap(), None);
    let start = std::time::Instant::now();
    while !begun.exists() {
        assert!(start.elapsed().as_secs() < 120, "it did not compile");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let lock = fs::File::options()
        .write(true)
        .open(p.join("target/.zex-stamp.lock"))
        .unwrap();
    assert!(
        matches!(lock.try_lock(), Err(fs::TryLockError::WouldBlock)),
        "a zex that builds does not hold the lock"
    );
    drop(lock);
    let mut b = zex(&p, &["build", "a.zex"]);
    b.env("ZEX_HOME", d.join("home2"))
        .stderr(std::process::Stdio::piped());
    let mut b = Helper::new(b.spawn().unwrap(), None);
    let (a, b) = (
        a.take().wait_with_output().unwrap(),
        b.take().wait_with_output().unwrap(),
    );
    assert!(a.status.success(), "{}", text(&a.stderr));
    assert!(b.status.success(), "{}", text(&b.stderr));
}

/// Changes the stamp in `p`'s `target/` so that zex no longer recognizes it.
fn old_stamp(p: &Path) {
    let s = p.join("target/.zex-stamp");
    let mut b = fs::read(&s).unwrap();
    b[0] ^= 1;
    fs::write(&s, b).unwrap();
}

/// Waits until `there` is true, for at most two minutes.
#[track_caller]
fn until(what: &str, there: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !there() {
        assert!(start.elapsed().as_secs() < 120, "not after 120 s: {what}");
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// One zex waits to clean `target/` while others build there, holding the shared
/// lock one after another without a gap. It must notice that the stamp has become
/// valid again and build alongside them. If it only kept asking for the exclusive
/// lock, it would time out after a minute.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn a_zex_that_waits_sees_that_target_is_good_again() {
    let d = dir("lock_good_again");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["build", "a.zex"]));
    let good = fs::read(p.join("target/.zex-stamp")).unwrap();
    // Stands in for another zex that builds for as long as this test runs.
    let lock = fs::File::options()
        .write(true)
        .open(p.join("target/.zex-stamp.lock"))
        .unwrap();
    lock.lock_shared().unwrap();
    old_stamp(&p);
    let (said, hook) = (d.join("said"), d.join("hook"));
    fs::create_dir(&hook).unwrap();
    let mut a = zex(&p, &["build", "a.zex"]);
    a.env("ZEX_DEBUG_CLEAN", &hook)
        .env("ZEX_DEBUG_LOCK_WAIT", "20000")
        .stderr(fs::File::create(&said).unwrap());
    let mut a = Helper::new(a.spawn().unwrap(), None);
    until("zex says that it waits", || {
        fs::read_to_string(&said).unwrap().contains("zex waits")
    });
    // The last thing a cleaning zex does is write the new stamp.
    fs::write(p.join("target/.zex-stamp"), &good).unwrap();
    let status = a.take().wait().unwrap();
    let said = fs::read_to_string(&said).unwrap();
    assert!(status.success(), "{said}");
    assert!(!hook.join("cleans").exists(), "it cleaned a good target/");
    drop(lock);
}

/// Eight zex processes start at once on a `target/` with an old stamp, and the
/// first compilation takes longer than a zex is willing to wait. Exactly one of
/// them cleans, the others don't wait for the slow build, and all succeed.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn eight_zex_on_an_old_target_clean_it_once() {
    eight_zex("lock_eight", false);
}

/// The same on a file system with exclusive locks only, such as NFSv4 when the
/// file isn't open for reading. Failing to get a shared lock must not lead zex to
/// clean without holding any lock.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn eight_zex_clean_once_without_shared_locks() {
    eight_zex("lock_eight_alone", true);
}

fn eight_zex(name: &str, no_shared: bool) {
    let d = dir(name);
    let p = project(&d, "p");
    for i in 0..8 {
        write(p.join(format!("p{i}.zex")), PROGRAM);
    }
    ok(&mut zex(&p, &["build", "p0.zex"]));
    old_stamp(&p);
    let (slow, first, hook) = (d.join("slow.sh"), d.join("first"), d.join("hook"));
    fs::create_dir(&hook).unwrap();
    // Only the very first C compiler run is slow: 15 s, where
    // a zex waits for 10 s.
    script(
        &slow,
        &format!(
            "case \"$*\" in *' -c '*) mkdir '{}' 2>/dev/null && sleep 15;; esac\nexec {} \"$@\"",
            first.display(),
            cc()
        ),
    );
    let all: Vec<_> = (0..8)
        .map(|i| {
            let mut c = zex(&p, &["run", &format!("p{i}.zex")]);
            c.env("CC", &slow)
                .env("ZEX_DEBUG_CLEAN", &hook)
                .env("ZEX_DEBUG_LOCK_WAIT", "10000");
            if no_shared {
                c.env("ZEX_DEBUG_NO_SHARED", "1");
            }
            std::thread::spawn(move || c.output().unwrap())
        })
        .collect();
    let mut bad = Vec::new();
    for (i, h) in all.into_iter().enumerate() {
        let o = h.join().unwrap();
        if !o.status.success() || !text(&o.stdout).starts_with("3 ") {
            bad.push(format!("p{i}: {:?} {}", o.status, text(&o.stderr)));
        }
    }
    assert!(first.exists(), "no build was slow");
    assert!(bad.is_empty(), "{} of 8:\n{}", bad.len(), bad.join("\n"));
    let cleans = fs::read_to_string(hook.join("cleans")).unwrap();
    assert_eq!(cleans, "clean\n", "cleaned more than once");
}

/// Another zex cleans just after this one saw the old stamp, but before this one
/// has the exclusive lock. Once it holds the lock it must check the stamp again,
/// and not remove what the other has already started to build.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn a_target_that_another_zex_just_cleaned_is_not_cleaned_again() {
    let d = dir("lock_just_cleaned");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["build", "a.zex"]));
    let good = fs::read(p.join("target/.zex-stamp")).unwrap();
    old_stamp(&p);
    let hook = d.join("hook");
    write(hook.join("unlocked"), "");
    let mut a = zex(&p, &["build", "a.zex"]);
    a.env("ZEX_DEBUG_CLEAN", &hook)
        .stderr(std::process::Stdio::piped());
    let mut a = Helper::new(a.spawn().unwrap(), None);
    until("a zex saw the old stamp", || {
        hook.join("unlocked.here").exists()
    });
    fs::write(p.join("target/.zex-stamp"), &good).unwrap();
    fs::remove_file(hook.join("unlocked")).unwrap();
    let o = a.take().wait_with_output().unwrap();
    assert!(o.status.success(), "{}", text(&o.stderr));
    assert!(!hook.join("cleans").exists(), "it cleaned a good target/");
}

/// If a zex is killed halfway through removing an old `target/`, the old
/// stamp is still there. The next zex therefore cleans from the start, and
/// one that was waiting takes over.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn a_clean_that_was_killed_is_done_again() {
    let d = dir("lock_killed");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["run", "a.zex"]));
    old_stamp(&p);
    let old = fs::read(p.join("target/.zex-stamp")).unwrap();
    let hook = d.join("hook");
    write(hook.join("half"), "");
    let start = || {
        let mut c = zex(&p, &["run", "a.zex"]);
        c.env("ZEX_DEBUG_CLEAN", &hook)
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        c
    };
    let mut a = Helper::new(start().spawn().unwrap(), None);
    until("a zex has removed a part", || {
        hook.join("half.here").exists()
    });
    let said = d.join("said");
    let mut b = start();
    b.stderr(fs::File::create(&said).unwrap());
    let mut b = Helper::new(b.spawn().unwrap(), None);
    until("the second zex waits", || {
        fs::read_to_string(&said).unwrap().contains("zex waits")
    });
    let mut a = a.take();
    a.kill().unwrap();
    a.wait().unwrap();
    assert_eq!(fs::read(p.join("target/.zex-stamp")).unwrap(), old);
    fs::remove_file(hook.join("half")).unwrap();
    let o = b.take().wait_with_output().unwrap();
    let said = fs::read_to_string(&said).unwrap();
    assert!(
        o.status.success() && text(&o.stdout).starts_with("3 "),
        "{said}"
    );
    let cleans = || fs::read_to_string(hook.join("cleans")).unwrap();
    assert_eq!(cleans(), "clean\nclean\n", "not cleaned from the start");
    assert_ne!(fs::read(p.join("target/.zex-stamp")).unwrap(), old);
    ok(&mut start());
    assert_eq!(cleans(), "clean\nclean\n", "a good target/ was cleaned");
}

/// A zex that has to wait for the lock on `target/` says so right away, with the
/// possible causes, and continues once the lock is free.
#[test]
fn a_zex_that_waits_for_the_lock_says_why() {
    use std::io::BufRead;
    let d = dir("n5_wait");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["build", "a.zex"]));
    // Hold the shared lock, as a zex started from within `zex test` would.
    let lock = fs::File::options()
        .write(true)
        .open(p.join("target/.zex-stamp.lock"))
        .unwrap();
    lock.lock_shared().unwrap();
    let mut b = zex(&p, &["build", "a.zex"]);
    b.env("ZEX_HOME", d.join("home2"))
        .stderr(std::process::Stdio::piped());
    let mut b = Helper::new(b.spawn().unwrap(), None);
    let err = std::io::BufReader::new(b.child.as_mut().unwrap().stderr.take().unwrap());
    let (tx, rx) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        for line in err.lines().map_while(Result::ok) {
            let _ = tx.send(line);
        }
    });
    let first = rx
        .recv_timeout(std::time::Duration::from_secs(50))
        .expect("a zex that waits says nothing");
    assert!(
        first.starts_with("zex waits: another zex holds `")
            && first.contains(".zex-stamp.lock`")
            && first.contains("with another `ZEX_HOME`"),
        "{first}"
    );
    drop(lock);
    assert!(b.take().wait().unwrap().success());
    reader.join().unwrap();
    let rest: Vec<String> = rx.try_iter().collect();
    assert!(!rest.iter().any(|l| l.contains("zex waits")), "{rest:?}");
}

/// `zex clean` and `zex run` at the same time on one `target/`, 30 times.
/// `zex clean` holds the exclusive lock while it removes files and deletes the
/// lock file last. A zex that had to wait, or whose lock file was deleted in the
/// meantime, checks everything again. So the run always prints the right output,
/// clean never fails, and any `target/` left behind has its stamp.
#[test]
fn clean_and_run_at_once_do_not_get_in_the_way() {
    let d = dir("f5_clean_and_run");
    let p = project(&d, "p");
    let t = p.join("target");
    for round in 0..30 {
        ok(&mut zex(&p, &["run", "a.zex"]));
        let mut clean = zex(&p, &["clean"]);
        let clean = std::thread::spawn(move || clean.output());
        let run = zex(&p, &["run", "a.zex"]).output().unwrap();
        let clean = clean.join().unwrap().unwrap();
        assert!(
            run.status.success() && text(&run.stdout).starts_with("3 "),
            "round {round}: run: {}",
            text(&run.stderr)
        );
        assert!(
            clean.status.success(),
            "round {round}: clean: {}",
            text(&clean.stderr)
        );
        assert!(
            !t.exists() || t.join(".zex-stamp").exists(),
            "round {round}: a target without its stamp"
        );
    }
}

/// Two `zex clean` and two `zex run` at the same time on one `target/`,
/// 30 times. No clean may fail (if `target/` is already gone there is
/// nothing to do), no run may fail to build, and any `target/` left
/// behind has its stamp. If a clean removes a program just as it starts,
/// macOS kills it with `SIGKILL`. That is a known limit, so it is counted
/// here but not treated as a failure.
#[test]
fn two_cleans_and_two_runs_at_once_do_not_get_in_the_way() {
    use std::os::unix::process::ExitStatusExt;
    let d = dir("r4_two_cleans_two_runs");
    let p = project(&d, "p");
    let t = p.join("target");
    let (mut bad, mut killed) = (Vec::new(), 0);
    for round in 0..30 {
        ok(&mut zex(&p, &["run", "a.zex"]));
        let all: Vec<_> = ["clean", "run", "clean", "run"]
            .into_iter()
            .map(|what| {
                let args = if what == "run" {
                    &["run", "a.zex"][..]
                } else {
                    &["clean"]
                };
                let mut c = zex(&p, args);
                (what, std::thread::spawn(move || c.output().unwrap()))
            })
            .collect();
        for (what, h) in all {
            let o = h.join().unwrap();
            let good = o.status.success() && (what == "clean" || text(&o.stdout).starts_with("3 "));
            let gone = o.status.code() == Some(128 + 9) || o.status.signal() == Some(9);
            if what == "run" && !good && gone && o.stdout.is_empty() {
                killed += 1;
            } else if !good {
                bad.push(format!(
                    "round {round}: {what}: {:?} {}",
                    o.status,
                    text(&o.stderr)
                ));
            }
        }
        if t.exists() && !t.join(".zex-stamp").exists() {
            bad.push(format!("round {round}: a target without its stamp"));
        }
    }
    eprintln!("runs killed as a clean removed the program: {killed} of 60");
    assert!(
        bad.is_empty(),
        "{} bad of 30 rounds:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// If the lock file in `target/` is a link, or not a regular file, zex stops with
/// E1126 instead of building without a lock, and leaves the link target alone.
#[test]
fn a_lock_that_is_not_a_file_is_refused() {
    for what in ["link", "fifo", "dir"] {
        let d = dir(&format!("n5_lock_{what}"));
        let p = project(&d, "p");
        ok(&mut zex(&p, &["build", "a.zex"]));
        let lock = p.join("target/.zex-stamp.lock");
        fs::remove_file(&lock).unwrap();
        let victim = d.join("victim.txt");
        write(&victim, "precious\n");
        match what {
            "link" => symlink(&victim, &lock).unwrap(),
            "fifo" => assert!(Command::new("/usr/bin/mkfifo")
                .arg(&lock)
                .status()
                .unwrap()
                .success()),
            _ => fs::create_dir(&lock).unwrap(),
        }
        for args in [&["build", "a.zex"][..], &["clean"]] {
            let err = refused(&mut zex(&p, args), "E1126");
            assert!(err.contains(".zex-stamp.lock` is"), "{what}: {err}");
        }
        assert_eq!(fs::read_to_string(&victim).unwrap(), "precious\n");
        assert!(p.join("target/debug/a").exists(), "{what}: nothing removed");
    }
}

/// When the stamp doesn't match, and in `zex clean`, zex removes only entries
/// whose names it uses itself, in the directories it uses. Other people's files
/// stay wherever they are. A planted file with one of zex's own names is removed
/// and never
/// used.
#[test]
fn only_what_zex_names_is_removed() {
    let d = dir("c_by_name");
    let p = project(&d, "p");
    ok(&mut zex(&p, &["build", "a.zex"]));
    let t = p.join("target");
    let gen = fs::read_dir(t.join("debug/gen.c"))
        .unwrap()
        .flatten()
        .find(|e| e.file_type().unwrap().is_dir())
        .unwrap()
        .path();
    let mine = [
        t.join("debug/gen.c/notes.txt"),
        gen.join("notes.txt"),
        t.join("debug/gen.o/notes.txt"),
        t.join("debug/pgo/notes.txt"),
        t.join("release/gen.o/notes.txt"),
        t.join("debug/notes.txt"),
        t.join("notes.txt"),
    ];
    for f in &mine {
        write(f, "mine\n");
    }
    // Planted objects and header records under names that zex would use.
    let objects = t.join("debug/gen.o");
    let planted = objects.join(format!("{}.o", "f".repeat(32)));
    write(&planted, "planted\n");
    for e in fs::read_dir(&objects).unwrap().flatten() {
        let n = e.file_name().into_string().unwrap();
        if n.ends_with(".o") || n.ends_with(".h.txt") {
            write(e.path(), "planted\n");
        }
    }
    // With another `ZEX_HOME` the stamp doesn't match.
    let mut c = zex(&p, &["run", "a.zex"]);
    let o = ok(c.env("ZEX_HOME", d.join("home2")));
    assert!(text(&o.stdout).starts_with("3 "), "{}", text(&o.stderr));
    assert!(!planted.exists());
    for e in fs::read_dir(&objects).unwrap().flatten() {
        let n = e.file_name().into_string().unwrap();
        if n != "notes.txt" {
            assert_ne!(fs::read(e.path()).unwrap(), b"planted\n", "{n}");
        }
    }
    for f in &mine {
        assert_eq!(fs::read_to_string(f).unwrap(), "mine\n");
    }
    let mut c = zex(&p, &["clean"]);
    let o = ok(c.env("ZEX_HOME", d.join("home2")));
    assert!(text(&o.stdout).contains("stays"), "{}", text(&o.stdout));
    let left: Vec<_> = contents(&t).into_iter().map(|(f, _)| f).collect();
    let mut want = mine.to_vec();
    want.sort();
    assert_eq!(left, want);
}

/// Files with zex-like names in places where zex doesn't write them survive
/// `zex clean`: a temporary file name directly in `target/`, in a profile or
/// in a target machine's directory, a lock in `gen.c/` that belongs to no
/// program, and a file in a profile named like a `gen.c/` directory that
/// holds no such program. Everything zex did make for a program and its
/// tests, debug and release, is removed.
#[test]
fn names_like_those_of_zex_stay() {
    let d = dir("f6_look_alikes");
    let p = project(&d, "p");
    write(
        p.join("a.zex"),
        &format!("{PROGRAM}test \"one\" {{\n    assert(1 + 1 == 2)\n}}\n"),
    );
    for args in [
        &["run", "a.zex"][..],
        &["build", "--release", "a.zex"],
        &["test", "a.zex"],
    ] {
        ok(&mut zex(&p, args));
    }
    let t = p.join("target");
    let o = ok(&mut zex(&p, &["clean"]));
    assert!(!t.exists(), "{}", text(&o.stderr));
    ok(&mut zex(&p, &["run", "a.zex"]));
    let hex = "0123456789abcdef01234567";
    let mine = [
        t.join(format!(".backup.{hex}.tmp")),
        t.join(format!("debug/.notes.{hex}.tmp")),
        t.join("debug/gen.c/notes.lock"),
        t.join(format!("macos-x64/.x.{hex}.tmp")),
        t.join("release/README"),
    ];
    for f in &mine {
        write(f, "mine\n");
    }
    fs::create_dir_all(t.join("release/gen.c/README.0123456789abcdef")).unwrap();
    ok(&mut zex(&p, &["clean"]));
    for f in &mine {
        assert_eq!(fs::read_to_string(f).unwrap(), "mine\n", "{}", f.display());
    }
    assert!(!t.join("debug/a").exists() && !t.join(".zex-stamp").exists());
}

/// If one of zex's names is on something zex can't have made (a directory where a
/// file belongs, or a fifo), or on a file that can't be removed, that is an error
/// (E1127). It is neither removed nor used.
#[test]
fn a_name_of_zex_that_cannot_be_removed_is_an_error() {
    for what in ["dir", "fifo", "stays"] {
        let d = dir(&format!("c_named_{what}"));
        let p = project(&d, "p");
        ok(&mut zex(&p, &["build", "a.zex"]));
        let objects = p.join("target/debug/gen.o");
        let at = objects.join(format!("{}.o", "e".repeat(32)));
        match what {
            "dir" => write(at.join("inside.txt"), "mine\n"),
            "fifo" => assert!(Command::new("/usr/bin/mkfifo")
                .arg(&at)
                .status()
                .unwrap()
                .success()),
            _ => {
                write(&at, "planted\n");
                mode(&objects, 0o500);
            }
        }
        for args in [&["run", "a.zex"][..], &["clean"]] {
            let mut c = zex(&p, args);
            let err = refused(c.env("ZEX_HOME", d.join("home2")), "E1127");
            let said = match what {
                "stays" => "is still there after zex removed it".to_string(),
                _ => format!("{}`", at.strip_prefix(&p).unwrap().display()),
            };
            assert!(err.contains(&said), "{what}: {err}");
            assert!(fs::symlink_metadata(&at).is_ok(), "{what}");
        }
        if what == "dir" {
            assert_eq!(fs::read_to_string(at.join("inside.txt")).unwrap(), "mine\n");
        }
        mode(&objects, 0o700);
    }
}

/// Before removing anything, zex checks every directory it removes from, for all
/// target machines and profiles and not just those of the current build. If others
/// can write one of them, nothing is removed, either by a build (which then goes
/// to `ZEX_HOME/cache`) or by
/// `zex clean`.
#[test]
fn every_level_zex_removes_under_is_looked_at() {
    for level in ["release", "linux-x64", "linux-x64/debug"] {
        let d = dir(&format!("n8_{}", level.replace('/', "_")));
        let p = project(&d, "p");
        ok(&mut zex(&p, &["build", "a.zex"]));
        let t = p.join("target");
        let at = t.join(level);
        let theirs = t
            .join("linux-x64/debug/gen.o")
            .join(format!("{}.o", "f".repeat(32)));
        write(&theirs, "planted\n");
        write(t.join("release/gen.o/notes.txt"), "mine\n");
        mode(&at, 0o775);
        // The program is the exception: only the group can write here, so it is copied.
        let exe = t.join("debug/a");
        let contents = |t: &Path| {
            let mut v = contents(t);
            v.retain(|(f, _)| f != &exe);
            v
        };
        let before = contents(&t);
        let mut c = zex(&p, &["run", "a.zex"]);
        let o = ok(c.env("ZEX_HOME", d.join("home2")));
        let err = text(&o.stderr);
        let shown = format!("target/{level}` can write to it");
        assert!(err.contains(&shown), "{err}");
        assert_eq!(contents(&t), before, "{level}");
        let o = ok(&mut zex(&p, &["clean"]));
        let out = text(&o.stdout);
        let shown = format!("target/{level}`:");
        assert!(out.contains("zex removes nothing in target"), "{out}");
        assert!(out.contains(&shown), "{out}");
        assert_eq!(contents(&t), before, "{level}");
        mode(&at, 0o755);
        let mut c = zex(&p, &["run", "a.zex"]);
        ok(c.env("ZEX_HOME", d.join("home2")));
        assert!(!theirs.exists());
    }
}

/// A header isn't read again while its device, inode, size and times are
/// unchanged. If a header is rewritten with the same size and its old
/// modification time is put back, zex still notices, because the inode change
/// time has moved. This is checked both when nothing needs compiling (the
/// project's build cache) and when individual objects are looked up.
#[test]
fn a_header_written_again_with_its_old_time_is_seen() {
    let d = dir("n6_same_time");
    let inc = d.join("inc");
    let h = inc.join("math.h");
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(600);
    let header = |n: i32| {
        write(
            &h,
            &format!("#include_next <math.h>\n#undef sqrt\n#define sqrt(x) (sqrt(x) + {n}.0)\n"),
        );
        let f = fs::File::options().write(true).open(&h).unwrap();
        f.set_modified(old).unwrap();
    };
    let p = d.join("p");
    write(
        p.join("sq.zex"),
        "fc main() {\n    fix x: f64 = 16.0\n    print(x.sqrt().to_int())\n}\n",
    );
    let with_inc = d.join("cc.sh");
    script(
        &with_inc,
        &format!("exec {} -I'{}' \"$@\"", cc(), inc.display()),
    );
    let run = || {
        let mut c = zex(&p, &["run", "sq.zex"]);
        text(&ok(c.env("CC", &with_inc)).stdout)
    };
    // zex trusts a file's times only once the file is at least 2 s old.
    let settle = || std::thread::sleep(std::time::Duration::from_millis(2500));
    header(1);
    settle();
    assert_eq!(run(), "5\n");
    assert_eq!(run(), "5\n");
    let size = fs::metadata(&h).unwrap().len();
    header(2);
    assert_eq!(fs::metadata(&h).unwrap().len(), size);
    settle();
    assert_eq!(run(), "6\n");
    // The same for the objects, without the project's build cache.
    for f in fs::read_dir(p.join("target/debug/gen.c"))
        .unwrap()
        .flatten()
    {
        let _ = fs::remove_file(f.path().join("front.txt"));
    }
    header(3);
    settle();
    assert_eq!(run(), "7\n");
}

/// The per-project directories in `ZEX_HOME/cache`.
fn caches(home: &Path) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = fs::read_dir(home.join("cache"))
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    all.retain(|p| p.is_dir());
    all.sort();
    all
}

/// When `target/` isn't safe, zex builds in `ZEX_HOME/cache/<key>` and says so
/// once per project. The cache records the path of the `target/` it stands in
/// for, and `ZEX_HOME/cache` is tagged so that backup tools skip it.
/// `zex build` prints the program's path there. `zex clean` removes that cache
/// and no other project's. The cache of a project that has moved away is
/// removed when a new one is created.
#[test]
fn a_moved_cache_is_said_once_kept_with_its_project_and_cleaned() {
    let d = dir("r7_cache");
    let home = d.join("home");
    let open = |n: &str| {
        let p = project(&d, n);
        fs::create_dir_all(p.join("target")).unwrap();
        mode(&p.join("target"), 0o777);
        p
    };
    let p = open("p");
    let mut notes = 0;
    for _ in 0..2 {
        let o = ok(&mut zex(&p, &["run", "a.zex"]));
        assert!(text(&o.stdout).starts_with("3 "));
        notes += text(&o.stderr).matches("note: zex builds in").count();
    }
    assert_eq!(notes, 1, "said once for the project");
    let tag = fs::read_to_string(home.join("cache/CACHEDIR.TAG")).unwrap();
    assert!(tag.starts_with("Signature: 8a477f597d28d172789f06886806bc55"));
    let [mine] = &caches(&home)[..] else {
        panic!("{:?}", caches(&home));
    };
    assert_eq!(mode_of(mine), 0o700);
    let record = fs::read(mine.join(".zex-project")).unwrap();
    let t = p.join("target").canonicalize().unwrap();
    assert!(record.starts_with(format!("{}\n", t.display()).as_bytes()));
    let o = ok(&mut zex(&p, &["build", "a.zex"]));
    let shown = text(&o.stdout);
    assert_eq!(shown.trim(), mine.join("debug/a").display().to_string());
    assert_eq!(fs::read_dir(&t).unwrap().count(), 0, "nothing in target/");
    // A second project, and one that is moved away.
    let q = open("q");
    ok(&mut zex(&q, &["run", "a.zex"]));
    assert_eq!(caches(&home).len(), 2);
    let o = ok(&mut zex(&p, &["clean"]));
    let out = text(&o.stdout);
    assert!(out.contains("zex removes nothing in target"), "{out}");
    assert!(
        out.contains(&format!("removed {}", mine.display())),
        "{out}"
    );
    let [theirs] = &caches(&home)[..] else {
        panic!("{:?}", caches(&home));
    };
    let o = ok(&mut zex(&p, &["clean"]));
    assert!(!text(&o.stdout).contains("removed"), "{}", text(&o.stdout));
    fs::rename(&q, d.join("q2")).unwrap();
    let r = open("r");
    ok(&mut zex(&r, &["run", "a.zex"]));
    let left = caches(&home);
    assert_eq!(left.len(), 1, "{left:?}");
    assert!(!left.contains(theirs), "the cache of a moved project goes");
}

/// If neither `target/` nor `ZEX_HOME` can be used, zex builds in a new temporary
/// directory and removes it once the program is no longer needed. `zex build`
/// leaves the program there if it can't be copied to `target/`. If no temporary
/// directory can be made either, the error is E1125.
#[test]
fn without_zex_home_a_temporary_cache_is_used_and_removed() {
    let d = dir("r7_temp");
    let guard = Kept::default();
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o775);
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    let p = project(&d, "p");
    let t = p.join("target");
    fs::create_dir_all(&t).unwrap();
    mode(&t, 0o777);
    let left = || fs::read_dir(&tmp).unwrap().count();
    for _ in 0..2 {
        let o = ok(zex(&p, &["run", "a.zex"]).env("TMPDIR", &tmp));
        assert!(text(&o.stdout).starts_with("3 "));
        let err = text(&o.stderr);
        assert!(err.contains("new temporary directory"), "{err}");
        assert_eq!(left(), 0, "it goes");
    }
    let o = ok(zex(&p, &["build", "a.zex"]).env("TMPDIR", &tmp));
    let shown = PathBuf::from(text(&o.stdout).trim());
    assert!(shown.starts_with(&tmp) && shown.exists(), "{shown:?}");
    // The directory stays, and the output names it.
    let kept = shown.ancestors().nth(2).unwrap();
    let err = text(&o.stderr);
    let said = format!(
        "note: the program is only in the temporary directory `{}`, and zex does not \
         remove that directory: remove it yourself once the program is not needed",
        kept.display()
    );
    guard.add(kept);
    assert!(err.contains(&said), "{err}");
    fs::remove_dir_all(kept).unwrap();
    // Only the group can write: the program is copied and the directory removed.
    mode(&t, 0o775);
    let o = ok(zex(&p, &["build", "a.zex"]).env("TMPDIR", &tmp));
    assert_eq!(text(&o.stdout).trim(), "target/debug/a");
    assert!(t.join("debug/a").exists());
    assert!(!text(&o.stderr).contains("zex does not remove"));
    assert_eq!(left(), 0);
    let bad = d.join("bad");
    fs::create_dir_all(&bad).unwrap();
    mode(&bad, 0o777);
    let err = refused(zex(&p, &["run", "a.zex"]).env("TMPDIR", &bad), "E1125");
    assert!(err.contains("target"), "{err}");
    mode(&bad, 0o755);
}

/// Upper limit in seconds for the swapping loop, in
/// case nothing stops it.
const SWAP_DEADLINE_S: u64 = 600;

/// A process started by a test and stopped when the test ends, even if an
/// assert fails, since unwinding drops this value. It first creates the file
/// `stop`, which the test's loop watches for, then kills the process through
/// its own handle and waits for it. If the test itself is killed, none of this
/// runs, so a looping script also has to exit by itself when its parent is gone
/// or its deadline has passed.
struct Helper {
    child: Option<std::process::Child>,
    stop: Option<PathBuf>,
}

impl Helper {
    fn new(child: std::process::Child, stop: Option<PathBuf>) -> Helper {
        Helper {
            child: Some(child),
            stop,
        }
    }

    /// Takes the process out to wait for it here, leaving nothing to stop later.
    fn take(&mut self) -> std::process::Child {
        self.child.take().unwrap()
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        if let Some(s) = &self.stop {
            let _ = fs::write(s, "");
        }
        if let Some(c) = &mut self.child {
            if still_running(c) {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Whether a child process is still running.
fn still_running(c: &mut std::process::Child) -> bool {
    matches!(c.try_wait(), Ok(None))
}

/// `zex` under `umask`, set through `/bin/sh` since `pre_exec` would need `unsafe`.
fn umasked(d: &Path, umask: &str, args: &[&str]) -> Command {
    let mut c = zex(d, args);
    let mut sh = Command::new("/bin/sh");
    sh.arg("-c")
        .arg(format!("umask {umask}; exec \"$0\" \"$@\""))
        .arg(ZEX)
        .args(args)
        .current_dir(d);
    for (k, v) in c.get_envs() {
        match v {
            Some(v) => sh.env(k, v),
            None => sh.env_remove(k),
        };
    }
    let _ = &mut c;
    sh
}

/// `target/` is 0777, and another process keeps swapping every file and
/// directory in it while zex builds, runs, cleans and builds again. It swaps
/// them for links to an outside directory that anybody can write, for its own
/// programs and objects, and back. If the project directory is 0777 too, it also
/// swaps `target/` itself. zex must run nothing from there (the planted program
/// would leave a marker file), every run must print the right output, and
/// nothing may be written outside `target/` through a link. Tested under `umask`
/// 002 and 000. The swapping process runs under the same account, since a test
/// can't create a second user.
#[test]
fn nothing_in_a_target_others_can_write_is_read_or_run_while_it_is_swapped() {
    for (n, (umask, project_open)) in [("002", false), ("000", false), ("002", true), ("000", true)]
        .into_iter()
        .enumerate()
    {
        let d = dir(&format!("r7_swap_{n}"));
        let p = project(&d, "p");
        let t = p.join("target");
        fs::create_dir_all(&t).unwrap();
        mode(&t, 0o777);
        if project_open {
            mode(&p, 0o777);
        }
        let out = d.join("outside");
        fs::create_dir_all(&out).unwrap();
        mode(&out, 0o777);
        let (mark, stop) = (d.join("mark"), d.join("stop"));
        let evil = d.join("evil");
        script(
            &evil,
            &format!("echo ran > '{}'\necho pwned", mark.display()),
        );
        let swapper = d.join("swap.sh");
        let whole = if project_open {
            "3) rm -rf \"$T\"; ln -s \"$O\" \"$T\";;"
        } else {
            ""
        };
        script(
            &swapper,
            &format!(
                "T='{t}'; O='{o}'; E='{e}'; i=0\n\
                 P=$PPID; END=$(( $(date +%s) + {deadline} ))\n\
                 while [ ! -e '{stop}' ] && kill -0 \"$P\" 2>/dev/null \
                 && [ \"$(date +%s)\" -lt \"$END\" ]; do\n\
                 i=$((i+1))\n\
                 case $((i % {k})) in\n\
                 0) if [ -L \"$T\" ]; then rm -f \"$T\"; mkdir -m 777 \"$T\"; fi\n\
                    for f in \"$T\"/* \"$T\"/.[!.]*; do rm -rf \"$f\"; done\n\
                    mkdir -m 777 \"$T/debug\" \"$T/debug/gen.o\" \"$T/debug/gen.c\" \"$T/release\"\n\
                    cp \"$E\" \"$T/debug/a\"; cp \"$E\" \"$T/debug/gen.o/ffffffffffffffffffffffffffffffff.o\"\n\
                    echo x > \"$T/.zex-stamp\";;\n\
                 1) for f in a gen.o gen.c; do rm -rf \"$T/debug/$f\"; ln -s \"$O\" \"$T/debug/$f\"; done;;\n\
                 2) for f in debug release .zex-stamp .zex-stamp.lock CACHEDIR.TAG; do\n\
                    rm -rf \"$T/$f\"; ln -s \"$O\" \"$T/$f\"; done;;\n\
                 {whole}\n\
                 esac 2>/dev/null\n\
                 done",
                t = t.display(),
                o = out.display(),
                e = evil.display(),
                stop = stop.display(),
                k = if project_open { 4 } else { 3 },
                deadline = SWAP_DEADLINE_S,
            ),
        );
        let child = Command::new("/bin/sh")
            .arg("-c")
            .arg(format!("umask {umask}; exec \"$0\""))
            .arg(&swapper)
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        // Stopped when the test ends, even by a failing assert.
        let swapping = Helper::new(child, Some(stop.clone()));
        let mut runs = 0;
        for args in [
            &["run", "a.zex"][..],
            &["run", "a.zex"],
            &["build", "a.zex"],
            &["clean"],
            &["run", "a.zex"],
            &["build", "--release", "a.zex"],
            &["build", "a.zex"],
        ] {
            let o = umasked(&p, umask, args).output().unwrap();
            let (so, se) = (text(&o.stdout), text(&o.stderr));
            assert!(o.status.success(), "{umask} {args:?}: {se}");
            if args[0] == "run" {
                assert!(so.starts_with("3 "), "{umask} {args:?}: {so}{se}");
                runs += 1;
            }
            assert!(!so.contains("pwned"), "{so}");
        }
        drop(swapping);
        assert_eq!(runs, 3);
        assert!(!mark.exists(), "{umask}: a program in target/ was run");
        let written: Vec<_> = fs::read_dir(&out)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .collect();
        assert!(
            written.is_empty(),
            "{umask}: written through a link: {written:?}"
        );
        mode(&p, 0o755);
    }
}

/// If a signal ends the program, `zex run` ends with the same status, whether zex
/// replaced itself with the program (cache in `target/`) or waited for it (a
/// temporary cache that is removed afterwards). It must be that signal and never
/// 101, which means a panic. After a signal that dumps core, here `SIGABRT`, the
/// temporary directory is kept because the core file needs the program, and zex
/// says so. After any other signal it is removed.
#[test]
fn a_signal_ends_zex_run_as_it_ends_the_program_in_every_cache() {
    use std::os::unix::process::ExitStatusExt;
    let d = dir("r8_signal");
    let guard = Kept::default();
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    for (name, n) in [("ABRT", 6), ("KILL", 9), ("TERM", 15)] {
        let p = d.join(name);
        write(
            p.join("a.zex"),
            &format!(
                "import std.proc\n\nfc main() ! {{\n    \
                 fix _ = try proc.run(\"sh\", [\"-c\", \"kill -{name} $PPID; sleep 5\"])\n    \
                 print(\"not ended\")\n}}\n"
            ),
        );
        let mut seen = Vec::new();
        for temp in [false, true] {
            mode(&home, if temp { 0o775 } else { 0o700 });
            let t = p.join("target");
            fs::create_dir_all(&t).unwrap();
            mode(&t, if temp { 0o777 } else { 0o755 });
            let o = zex(&p, &["run", "a.zex"])
                .env("TMPDIR", &tmp)
                .output()
                .unwrap();
            let err = text(&o.stderr);
            assert_eq!(err.contains("new temporary directory"), temp, "{err}");
            assert!(
                !text(&o.stdout).contains("not ended"),
                "{name} {temp}: {err}"
            );
            assert_ne!(o.status.code(), Some(101), "{name} {temp}: {err}");
            assert_eq!(
                o.status.signal(),
                Some(n),
                "{name} {temp}: {:?} {err}",
                o.status
            );
            seen.push(o.status.into_raw());
            let left: Vec<PathBuf> = fs::read_dir(&tmp)
                .unwrap()
                .flatten()
                .map(|e| e.path())
                .collect();
            if temp && name == "ABRT" {
                let [kept] = &left[..] else {
                    panic!("{name}: {left:?}");
                };
                guard.add(kept);
                assert!(kept.join("debug/a").is_file(), "{kept:?}");
                let said = format!(
                    "zex does not remove the temporary directory `{}`",
                    kept.display()
                );
                assert!(err.contains(&said), "{err}");
                assert!(!kept.join(".zex-temp").exists(), "not swept later");
                fs::remove_dir_all(kept).unwrap();
            } else {
                assert!(left.is_empty(), "{name} {temp}: it goes: {left:?}");
                assert!(!err.contains("zex does not remove"), "{err}");
            }
        }
        assert_eq!(seen[0], seen[1], "{name}");
    }
    mode(&home, 0o700);
}

/// If zex is killed, its temporary cache is left behind. (The test sends
/// `SIGKILL` to the `zex run` it started while the program is running.) A
/// later zex that makes a temporary cache removes the old one, by the names
/// zex uses. It must leave alone a cache kept by `zex build`, one locked by a
/// live zex, one that others can write, a link with such a name, and a
/// directory without the marker file.
#[test]
fn a_temporary_cache_that_a_stopped_zex_left_is_removed_later() {
    let d = dir("r8_sweep");
    let guard = Kept::default();
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o775);
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    let p = d.join("p");
    write(
        p.join("a.zex"),
        &format!(
            "import std.proc\n\nfc main() ! {{\n    \
             fix _ = try proc.run(\"sh\", [\"-c\", \"touch '{}'; n=0; \
             while [ ! -e '{}' ] && [ $n -lt 600 ]; do sleep 0.1; n=$((n + 1)); done\"])\n}}\n",
            d.join("started").display(),
            d.join("go").display()
        ),
    );
    let t = p.join("target");
    fs::create_dir_all(&t).unwrap();
    mode(&t, 0o777);
    let names = || {
        let mut v: Vec<String> = fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    };
    let c = zex(&p, &["run", "a.zex"])
        .env("TMPDIR", &tmp)
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let mut c = Helper::new(c, Some(d.join("go")));
    until("the program of `zex run` runs", || {
        d.join("started").exists()
    });
    let mut c = c.take();
    // The program is waiting for `go`, so the kill is what ends zex.
    c.kill().unwrap();
    let ended = c.wait().unwrap();
    write(d.join("go"), "");
    assert!(ended.code().is_none(), "zex ended by itself: {ended}");
    let left = names();
    assert_eq!(left.len(), 1, "{left:?}");
    let orphan = tmp.join(&left[0]);
    assert!(orphan.join(".zex-temp").exists() && orphan.join("debug/a").exists());
    // Kept by `zex build`, locked by a live zex, open to others, a link, no marker.
    let o = ok(zex(&p, &["build", "a.zex"]).env("TMPDIR", &tmp));
    let kept = PathBuf::from(text(&o.stdout).trim());
    let kept = kept.ancestors().nth(2).unwrap().to_path_buf();
    guard.add(&kept);
    let fake = |n: char, m: u32, mark: bool| {
        let f = tmp.join(format!("zex-build-{}", n.to_string().repeat(32)));
        fs::create_dir_all(f.join("debug")).unwrap();
        write(f.join("debug/a"), "mine\n");
        if mark {
            write(f.join(".zex-temp"), "");
        }
        mode(&f, m);
        f
    };
    let held = fake('a', 0o700, true);
    let lock = fs::File::create(held.join(".zex-stamp.lock")).unwrap();
    lock.lock_shared().unwrap();
    let open = fake('b', 0o755, true);
    let unmarked = fake('c', 0o700, false);
    let elsewhere = d.join("elsewhere");
    fs::create_dir_all(elsewhere.join("debug")).unwrap();
    write(elsewhere.join(".zex-temp"), "");
    mode(&elsewhere, 0o700);
    symlink(
        &elsewhere,
        tmp.join(format!("zex-build-{}", "d".repeat(32))),
    )
    .unwrap();
    let before = names();
    // A later run with a temporary cache removes the orphan and nothing else.
    write(p.join("a.zex"), PROGRAM);
    let o = ok(zex(&p, &["run", "a.zex"]).env("TMPDIR", &tmp));
    assert!(text(&o.stdout).starts_with("3 "));
    let mut want = before.clone();
    want.retain(|n| tmp.join(n) != orphan);
    assert_eq!(names(), want, "only the orphan goes");
    assert!(kept.join("debug/a").exists());
    for f in [&held, &open, &unmarked] {
        assert_eq!(fs::read_to_string(f.join("debug/a")).unwrap(), "mine\n");
    }
    // Not even the files with zex's own names in them are touched.
    for f in [&held, &open] {
        assert!(f.join(".zex-temp").exists(), "{}", f.display());
    }
    assert!(elsewhere.join(".zex-temp").exists() && elsewhere.join("debug").exists());
    drop(lock);
    // Once the lock is free, zex's own files in it are removed too. The program
    // stays: with no directory for it in `gen.c/`, zex can't have made it.
    ok(zex(&p, &["run", "a.zex"]).env("TMPDIR", &tmp));
    assert!(!held.join(".zex-temp").exists());
    assert!(!held.join(".zex-stamp.lock").exists());
    assert_eq!(fs::read_to_string(held.join("debug/a")).unwrap(), "mine\n");
    mode(&open, 0o700);
    mode(&home, 0o700);
}

/// If others can write `target/`, `zex build --pgo` is rejected with E1128
/// before anything is built, whether the training command names the program
/// there directly, through a script, through `sh -c`, or with `..` in the
/// path. The planted program never runs. With a safe `target/`, `--pgo`
/// isn't rejected for that reason.
#[test]
fn pgo_is_refused_where_others_can_write_target() {
    let d = dir("r9_pgo");
    let p = project(&d, "p");
    let t = p.join("target");
    fs::create_dir_all(t.join("release")).unwrap();
    let mark = d.join("ran");
    script(&p.join("bench.sh"), "exec target/release/a \"$@\"");
    for cmd in [
        "target/release/a",
        "./bench.sh",
        "/bin/sh -c 'target/release/a 1'",
        "target/release/../release/a",
    ] {
        mode(&t, 0o777);
        mode(&t.join("release"), 0o777);
        script(
            &t.join("release/a"),
            &format!("echo planted >> '{}'", mark.display()),
        );
        let err = refused(
            &mut zex(&p, &["build", "--release", "--pgo", cmd, "a.zex"]),
            "E1128",
        );
        assert!(
            err.contains("ZEX_TARGET_DIR") && err.contains("chmod go-w"),
            "{err}"
        );
        assert!(!mark.exists(), "{cmd}: the planted program ran");
    }
    fs::remove_dir_all(&t).unwrap();
    let o = zex(&p, &["build", "--release", "--pgo", "./bench.sh", "a.zex"])
        .output()
        .unwrap();
    assert!(!text(&o.stderr).contains("E1128"), "{}", text(&o.stderr));
}

/// `umask 002` creates directories owned by the user that only the group can
/// also write. zex prints a single note with one line of help, whether that
/// directory is only above `target/` or above `ZEX_HOME` as well, and running the
/// suggested command as printed makes the note go away. `--pgo` is rejected with
/// the same command. Directories that anybody can write keep the longer message.
#[test]
fn a_directory_open_to_the_group_is_said_shortly_with_what_ends_it() {
    let d = dir("group_can_write");
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    let build = |p: &Path, args: &[&str]| {
        let args = [&["build"], args, &["a.zex"]].concat();
        let o = zex(p, &args).env("TMPDIR", &tmp).output().unwrap();
        (o.status.code(), text(&o.stdout), text(&o.stderr))
    };
    // Runs the command from the message in a shell.
    let follow = |said: &str, dirs: &[&Path]| {
        let cmd = said.split("`chmod g-w ").nth(1).unwrap();
        let cmd = cmd.split('`').next().unwrap();
        let want: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
        assert_eq!(cmd, want.join(" "), "{said}");
        let line = format!("chmod g-w {cmd}");
        ok(Command::new("/bin/sh").args(["-c", &line]));
    };
    let pgo = ["--release", "--pgo", "true"];
    for both in [false, true] {
        let c = d.join(if both { "both" } else { "target_only" });
        let p = project(&c, "p");
        let at = if both { &c } else { &p };
        fs::create_dir_all(p.join("target")).unwrap();
        mode(&p.join("target"), 0o775);
        mode(at, 0o775);
        let dirs = [at.as_path(), &p.join("target")];
        for n in 0..2 {
            let (code, out, err) = build(&p, &[]);
            assert_eq!((code, out.as_str()), (Some(0), "target/debug/a\n"), "{err}");
            if n == 1 && !both {
                assert_eq!(err, "", "said once for the project");
                continue;
            }
            assert_eq!(err.lines().count(), 2, "{err}");
            let first = if both {
                "note: zex keeps nothing between builds: "
            } else {
                "note: zex builds in "
            };
            assert!(err.starts_with(first), "{err}");
            let why = format!(
                ": the group of `{}` can write to it, which is usual with umask 002; ",
                at.display()
            );
            assert!(err.contains(&why), "{err}");
            assert!(err.contains("still puts the program in"), "{err}");
            let help = err.lines().nth(1).unwrap();
            assert!(help.starts_with("  = help: `chmod g-w "), "{err}");
        }
        let (code, _, err) = build(&p, &pgo);
        assert_eq!(code, Some(2), "{err}");
        let refusal = &err[err.find("E1128").unwrap()..];
        follow(refusal, &dirs);
        assert_eq!(build(&p, &[]).2, "", "{both}: it ends");
        assert!(!p.join("target").join("debug/a").is_symlink());
        // The command from the note fixes this too.
        ok(&mut zex(&p, &["clean"]));
        fs::create_dir_all(p.join("target")).unwrap();
        mode(&p.join("target"), 0o775);
        mode(at, 0o775);
        let (_, _, err) = build(&p, &[]);
        follow(&err, &dirs);
        assert_eq!(build(&p, &[]).2, "", "{both}: it ends");
        // Anybody can write it: no mention of umask, and the advice is `chmod go-w`.
        mode(at, 0o777);
        let (_, _, err) = build(&p, &pgo);
        assert!(!err.contains("umask") && !err.contains("g-w "), "{err}");
        assert!(err.contains("anybody can write to `") && err.contains("chmod go-w"));
        assert_eq!(err.contains(WARNING), both, "{err}");
        mode(at, 0o755);
    }
}

/// Commands that zex suggests must act on the named directory and nothing else,
/// whatever its name is; a fetched repository could contain a directory called
/// `$(command)`. Each command here is taken from the message and run in a shell.
/// If the name has a character that can't be printed safely, no command is given.
#[test]
fn a_command_that_is_told_changes_that_directory_and_runs_nothing_else() {
    let d = dir("told_commands");
    let tmp = d.join("tmp");
    let cwd = d.join("cwd");
    // What a badly quoted name would hit instead.
    let others = ["a", "b", "it", "s", "x"].map(|n| cwd.join(n));
    for o in others.iter().chain([&tmp]) {
        fs::create_dir_all(o).unwrap();
        mode(o, 0o775);
    }
    mode(&tmp, 0o700);
    let run = |p: &Path, t: Option<&str>| {
        let mut c = zex(p, &["run", "a.zex"]);
        if let Some(t) = t {
            c.env("ZEX_TARGET_DIR", t);
        }
        text(&ok(c.env("TMPDIR", &tmp)).stderr)
    };
    let follow = |said: &str, what: &str, end: &str, at: &Path| {
        let start = said.find(&format!("`chmod {what} ")).expect(said) + 1;
        let len = said[start..].find(end).expect(said);
        let cmd = &said[start..start + len];
        let o = ok(Command::new("/bin/sh").args(["-c", cmd]).current_dir(at));
        assert_eq!(text(&o.stdout) + &text(&o.stderr), "", "{cmd}");
    };
    for name in [
        "a b",
        "it's",
        "$(touch ran)",
        "`touch ran`",
        "x;touch ran",
        "x' ; touch ran ; '",
    ] {
        // This directory contains both `ZEX_HOME` and the project.
        let c = d.join(name);
        let p = project(&c, "p");
        for (m, what, end, then) in [
            (0o775, "g-w", "` ends this", 0o755),
            (0o777, "go-w", "` or `chmod +t", 0o755),
            (0o777, "+t", "` makes it usable", 0o777),
        ] {
            mode(&c, m);
            let said = run(&p, None);
            assert!(said.contains(&what.to_string()), "{said}");
            follow(&said, what, end, &cwd);
            assert_eq!(mode_of(&c), then, "{name}: {said}");
            assert_eq!(run(&p, None), "", "{name}: it ends");
            for o in &others {
                assert_eq!(mode_of(o), 0o775, "{name}: {}", o.display());
            }
            assert_eq!(fs::read_dir(&cwd).unwrap().count(), others.len(), "{name}");
            assert!(!p.join("ran").exists(), "{name}");
        }
    }
    // A relative path that starts with `-`.
    let p = project(&d.join("dash"), "p");
    fs::create_dir_all(p.join("-t/debug")).unwrap();
    mode(&p.join("-t/debug"), 0o775);
    let said = run(&p, Some("-t"));
    assert!(said.contains("`chmod g-w ./-t/debug`"), "{said}");
    follow(&said, "g-w", "` ends this", &p);
    assert_eq!(mode_of(&p.join("-t/debug")), 0o755);
    // No command is given, and the escape sequence never reaches the terminal.
    let c = d.join("a\u{1b}[2Jb");
    let p = project(&c, "p");
    mode(&c, 0o775);
    let said = run(&p, None);
    assert!(
        !said.contains("chmod") && !said.contains('\u{1b}'),
        "{said:?}"
    );
    assert!(
        said.contains("told_commands/a\u{fffd}[2Jb` (with characters"),
        "{said:?}"
    );
    mode(&c, 0o755);
}

/// zex checks the path to `target/` before it creates anything along it. If
/// `ZEX_TARGET_DIR` lies below a directory that anybody can write, missing
/// directories aren't created there, since another user could have put a link
/// in place of one. They aren't created through an existing link either. (The
/// link here is the user's own and stands in for another user's: macOS
/// doesn't protect against following such links in sticky directories.) zex
/// builds in its cache instead. If the path is safe, the missing directories
/// are created with mode 0700.
#[test]
fn nothing_is_made_on_the_way_to_target_before_it_is_looked_at() {
    let d = dir("r9_premake");
    let p = project(&d, "p");
    let open = d.join("open");
    let victim = d.join("victim");
    fs::create_dir_all(&open).unwrap();
    fs::create_dir_all(&victim).unwrap();
    mode(&open, 0o777);
    symlink(&victim, open.join("l")).unwrap();
    for t in ["open/a/b/t", "open/l/b/t", "new/../open/c/t"] {
        let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", d.join(t)));
        assert!(text(&o.stdout).starts_with("3 "), "{t}");
        let err = text(&o.stderr);
        assert!(err.contains("note: zex builds in"), "{t}: {err}");
        let mut made: Vec<_> = fs::read_dir(&open)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        made.sort();
        assert_eq!(made, ["l"], "{t}: made in `open`");
        assert_eq!(fs::read_dir(&victim).unwrap().count(), 0, "{t}");
        assert!(!d.join("new").exists(), "{t}");
    }
    mode(&open, 0o755);
    let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", d.join("open/a/b/t")));
    assert!(text(&o.stdout).starts_with("3 "));
    for l in ["open/a", "open/a/b", "open/a/b/t"] {
        let m = fs::symlink_metadata(d.join(l)).unwrap();
        assert!(m.is_dir() && m.mode() & 0o777 == 0o700, "{l}");
    }
    mode(&open, 0o777);
}

/// If the copy into `target/` can't be made, `zex build` prints the path
/// of the program in the cache, never `target/debug/a`, which isn't what
/// was built. Here only the group can write `target/`, so zex would copy,
/// but `target/debug` is a link and the copy doesn't go through links.
/// With a temporary cache, the directory is then kept because it holds the
/// only copy, and zex says so.
#[test]
fn a_copy_that_was_not_made_is_not_shown() {
    let d = dir("r9_shown");
    let guard = Kept::default();
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    let p = project(&d, "p");
    let t = p.join("target");
    fs::create_dir_all(&t).unwrap();
    mode(&t, 0o775);
    let elsewhere = d.join("elsewhere");
    script(&elsewhere.join("a"), "echo planted");
    symlink(&elsewhere, t.join("debug")).unwrap();
    for temp in [false, true] {
        mode(&home, if temp { 0o775 } else { 0o700 });
        let o = ok(zex(&p, &["build", "a.zex"]).env("TMPDIR", &tmp));
        let err = text(&o.stderr);
        assert!(err.contains("note: the program is not copied"), "{err}");
        let shown = PathBuf::from(text(&o.stdout).trim());
        assert!(!shown.ends_with("target/debug/a"), "{temp}: {shown:?}");
        let under = if temp { &tmp } else { &home };
        assert!(shown.starts_with(under), "{temp}: {shown:?}");
        let run = Command::new(&shown).output().unwrap();
        assert!(text(&run.stdout).starts_with("3 "), "{temp}: {shown:?}");
        if temp {
            guard.add(shown.ancestors().nth(2).unwrap());
            assert!(err.contains("zex does not remove that directory"), "{err}");
        }
    }
    assert_eq!(
        fs::read_to_string(elsewhere.join("a")).unwrap(),
        "#!/bin/sh\necho planted\n"
    );
    mode(&home, 0o700);
}

/// A group-writable `target/` gets a copy of the program. Once anybody can write
/// it, zex stops copying. On every build, one line then says that the old copy
/// is out of date and must not be run, and where the current program is. zex
/// removes nothing in
/// `target/`.
#[test]
fn a_copy_that_is_no_longer_made_is_said_to_be_old() {
    let d = dir("r9_stale");
    let p = project(&d, "p");
    let t = p.join("target");
    fs::create_dir_all(&t).unwrap();
    mode(&t, 0o775);
    let o = ok(&mut zex(&p, &["build", "a.zex"]));
    assert_eq!(text(&o.stdout).trim(), "target/debug/a");
    assert!(!text(&o.stderr).contains("is not updated"));
    let old = fs::read(t.join("debug/a")).unwrap();
    mode(&t, 0o777);
    for args in [&["build", "a.zex"][..], &["run", "a.zex"]] {
        let o = ok(&mut zex(&p, args));
        let err = text(&o.stderr);
        let said = "note: `target/debug/a` is not updated";
        assert_eq!(err.matches(said).count(), 1, "{args:?}: {err}");
        assert!(err.contains("do not run it"), "{err}");
    }
    assert_eq!(fs::read(t.join("debug/a")).unwrap(), old, "nothing removed");
    mode(&t, 0o755);
}

/// When zex creates a new directory in `ZEX_HOME/cache`, it removes
/// caches whose project no longer exists on this machine. It skips a
/// cache that another zex has locked, rather than waiting a minute
/// for the lock, and one whose project is back at the same path.
/// That can happen when machines share a `ZEX_HOME`: each sees the
/// others' projects as missing.
#[test]
fn trimming_waits_for_no_cache_and_removes_only_those_of_gone_projects() {
    let d = dir("r9_trim");
    let home = d.join("home");
    let open = |n: &str| {
        let p = project(&d, n);
        fs::create_dir_all(p.join("target")).unwrap();
        mode(&p.join("target"), 0o777);
        p
    };
    let first = |n: &str| {
        let before = caches(&home);
        let p = open(n);
        ok(&mut zex(&p, &["run", "a.zex"]));
        let mut new = caches(&home);
        new.retain(|c| !before.contains(c));
        assert_eq!(new.len(), 1, "{n}: {new:?}");
        new.remove(0)
    };
    let held = first("held");
    let again = first("again");
    let lock = fs::File::create(held.join(".zex-stamp.lock")).unwrap();
    lock.lock().unwrap();
    fs::rename(d.join("held"), d.join("held2")).unwrap();
    fs::remove_dir_all(d.join("again")).unwrap();
    project(&d, "again");
    let start = std::time::Instant::now();
    let next = first("next");
    let took = start.elapsed();
    assert!(took < std::time::Duration::from_secs(30), "{took:?}");
    assert!(held.join("debug/a").exists(), "a held cache stays");
    assert!(again.join("debug/a").exists(), "its project is there again");
    drop(lock);
    first("last");
    assert!(!held.exists(), "its project is gone and nobody holds it");
    assert!(again.exists() && next.exists());
}

/// `zex bundle` puts the app next to the program in the cache, also when that
/// cache isn't `target/`: below a `ZEX_HOME` that is a link made by the user,
/// or in a temporary cache whose `TMPDIR` is a link. The system's own
/// `TMPDIR` on macOS is below `/var`, which is a link owned by root. Links
/// above the cache are allowed if they belong to the user or root; one at
/// `bundle` itself is still rejected.
#[cfg(target_os = "macos")]
#[test]
fn an_app_is_bundled_from_a_cache_below_a_link() {
    let d = dir("r9_bundle");
    let guard = Kept::default();
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    symlink(&home, d.join("hl")).unwrap();
    symlink(&tmp, d.join("tl")).unwrap();
    let p = d.join("p");
    write(
        p.join("zex.toml"),
        "[package]\nname = \"pb\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n\
         [bundle]\nid = \"com.example.pb\"\n",
    );
    write(
        p.join("src/main.zex"),
        "fc main() {\n    print(\"hi\")\n}\n",
    );
    fs::create_dir_all(p.join("target")).unwrap();
    mode(&p.join("target"), 0o777);
    let system = text(
        &Command::new("/usr/bin/getconf")
            .arg("DARWIN_USER_TEMP_DIR")
            .output()
            .unwrap()
            .stdout,
    );
    // Use a directory of our own inside the system's `TMPDIR`: the path still
    // goes through root's `/var` link, and the guard removes the directory, so
    // nothing that zex keeps is left there.
    let system = PathBuf::from(system.trim()).join(format!(
        "zex-m5-trust-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&system).unwrap();
    guard.add(&system);
    mode(&system, 0o700);
    for (what, home_at, tmpdir) in [
        ("ZEX_HOME by a link", d.join("hl"), tmp.clone()),
        ("TMPDIR by a link", home.clone(), d.join("tl")),
        ("TMPDIR of the system", home.clone(), system),
    ] {
        mode(
            &home,
            if what.starts_with("ZEX") {
                0o700
            } else {
                0o775
            },
        );
        let o = zex(&p, &["bundle", "--no-dmg"])
            .env("ZEX_HOME", &home_at)
            .env("TMPDIR", &tmpdir)
            .output()
            .unwrap();
        let err = text(&o.stderr);
        assert!(o.status.success() && err.contains("app:"), "{what}: {err}");
        assert!(!err.contains("E1404"), "{what}: {err}");
        // With a temporary cache, the directory holding the app is kept and zex
        // says so. With `ZEX_HOME` there is nothing to say.
        let temp = !what.starts_with("ZEX");
        let said = err.contains("zex does not remove that directory");
        assert_eq!(said, temp, "{what}: {err}");
        if temp {
            let app = err
                .lines()
                .find_map(|l| l.trim().strip_prefix("app: "))
                .unwrap();
            let app = Path::new(app);
            let kept = app.ancestors().find(|a| {
                a.file_name()
                    .is_some_and(|n| n.to_string_lossy().starts_with("zex-build-"))
            });
            let kept = kept.unwrap_or_else(|| panic!("{what}: {app:?}"));
            guard.add(kept);
            assert!(app.is_dir(), "{what}: {app:?}");
            assert!(err.contains(&format!("`{}`", kept.display())), "{err}");
            assert!(!kept.join(".zex-temp").exists(), "{what}: not swept later");
            fs::remove_dir_all(kept).unwrap();
        }
    }
    mode(&home, 0o700);
}

/// A `ZEX_TARGET_DIR` that ends in `..` is judged by the directory it
/// resolves to. Here that is `S`, a sticky directory that anybody can
/// write (1777, owned by the user), which isn't safe as a `target/`. zex
/// builds in its cache as it would for any other unsafe one, rather than
/// stopping with E1125, and writes nothing through the link `S/debug`,
/// which anybody could have put there.
#[test]
fn a_target_that_ends_with_dot_dot_is_judged_where_it_lands() {
    let d = dir("r9_dotdot");
    let p = project(&d, "p");
    let s = d.join("S");
    let outside = d.join("outside");
    fs::create_dir_all(s.join("m")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    mode(&s, 0o1777);
    mode(&outside, 0o777);
    symlink(&outside, s.join("debug")).unwrap();
    let o = zex(&p, &["run", "a.zex"])
        .env("ZEX_TARGET_DIR", s.join("m/.."))
        .output()
        .unwrap();
    let err = text(&o.stderr);
    assert!(o.status.success(), "{err}");
    assert!(text(&o.stdout).starts_with("3 "), "{err}");
    assert!(err.contains("note: zex builds in"), "{err}");
    assert_eq!(fs::read_dir(&outside).unwrap().count(), 0);
    mode(&s, 0o755);
    mode(&outside, 0o755);
}

/// `zex doctor` writes nothing in an unsafe `target/` or on the way to
/// it. It tests the cache in `ZEX_HOME` instead, which is where zex
/// would build, and says so.
#[test]
fn doctor_writes_nothing_where_zex_does_not_build() {
    let d = dir("r9_doctor");
    let p = d.join("p");
    fs::create_dir_all(&p).unwrap();
    let open = d.join("open");
    fs::create_dir_all(&open).unwrap();
    mode(&open, 0o777);
    let o = ok(zex(&p, &["doctor"]).env("ZEX_TARGET_DIR", open.join("t")));
    let out = text(&o.stdout);
    let line = out
        .lines()
        .find(|l| l.starts_with("output directory"))
        .unwrap_or_default();
    assert!(
        line.contains(" ok ") && line.contains("does not build in"),
        "{out}"
    );
    assert!(line.contains("cache"), "{out}");
    assert_eq!(fs::read_dir(&open).unwrap().count(), 0, "{out}");
    mode(&open, 0o755);
}

/// A project whose path contains a newline gets a cache like any other.
/// `zex clean` finds it, and it is trimmed once the project is gone.
/// The first line of `.zex-project` must hold the whole path, not just
/// the part before the newline.
#[test]
fn a_project_path_with_a_line_end_is_kept_whole() {
    let d = dir("r9_newline");
    let home = d.join("home");
    let open = |p: &Path| {
        write(p.join("a.zex"), PROGRAM);
        fs::create_dir_all(p.join("target")).unwrap();
        mode(&p.join("target"), 0o777);
    };
    let z = |p: &Path, args: &[&str]| {
        let mut c = zex(p, args);
        c.env("ZEX_HOME", &home);
        c
    };
    let odd = d.join("a\nb/p");
    open(&odd);
    ok(&mut z(&odd, &["run", "a.zex"]));
    let [mine] = &caches(&home)[..] else {
        panic!("{:?}", caches(&home));
    };
    let record = fs::read(mine.join(".zex-project")).unwrap();
    assert_eq!(
        record.iter().filter(|b| **b == b'\n').count(),
        2,
        "{record:?}"
    );
    let o = ok(&mut z(&odd, &["clean"]));
    assert!(text(&o.stdout).contains("removed"), "{}", text(&o.stdout));
    assert!(caches(&home).is_empty());
    ok(&mut z(&odd, &["run", "a.zex"]));
    let [mine] = &caches(&home)[..] else {
        panic!("{:?}", caches(&home));
    };
    let mine = mine.clone();
    let q = d.join("q");
    open(&q);
    ok(&mut z(&q, &["run", "a.zex"]));
    assert!(mine.exists(), "its project is there");
    fs::rename(d.join("a\nb"), d.join("gone")).unwrap();
    let r = d.join("r");
    open(&r);
    ok(&mut z(&r, &["run", "a.zex"]));
    assert!(!mine.exists(), "its project is gone");
    assert_eq!(caches(&home).len(), 2);
}

/// A directory in `d` with the raw name `name`, or `None` if the file system
/// refuses it, as macOS does for names that aren't UTF-8.
fn odd_dir(d: &Path, name: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let p = d.join(std::ffi::OsStr::from_bytes(name));
    match fs::create_dir_all(&p) {
        Ok(()) => Some(p),
        Err(e) => {
            eprintln!("not tested here, the file system refuses {name:?}: {e}");
            None
        }
    }
}

/// Project paths with a space, tab, `\r`, newline, `é`, quotes and backslash,
/// a byte that isn't UTF-8 (if the file system allows it), or a component
/// starting with `-`. `ZEX_HOME` is next to the project, so its path has them
/// too. `zex run`, `zex test`, `zex build` and `zex clean` all work. So does C
/// code with a header: the preprocessor escapes file names in its output, and
/// zex must decode them to notice when the header changes. So does a package
/// from git, stored in `ZEX_HOME/git`. With `target/` at 0777 the cache is in
/// `ZEX_HOME/cache`: its `.zex-project` holds the path on one line,
/// `zex clean` removes exactly that cache, and once the project is gone,
/// trimming removes exactly that one. `--pgo` is rejected there with E1128 and
/// names the path, and `zex doctor` writes nothing in the open `target/`. The
/// C compiler never mistakes a relative `ZEX_TARGET_DIR` or `TMPDIR` that
/// starts with `-` for an option.
#[test]
fn odd_characters_in_the_path_of_a_project_are_handled() {
    let d = dir("r9b_odd");
    git_release(&d, "0.1.0", 7);
    let names: [&[u8]; 8] = [
        b"sp ace",
        b"t\tab",
        b"c\rr",
        b"n\nl",
        "\u{e9}".as_bytes(),
        b"q\"uo\\te",
        b"n\xff\xfeu",
        b"-dash",
    ];
    for name in names {
        let Some(at) = odd_dir(&d, name) else {
            continue;
        };
        let home = at.join("home");
        let what = String::from_utf8_lossy(name).into_owned();
        // A plain program.
        let p = project(&at, "p");
        let o = ok(&mut zex(&p, &["run", "a.zex"]));
        assert!(text(&o.stdout).starts_with("3 "), "{what:?}");
        ok(&mut zex(&p, &["test", "a.zex"]));
        let o = ok(&mut zex(&p, &["build", "a.zex"]));
        assert_eq!(text(&o.stdout).trim(), "target/debug/a", "{what:?}");
        ok(&mut zex(&p, &["clean"]));
        assert!(!p.join("target").exists(), "{what:?}");
        // C code with a header.
        let c = at.join("c");
        write(
            c.join("zex.toml"),
            "[package]\nname = \"pc\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n\
             [link]\nc_sources = [\"c/x.c\"]\n",
        );
        write(
            c.join("c/x.c"),
            "#include \"x.h\"\nint c_val(void) { return V; }\n",
        );
        write(c.join("c/x.h"), "#define V 7\n");
        write(
            c.join("src/main.zex"),
            "extern \"C\" fc c_val(): i32\nfc main() { print(unsafe { c_val() }) }\n",
        );
        let o = ok(&mut zex(&c, &["run"]));
        assert_eq!(text(&o.stdout), "7\n", "{what:?}");
        write(c.join("c/x.h"), "#define V 8\n");
        let o = ok(&mut zex(&c, &["run"]));
        assert_eq!(text(&o.stdout), "8\n", "{what:?}: the header change");
        // A package from git, stored in this `ZEX_HOME`.
        let g = git_app(&at, "g");
        let add = ["add", "https://example.com/gp", "--tag", "v0.1.0"];
        ok(with_git(&mut zex(&g, &add), &d));
        let o = ok(with_git(&mut zex(&g, &["run"]), &d));
        assert_eq!(text(&o.stdout), "7\n", "{what:?}");
        // The cache in `ZEX_HOME`.
        fs::create_dir_all(p.join("target")).unwrap();
        mode(&p.join("target"), 0o777);
        let before = caches(&home);
        ok(&mut zex(&p, &["run", "a.zex"]));
        let mut mine = caches(&home);
        mine.retain(|c| !before.contains(c));
        let [mine] = &mine[..] else {
            panic!("{what:?}: {mine:?}");
        };
        let record = fs::read(mine.join(".zex-project")).unwrap();
        assert_eq!(
            record.iter().filter(|b| **b == b'\n').count(),
            2,
            "{what:?}: {record:?}"
        );
        let err = refused(
            &mut zex(&p, &["build", "--release", "--pgo", "./x", "a.zex"]),
            "E1128",
        );
        assert!(err.contains("target"), "{err}");
        let o = ok(zex(&p, &["doctor"]).env("ZEX_TARGET_DIR", p.join("target/t")));
        assert!(text(&o.stdout).contains("does not build in"), "{what:?}");
        assert!(!p.join("target/t").exists(), "{what:?}");
        let o = ok(&mut zex(&p, &["clean"]));
        assert!(text(&o.stdout).contains("removed"), "{what:?}");
        let mut left = caches(&home);
        left.sort();
        let mut want = before.clone();
        want.sort();
        assert_eq!(left, want, "{what:?}: exactly its cache");
        ok(&mut zex(&p, &["run", "a.zex"]));
        let kept = caches(&home);
        let q = project(&at, "q");
        fs::create_dir_all(q.join("target")).unwrap();
        mode(&q.join("target"), 0o777);
        ok(&mut zex(&q, &["run", "a.zex"]));
        assert!(
            kept.iter().all(|c| c.exists()),
            "{what:?}: its project is there"
        );
        fs::rename(&p, at.join("p-gone")).unwrap();
        let r = project(&at, "r");
        fs::create_dir_all(r.join("target")).unwrap();
        mode(&r.join("target"), 0o777);
        ok(&mut zex(&r, &["run", "a.zex"]));
        let gone: Vec<_> = kept.iter().filter(|c| !c.exists()).collect();
        assert_eq!(
            gone.len(),
            1,
            "{what:?}: exactly the cache of the gone project"
        );
        mode(&at.join("p-gone/target"), 0o755);
        mode(&q.join("target"), 0o755);
        mode(&r.join("target"), 0o755);
    }
    // A relative `ZEX_TARGET_DIR` and `TMPDIR` that start with `-`.
    let p = project(&d, "dash");
    let o = ok(zex(&p, &["run", "a.zex"]).env("ZEX_TARGET_DIR", "-t"));
    assert!(text(&o.stdout).starts_with("3 "), "{}", text(&o.stderr));
    assert!(p.join("-t/debug/a").is_file());
    fs::create_dir_all(p.join("-tmp")).unwrap();
    mode(&p.join("-tmp"), 0o700);
    fs::create_dir_all(p.join("-t2")).unwrap();
    mode(&p.join("-t2"), 0o777);
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o775);
    let o = ok(zex(&p, &["run", "a.zex"])
        .env("ZEX_TARGET_DIR", "-t2")
        .env("TMPDIR", "-tmp"));
    let err = text(&o.stderr);
    assert!(err.contains("new temporary directory"), "{err}");
    assert!(text(&o.stdout).starts_with("3 "), "{err}");
    mode(&home, 0o700);
    mode(&p.join("-t2"), 0o755);
}

/// `zex bundle` makes the app and its disk image for a package whose path has a
/// space, a tab, `é`, quotes, or a component that starts with `-` or `@`, also
/// with a relative `ZEX_TARGET_DIR` that starts that way. `codesign`, `ditto` and
/// `hdiutil` get each path unchanged and never read it as an option. An `@` path
/// must not be read as an argument file either: one is planted under `t/...` for
/// every file under `@t`, and none may be used.
#[cfg(target_os = "macos")]
#[test]
fn an_app_is_bundled_from_a_path_with_odd_characters() {
    let d = dir("r9b_bundle_odd");
    // A private `TMPDIR`, as in every test where zex might keep
    // a temporary directory.
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    let names: [&[u8]; 6] = [
        b"sp ace",
        b"t\tab",
        "\u{e9}".as_bytes(),
        b"q\"uo\\te",
        b"-dash",
        b"@at",
    ];
    for name in names {
        let Some(at) = odd_dir(&d, name) else {
            continue;
        };
        let what = String::from_utf8_lossy(name).into_owned();
        let p = at.join("p");
        write(
            p.join("zex.toml"),
            "[package]\nname = \"pb\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n\
             [bundle]\nid = \"com.example.pb\"\n",
        );
        write(
            p.join("src/main.zex"),
            "fc main() {\n    print(\"hi\")\n}\n",
        );
        let mut c = zex(&p, &["bundle"]);
        c.env("TMPDIR", &tmp);
        match name {
            b"-dash" => _ = c.env("ZEX_TARGET_DIR", "-t"),
            b"@at" => {
                c.env("ZEX_TARGET_DIR", "@t");
                ok(zex(&p, &["build", "--release"]).env("ZEX_TARGET_DIR", "@t"));
                assert!(plant_mirror(&p.join("@t"), &p.join("t"), &d, "bundle") > 5);
                ok(zex(&p, &["clean"]).env("ZEX_TARGET_DIR", "@t"));
            }
            _ => {}
        }
        let o = c.output().unwrap();
        let err = text(&o.stderr);
        assert!(o.status.success(), "{what:?}: {err}");
        let app = err
            .lines()
            .find_map(|l| l.trim().strip_prefix("app: "))
            .unwrap();
        let dmg = err
            .lines()
            .find_map(|l| l.trim().strip_prefix("dmg: "))
            .unwrap();
        let exe = Path::new(app).join("Contents/MacOS/pb");
        let exe = if exe.is_absolute() { exe } else { p.join(exe) };
        let run = Command::new(&exe).output().unwrap();
        assert_eq!(text(&run.stdout), "hi\n", "{what:?}");
        let dmg = if Path::new(dmg).is_absolute() {
            PathBuf::from(dmg)
        } else {
            p.join(dmg)
        };
        assert!(dmg.is_file(), "{what:?}: {dmg:?}");
    }
    assert_eq!(planted(&d), Vec::<PathBuf>::new());
}

/// A command-line argument that isn't valid UTF-8 (such as a path) gives a clear
/// error and status 2, never a panic (101).
#[test]
fn an_argument_that_is_not_utf8_is_said() {
    use std::os::unix::ffi::OsStrExt;
    let d = dir("r9b_args");
    let p = project(&d, "p");
    let bad = std::ffi::OsStr::from_bytes(b"n\xff\xfeu/a.zex");
    let o = zex(&p, &["run"]).arg(bad).output().unwrap();
    let err = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{err}");
    assert!(
        err.contains("argument 2") && err.contains("not UTF-8"),
        "{err}"
    );
    assert!(!err.contains("panicked"), "{err}");
}

/// Files in `d` whose name starts with `planted`. A C compiler creates one if it
/// reads a planted argument file (`-o <d>/planted.<tag>`).
fn planted(d: &Path) -> Vec<PathBuf> {
    let all = fs::read_dir(d).unwrap().flatten().map(|e| e.path());
    all.filter(|p| {
        p.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("planted")
    })
    .collect()
}

/// For every file under `from`, writes a file at the same relative path under
/// `to` that contains `-o <d>/planted.<tag>`. Any tool that takes `@<from>/...`
/// for an argument file will read it.
fn plant_mirror(from: &Path, to: &Path, d: &Path, tag: &str) -> usize {
    let mut n = 0;
    let mut left = vec![from.to_path_buf()];
    while let Some(dir) = left.pop() {
        for e in fs::read_dir(&dir).unwrap().flatten() {
            let p = e.path();
            if e.file_type().unwrap().is_dir() {
                left.push(p);
            } else {
                let there = to.join(p.strip_prefix(from).unwrap());
                write(
                    there,
                    &format!("-o {}\n", d.join(format!("planted.{tag}")).display()),
                );
                n += 1;
            }
        }
    }
    n
}

/// gcc and clang treat an argument `@file` as a file with more arguments, wherever
/// it appears. This test uses `@` names everywhere: a project in `@p`, relative
/// `ZEX_TARGET_DIR` `@t` and `TMPDIR` `@tmp`, a package with C code in `@c`, a
/// path dependency in `@dep`, an include directory `@inc`, a header `@h.h`, a
/// source `@a.zex`, `--pgo` with `@t`, and a git package with `ZEX_HOME` under
/// `@home`. zex must pass every path with a leading `./` or `/`, so the argument
/// files planted next to them (`t/...` for every file under `@t`, `inc`, `a.zex`)
/// are never read. A C file called `@x.c` is rejected (E1003): clang's driver
/// passes the bare name to its own compiler process, which reads it as an
/// argument file whatever path zex gave.
#[test]
fn a_name_that_starts_with_at_is_never_a_file_of_arguments() {
    let d = dir("r9c_at");
    let plant = |p: PathBuf, tag: &str| {
        write(
            p,
            &format!("-o {}\n", d.join(format!("planted.{tag}")).display()),
        );
    };
    // `ZEX_TARGET_DIR=@t`, with an argument file planted as `t/...` for each file in `@t`.
    let p = d.join("@p");
    write(p.join("a.zex"), "fc main() { print(3) }\n");
    let t = |c: &mut Command| -> Output { ok(c.env("ZEX_TARGET_DIR", "@t")) };
    let o = t(&mut zex(&p, &["run", "a.zex"]));
    assert_eq!(text(&o.stdout), "3\n");
    t(&mut zex(&p, &["build", "--release", "a.zex"]));
    assert!(plant_mirror(&p.join("@t"), &p.join("t"), &d, "t") > 10);
    t(&mut zex(&p, &["clean"]));
    let o = t(&mut zex(&p, &["run", "a.zex"]));
    assert_eq!(text(&o.stdout), "3\n", "{}", text(&o.stderr));
    t(&mut zex(&p, &["build", "--release", "a.zex"]));
    assert!(p.join("@t/release/a").is_file());
    assert_eq!(planted(&d), Vec::<PathBuf>::new());
    // `--pgo`, if this clang supports it.
    let exe = p.join("@t/release/a");
    let o = zex(
        &p,
        &[
            "build",
            "--release",
            "--pgo",
            exe.to_str().unwrap(),
            "a.zex",
        ],
    )
    .env("ZEX_TARGET_DIR", "@t")
    .output()
    .unwrap();
    let err = text(&o.stderr);
    if o.status.success() {
        let run = Command::new(&exe).output().unwrap();
        assert_eq!(text(&run.stdout), "3\n");
    } else {
        assert!(
            err.contains("llvm-profdata") || err.contains("cannot build a program that counts"),
            "{err}"
        );
        eprintln!("`--pgo` not tested, it does not work here: {err}");
    }
    assert_eq!(planted(&d), Vec::<PathBuf>::new());
    // A source `@a.zex`, with `a.zex` planted.
    let q = d.join("q");
    write(q.join("@a.zex"), "fc main() { print(5) }\n");
    plant(q.join("a.zex"), "q");
    let o = ok(&mut zex(&q, &["run", "@a.zex"]));
    assert_eq!(text(&o.stdout), "5\n");
    // A relative `TMPDIR` `@tmp`, with the cache in a new temporary directory.
    let home = d.join("home");
    fs::create_dir_all(&home).unwrap();
    mode(&home, 0o775);
    fs::create_dir_all(p.join("@tmp")).unwrap();
    mode(&p.join("@tmp"), 0o700);
    fs::create_dir_all(p.join("@t2")).unwrap();
    mode(&p.join("@t2"), 0o777);
    let o = ok(zex(&p, &["run", "a.zex"])
        .env("ZEX_TARGET_DIR", "@t2")
        .env("TMPDIR", "@tmp"));
    let err = text(&o.stderr);
    assert!(err.contains("new temporary directory"), "{err}");
    assert_eq!(text(&o.stdout), "3\n", "{err}");
    mode(&home, 0o700);
    mode(&p.join("@t2"), 0o755);
    // C code in `@c`, including from `@inc`, with a header `@h.h`, and a dependency
    // in `@dep` with its own C code. `inc` is planted next to each.
    let c = d.join("@c");
    let dep = d.join("@dep");
    write(
        c.join("zex.toml"),
        "[package]\nname = \"pc\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n\
         [dependencies]\npd = { path = \"../@dep\" }\n\n\
         [link]\nc_sources = [\"y.c\"]\nc_include = [\"@inc\"]\n",
    );
    write(
        c.join("y.c"),
        "#include \"@h.h\"\nint c_val(void) { return V; }\n",
    );
    write(c.join("@inc/@h.h"), "#define V 7\n");
    write(
        c.join("src/main.zex"),
        "import pd\nextern \"C\" fc c_val(): i32\n\
         fc main() { print(unsafe { c_val() } + pd.ten()) }\n",
    );
    write(
        dep.join("zex.toml"),
        "[package]\nname = \"pd\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n\
         [link]\nc_sources = [\"d.c\"]\nc_include = [\"@inc\"]\n",
    );
    write(
        dep.join("d.c"),
        "#include \"@d.h\"\nint d_val(void) { return D; }\n",
    );
    write(dep.join("@inc/@d.h"), "#define D 10\n");
    write(
        dep.join("src/lib.zex"),
        "extern \"C\" fc d_val(): i32\npub fc ten(): i32 { unsafe { d_val() } }\n",
    );
    plant(c.join("inc"), "c");
    plant(dep.join("inc"), "dep");
    let o = ok(&mut zex(&c, &["run"]));
    assert_eq!(text(&o.stdout), "17\n");
    write(c.join("@inc/@h.h"), "#define V 8\n");
    let o = ok(&mut zex(&c, &["run"]));
    assert_eq!(text(&o.stdout), "18\n", "the header change");
    assert_eq!(planted(&d), Vec::<PathBuf>::new());
    // A C file `@x.c` is rejected, and `x.c` is never read.
    let x = d.join("x");
    write(
        x.join("zex.toml"),
        "[package]\nname = \"px\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n\
         [link]\nc_sources = [\"@x.c\"]\n",
    );
    write(x.join("@x.c"), "int c_val(void) { return 7; }\n");
    plant(x.join("x.c"), "x");
    write(
        x.join("src/main.zex"),
        "extern \"C\" fc c_val(): i32\nfc main() { print(unsafe { c_val() }) }\n",
    );
    let err = refused(&mut zex(&x, &["run"]), "E1003");
    assert!(err.contains("cannot start with `@`"), "{err}");
    // The same name in a dependency.
    write(
        x.join("zex.toml"),
        "[package]\nname = \"px\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n\
         [dependencies]\npd = { path = \"../@dep\" }\n",
    );
    write(
        x.join("src/main.zex"),
        "import pd\nfc main() { print(pd.ten()) }\n",
    );
    fs::rename(dep.join("d.c"), dep.join("@d.c")).unwrap();
    let toml = fs::read_to_string(dep.join("zex.toml")).unwrap();
    write(dep.join("zex.toml"), &toml.replace("\"d.c\"", "\"@d.c\""));
    plant(dep.join("d.c"), "d");
    let err = refused(&mut zex(&x, &["run"]), "E1003");
    assert!(err.contains("cannot start with `@`"), "{err}");
    assert_eq!(planted(&d), Vec::<PathBuf>::new());
    // A git package, stored in a `ZEX_HOME` under `@home`.
    git_release(&d, "0.1.0", 7);
    let g = git_app(&d, "@g");
    let gh = d.join("@home");
    let add = ["add", "https://example.com/gp", "--tag", "v0.1.0"];
    ok(with_git(&mut zex(&g, &add), &d).env("ZEX_HOME", &gh));
    let o = ok(with_git(&mut zex(&g, &["run"]), &d).env("ZEX_HOME", &gh));
    assert_eq!(text(&o.stdout), "7\n");
    assert!(gh.join("git").is_dir());
    assert_eq!(planted(&d), Vec::<PathBuf>::new());
}

/// Another zex creates the project's cache in `ZEX_HOME` between this one's check
/// and its `mkdir`. The race is forced with `ZEX_DEBUG_CACHE_RACE`, which zex
/// reads only when built with the feature
/// `internal-switches`. zex must
/// then build in a new temporary directory, say why, and leave the other's
/// half-made cache alone. It must not wait for the lock on that directory, since
/// it holds that lock itself and would time out after a minute. The next zex
/// uses the cache in `ZEX_HOME`.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn a_cache_another_zex_is_making_is_not_waited_for() {
    let d = dir("r9d_race");
    let guard = Kept::default();
    let tmp = d.join("tmp");
    fs::create_dir_all(&tmp).unwrap();
    mode(&tmp, 0o700);
    let p = project(&d, "p");
    let t = p.join("target");
    fs::create_dir_all(&t).unwrap();
    mode(&t, 0o777);
    let start = std::time::Instant::now();
    let o = zex(&p, &["run", "a.zex"])
        .env("TMPDIR", &tmp)
        .env("ZEX_DEBUG_CACHE_RACE", "1")
        .output()
        .unwrap();
    let took = start.elapsed();
    for e in fs::read_dir(&tmp).unwrap().flatten() {
        guard.add(&e.path());
    }
    let err = text(&o.stderr);
    assert!(o.status.success(), "{err}");
    assert!(took < std::time::Duration::from_secs(30), "{took:?}: {err}");
    assert!(text(&o.stdout).starts_with("3 "), "{err}");
    assert!(
        err.contains("another zex is making this project's cache in `ZEX_HOME` just now"),
        "{err}"
    );
    assert!(err.contains("new temporary directory"), "{err}");
    assert!(!err.contains("nor `ZEX_HOME` can be used"), "{err}");
    assert!(!err.contains("zex waits"), "{err}");
    assert_eq!(fs::read_dir(&tmp).unwrap().count(), 0, "it goes");
    // The next one uses the cache in `ZEX_HOME`.
    let o = ok(zex(&p, &["run", "a.zex"]).env("TMPDIR", &tmp));
    let err = text(&o.stderr);
    assert!(text(&o.stdout).starts_with("3 "), "{err}");
    assert!(!err.contains("temporary directory"), "{err}");
    assert_eq!(caches(&d.join("home")).len(), 1, "{err}");
}
