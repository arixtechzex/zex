//! Tries 20,000 variants each of a `zex.toml` with dependencies and of a `zex.lock`. None may
//! cause a panic or take longer than a second.

mod common;

use std::fs;
use std::path::Path;
use std::time::{Duration, Instant};

use common::*;
use zex_pkg::{Add, Options};
use zex_syntax::{manifest, Diags, SourceMap};

const VARIANTS: u64 = 20_000;

/// A random number generator with a fixed sequence.
struct Random(u64);

impl Random {
    fn next(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % below.max(1)
    }

    fn of<'a>(&mut self, all: &[&'a str]) -> &'a str {
        all[self.next(all.len())]
    }
}

const PIECES: &[&str] = &[
    "[",
    "]",
    "[[",
    "]]",
    "{",
    "}",
    "=",
    ",",
    ".",
    "#",
    "\"",
    "'",
    "\"\"\"",
    "\\",
    "\\u{1F600}",
    "\\u{110000}",
    "\n",
    "\r\n",
    "\r",
    "\t",
    "\0",
    "\u{feff}",
    "\u{202e}",
    "é",
    "a",
    "a.b.c = 1\n",
    "-1",
    "0",
    "99999999999999999999",
    "4294967295",
    "4294967296",
    "1_0",
    "0x7f",
    "true",
    "false",
    "git",
    "tag",
    "rev",
    "path",
    "features",
    "optional",
    "default",
    "dep:",
    "dep:a",
    "a/x",
    "a/",
    "/",
    "..",
    "../",
    "../a",
    "../b",
    ".",
    "~",
    "[dependencies]\n",
    "[dev-dependencies]\n",
    "[features]\n",
    "[workspace]\n",
    "[package]\n",
    "[\"a 1\"]\n",
    "[\"b 0\"]\n",
    "a 1",
    "b 0",
    "a 4294967295",
    "v1.0.0",
    "v4294967295.4294967295.4294967295",
    "1.0.0",
    "sha256:",
    "https://example.com/",
    "https://u:p@x/",
    "ssh://",
    "git@x:y",
    "--upload-pack=x",
    "vendor = true\n",
    "lock = 1\n",
    "lock = 2\n",
];

/// `seed` with a few random changes.
fn variant(seed: &str, r: &mut Random) -> Vec<u8> {
    let mut b = seed.as_bytes().to_vec();
    for _ in 0..1 + r.next(4) * r.next(2) {
        let (i, j) = (r.next(b.len() + 1), r.next(b.len() + 1));
        let (i, j) = (i.min(j), i.max(j));
        match r.next(8) {
            0 => drop(b.drain(i..j.min(i + 40))),
            1 if i < b.len() => b[i] ^= 1 << r.next(8),
            2 => {
                let p = r.of(PIECES);
                // Very deep or long ones are rare, but they do occur.
                let most = if r.next(50) == 0 { 20_000 } else { 3 };
                let p = p.repeat(1 + r.next(most));
                b.splice(i..i, p.into_bytes());
            }
            3 => {
                let p = r.of(PIECES).bytes();
                b.splice(i..j.min(i + 8), p);
            }
            // Copies a piece of the file elsewhere, once or many times.
            4 | 5 => {
                let part = b[i..j.min(i + 200)].to_vec();
                let n = if r.next(50) == 0 { 300 } else { 1 };
                let at = r.next(b.len() + 1);
                b.splice(at..at, part.repeat(n));
            }
            6 => b.truncate(j),
            // Swaps two lines.
            _ => {
                let mut lines: Vec<&[u8]> = b.split(|c| *c == b'\n').collect();
                let (i, j) = (r.next(lines.len()), r.next(lines.len()));
                lines.swap(i, j);
                b = lines.join(&b'\n');
            }
        }
    }
    b
}

/// Runs `f` on each variant. A slow one gets two more tries, since the machine
/// may be busy with other things.
fn each(seeds: &[String], seed: u64, f: impl Fn(&[u8]) -> bool) {
    let mut r = Random(seed);
    let (mut worst, mut good) = (Duration::ZERO, 0);
    for i in 0..VARIANTS {
        let text = variant(&seeds[i as usize % seeds.len()], &mut r);
        let mut least = Duration::MAX;
        for n in 0..3 {
            let t = Instant::now();
            let ok = f(&text);
            least = least.min(t.elapsed());
            good += u64::from(ok && n == 0);
            if least < Duration::from_secs(1) {
                break;
            }
        }
        let text = String::from_utf8_lossy(&text);
        assert!(least < Duration::from_secs(1), "{least:?} for\n{text}");
        worst = worst.max(least);
    }
    println!("{good} of {VARIANTS} were accepted, the slowest took {worst:?}");
    // Otherwise we'd be testing little more than the parser.
    assert!(good > VARIANTS / 100, "{good}");
}

