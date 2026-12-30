//! What holds for any file, tried on those of the repository.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
use std::time::{Duration, Instant};

use zex_syntax::token::{Tok, Token};

use crate::check::Meaning;
use crate::{format, Parsed, Refused};

fn big_stack(f: impl FnOnce() + Send + 'static) {
    let t = std::thread::Builder::new().stack_size(512 << 20);
    t.spawn(f).unwrap().join().unwrap()
}

fn zex_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let p = e.path();
        match p.is_dir() {
            true if !p.ends_with("target") => zex_files(&p, out),
            false if p.extension().is_some_and(|x| x == "zex") => out.push(p),
            _ => {}
        }
    }
}

/// The files that are there to be compiled, with their texts.
fn corpus() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for d in [
        "lib",
        "tests/run",
        "tests/native",
        "tests/zir_borrow",
        "bench/zex",
        "examples",
    ] {
        zex_files(&root.join(d), &mut files);
    }
    files.sort();
    assert!(files.len() > 300, "{} files", files.len());
    let read = |p: PathBuf| {
        (
            p.display().to_string(),
            std::fs::read_to_string(&p).unwrap(),
        )
    };
    let mut all: Vec<_> = files.into_iter().map(read).collect();
    all.extend(attacks(&root.join("tests/attack")));
    all
}

/// The programs of `tests/attack`, many in one file, but for those that stop at
/// the parser.
fn attacks(dir: &Path) -> Vec<(String, String)> {
    let mut all = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        let text = std::fs::read_to_string(&p).unwrap();
        for part in text.split("//# ").skip(1) {
            let (name, text) = part.split_once('\n').unwrap();
            all.push((format!("{}/{name}", p.display()), text.to_string()));
        }
    }
    let count = all.len();
    all.retain(|a| !Parsed::new(&a.1).diags.has_errors());
    assert!(
        all.len() > 1000 && all.len() + 20 > count,
        "{count} attacks"
    );
    all.sort();
    all
}

/// The text after one round, without the checks; none if it has an error.
fn once(text: &str) -> Option<Result<String, String>> {
    let p = Parsed::new(text);
    (!p.diags.has_errors()).then(|| p.laid_out(text))
}

