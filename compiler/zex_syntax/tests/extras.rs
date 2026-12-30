//! What the parser reports in addition to the tree (`zex_syntax::extras`).

use std::path::{Path, PathBuf};

use zex_syntax::ast::*;
use zex_syntax::build::BuildCfg;
use zex_syntax::extras::{CommentKind, Extras, Place};
use zex_syntax::parser::{parse_module_extras, parse_module_with};
use zex_syntax::{Diags, SourceMap, Span};

fn big_stack<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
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

/// The tree with its ids and positions, and the messages about the file.
fn parsed(text: &str, lib: bool, extras: Option<&mut Extras>) -> (String, Vec<String>) {
    let mut sm = SourceMap::new();
    let f = sm.add("t.zex".into(), text.into());
    let (mut d, mut next) = (Diags::default(), 0);
    let cfg = BuildCfg {
        lib,
        ..BuildCfg::default()
    };
    let m = match extras {
        Some(_) => parse_module_extras(text, f, &mut next, &mut d, cfg, extras),
        None => parse_module_with(text, f, &mut next, &mut d, cfg),
    };
    let said = d.list().iter().map(|d| d.render(&sm)).collect();
    (format!("{next} {m:?}"), said)
}

#[test]
fn the_tree_is_the_same() {
    big_stack(|| {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut files = Vec::new();
        for d in ["tests", "lib", "bench", "examples"] {
            zex_files(&root.join(d), &mut files);
        }
        assert!(files.len() > 300, "{} files", files.len());
        for p in files {
            let Ok(text) = std::fs::read_to_string(&p) else {
                continue;
            };
            let lib = p.starts_with(root.join("lib"));
            let mut x = Extras::default();
            let with = parsed(&text, lib, Some(&mut x));
            assert!(with == parsed(&text, lib, None), "{}", p.display());
            for c in &x.comments {
                let t = &text[c.span.lo as usize..c.span.hi as usize];
                assert!(t.starts_with("//") || t.starts_with("/*"), "{t}");
            }
            for p in &x.parens {
                let t = &text[p.span.lo as usize..p.span.hi as usize];
                assert!(t.starts_with('(') && t.ends_with(')'), "{t}");
                assert!(p.span.lo < p.inner.lo && p.inner.hi < p.span.hi);
            }
        }
    });
}

fn at(text: &str, s: Span) -> &str {
    &text[s.lo as usize..s.hi as usize]
}

#[test]
fn comments() {
    let text = "/// doc\n//// line\nfc f() { // end\r\n  g(/* in */ 1) /* two\n lines */\n  /* b */ fix s = \"// {1 /* no */}\"\n} /* open";
    let mut x = Extras::default();
    parsed(text, false, Some(&mut x));
    let all = x.comments.iter();
    let got: Vec<_> = all.map(|c| (at(text, c.span), c.kind, c.place)).collect();
    use {CommentKind::*, Place::*};
    let want = [
        ("/// doc", Doc, Alone),
        ("//// line", Line, Alone),
        ("// end", Line, End),
        ("/* in */", Block, Inside),
        ("/* two\n lines */", Block, End),
        ("/* b */", Block, Inside),
        ("/* open", Block, End),
    ];
    assert_eq!(got, want);
}

#[test]
fn parens() {
    // The parser first tries the `<` as the start of type arguments.
    let text = "fc f() {\n  fix x = (( 0xFF )) + a<(b)\n  fix t = (1, (2))\n}";
    let mut x = Extras::default();
    parsed(text, false, Some(&mut x));
    let all = x.parens.iter();
    let got: Vec<_> = all.map(|p| (at(text, p.span), at(text, p.inner))).collect();
    let want = [
        ("( 0xFF )", "0xFF"),
        ("(( 0xFF ))", "( 0xFF )"),
        ("(b)", "b"),
        ("(2)", "2"),
    ];
    assert_eq!(got, want);
    assert_eq!(x.parens[0].expr, x.parens[1].expr);
}

