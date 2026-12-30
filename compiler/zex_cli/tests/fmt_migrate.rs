//! `zex fmt --migrate` on copies of programs in a temporary directory.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

/// A fresh, empty directory for one test.
fn scratch(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("fmt_migrate")
        .join(name);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn zex(args: &[&str], cwd: &Path) -> Output {
    Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

fn text(o: &[u8]) -> String {
    String::from_utf8_lossy(o).into_owned()
}

fn read(p: &Path) -> String {
    fs::read_to_string(p).unwrap()
}

/// Every file of a directory, by name.
fn snapshot(dir: &Path) -> Vec<(String, String)> {
    let mut v: Vec<_> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.is_file())
        .map(|p| {
            (
                p.file_name().unwrap().to_string_lossy().into_owned(),
                read(&p),
            )
        })
        .collect();
    v.sort();
    v
}

#[test]
fn programs_migrate_once() {
    let dir = scratch("programs");
    // Three programs from tests/run and one from tests/fail in the old
    // spelling. They are stored as `<name>.old` so that nothing that looks for
    // `.zex` files picks them up.
    let progs = [
        "05_3_char_range.zex",
        "06_2_default_drops.zex",
        "07_1_self_assign.zex",
        "01_1_unexpected_char.zex",
    ];
    for p in progs {
        let from = root()
            .join("compiler/zex_cli/tests/fmt_migrate")
            .join(format!("{p}.old"));
        fs::copy(&from, dir.join(p)).unwrap();
    }
    let before = snapshot(&dir);
    let lines = |s: &str| s.matches('\n').count();

    // `--check` writes nothing, lists the files that would change, and exits with 1.
    let o = zex(&["fmt", "--migrate", "--check", "."], &dir);
    assert_eq!(o.status.code(), Some(1), "{}", text(&o.stderr));
    let named: Vec<String> = text(&o.stdout).lines().map(String::from).collect();
    assert_eq!(named.len(), 4, "{named:?}");
    assert_eq!(snapshot(&dir), before);

    let o = zex(
        &["fmt", "--migrate", "--edits", "../programs.tsv", "."],
        &dir,
    );
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("01_1_unexpected_char.zex:1: note: the file does not parse"));
    let after = snapshot(&dir);
    for ((n, old), (_, new)) in before.iter().zip(&after) {
        assert_ne!(old, new, "{n}");
        assert_eq!(lines(old), lines(new), "{n}");
        assert!(
            !new.contains("fn ") && !new.contains("let ") && !new.contains("=>"),
            "{n}:\n{new}"
        );
    }
    // Each edit is `path line col old-len new-len`.
    let tsv = read(&dir.join("../programs.tsv"));
    assert!(tsv.lines().count() > 10);
    for l in tsv.lines() {
        let f: Vec<&str> = l.split('\t').collect();
        assert_eq!(f.len(), 5, "{l}");
        assert!(f[1..].iter().all(|n| n.parse::<usize>().is_ok()), "{l}");
    }

    // A second run changes nothing.
    let o = zex(&["fmt", "--migrate", "--check"], &dir);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert!(o.stdout.is_empty());
    let o = zex(&["fmt", "--migrate", "."], &dir);
    assert_eq!(o.status.code(), Some(0));
    assert_eq!(snapshot(&dir), after);
}

#[test]
fn markdown_and_zexs() {
    let dir = scratch("md");
    let md = "# Notes\n\nlet it be: fn\n\n```zex\nfn main() -> int {\n    let xs: List<int> = []\n    0\n}\n```\n\n```zex\nlet x = 1 => 2\n```\n\n```rust\nfn f() -> i32 { 1 }\n```\n";
    let zexs = "//# 01_a\n//! E0728 2:5\nfn f() -> List<int> { [] }\n//# 02_b\n//> 3\nfn main() {\n    let x = 3\n    print(x)\n}\n";
    fs::write(dir.join("a.md"), md).unwrap();
    fs::write(dir.join("b.zexs"), zexs).unwrap();
    let o = zex(&["fmt", "--migrate", "a.md", "b.zexs"], &dir);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stderr));
    assert!(text(&o.stderr).contains("a.md:12: note: this block does not parse (13:1: [E"));
    let want_md = "# Notes\n\nlet it be: fn\n\n```zex\nfc main(): int {\n    fix xs: [int] = []\n    0\n}\n```\n\n```zex\nfix x = 1 -> 2\n```\n\n```rust\nfn f() -> i32 { 1 }\n```\n";
    assert_eq!(read(&dir.join("a.md")), want_md);
    let want_zexs = "//# 01_a\n//! E0728 2:5\nfc f(): [int] { [] }\n//# 02_b\n//> 3\nfc main() {\n    fix x = 3\n    print(x)\n}\n";
    assert_eq!(read(&dir.join("b.zexs")), want_zexs);
    let o = zex(&["fmt", "--migrate", "--check", "."], &dir);
    assert_eq!(o.status.code(), Some(0), "{}", text(&o.stdout));
}