/// The layout does not depend on the one before: the second round of `format`
/// is only there to see that.
#[test]
fn one_round_is_enough() {
    big_stack(|| {
        for (name, text) in corpus() {
            let first = once(&text).expect(&name).expect(&name);
            let second = once(&first).expect(&name).expect(&name);
            assert_eq!(first, second, "{name}");
        }
    });
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// Lines and comments where nobody puts them. What still parses is formatted,
/// and the checks find nothing.
#[test]
fn comments_and_lines_anywhere() {
    const PARTS: [&str; 8] = [
        " /* in */ ",
        " // end\n",
        "\n// alone\n",
        "\n\n// after a blank\n\n",
        "\n/* two\n   lines */\n",
        "\n",
        "\n\n\n",
        " /* a */ /* b */ // c\n",
    ];
    big_stack(|| {
        let (mut r, mut tried, mut bad) = (Rng(88172645463325252), 0, Vec::new());
        for (name, text) in corpus() {
            // The big tables take long, and have nothing else in them.
            if text.len() > 30_000 {
                continue;
            }
            let toks = Parsed::new(&text).toks;
            for _ in 0..rounds() {
                let mut at: Vec<usize> = (0..1 + r.below(4)).map(|_| r.below(toks.len())).collect();
                at.sort_unstable();
                let mut new = text.clone();
                for i in at.into_iter().rev() {
                    let part = PARTS[r.below(PARTS.len())];
                    new.insert_str(toks[i].span.lo as usize, part);
                }
                match format(&name, &new) {
                    Ok(_) => tried += 1,
                    Err(Refused::Syntax(..)) => {}
                    Err(Refused::Internal(why)) => bad.push((name.clone(), why, new)),
                }
            }
        }
        if let Ok(dir) = std::env::var("ZEX_FMT_BAD") {
            for (i, (_, _, text)) in bad.iter().enumerate() {
                std::fs::write(format!("{dir}/{i}.zex"), text).unwrap();
            }
        }
        let said: Vec<String> = bad.iter().map(|(n, w, _)| format!("{n}: {w}")).collect();
        assert!(
            bad.is_empty(),
            "{} of {tried}:\n{}",
            bad.len(),
            said.join("\n")
        );
        assert!(tried > 1000, "only {tried} texts");
    });
}

fn rounds() -> usize {
    from_env("ZEX_FMT_ROUNDS", 20)
}

fn from_env(name: &str, otherwise: usize) -> usize {
    let n = std::env::var(name).ok();
    n.and_then(|n| n.parse().ok()).unwrap_or(otherwise)
}

const BYTES: &[u8] = b" \n\t\r\\\"'`{}()[]<>/*+-=!?.,;:@#_0aZ~\xc3\0";

/// A text with a few things done to it that a person or an attacker might do.
fn broken(r: &mut Rng, text: &str, other: &str) -> String {
    let mut b = text.as_bytes().to_vec();
    for _ in 0..1 + r.below(2) * r.below(3) {
        let now = String::from_utf8_lossy(&b).into_owned();
        b = now.clone().into_bytes();
        let toks = Parsed::new(&now).toks;
        let place = |i: usize| toks[i].span.lo as usize..toks[i].span.hi as usize;
        let (i, j) = (r.below(toks.len()), r.below(toks.len()));
        let (i, j) = (i.min(j), i.max(j));
        // Near to one another, what is between them is more often a whole.
        let j = if r.below(2) == 0 {
            j
        } else {
            (i + 1 + r.below(12)).min(toks.len() - 1)
        };
        // Something of the same kind often makes sense there too.
        let kind = std::mem::discriminant(&toks[i].tok);
        let alike = |t: &Token| std::mem::discriminant(&t.tok) == kind;
        let j = match toks[i + 1..].iter().position(alike) {
            Some(n) if r.below(3) > 0 => i + 1 + n,
            _ => j,
        };
        let (pi, pj) = (place(i), place(j));
        let at = r.below(now.len());
        let (ti, tj) = (&now[pi.clone()], &now[pj.clone()]);
        match r.below(12) {
            0 => drop(b.splice(pi, [])),
            1 => drop(b.splice(pi.clone(), format!("{ti} {ti}").into_bytes())),
            2 if i < j => {
                let new = [tj, &now[pi.end..pj.start], ti].concat();
                b.splice(pi.start..pj.end, new.into_bytes());
            }
            3 => drop(b.splice(pi, tj.bytes())),
            4 => drop(b.splice(pi.start..pj.end.max(pi.start), [])),
            5 => {
                let part = &now[pi.start..pj.end.max(pi.start)];
                b.splice(pi.start..pi.start, format!("{part} ").into_bytes());
            }
            6 => {
                // Lines that end where they did not, or go on.
                let lines = toks.iter().filter(|t| t.tok == Tok::Newline);
                if let Some(t) = lines.clone().nth(r.below(lines.count())) {
                    b.splice(t.span.lo as usize..t.span.hi as usize, *b" ");
                }
            }
            7 => drop(b.splice(pi.start..pi.start, *b"\n")),
            8 => {
                // Something of another file.
                let toks = Parsed::new(other).toks;
                let (k, n) = (r.below(toks.len()), r.below(20));
                let end = toks[(k + n).min(toks.len() - 1)].span.hi as usize;
                let part = &other[(toks[k].span.lo as usize).min(end)..end];
                b.splice(pi.start..pi.start, format!(" {part} ").into_bytes());
            }
            9 => b[at] = BYTES[r.below(BYTES.len())],
            10 => drop(b.remove(at)),
            _ => {
                let end = (at + r.below(200)).min(b.len());
                let part = b[at..end].to_vec();
                b.splice(at..at, part);
            }
        }
        if b.is_empty() {
            break;
        }
    }
    String::from_utf8_lossy(&b).into_owned()
}

/// Whatever the text is: no panic, no other meaning, and the second time
/// nothing changes. `ZEX_FMT_FUZZ=20000` is the whole of it.
#[test]
fn whatever_the_text_is() {
    let all = from_env("ZEX_FMT_FUZZ", 2000);
    let mut files = corpus();
    files.retain(|f| f.1.len() < 12_000 && !f.1.is_empty());
    let next = AtomicUsize::new(0);
    let work = || {
        let (mut good, mut slow, mut bad) = (0, Duration::ZERO, Vec::new());
        loop {
            let n = next.fetch_add(1, Relaxed);
            if n >= all {
                return (good, slow, bad);
            }
            // The number alone says what is tried.
            let mut r = Rng(88172645463325252 ^ (n as u64 + 1).wrapping_mul(0x9E3779B97F4A7C15));
            let (name, text) = &files[r.below(files.len())];
            let other = &files[r.below(files.len())].1;
            let new = broken(&mut r, text, other);
            let start = Instant::now();
            match std::panic::catch_unwind(|| right(&new)) {
                Ok(Ok(formatted)) => good += formatted as usize,
                Ok(Err(why)) => bad.push((format!("{n} ({name}): {why}"), new)),
                Err(_) => bad.push((format!("{n} ({name}): a panic"), new)),
            }
            slow = slow.max(start.elapsed());
        }
    };
    let (mut good, mut slow, mut bad) = (0, Duration::ZERO, Vec::new());
    std::thread::scope(|s| {
        let spawn = |_| {
            let t = std::thread::Builder::new().stack_size(512 << 20);
            t.spawn_scoped(s, work).unwrap()
        };
        for t in (0..4).map(spawn).collect::<Vec<_>>() {
            let (g, t, b) = t.join().unwrap();
            (good, slow) = (good + g, slow.max(t));
            bad.extend(b);
        }
    });
    if let Ok(dir) = std::env::var("ZEX_FMT_BAD") {
        for (i, (_, text)) in bad.iter().enumerate() {
            std::fs::write(format!("{dir}/fuzz{i}.zex"), text).unwrap();
        }
    }
    println!("{good} of {all} without an error of syntax, the slowest {slow:?}");
    let said: Vec<&str> = bad.iter().map(|b| b.0.as_str()).collect();
    assert!(
        bad.is_empty(),
        "{} of {all}:\n{}",
        bad.len(),
        said.join("\n")
    );
    assert!(good > all / 20, "only {good} of {all} without an error");
    assert!(slow < Duration::from_secs(20), "{slow:?}");
}

/// Whether the text was formatted, and not refused for an error of its own.
fn right(text: &str) -> Result<bool, String> {
    let new = match format("t", text) {
        Ok(new) => new,
        Err(Refused::Syntax(..)) => return Ok(false),
        Err(Refused::Internal(why)) => return Err(why),
    };
    // Not only because `format` says so. The types that are written short have
    // other words, and the same tree.
    let short = crate::short_types(text);
    if short.is_some() && Parsed::new(text).tree() != Parsed::new(&new).tree() {
        return Err("a type is another one".into());
    }
    if let Some(what) = differ(short.as_deref().unwrap_or(text), &new) {
        return Err(what.into());
    }
    match format("t", &new) {
        Ok(again) if again == new => Ok(true),
        _ => Err("it changes again".into()),
    }
}

impl Parsed {
    /// The tree without its places and the numbers of its nodes.
    fn tree(&self) -> Vec<String> {
        let plain = |i: &zex_syntax::ast::Item| {
            let s = format!("{:?}", i.kind);
            let digits = |c: char| c.is_ascii_digit();
            let parts = s.split("span: ").map(|p| p.trim_start_matches(digits));
            let parts = parts.map(|p| p.trim_start_matches("..").trim_start_matches(digits));
            let s = parts.collect::<Vec<_>>().join("");
            let ids = s.split("NodeId(").map(|p| p.trim_start_matches(digits));
            ids.collect::<Vec<_>>().join("")
        };
        self.module.items.iter().map(plain).collect()
    }
}

/// `[T]` and `{K: V}` are written for the long forms, where they can be.
#[test]
fn types_are_written_short() {
    for (a, b) in [
        ("type A = List< int >", "type A = [int]"),
        (
            "type A = Map<str,List<Map<int, B<C, D>>>>",
            "type A = {str: [{int: B<C, D>}]}",
        ),
        (
            "type A = Map<fc(int), List<u8>>",
            "type A = Map<fc(int), [u8]>",
        ),
        ("type A = { (fc(int)) :str}", "type A = {(fc(int)): str}"),
        ("type A = (( fc(int) ))! E", "type A = ((fc(int))) ! E"),
        ("fc f(a:List<int>) ! E{}", "fc f(a: [int]) ! E {}"),
        ("fc f() !{}", "fc f() ! {}"),
        ("fc f():Map<int,int>{g()}", "fc f(): {int: int} { g() }"),
        ("fc f():int!{g()}", "fc f(): int! { g() }"),
        // Values have no short form, and what is in a text has one.
        ("const A = List<int>()", "const A = List<int>()"),
        (
            "const A = \"{f(x as List<int>)} List<int>\"",
            "const A = \"{f(x as [int])} List<int>\"",
        ),
        // Comments stay where they are.
        ("type A = List</* c */ int>", "type A = [/* c */ int]"),
    ] {
        match format("t", a) {
            Ok(got) => assert_eq!(got, format!("{b}\n"), "{a}"),
            Err(_) => panic!("{a}"),
        }
        assert_eq!(right(a), Ok(true), "{a}");
    }
}

/// What the checks would say if one text were the result for the other.
fn differ(a: &str, b: &str) -> Option<&'static str> {
    let (pa, pb) = (Parsed::new(a), Parsed::new(b));
    assert!(!pa.diags.has_errors() && !pb.diags.has_errors(), "{a} {b}");
    Meaning::of(&pa.file(a)).differs(&Meaning::of(&pb.file(b)))
}