#[test]
fn extern_blocks() {
    let text = "@link(\"a\")\nextern \"C\" {\n  fc f()\n  @cold type T\n}\n@link(\"b\") extern \"C\" { }\nextern \"C\" fc g()\n";
    let mut x = Extras::default();
    let (mut d, mut next) = (Diags::default(), 0);
    let file = zex_syntax::FileId(0);
    let cfg = BuildCfg::default();
    let m = parse_module_extras(text, file, &mut next, &mut d, cfg, Some(&mut x));
    let ids: Vec<NodeId> = m.items.iter().map(|i| i.id).collect();
    let [a, b] = &x.externs[..] else {
        panic!("two blocks")
    };
    assert_eq!((&a.items[..], a.annotations), (&ids[..2], 1));
    assert_eq!((&b.items[..], b.annotations), (&ids[2..3], 1));
    assert!(at(text, a.span).starts_with("@link") && at(text, a.span).ends_with('}'));
    assert_eq!(at(text, a.open), "{");
}

#[test]
fn nothing_is_left_out() {
    let text = "@if(build.os == \"none\")\nfc f() { }\n@if(oops)\nconst A = 1\nfc g() {\n  const if build.test { a() } else if x { b() } else { c() }\n}";
    let mut x = Extras {
        keep_all: true,
        ..Extras::default()
    };
    let (tree, said) = parsed(text, false, Some(&mut x));
    assert_eq!(said, [] as [String; 0]);
    assert_eq!(tree.matches("ConstIf").count(), 2);
    assert!(tree.contains("\"f\"") && tree.contains("\"c\""));
    let (tree, said) = parsed(text, false, None);
    assert!(!tree.contains("\"f\"") && !tree.contains("ConstIf {") || !said.is_empty());
}

/// Every level is read again by all the levels around it, and a malicious program
/// could have a great many (E0210).
#[test]
fn strings_inside_of_strings() {
    let of = |n: usize| {
        let s = format!(
            "fc main() {{ print({}1{}) }}\n",
            "\"{".repeat(n),
            "}\"".repeat(n)
        );
        let (mut id, mut diags) = (0, zex_syntax::Diags::default());
        let file = zex_syntax::SourceMap::new().add("a".into(), s.clone());
        zex_syntax::parser::parse_module(&s, file, &mut id, &mut diags);
        diags.list().iter().map(|d| d.code).collect::<Vec<_>>()
    };
    assert_eq!(of(15), [] as [&str; 0]);
    assert!(of(20).contains(&"E0210"), "{:?}", of(20));
    assert!(of(100).contains(&"E0210"), "{:?}", of(100));
    let t = std::time::Instant::now();
    assert!(of(200_000).contains(&"E0210"));
    assert!(t.elapsed().as_secs() < 5);
}

/// Trees that are deep even though the source isn't nested.
#[test]
fn long_chains() {
    let of = |s: String| {
        big_stack(move || {
            let f = SourceMap::new().add("t.zex".into(), s.clone());
            let (mut d, mut next) = (Diags::default(), 0);
            parse_module_with(&s, f, &mut next, &mut d, BuildCfg::default());
            d.list().iter().any(|d| d.code == "E0210")
        })
    };
    let chain = |a: &str, link: &str, n: usize| format!("fc f() {{ {a}{} }}\n", link.repeat(n));
    for (a, link) in [
        ("a", ".b(1)"),
        ("a", "[0]"),
        ("a", " + a"),
        ("if a {}", " else if a {}"),
    ] {
        // A method call adds two steps to a chain.
        assert!(!of(chain(a, link, 4_900)), "{link}");
        assert!(of(chain(a, link, 11_000)), "{link}");
    }
    // The depth inside a string adds to the depth around it.
    let half = " + a".repeat(6_000);
    assert!(of(format!("fc f() {{ \"{{a{half}}}\"{half} }}\n")));
}

/// `mut` before a value is an error, not silently ignored.
#[test]
fn a_value_is_not_passed() {
    assert!(!parsed("fc f(a: A<mut 3>) {}\n", false, None).1.is_empty());
    assert!(parsed("fc f(a: A<mut B, 3>) {}\n", false, None)
        .1
        .is_empty());
}
