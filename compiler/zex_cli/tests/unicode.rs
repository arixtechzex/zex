//! `lib/core/unicode.zex` contains the tables for the Unicode version of this Rust toolchain, so
//! that native programs and the interpreter agree. A different Rust version may come with a
//! different Unicode, and then there is nothing to compare.
//! `ZEX_UPDATE_UNICODE=1 cargo test --test unicode` regenerates the file.

use std::fmt::Write;
use zex_guard::Guarded;

mod common;

fn all() -> impl Iterator<Item = char> {
    (0u32..=0x10FFFF).filter_map(char::from_u32)
}

/// The boundaries of the ranges of characters for which `f` holds: `from`,
/// `to` (exclusive), and so on.
fn runs(f: impl Fn(char) -> bool) -> Vec<u32> {
    let mut out: Vec<u32> = Vec::new();
    for c in all().filter(|c| f(*c)) {
        let c = c as u32;
        match out.last_mut() {
            Some(e) if *e == c => *e += 1,
            _ => out.extend([c, c + 1]),
        }
    }
    out
}

/// Three numbers per range: the first character, with the lowest bit set if only every second
/// one is meant; the last character; and what the first one maps to. The others map to the
/// characters after it, one for one.
fn mapping(f: impl Fn(char) -> Option<char>) -> Vec<u32> {
    let mut out: Vec<(u32, u32, u32, u32)> = Vec::new(); // from, last, to, step (0: not known)
    for c in all() {
        let Some(d) = f(c).filter(|d| *d != c) else {
            continue;
        };
        let (c, d) = (c as u32, d as u32);
        if let Some((from, last, to, step)) = out.last_mut() {
            let by = c - *last;
            if (*step == by || (*step == 0 && by <= 2)) && d.wrapping_sub(*to) == c - *from {
                *step = by;
                *last = c;
                continue;
            }
        }
        out.push((c, c, d, 0));
    }
    out.iter()
        .flat_map(|(from, last, to, step)| [from * 2 + u32::from(*step == 2), *last, *to])
        .collect()
}

fn single(mut it: impl Iterator<Item = char>) -> Option<char> {
    it.next().filter(|_| it.next().is_none())
}

/// The characters that map to two or three, together with those.
fn many(f: impl Fn(char) -> Vec<char>) -> Vec<u32> {
    let mut out = Vec::new();
    for c in all() {
        let v = f(c);
        if v.len() > 1 {
            out.push(c as u32);
            out.extend((0..3).map(|i| v.get(i).map_or(0, |c| *c as u32)));
        }
    }
    out
}

fn table(out: &mut String, doc: &str, name: &str, v: &[u32]) {
    let _ = write!(out, "\n/// {doc}\nstatic {name}: [u32; {}] = [", v.len());
    for (i, x) in v.iter().enumerate() {
        let sep = if i % 12 == 0 { "\n    " } else { " " };
        let _ = write!(out, "{sep}{x},");
    }
    out.push_str("\n]\n");
}

/// The version line in the file, for this toolchain's Unicode version.
fn version() -> String {
    let (a, b, c) = char::UNICODE_VERSION;
    format!("// Unicode {a}.{b}.{c}\n")
}

/// Whether the file was generated with this toolchain's Unicode version.
fn comparable(file: &str) -> bool {
    let same = file.contains(&version());
    if !same {
        let of_rust = version();
        eprintln!("not compared: this Rust knows {}", of_rust[3..].trim_end());
    }
    same
}

fn file() -> std::path::PathBuf {
    common::gate_env();
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib/core/unicode.zex")
}

fn generated() -> String {
    // Rust doesn't expose what counts as the end of a word, which decides whether `Σ` becomes
    // `ς`. We derive it from `Σ` itself. An ignored character leaves `ς` at the end and has no
    // effect before a letter, while a letter after `Σ` gives `σ`.
    let final_sigma = |s: String| s.to_lowercase().starts_with("aς");
    let passed = |c: char| final_sigma(format!("aΣ{c}")) && !final_sigma(format!("aΣ{c}a"));
    let cased = |c: char| !final_sigma(format!("aΣ{c}"));
    let mut o = String::from(
        "// The Unicode tables of the text methods. Made by compiler/zex_cli/tests/unicode.rs.\n",
    );
    let runs_doc = "Where the runs of them begin and end.";
    table(
        &mut o,
        &format!("Letters. {runs_doc}"),
        "ALPHA",
        &runs(|c| c.is_alphabetic()),
    );
    table(
        &mut o,
        "Letters with another form that is one character: the first of a run times two, plus one\n\
         /// when only every second one is meant; the last one; what the first one becomes.",
        "UPPER",
        &mapping(|c| single(c.to_uppercase())),
    );
    table(
        &mut o,
        "The same for small letters.",
        "LOWER",
        &mapping(|c| single(c.to_lowercase())),
    );
    table(
        &mut o,
        "Letters whose capital form is two or three characters, with those.",
        "UPPER_MANY",
        &many(|c| c.to_uppercase().collect()),
    );
    table(
        &mut o,
        &format!("Characters inside a word that are no letters. {runs_doc}"),
        "PASSED",
        &runs(passed),
    );
    table(
        &mut o,
        &format!("Capital and small letters. {runs_doc}"),
        "CASED",
        &runs(cased),
    );
    o
}