/// The checks must see what a formatter could do wrong.
#[test]
fn the_checks_see_a_change() {
    let tree = Some("the tree is another one");
    let words = Some("the words are others");
    let comments = Some("the comments are others");
    for (a, b, want) in [
        ("fc f() { a(b, c) }", "fc f() {\n    a(b, c,);\n}", None),
        ("fc f() { a(b, c) }", "fc f() { a(c, b) }", tree),
        ("fc f() { a }", "pub fc f() { a }", tree),
        ("fc f() { a }", "@cold fc f() { a }", tree),
        ("fc f<T: A>() { }", "fc f<T>() { }", tree),
        ("const A = \"1..2\"", "const A = \"1..3\"", tree),
        ("const A = \"\\\"1..2\"", "const A = \"\\\"1..3\"", tree),
        ("const A = \"NodeId(1)\"", "const A = \"NodeId(2)\"", tree),
        (
            "const A = ('\"', 1, '\"')",
            "const A = ('\"', 2, '\"')",
            tree,
        ),
        (
            "const A = ('\\'', 1, '\\'')",
            "const A = ('\\'', 2, '\\'')",
            tree,
        ),
        ("const A = \"{a}\"", "const A = \"{b}\"", tree),
        ("const A = 1.5", "const A = 1.25", tree),
        ("const A = 1..2", "const A = 1..3", tree),
        ("const A = x.0.1", "const A = x.0.2", tree),
        ("const A = 0xFF", "const A = 255", words),
        ("const A = (1 * 2) + 3", "const A = 1 * 2 + 3", words),
        ("const A = \"a\"", "const A = r\"a\"", words),
        ("// a\nfc f() { }", "// b\nfc f() { }", comments),
        ("// a\nfc f() { }", "fc f() { }", comments),
        ("// a\n// b\nfc f() { }", "// b\n// a\nfc f() { }", comments),
        ("import a\nimport b", "import b\nimport a", None),
        ("import a\nimport b", "import b\nimport b", tree),
        ("import a\nimport b", "import a", tree),
        ("import a // a\nimport b", "import b\nimport a // a", None),
        (
            "import a\nfc f() { }\nimport b",
            "import b\nfc f() { }\nimport a",
            tree,
        ),
        ("fc f() { }\nfc g() { }", "fc g() { }\nfc f() { }", tree),
        (
            "extern \"C\" { fc f()\n fc g() }",
            "extern \"C\" { fc f() }\nextern \"C\" { fc g() }",
            words,
        ),
    ] {
        assert_eq!(differ(a, b), want, "{a} | {b}");
    }
}