#[test]
fn refusal_leaves_the_file() {
    let dir = scratch("refuse");
    let bad = "fn fc_() { }\nfn fc() { }\n";
    let good = "fn fc() { }\nfn main() { fc() }\n";
    fs::write(dir.join("bad.zex"), bad).unwrap();
    fs::write(dir.join("good.zex"), good).unwrap();
    let o = zex(&["fmt", "--migrate", "."], &dir);
    assert_eq!(o.status.code(), Some(1));
    let err = text(&o.stderr);
    assert!(
        err.contains("error: ./bad.zex:1:4: `fc` is a keyword now"),
        "{err}"
    );
    assert!(err.contains("./good.zex:1:4: renamed fc to fc_"), "{err}");
    assert!(err.contains("./good.zex:2:13: renamed fc to fc_"), "{err}");
    assert_eq!(read(&dir.join("bad.zex")), bad);
    assert_eq!(
        read(&dir.join("good.zex")),
        "fc fc_() { }\nfc main() { fc_() }\n"
    );
    // No temporary file is left behind.
    assert_eq!(snapshot(&dir).len(), 2);
}

#[test]
fn what_is_walked() {
    let dir = scratch("walk");
    let src = "fn main() { }\n";
    for d in ["sub/deep", "target", ".hidden"] {
        fs::create_dir_all(dir.join(d)).unwrap();
    }
    for f in [
        "a.zex",
        "sub/deep/b.zex",
        "target/c.zex",
        ".hidden/d.zex",
        ".e.zex",
        "f.txt",
    ] {
        fs::write(dir.join(f), src).unwrap();
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(dir.join("a.zex"), dir.join("sub/link.zex")).unwrap();
    let o = zex(&["fmt", "--migrate", "--check"], &dir);
    assert_eq!(o.status.code(), Some(1));
    assert_eq!(text(&o.stdout), "./a.zex\n./sub/deep/b.zex\n");
    // A file named on the command line must be Zex or Markdown and not a link.
    let o = zex(&["fmt", "--migrate", "f.txt"], &dir);
    assert_eq!(o.status.code(), Some(1));
    #[cfg(unix)]
    {
        let o = zex(&["fmt", "--migrate", "sub/link.zex"], &dir);
        assert_eq!(o.status.code(), Some(1));
        assert!(text(&o.stderr).contains("symbolic link"));
    }
    assert_eq!(read(&dir.join("target/c.zex")), src);
}

#[test]
fn fmt_without_migrate_says_what_is_old() {
    let dir = scratch("plain");
    fs::write(dir.join("a.zex"), "fn main() { }\n").unwrap();
    let o = zex(&["fmt", "a.zex"], &dir);
    assert_eq!(o.status.code(), Some(2));
    assert!(text(&o.stderr).contains("error[E0216]"));
    let o = zex(&["fmt", "--migrate", "--bogus"], &dir);
    assert_eq!(o.status.code(), Some(2));
    let o = zex(&["fmt", "--migrate", "--edits"], &dir);
    assert_eq!(o.status.code(), Some(2));
    assert_eq!(read(&dir.join("a.zex")), "fn main() { }\n");
}

#[cfg(unix)]
#[test]
fn a_link_with_a_slash_is_not_walked() {
    let dir = scratch("slash");
    fs::create_dir_all(dir.join("real")).unwrap();
    fs::write(dir.join("real/a.zex"), "fn main() { }\n").unwrap();
    std::os::unix::fs::symlink(dir.join("real"), dir.join("link")).unwrap();
    for arg in ["link/", "link//", "link"] {
        let o = zex(&["fmt", "--migrate", arg], &dir);
        assert_eq!(o.status.code(), Some(1), "{arg}");
        assert!(text(&o.stderr).contains("symbolic link"), "{arg}");
    }
    assert_eq!(read(&dir.join("real/a.zex")), "fn main() { }\n");
}

/// File names from a repository may contain control characters that move the
/// cursor or reverse the text direction. The terminal gets a visible character in
/// their place, whether the file is changed, rejected or renamed in, and in
/// errors, like everywhere else in zex.
#[test]
fn names_are_shown_without_control_characters() {
    let dir = scratch("names");
    let bad = ["a\u{1b}[2Jb", "c\u{202e}d", "e\rf"];
    for (i, n) in bad.iter().enumerate() {
        let d = dir.join(n);
        fs::create_dir_all(&d).unwrap();
        // Changed, with a rename (`fc` is a keyword now), and rejected.
        fs::write(
            d.join(format!("{n}{i}.zex")),
            "fn fc() { }\nfn main() { fc() }\n",
        )
        .unwrap();
        fs::write(d.join(format!("{n}x.zex")), "fn fc_() { }\nfn fc() { }\n").unwrap();
        fs::write(d.join(format!("{n}.txt")), "").unwrap();
    }
    let edits = dir.join("edits.tsv");
    let mut said = String::new();
    for args in [
        vec!["fmt", "--migrate", "--check", "."],
        vec!["fmt", "--migrate", "--edits", edits.to_str().unwrap(), "."],
        vec!["fmt", "--migrate", &format!("{}/{}.txt", bad[0], bad[0])],
        vec!["fmt", "--migrate", &format!("{}/missing", bad[1])],
    ] {
        let o = zex(&args, &dir);
        said += &text(&o.stdout);
        said += &text(&o.stderr);
    }
    for c in ['\u{1b}', '\u{202e}', '\r'] {
        assert!(!said.contains(c), "{c:?} in {said:?}");
    }
    for part in [
        "renamed fc to fc_",
        "not a .zex",
        "refused",
        "a\u{fffd}[2Jb",
    ] {
        assert!(said.contains(part), "{part}: {said}");
    }
    assert!(said.contains("c\u{fffd}d"), "{said}");
}