#[test]
fn unicode_tables() {
    let path = file();
    let file = std::fs::read_to_string(&path).unwrap_or_default();
    let (code, _) = file.split_once("// -- tables").unwrap_or((&file, ""));
    let want = format!("{code}// -- tables\n{}{}", version(), generated());
    if common::rewrites("ZEX_UPDATE_UNICODE") {
        std::fs::write(&path, want).expect("written");
    } else if comparable(&file) {
        assert!(
            file == want,
            "lib/core/unicode.zex is not what this Rust knows; run with ZEX_UPDATE_UNICODE=1"
        );
    }
    // The only character whose lowercase form is longer than one character.
    let v = many(|c| c.to_lowercase().collect());
    assert_eq!(v, [0x130, 0x69, 0x307, 0]);
}

/// Runs every character through the native text methods, in a program
/// that prints the results.
const PROGRAM: &str = r#"
fc main() {
    loop n in 0..0x110000 {
        fix c = n.to_char() else { continue }
        fix s = "{c}"
        var what = ""
        if c.is_alpha() { what = "{what}a" }
        if c.is_whitespace() { what = "{what}s" }
        if c.to_upper() != c { what = "{what} {c.to_upper().to_int()}" }
        if c.to_lower() != c { what = "{what} {c.to_lower().to_int()}" }
        if s.to_upper() != s { what = "{what} {s.to_upper()}" }
        if s.to_lower() != s { what = "{what} {s.to_lower()}" }
        fix t = "aΣ{c}"
        if t.to_lower().slice(1, 3) == "ς" { what = "{what}f" }
        if "{t}a".to_lower().slice(1, 3) == "ς" { what = "{what}g" }
        if "{c}Σ".to_lower().ends_with("ς") { what = "{what}h" }
        if what != "fg" { print("{n}{what}") }
    }
}
"#;

fn expected() -> String {
    let mut out = String::new();
    for c in all() {
        let s = c.to_string();
        let mut w = String::new();
        let one = |x: Option<char>| x.filter(|x| *x != c).map(|x| format!(" {}", x as u32));
        w.push_str(if c.is_alphabetic() { "a" } else { "" });
        w.push_str(if c.is_whitespace() { "s" } else { "" });
        w.push_str(&one(single(c.to_uppercase())).unwrap_or_default());
        w.push_str(&one(single(c.to_lowercase())).unwrap_or_default());
        for t in [s.to_uppercase(), s.to_lowercase()] {
            if t != s {
                w.push_str(&format!(" {t}"));
            }
        }
        let t = format!("aΣ{c}");
        for (is, flag) in [
            (t.to_lowercase().starts_with("aς"), "f"),
            (format!("{t}a").to_lowercase().starts_with("aς"), "g"),
            (format!("{c}Σ").to_lowercase().ends_with('ς'), "h"),
        ] {
            w.push_str(if is { flag } else { "" });
        }
        if w != "fg" {
            let _ = writeln!(out, "{}{w}", c as u32);
        }
    }
    out
}

#[test]
fn unicode_native() {
    if !comparable(&std::fs::read_to_string(file()).unwrap_or_default()) {
        return;
    }
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("unicode");
    std::fs::create_dir_all(&dir).expect("a directory");
    let file = dir.join("all.zex");
    std::fs::write(&file, PROGRAM).expect("written");
    let built = std::process::Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["build", "--release"])
        .arg(&file)
        .env("ZEX_TARGET_DIR", &dir)
        .guarded()
        .expect("zex runs");
    let err = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{err}");
    let exe = String::from_utf8_lossy(&built.stdout).trim().to_string();
    let out = std::process::Command::new(exe).guarded().expect("it runs");
    let got = String::from_utf8_lossy(&out.stdout);
    let want = expected();
    for (g, w) in got.lines().zip(want.lines()) {
        assert_eq!(g, w);
    }
    assert_eq!(got.len(), want.len());
}