#[test]
fn line_ends_and_the_mark_at_the_start() {
    let Ok(new) = format(
        "t",
        "\u{feff}// a\r\nfc f() {\r\n  g(\"\"\"\r\n  x\r\r\n  \"\"\")\r\n}",
    ) else {
        panic!("refused")
    };
    assert_eq!(new, "// a\nfc f() {\n    g(\"\"\"\n  x\n  \"\"\")\n}\n");
    assert!(matches!(format("t", ""), Ok(s) if s.is_empty()));
    assert!(matches!(format("t", "\n\n"), Ok(s) if s.is_empty()));
}

#[test]
fn an_error_of_syntax_is_the_one_of_the_compiler() {
    let Err(Refused::Syntax(sm, d)) = format("a.zex", "fc f() {\n  fix = 1\n}\n") else {
        panic!("not refused")
    };
    let said = d.list()[0].render(&sm);
    assert!(said.contains("--> a.zex:2:7"), "{said}");
}

/// As deep and as long as the parser takes it.
#[test]
fn what_is_very_deep_or_long() {
    let nested =
        |a: &'static str, b: &'static str, mid: &'static str, c: &'static str, d: &'static str| {
            move |n: usize| [a, &b.repeat(n), mid, &c.repeat(n), d].concat()
        };
    type Make = Box<dyn Fn(usize) -> String + Send>;
    let all: Vec<(&str, usize, Make)> = vec![
        (
            "blocks",
            2500,
            Box::new(nested("fc f() ", "{\n", "a", "\n}", "")),
        ),
        (
            "ifs",
            2500,
            Box::new(nested("fc f() {", "if a {\n", "a", "\n}", "}")),
        ),
        (
            "loops",
            2500,
            Box::new(nested("fc f() {", "loop x in y {\n", "a", "\n}", "}")),
        ),
        (
            "matches",
            2500,
            Box::new(nested("fc f() {", "match a { b -> ", "a", "}", "}")),
        ),
        (
            "closures",
            2500,
            Box::new(nested("fc f() {", "g(fc(x) {\n", "a", "\n})", "}")),
        ),
        (
            "parentheses",
            2500,
            Box::new(nested("const A = ", "(", "1", ")", "")),
        ),
        (
            "calls",
            2500,
            Box::new(nested("const A = ", "f(", "1", ")", "")),
        ),
        (
            "lists",
            2500,
            Box::new(nested("const A = ", "[", "1", "]", "")),
        ),
        (
            "indexes",
            2500,
            Box::new(nested("const A = ", "a[", "1", "]", "")),
        ),
        (
            "values",
            2500,
            Box::new(nested("const A = ", "P(x: ", "1", ")", "")),
        ),
        (
            "signs",
            2500,
            Box::new(nested("const A = ", "- ", "1", "", "")),
        ),
        (
            "types",
            2500,
            Box::new(nested("type A = ", "List<", "int", ">", "")),
        ),
        (
            "tuples",
            2500,
            Box::new(nested("type A = ", "(int, ", "int", ")", "")),
        ),
        (
            "functions",
            2500,
            Box::new(nested("type A = ", "fc(", "int", ")", "")),
        ),
        (
            "patterns",
            2500,
            Box::new(nested("fc f() { match a { ", "S(", "x", ")", " -> 1 } }")),
        ),
        (
            "strings",
            64,
            Box::new(nested("const A = ", "\"{f(", "1", ")}\"", "")),
        ),
        (
            "sum",
            10_010,
            Box::new(nested("const A = 1", " + a", "", "", "")),
        ),
        (
            "chain",
            10_010,
            Box::new(nested("const A = a", ".b()", "", "", "")),
        ),
        (
            "fields",
            10_010,
            Box::new(nested("const A = a", ".b", "", "", "")),
        ),
        (
            "else if",
            10_010,
            Box::new(nested(
                "fc f() { if a { 1 }",
                " else if a { 1 }",
                "",
                "",
                "}",
            )),
        ),
    ];
    big_stack(move || {
        for (name, most, make) in all {
            // The parser may count a level more than once.
            let (mut good, mut bad) = (0, most + 1);
            let parses = |n| !Parsed::new(&make(n)).diags.has_errors();
            assert!(parses(1), "{name}: {}", make(1));
            while bad - good > 1 {
                // Most often it is this one, and to try takes long.
                let n = match bad > most {
                    true => most,
                    false => (good + bad) / 2,
                };
                if parses(n) {
                    good = n
                } else {
                    bad = n
                }
            }
            assert!(good > most / 10, "{name}: only {good} deep");
            let start = Instant::now();
            let (mut n, mut r) = (good, right(&make(good)));
            while r == Ok(false) && n > 200 {
                // Each block is further in, and the result has a largest size.
                n /= 2;
                r = right(&make(n));
            }
            println!("{name}: {n} deep, {:?}", start.elapsed());
            assert_eq!(r, Ok(true), "{name}, {n} deep");
            // One more is an error of syntax.
            if good < most {
                assert_eq!(right(&make(good + 1)), Ok(false), "{name}");
            }
        }
    });
}