/// A package with two path dependencies and two from repositories, which are in
/// the cache and in `vendor/`.
fn world(d: &Path, o: &Options) -> std::path::PathBuf {
    let top = d.join("top");
    package(&d.join("p"), "p", "1.2.3", "[features]\nx = []\n");
    let q = "[dependencies]\np = { path = \"../p\" }\n";
    package(&d.join("q"), "q", "0.1.0", q);
    let b = d.join("b");
    package(&b, "b", "0.1.0", "[features]\nx = []\n");
    commit(&b, Some("v0.1.0"));
    let a = d.join("a");
    let needs = format!(
        "[dependencies]\nb = {{ git = \"{}\", tag = \"v0.1.0\" }}\n",
        url(&b)
    );
    package(&a, "a", "1.0.0", &needs);
    commit(&a, Some("v1.0.0"));
    let all = format!(
        "[dependencies]\n\
         a = {{ git = \"{}\", tag = \"v1.0.0\" }}\n\
         q = {{ path = \"../q\", optional = true }}\n\n\
         [dependencies.p]\npath = \"../p\"\nfeatures = [\"x\"]\n\n\
         [dev-dependencies]\nb = {{ git = \"{}\", tag = \"v0.1.0\" }}\n\n\
         [features]\ndefault = [\"y\"]\ny = [\"dep:q\", \"p/x\"]\n",
        url(&a),
        url(&b)
    );
    package(&top, "top", "1.0.0", &all);
    good(told(|out| zex_pkg::update(&top, None, &[], o, out)));
    top
}

#[test]
fn variants_of_zex_toml() {
    let d = dir();
    let o = options(&d);
    let top = world(&d.0, &o);
    let seed = fs::read_to_string(top.join("zex.toml")).unwrap();
    let lock = fs::read_to_string(top.join("zex.lock")).unwrap();
    let off = Options { offline: true, ..o };
    let file = top.join("zex.toml");
    each(&[seed], 0x2545_f491_4f6c_dd1d, |b| {
        let text = String::from_utf8_lossy(b).into_owned();
        let mut sm = SourceMap::new();
        let mut diags = Diags::default();
        let m = manifest::read(&text, sm.add("zex.toml".into(), text.clone()), &mut diags);
        let ok = !diags.has_errors();
        diags.list().iter().for_each(|e| drop(e.render(&sm)));
        let built = ok && zex_pkg::resolve(&top, &m, true, &off).map_err(said).is_ok();
        // The commands edit the file and check their own result.
        fs::write(&file, b).unwrap();
        let _ = told(|out| zex_pkg::remove(&top, "p", &[], &off, out));
        fs::write(&file, b).unwrap();
        let a = Add {
            from: d.0.join("q").display().to_string(),
            is_path: true,
            ..Add::default()
        };
        let _ = told(|out| zex_pkg::add(&top, &a, &off, out));
        fs::write(top.join("zex.lock"), &lock).unwrap();
        built
    });
}

#[test]
fn variants_of_zex_lock() {
    let d = dir();
    let o = options(&d);
    let top = world(&d.0, &o);
    let file = top.join("zex.lock");
    let cached = fs::read_to_string(&file).unwrap();
    good(told(|out| zex_pkg::vendor(&top, false, &o, out)));
    let vendored = fs::read_to_string(&file).unwrap();
    let want = graph(&good(resolve(&top, true, &o)));
    let off = Options { offline: true, ..o };
    each(&[cached, vendored], 0x9e37_79b9_7f4a_7c15, |b| {
        fs::write(&file, b).unwrap();
        if let Ok(text) = std::str::from_utf8(b) {
            if let Ok(l) = zex_pkg::lock::read(text, Default::default()) {
                let again = zex_pkg::lock::read(&l.write(), Default::default());
                assert!(again == Ok(l), "{text}");
            }
        }
        let _ = told(|out| zex_pkg::vendor(&top, true, &off, out));
        // Whatever the file says, we build exactly this or nothing.
        match resolve(&top, true, &off) {
            Ok(r) => assert_eq!(graph(&r), want),
            Err(_) => return false,
        }
        let exact = Options {
            locked: true,
            ..off.clone()
        };
        let _ = resolve(&top, true, &exact);
        true
    });
}
