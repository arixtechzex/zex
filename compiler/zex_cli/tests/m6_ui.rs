//! `[ui]` in `zex.toml` and the native code behind `std.ui.webview`,
//! as part of a build. Tests that need the module itself run only
//! where it is registered.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ZEX: &str = env!("CARGO_BIN_EXE_zex");

/// A fresh, empty directory.
fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("m6_ui/{name}"));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn write(p: impl AsRef<Path>, text: &str) {
    fs::create_dir_all(p.as_ref().parent().unwrap()).unwrap();
    fs::write(p, text).unwrap();
}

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

/// A package `app` with `[ui]` lines, a program that prints something, and a page.
fn package(d: &Path, ui: &str) {
    write(
        d.join("zex.toml"),
        &format!("[package]\nname = \"pages\"\nversion = \"0.1.0\"\n{ui}"),
    );
    write(
        d.join("src/main.zex"),
        "fc main() {\n    print(\"hi\")\n}\n",
    );
    write(d.join("ui/index.html"), "<p>hi</p>\n");
}

/// A mistake in `[ui]` is an error only for programs that use
/// `std.ui.webview` (`ui.rs` has the rules). All others are built as
/// if there were no `[ui]`.
#[test]
fn pages_that_are_wrong_stop_only_a_program_of_the_module() {
    let d = dir("rules");
    for ui in [
        "[ui]\ndir = \".\"\n",
        "[ui]\ndir = \"../ui\"\n",
        "[ui]\ndir = \"nowhere\"\n",
        "[ui]\ndir = \"ui\"\nopen = [\"http://example.com\"]\n",
    ] {
        package(&d, ui);
        ok(&mut zex(&d, &["build"]));
    }
    package(&d, "[ui]\ndir = \"ui\"\n");
    symlink(d.join("src"), d.join("ui/src")).unwrap();
    write(d.join("ui/main.zex"), "x\n");
    ok(&mut zex(&d, &["build"]));
    ok(&mut zex(&d, &["run"]));
}

/// For a program that doesn't use the module, `[ui]` changes nothing: same objects,
/// same link line, same executable.
#[test]
fn a_program_without_the_module_is_built_as_before() {
    let d = dir("same");
    package(&d, "");
    ok(&mut zex(&d, &["build"]));
    let exe = d.join("target/debug/pages");
    let first = fs::read(&exe).unwrap();
    let gen = fs::read_dir(d.join("target/debug/gen.c")).unwrap();
    let gen: Vec<_> = gen
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    let [gen] = &gen[..] else { panic!("{gen:?}") };
    let link = fs::read_to_string(gen.join("link.txt")).unwrap();
    let files = |g: &Path| {
        let mut v: Vec<_> = fs::read_dir(g)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        v.sort();
        v
    };
    let before = files(gen);

    package(
        &d,
        "[ui]\ndir = \"ui\"\nopen = [\"https://example.com/\"]\n",
    );
    let o = ok(&mut zex(&d, &["build"]));
    assert_eq!(fs::read(&exe).unwrap(), first, "{}", text(&o.stderr));
    let after = fs::read_to_string(gen.join("link.txt")).unwrap();
    // The first line only identifies the executable file.
    assert_eq!(
        after.lines().skip(1).collect::<Vec<_>>(),
        link.lines().skip(1).collect::<Vec<_>>()
    );
    assert_eq!(files(gen), before);
    assert!(!before
        .iter()
        .any(|f| f.to_string_lossy().starts_with("zex_wv")));
}

/// The native bridge is linked only for a C function that nothing but `lib/` declares. A program
/// that declares it itself links without the bridge and fails.
#[test]
fn only_the_library_brings_the_bridge() {
    let d = dir("only_lib");
    package(&d, "[ui]\ndir = \"ui\"\n");
    write(
        d.join("src/main.zex"),
        "extern \"C\" fc zx_wv_quit(w: i64)\n\nfc main() {\n    // AN TOÀN VÌ: the test\n    unsafe { zx_wv_quit(0) }\n}\n",
    );
    let o = zex(&d, &["build"]).output().unwrap();
    assert!(!o.status.success());
    let t = text(&o.stderr);
    assert!(t.contains("zx_wv_quit"), "{t}");
    assert!(t.contains("cannot be linked"), "{t}");
}