/// A small text may have a result that is larger than any file should be.
#[test]
fn a_result_has_a_largest_size() {
    big_stack(|| {
        let deep = |blocks, n| {
            format!(
                "fc f() {}{}{}",
                "{\n".repeat(blocks),
                "a\n".repeat(n),
                "}".repeat(blocks)
            )
        };
        let Err(Refused::Syntax(sm, d)) = format("t", &deep(2000, 10_000)) else {
            panic!("not refused")
        };
        let said = d.list()[0].render(&sm);
        assert!(said.contains("too much of this file is too deep"), "{said}");
        assert_eq!(right(&deep(500, 100)), Ok(true));
    });
}

/// Two tokens that would be another one, or were one that is now two.
#[test]
fn tokens_stay_apart() {
    for (given, want) in [
        ("0 .3", "0 .3"),
        ("0x1. 2", "0x1 .2"),
        ("a+0 .1", "a + 0 .1"),
        ("(1) . 2", "(1).2"),
        ("x.0 . 1", "x.0.1"),
        ("2 . f()", "2.f()"),
        ("0 .1().a().b()", "0 .1().a().b()"),
        ("x as T? . f", "x as T? .f"),
        ("x as T? .f().g()", "x as T? .f().g()"),
        ("(x as T?).f", "(x as T?).f"),
        ("a - -x", "a - -x"),
    ] {
        let text = format!("const A = {given}\n");
        match format("t", &text) {
            Ok(new) => assert_eq!(new, format!("const A = {want}\n")),
            Err(Refused::Internal(why)) => panic!("{given}: {why}"),
            Err(Refused::Syntax(..)) => panic!("{given} has an error"),
        }
    }
    for (given, want) in [
        ("fc f() { var x: A<B>=c }", "fc f() { var x: A<B> = c }\n"),
        (
            "fc f() { var x: A<B<C>>=c }",
            "fc f() { var x: A<B<C>> = c }\n",
        ),
        (
            "fc f() { var x: A<B<C> > =c }",
            "fc f() { var x: A<B<C>> = c }\n",
        ),
    ] {
        assert!(
            matches!(format("t", given), Ok(new) if new == want),
            "{given}"
        );
    }
}

/// Formats `given` and says what is wrong if the result is not `want`.
fn formats_to(given: &str, want: &str) -> Result<(), String> {
    match format("t", given) {
        Ok(new) if new == want => Ok(()),
        Ok(new) => Err(format!("{given:?} gives {new:?}")),
        Err(Refused::Internal(why)) => Err(format!("{given:?}: {why}")),
        Err(Refused::Syntax(..)) => Err(format!("{given:?} has an error")),
    }
}

const MODE_HEAD: &str = "fc mk(): [int] { [1, 2] }
fc take(own xs: [int]): int { xs.len() }
fc grow(mut xs: [int]) { xs.push(1) }
fc call(f: fc(): int): int { f() }
";

fn in_main(body: &str) -> String {
    format!("{MODE_HEAD}fc main() {{\n    var xs = mk()\n    {body}\n}}\n")
}

/// Inside `(...)` and `[...]` a line end after a mode word counts for
/// nothing (rule 1 of §1.2): `own` + line end + `fc` is `own fc`, an `own`
/// closure, as on one line. The parser once read it as an `own` argument of
/// a closure without `own`, and `zex fmt`, which writes `own fc`, refused
/// such files as "the tree is another one".
#[test]
fn a_line_end_after_own_before_fn() {
    let mut wrong = Vec::new();
    for (given, want) in [
        // An argument.
        (
            "print(call(own \nfc(): int { 1 }))",
            "print(call(own fc(): int { 1 }))",
        ),
        // In parentheses.
        (
            "fix f = (own \nfc(): int { 1 })\n    print(f())",
            "fix f = (own fc(): int { 1 })\n    print(f())",
        ),
        // In a list.
        (
            "fix f = [own \nfc(): int { 1 }]",
            "fix f = [own fc(): int { 1 }]",
        ),
        // After `shared`.
        (
            "fix f = (shared own \nfc(): int { 1 })",
            "fix f = (shared own fc(): int { 1 })",
        ),
        // `const` + line end + `if` is `const if` the same way.
        (
            "print((const \nif true { 1 } else { 2 }))",
            "print((const if true { 1 } else { 2 }))",
        ),
    ] {
        if let Err(e) = formats_to(&in_main(given), &in_main(want)) {
            wrong.push(e);
        }
    }
    // A comment in between: the same tree and words as on one line.
    let a = in_main("print(call(own // c\nfc(): int { 1 }))");
    let b = in_main("print(call(own fc(): int { 1 }))");
    if let Some(what) = differ(&a, &b).filter(|w| *w != "the comments are others") {
        wrong.push(format!("{a:?}: {what}"));
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Every other place of a mode word, with a line end after it: inside
/// brackets it counts for nothing, in a block it ends the statement, and the
/// value is missing. These were right before the fix above, and stay so.
#[test]
fn a_line_end_after_a_mode_word() {
    let mut wrong = Vec::new();
    for (given, want) in [
        ("print(take(own \nxs))", "print(take(own xs))"),
        ("grow(mut \nxs)", "grow(mut xs)"),
        ("fix s = (shared own \nmk())", "fix s = (shared own mk())"),
        (
            "fix f = fc(own \nx: [int]): int { x.len() }",
            "fix f = fc(own x: [int]): int { x.len() }",
        ),
        (
            "fix g = fc(mut \nx: [int]) { x.push(1) }",
            "fix g = fc(mut x: [int]) { x.push(1) }",
        ),
        (
            "print((match own \nxs { _ -> 1 }))",
            "print((match own xs { _ -> 1 }))",
        ),
        (
            "print((match mut \nxs { _ -> 1 }))",
            "print((match mut xs { _ -> 1 }))",
        ),
    ] {
        if let Err(e) = formats_to(&in_main(given), &in_main(want)) {
            wrong.push(e);
        }
    }
    for (given, want) in [
        (
            "fc t(own \nxs: [int]): int { xs.len() }\n",
            "fc t(own xs: [int]): int { xs.len() }\n",
        ),
        (
            "fc t(mut \nxs: [int]) { xs.push(1) }\n",
            "fc t(mut xs: [int]) { xs.push(1) }\n",
        ),
        (
            "fc c(f: fc(own \n[int]): int): int { f([1]) }\n",
            "fc c(f: fc(own [int]): int): int { f([1]) }\n",
        ),
        (
            "fc c(f: fc(mut \n[int])) {}\n",
            "fc c(f: fc(mut [int])) {}\n",
        ),
    ] {
        if let Err(e) = formats_to(given, want) {
            wrong.push(e);
        }
    }
    for given in [
        "fix v = own \nxs",
        "fix v = mut \nxs",
        "fix v = own \nfc(): int { 1 }",
        "fix v = shared own \nfc(): int { 1 }",
        "fix v = match own \nxs { _ -> 1 }",
        "loop x in own \nxs { print(x) }",
        "loop x in mut \nxs { print(x) }",
    ] {
        let text = in_main(given);
        if !matches!(format("t", &text), Err(Refused::Syntax(..))) {
            wrong.push(format!("{text:?} is taken"));
        }
        // Only the line end is wrong there.
        let one = in_main(&given.replace(" \n", " "));
        if format("t", &one).is_err() {
            wrong.push(format!("{one:?} is refused"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// `x as io.` + line end + `Failure` is the cast `x as io.Failure`: the line
/// end after `.` does not count (rule 2 of §1.2), as for the one-line form and
/// for `x as io` + line end + `.Failure` (rule 3). The parser once read it
/// as `(x as io).Failure`, a field of the cast, and `zex fmt` refused it.
#[test]
fn a_line_end_after_a_dot_in_a_cast() {
    let main = |body: &str| format!("fc main() {{\n    {body}\n}}\n");
    let mut wrong = Vec::new();
    for (given, want) in [
        (
            "fix f = err as io.\n        Failure",
            "fix f = err as io.Failure",
        ),
        ("g(err as io.\nFailure)", "g(err as io.Failure)"),
    ] {
        if let Err(e) = formats_to(&main(given), &main(want)) {
            wrong.push(e);
        }
    }
    let given = main("fix f = err as io.\n        Failure");
    for (other, want) in [
        ("fix f = err as io.Failure", None),
        ("fix f = err as io\n        .Failure", None),
        (
            "fix f = (err as io).Failure",
            Some("the tree is another one"),
        ),
    ] {
        let other = main(other);
        let got = differ(&given, &other);
        if got != want {
            wrong.push(format!("{given:?} and {other:?}: {got:?}"));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The other look-aheads of the parser follow §1.2 too: a line end inside
/// `(...)`, or after `.`, gives the tree of the one-line form. Each of these
/// was an error before. The cases are those of the review of the fix.
#[test]
fn a_line_end_in_a_look_ahead() {
    let main = |body: &str| format!("fc main() {{\n    {body}\n}}\n");
    let mut wrong = Vec::new();
    for (given, one) in [
        // A named argument.
        (main("f(a\n: 1)"), main("f(a: 1)")),
        (main("f(fc() { h(x\n: 1) })"), main("f(fc() { h(x: 1) })")),
        // A named sub-pattern.
        (
            main("f(match v { Some(x\n: p) -> 1, _ -> 2 })"),
            main("f(match v { Some(x: p) -> 1, _ -> 2 })"),
        ),
        // A path in a pattern.
        (
            main("f(match v { A.\nB(x) -> 1, _ -> 2 })"),
            main("f(match v { A.B(x) -> 1, _ -> 2 })"),
        ),
        // A value as a type argument.
        (main("f(g<N\n+ 1>(x))"), main("f(g<N + 1>(x))")),
        // `with x = ...` inside brackets.
        (main("f(with x\n= y { 1 })"), main("f(with x = y { 1 })")),
        // Paths in types and annotations.
        (main("fix x: a.\nb = 1"), main("fix x: a.b = 1")),
        (
            main("f(fc() { fix v: m.\nT = 1 })"),
            main("f(fc() { fix v: m.T = 1 })"),
        ),
        ("fc f(x: a.\nb) {}\n".into(), "fc f(x: a.b) {}\n".into()),
        ("@a.\nb\nfc f() {}\n".into(), "@a.b\nfc f() {}\n".into()),
        // `group` or `select`, a line end and `{`.
        (main("f(group\n{ })"), main("f(group { })")),
        (
            main("f(select\n{ v = c.recv() -> v })"),
            main("f(select { v = c.recv() -> v })"),
        ),
    ] {
        match format("t", &given) {
            Ok(_) => {
                if let Some(what) = differ(&given, &one) {
                    wrong.push(format!("{given:?}: {what}"));
                }
            }
            Err(Refused::Internal(why)) => wrong.push(format!("{given:?}: {why}")),
            Err(Refused::Syntax(..)) => wrong.push(format!("{given:?} has an error")),
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}
