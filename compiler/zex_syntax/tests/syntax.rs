//! Lexer and parser tests. Expected trees and error codes are written by hand from
//! the language rules, never copied from what the implementation prints.

use zex_syntax::ast::{Item, ItemKind, Module, StmtKind, TypeExpr};
use zex_syntax::build::BuildCfg;
use zex_syntax::lexer::{lex, lex_dialect};
use zex_syntax::parser::{parse_module, parse_source, Dialect, LongForm, ShortKind};
use zex_syntax::printer;
use zex_syntax::token::{Kw, StrPiece, Tok};
use zex_syntax::{Diags, SourceMap};

fn codes(sm: &SourceMap, d: &Diags) -> Vec<String> {
    d.list()
        .iter()
        .map(|x| {
            let f = sm.file(x.span.file);
            let (l, c) = f.line_col(x.span.lo);
            format!("{} {l}:{c}", x.code)
        })
        .collect()
}

fn parse(src: &str) -> (String, Vec<String>) {
    let src = src.to_string();
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let mut sm = SourceMap::new();
            let f = sm.add("t.zex".into(), src.clone());
            let mut d = Diags::default();
            let mut next = 0;
            let m = parse_module(&src, f, &mut next, &mut d);
            (printer::module(&m), codes(&sm, &d))
        })
        .unwrap()
        .join()
        .unwrap()
}

/// Parses `fn main() { <body> }` and returns the printed body statements.
fn body(src: &str) -> String {
    let (out, errs) = parse(&format!("fc main() {{\n{src}\n}}"));
    assert!(
        errs.is_empty(),
        "unexpected diagnostics {errs:?} for {src:?}"
    );
    let start = out.find("{").unwrap();
    out[start + 1..out.len() - 2].to_string()
}

fn body_errs(src: &str) -> Vec<String> {
    parse(&format!("fc main() {{\n{src}\n}}")).1
}

fn only_codes(errs: &[String]) -> Vec<&str> {
    errs.iter().map(|e| e.split(' ').next().unwrap()).collect()
}

fn toks(src: &str) -> (Vec<Tok>, Vec<String>) {
    let mut sm = SourceMap::new();
    let f = sm.add("t.zex".into(), src.into());
    let mut d = Diags::default();
    let t = lex(src, f, &mut d);
    (t.into_iter().map(|t| t.tok).collect(), codes(&sm, &d))
}

fn lex_codes(src: &str) -> Vec<String> {
    toks(src).1
}

// ------------------------------------------------------------------ lexer

#[test]
fn lex_keywords_and_idents() {
    let (t, e) = toks("fix x_1 = mut _y");
    assert!(e.is_empty());
    assert_eq!(
        t,
        vec![
            Tok::Kw(Kw::Fix),
            Tok::Ident("x_1".into()),
            Tok::Assign,
            Tok::Kw(Kw::Mut),
            Tok::Ident("_y".into()),
            Tok::Eof
        ]
    );
    // Contextual words are ordinary identifiers to the lexer.
    let (t, _) = toks("test view group select after on annotation");
    assert!(t[..7].iter().all(|t| matches!(t, Tok::Ident(_))));
    // Unicode identifiers.
    let (t, e) = toks("tên");
    assert!(e.is_empty());
    assert_eq!(t[0], Tok::Ident("tên".into()));
}

#[test]
fn lex_numbers() {
    let (t, e) = toks("42 1_000 0xff 0o17 0b101 2.75 1e3 2.5e-1");
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(t[0], Tok::Int(42));
    assert_eq!(t[1], Tok::Int(1000));
    assert_eq!(t[2], Tok::Int(255));
    assert_eq!(t[3], Tok::Int(15));
    assert_eq!(t[4], Tok::Int(5));
    assert_eq!(t[5], Tok::Float(2.75));
    assert_eq!(t[6], Tok::Float(1000.0));
    assert_eq!(t[7], Tok::Float(0.25));
}

#[test]
fn lex_units() {
    let (t, e) = toks("5ms 2m 1h 1.5s 4kb 1mb 10b");
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(t[0], Tok::Duration(5_000_000));
    assert_eq!(t[1], Tok::Duration(120_000_000_000));
    assert_eq!(t[2], Tok::Duration(3_600_000_000_000));
    assert_eq!(t[3], Tok::Duration(1_500_000_000));
    assert_eq!(t[4], Tok::Size(4096));
    assert_eq!(t[5], Tok::Size(1 << 20));
    assert_eq!(t[6], Tok::Size(10));
}

#[test]
fn lex_punctuation() {
    let (t, e) = toks("?. ? -> => .. ..= ... != !in << >> += <<= >>= && || @ ~ ^ %");
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(
        &t[..19],
        &[
            Tok::QDot,
            Tok::Question,
            Tok::Arrow,
            Tok::FatArrow,
            Tok::DotDot,
            Tok::DotDotEq,
            Tok::Ellipsis,
            Tok::Ne,
            Tok::NotIn,
            Tok::Shl,
            Tok::Shr,
            Tok::PlusEq,
            Tok::ShlEq,
            Tok::ShrEq,
            Tok::AndAnd,
            Tok::OrOr,
            Tok::At,
            Tok::Tilde,
            Tok::Caret,
        ]
    );
}

#[test]
fn lex_strings_and_chars() {
    let (t, e) = toks(r#""a\n\t\"\\\{x" 'c' '\n' '\u{41}'"#);
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(t[0], Tok::Str(vec![StrPiece::Text("a\n\t\"\\{x".into())]));
    assert_eq!(t[1], Tok::Char('c'));
    assert_eq!(t[2], Tok::Char('\n'));
    assert_eq!(t[3], Tok::Char('A'));
}

#[test]
fn lex_interpolation() {
    let (t, e) = toks(r#""x = {x + 1:>5}!""#);
    assert!(e.is_empty(), "{e:?}");
    let Tok::Str(pieces) = &t[0] else { panic!() };
    assert_eq!(pieces.len(), 3);
    let StrPiece::Interp { tokens, format, .. } = &pieces[1] else {
        panic!()
    };
    assert_eq!(tokens.len(), 4); // x + 1 Eof
    let f = format.as_ref().unwrap();
    assert_eq!(f.width, Some(5));
}

#[test]
fn lex_multiline_string() {
    let src = "fix s = \"\"\"\n    a\n      b\n    \"\"\"";
    let (t, e) = toks(src);
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(t[3], Tok::Str(vec![StrPiece::Text("a\n  b".into())]));
}

#[test]
fn lex_comments_and_newlines() {
    let (t, e) = toks("a // c\n\n/* b\n */ b");
    assert!(e.is_empty());
    assert_eq!(
        t,
        vec![
            Tok::Ident("a".into()),
            Tok::Newline,
            Tok::Ident("b".into()),
            Tok::Eof
        ]
    );
}

#[test]
fn lex_errors() {
    assert_eq!(lex_codes("fix x = 5 $ 3"), vec!["E0101 1:11"]);
    assert_eq!(lex_codes("fix s = \"abc"), vec!["E0102 1:9"]);
    assert_eq!(only_codes(&lex_codes(r#""a\qb""#)), vec!["E0103"]);
    assert_eq!(only_codes(&lex_codes("0b102")), vec!["E0104"]);
    assert_eq!(only_codes(&lex_codes("5sec")), vec!["E0105"]);
    assert_eq!(only_codes(&lex_codes("1.3b")), vec!["E0106"]);
    assert_eq!(only_codes(&lex_codes("/* open")), vec!["E0107"]);
    assert_eq!(only_codes(&lex_codes("'ab'")), vec!["E0108"]);
    assert_eq!(only_codes(&lex_codes("\"\"\"text\n\"\"\"")), vec!["E0109"]);
    assert_eq!(
        only_codes(&lex_codes("\"\"\"\n  a\n    \"\"\"")),
        vec!["E0110"]
    );
    assert_eq!(only_codes(&lex_codes(r#""{x:>>q}""#)), vec!["E0111"]);
    assert_eq!(only_codes(&lex_codes(r#""v {}""#)), vec!["E0112"]);
    assert_eq!(
        only_codes(&lex_codes("999999999999999999999999999999999999999999")),
        vec!["E0113"]
    );
}

// ------------------------------------------------------------------ expressions

#[test]
fn precedence() {
    assert_eq!(body("1 + 2 * 3"), "(+ 1 (* 2 3))");
    assert_eq!(body("a || b && c == d"), "(|| a (&& b (== c d)))");
    assert_eq!(body("a | b ^ c & d << 1"), "(| a (^ b (& c (<< d 1))))");
    assert_eq!(body("-a.b(1)[0]"), "(- (index (call (. a b) 1) 0))");
    assert_eq!(body("x else 0 + 1"), "(else x (+ 0 1))");
    assert_eq!(body("a == b else c"), "(== a (else b c))");
    assert_eq!(body("0..n + 1"), "(.. 0 (+ n 1))");
    assert_eq!(body("x in 1..=5"), "(in x (..= 1 5))");
    assert_eq!(body("try f() + 1"), "(+ (try (call f)) 1)");
    // The operand of `shared` is `[ "own" ] unary`.
    assert_eq!(body("shared own n"), "(shared own n)");
    assert_eq!(body("shared f() + 1"), "(+ (shared (call f)) 1)");
    assert_eq!(body("a as i64 + 1"), "(+ (as a i64) 1)");
}

#[test]
fn chained_comparison_is_error() {
    assert_eq!(only_codes(&body_errs("1 < x < 5")), vec!["E0203"]);
    assert_eq!(only_codes(&body_errs("a == b == c")), vec!["E0203"]);
    assert_eq!(only_codes(&body_errs("0..1..2")), vec!["E0203"]);
    assert!(body_errs("a < b && b < c").is_empty());
}

#[test]
fn literals_and_collections() {
    assert_eq!(body("[1, 2, 3,]"), "[1 2 3]");
    assert_eq!(body("(1, \"a\")"), "(tuple 1 (str \"a\"))");
    assert_eq!(body("(1 + 2) * 3"), "(* (+ 1 2) 3)");
    assert_eq!(
        body("fix m = {\"a\": 1, \"b\": 2}"),
        "(let m {(str \"a\"): 1, (str \"b\"): 2})"
    );
    assert_eq!(body("p.0 + p.1"), "(+ (. p 0) (. p 1))");
    assert_eq!(body("a?.b?.c"), "(?. (?. a b) c)");
    assert_eq!(body("\"n = {n}\""), "(str \"n = \" {n})");
}

#[test]
fn calls_and_generics() {
    assert_eq!(
        body("f(1, mut x, own y, name: 2)"),
        "(call f 1 mut x own y name: 2)"
    );
    assert_eq!(body("List<int>()"), "(call List<int>)");
    assert_eq!(body("Map<str, List<int>>()"), "(call Map<str, List<int>>)");
    assert_eq!(body("a < b"), "(< a b)");
    assert_eq!(body("f(a < b, c > d)"), "(call f (< a b) (> c d))");
    assert_eq!(body("parse<int>(s)"), "(call parse<int> s)");
    assert_eq!(only_codes(&body_errs("f(name: 1, 2)")), vec!["E0204"]);
}

#[test]
fn closures() {
    assert_eq!(body("fc(x) { x + 1 }"), "(fn (x) {(+ x 1)})");
    assert_eq!(
        body("own fc(x: int): int { x }"),
        "(own fn (x: int) -> int {x})"
    );
}

#[test]
fn if_and_match() {
    assert_eq!(
        body("if a { 1 } else if b { 2 } else { 3 }"),
        "(if a {1} (if b {2} {3}))"
    );
    // An `else` on the next line continues the `if`.
    assert_eq!(body("if a {\n1\n}\nelse {\n2\n}"), "(if a {1} {2})");
    assert_eq!(
        body("match x {\n0 -> \"a\"\n1 | 2 -> \"b\", n if n > 5 -> { n }\n_ -> return\n}"),
        "(match x [0 => (str \"a\")] [1 | 2 => (str \"b\")] [n if (> n 5) => {n}] [_ => (return)])"
    );
    assert_eq!(
        body(
            "match s {\nCircle(r) -> r\nRect(w: w, ..) -> w\nnone -> 0\n(a, b) -> a\n1..=9 -> 1\n}"
        ),
        "(match s [Circle(r) => r] [Rect(w: w, ..) => w] [none => 0] [(a, b) => a] [1..=9 => 1])"
    );
}

#[test]
fn newline_rules() {
    // A newline ends a statement.
    assert_eq!(body("a\nb"), "a b");
    // A trailing operator continues the line.
    assert_eq!(body("a +\nb"), "(+ a b)");
    assert_eq!(body("f(\n1,\n2\n)"), "(call f 1 2)");
    // A leading `.` continues the line.
    assert_eq!(body("xs\n.len()"), "(call (. xs len))");
    assert_eq!(body("x\n?.y"), "(?. x y)");
    assert_eq!(body("f()\nelse 0"), "(else (call f) 0)");
    // A leading `+` does not continue the line, and `+b` is not an expression.
    assert_eq!(only_codes(&body_errs("fix t = a\n+ b")), vec!["E0201"]);
    assert_eq!(
        body("fix m = {\n\"a\": 1,\n\"b\": 2\n}"),
        "(let m {(str \"a\"): 1, (str \"b\"): 2})"
    );
    assert_eq!(
        only_codes(&body_errs("fix m = {\"a\"\n: 1}")),
        vec!["E0201"]
    );
    assert_eq!(body("[1,\n2]"), "[1 2]");
}

#[test]
fn jumps_only_where_allowed() {
    assert_eq!(
        body("fix x = f() else return"),
        "(let x (else (call f) (return)))"
    );
    assert_eq!(
        body("fix x = f() else { fail \"e\" }"),
        "(let x (else (call f) {(fail (str \"e\"))}))"
    );
    assert_eq!(only_codes(&body_errs("fix x = 1 + return")), vec!["E0201"]);
}

// ------------------------------------------------------------------ statements

#[test]
fn statements() {
    assert_eq!(body("fix x: int = 1"), "(let x: int 1)");
    assert_eq!(body("var (a, b) = p"), "(var (a, b) p)");
    assert_eq!(body("x += 1"), "(+= x 1)");
    assert_eq!(body("a.b[0] = own c"), "(= (index (. a b) 0) own c)");
    assert_eq!(body("loop { break }"), "(loop {(break)})");
    assert_eq!(
        body("loop i in 0..3 { continue }"),
        "(loop i in (.. 0 3) {(continue)})"
    );
    assert_eq!(body("loop (k, v) in m { }"), "(loop (k, v) in m {})");
    assert_eq!(body("loop x < 3 { }"), "(loop (< x 3) {})");
    assert_eq!(
        body("outer: loop {\nbreak outer\n}"),
        "(outer: loop {(break outer)})"
    );
    assert_eq!(body("defer { close() }"), "(defer {(call close)})");
    assert_eq!(body("defer close()"), "(defer (call close))");
    assert_eq!(body("const N = 3"), "(const N = 3)");
    assert_eq!(body("fix b = own a"), "(let b own a)");
    assert_eq!(body("a; b"), "a b");
}

#[test]
fn statement_errors() {
    assert_eq!(only_codes(&body_errs("f() = 3")), vec!["E0207"]);
    assert_eq!(only_codes(&body_errs("fix x = 1 fix y = 2")), vec!["E0209"]);
    assert_eq!(only_codes(&body_errs("x = mut y")), vec!["E0212"]);
    assert_eq!(only_codes(&body_errs("var x = mut y")), vec!["E0212"]);
    assert_eq!(only_codes(&body_errs("fix v = [mut a]")), vec!["E0212"]);
    assert_eq!(only_codes(&body_errs("fix = 5")), vec!["E0208"]);
    assert_eq!(
        only_codes(&body_errs("match s { Status.Pending -> 0 }")),
        vec!["E0208"]
    );
    assert_eq!(only_codes(&body_errs("match s { -1 -> 0 }")), vec!["E0208"]);
    assert_eq!(only_codes(&body_errs("fix x: int?? = none")), vec!["E0211"]);
}

#[test]
fn errors_do_not_cascade() {
    // Two independent errors on two lines; the valid line between them still parses.
    let errs = body_errs("fix = 1\nfix ok = 2\nf() = 3");
    assert_eq!(only_codes(&errs), vec!["E0208", "E0207"]);
    assert_eq!(errs[0], "E0208 2:5");
    assert_eq!(errs[1], "E0207 4:1");
}

// ------------------------------------------------------------------ items

#[test]
fn items() {
    let (out, errs) = parse(
        "import std.math\nimport std.io as io\nimport util.{a, b}\npub const PI = 3\n\
         pub fc add<T: Num>(a: T, b: T = 1): T { a + b }\n\
         type Age = int where 0..=150\n\
         type P: Shape {\n    x: int\n    pub y: int = 0\n    fc area(self): int { self.x }\n}\n\
         type S {\n    | A | B\n    | C(r: f64) = 3\n}\n\
         interface Shape {\n    fc area(self): int\n    fc twice(self): int { 2 }\n}\n\
         test \"adds\" { add(1, 2) }\n\
         fc f(): int ! str { 0 }\nfc g() ! { }",
    );
    assert!(errs.is_empty(), "{errs:?}");
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "(import std math)");
    assert_eq!(lines[1], "(import std io as io)");
    assert_eq!(lines[2], "(import util {a b})");
    assert_eq!(lines[3], "(pub const PI = 3)");
    assert_eq!(
        lines[4],
        "(pub fn add<T> ([a: T] [b: T = 1]) -> T {(+ a b)})"
    );
    assert_eq!(lines[5], "(type Age = int where (..= 0 150))");
    assert_eq!(
        lines[6],
        "(type P : Shape [x: int] [pub y: int = 0] (fn area ([self]) -> int {(. self x)}))"
    );
    assert_eq!(lines[7], "(type S (| A) (| B) (| C([r: f64]) = 3))");
    assert_eq!(
        lines[8],
        "(interface Shape fn area ([self]) -> int fn twice ([self]) -> int {2})"
    );
    assert_eq!(lines[9], "(test \"adds\" {(call add 1 2)})");
    assert_eq!(lines[10], "(fn f () -> int ! str {0})");
    assert_eq!(lines[11], "(fn g () -> ! {})");
}

#[test]
fn item_errors() {
    let (_, e) = parse("print(1)");
    assert_eq!(only_codes(&e), vec!["E0206"]);
    let (_, e) = parse("type T {\n    x: int\n    | A\n}");
    assert_eq!(only_codes(&e), vec!["E0205"]);
    let (_, e) = parse("test \"case {n}\" { }");
    assert_eq!(only_codes(&e), vec!["E0213"]);
    let (_, e) = parse("@route\nfc f() { }");
    assert_eq!(only_codes(&e), vec!["W0001"]);
    let (_, e) = parse("@skip(\"slow\")\ntest \"t\" { }");
    assert!(e.is_empty(), "{e:?}");
}

// ------------------------------------------------------------------ unsupported forms (E09xx)

#[test]
fn unsupported_forms_are_reported_and_parsing_continues() {
    let cases: &[(&str, &str)] = &[
        ("const loop x in xs { }", "E0904"),
        ("const assert(true)", "E0904"),
        ("fix a = x.[1, 2]", "E0908"),
    ];
    for (src, code) in cases {
        // An unrelated error after the unsupported form must still be found.
        let errs = body_errs(&format!("{src}\nf() = 3"));
        assert_eq!(
            only_codes(&errs),
            vec![*code, "E0207"],
            "for {src:?}: {errs:?}"
        );
    }
    let item_cases: &[(&str, &str)] = &[
        ("annotation Route { }", "E0902"),
        ("const fc sq(n: int): int { n }", "E0904"),
        ("fc f(const n: int) { }", "E0904"),
    ];
    for (src, code) in item_cases {
        let (_, errs) = parse(&format!("{src}\nprint(1)"));
        assert_eq!(
            only_codes(&errs),
            vec![*code, "E0206"],
            "for {src:?}: {errs:?}"
        );
    }
}

// ------------------------------------------------------------------ robustness

#[test]
fn hostile_inputs_do_not_panic() {
    let (_, e) = parse("");
    assert!(e.is_empty());
    let (_, e) = parse("fc main() {\n    fix x = f(1,");
    assert!(only_codes(&e).contains(&"E0202"), "{e:?}");
    parse("\u{0}\u{7f}\u{feff}ﷺ 😀 \\ ` # $");
    parse("}}}))) ]]] fc fc fc type { | | | ");
    parse("fc main() { match { } } } type T: { interface");
    parse("\"{\"{\"{\"");
    let nested = format!(
        "fc main() {{ fix x = {}1{} }}",
        "(".repeat(1000),
        ")".repeat(1000)
    );
    let (_, e) = parse(&nested);
    assert!(e.is_empty(), "{e:?}");
    let deeper = format!(
        "fc main() {{ fix x = {}1{} }}",
        "(".repeat(100_000),
        ")".repeat(100_000)
    );
    let (_, e) = parse(&deeper);
    assert_eq!(only_codes(&e), vec!["E0210"]);
    let open = format!("fc main() {{ fix x = {}", "[".repeat(5000));
    parse(&open);
    // Truncate a valid program at every byte.
    let prog = "fc main() {\n    fix xs = [1, 2]\n    loop x in xs { print(\"{x:>3}\") }\n    match xs.len() { 0 -> none, n -> n }\n}\n";
    for i in 0..prog.len() {
        if prog.is_char_boundary(i) {
            parse(&prog[..i]);
        }
    }
}

#[test]
fn acceptance_program_parses_cleanly() {
    // A complete program in the older spelling, so it is parsed as `Legacy`.
    // `tests/run/acceptance.zex` is the same program in the current spelling.
    let (_, e, _) = parse_in(include_str!("m1_program.txt"), Dialect::Legacy);
    assert!(e.is_empty(), "{e:?}");
}

// ------------------------------------------------------------------ the current spelling
// `fc`, `fix`, `->` in `match`, `: T` after a signature, `[T]` and `{K: V}`.
// `Dialect::Legacy` is the older one: `fn`, `let`, `=>`, `-> T`.

/// Parses `src` in `dialect` under `cfg`. Returns the printed tree, the codes, the
/// long forms and the number of node ids used.
fn parse_cfg(
    src: &str,
    dialect: Dialect,
    cfg: BuildCfg,
) -> (String, Vec<String>, Vec<LongForm>, u32) {
    let src = src.to_string();
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let mut sm = SourceMap::new();
            let f = sm.add("t.zex".into(), src.clone());
            let mut d = Diags::default();
            let mut next = 0;
            let (m, long) = parse_source(&src, f, &mut next, &mut d, cfg, dialect);
            (printer::module(&m), codes(&sm, &d), long, next)
        })
        .unwrap()
        .join()
        .unwrap()
}

fn parse_in(src: &str, dialect: Dialect) -> (String, Vec<String>, Vec<LongForm>) {
    let (t, e, l, _) = parse_cfg(src, dialect, BuildCfg::default());
    (t, e, l)
}

/// The module and diagnostics for `src` in the current spelling.
fn module_of(src: &str) -> (Module, Diags) {
    let src = src.to_string();
    std::thread::Builder::new()
        .stack_size(256 << 20)
        .spawn(move || {
            let mut sm = SourceMap::new();
            let f = sm.add("t.zex".into(), src.clone());
            let mut d = Diags::default();
            let mut next = 0;
            let m = parse_module(&src, f, &mut next, &mut d);
            (m, d)
        })
        .unwrap()
        .join()
        .unwrap()
}

/// The printed tree of `src`, which must parse in `dialect` without diagnostics.
fn tree_in(src: &str, dialect: Dialect) -> String {
    let (t, e, _) = parse_in(src, dialect);
    assert!(
        e.is_empty(),
        "unexpected diagnostics {e:?} for {src:?} ({dialect:?})"
    );
    t
}

#[test]
fn new_keywords_by_dialect() {
    let (t, e) = toks("fc fix fn let var");
    assert!(e.is_empty(), "{e:?}");
    assert_eq!(
        &t[..5],
        &[
            Tok::Kw(Kw::Fc),
            Tok::Kw(Kw::Fix),
            Tok::Kw(Kw::Fn),
            Tok::Kw(Kw::Let),
            Tok::Kw(Kw::Var)
        ]
    );
    let legacy = |src: &str| {
        let mut sm = SourceMap::new();
        let f = sm.add("t.zex".into(), src.into());
        let mut d = Diags::default();
        let t = lex_dialect(src, f, &mut d, Dialect::Legacy);
        assert!(d.list().is_empty());
        t.into_iter().map(|t| t.tok).collect::<Vec<_>>()
    };
    assert_eq!(
        &legacy("fc fix fn let")[..4],
        &[
            Tok::Ident("fc".into()),
            Tok::Ident("fix".into()),
            Tok::Kw(Kw::Fn),
            Tok::Kw(Kw::Let)
        ]
    );
    // An interpolation uses the spelling of its file, even when nested in another one.
    fn deepest(t: &Tok) -> Tok {
        match t {
            Tok::Str(p) => match p.first() {
                Some(StrPiece::Interp { tokens, .. }) => deepest(&tokens[0].tok),
                _ => panic!("no interpolation"),
            },
            t => t.clone(),
        }
    }
    assert_eq!(deepest(&toks("\"{fix}\"").0[0]), Tok::Kw(Kw::Fix));
    assert_eq!(deepest(&toks("\"{\"{fc}\"}\"").0[0]), Tok::Kw(Kw::Fc));
    assert_eq!(deepest(&legacy("\"{fix}\"")[0]), Tok::Ident("fix".into()));
    assert_eq!(
        deepest(&legacy("\"{\"{fc}\"}\"")[0]),
        Tok::Ident("fc".into())
    );
}

#[test]
fn signatures_of_the_current_spelling() {
    let out = tree_in(
        "fc a(x: int): int { x }\n\
         fc b() ! { }\n\
         fc c() ! str { }\n\
         fc d(): int ! str { 0 }\n\
         fc e(): int! { 0 }\n\
         fc f() { }\n\
         fc g(): {str: int} { m }\n\
         fc h(): [int] { xs }\n\
         interface I {\n    fc m(self): int\n    fc n(self) !\n    fc o(self) ! str\n}\n\
         type T {\n    pub fc p(self): [T; 4] { q }\n    unsafe fc r(self) { }\n}\n\
         extern \"C\" fc puts(s: *u8): i32\n\
         unsafe fc u(): int { 1 }",
        Dialect::Current,
    );
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "(fn a ([x: int]) -> int {x})");
    assert_eq!(lines[1], "(fn b () -> ! {})");
    // `! E` means `: void ! E`, as `-> ! E` did in the old spelling.
    assert_eq!(lines[2], "(fn c () -> void ! str {})");
    assert_eq!(lines[3], "(fn d () -> int ! str {0})");
    assert_eq!(lines[4], "(fn e () -> int ! {0})");
    assert_eq!(lines[5], "(fn f () {})");
    // A type must follow `:`, so the first `{` is a map type and the next one the body.
    assert_eq!(lines[6], "(fn g () -> Map<str, int> {m})");
    assert_eq!(lines[7], "(fn h () -> List<int> {xs})");
    assert_eq!(
        lines[8],
        "(interface I fn m ([self]) -> int fn n ([self]) -> ! fn o ([self]) -> void ! str)"
    );
    assert_eq!(
        lines[9],
        "(type T (fn p ([self]) -> [T; 4] {q}) (fn r ([self]) {}))"
    );
    assert_eq!(lines[10], "(fn puts ([s: *u8]) -> i32)");
    assert_eq!(lines[11], "(fn u () -> int {1})");
}

#[test]
fn closures_and_function_types_of_the_current_spelling() {
    assert_eq!(
        body("fc(a, b) { a.compare(b) }"),
        "(fn (a b) {(call (. a compare) b)})"
    );
    assert_eq!(
        body("fc(a, b): bool { a < b }"),
        "(fn (a b) -> bool {(< a b)})"
    );
    assert_eq!(body("fc(x) ! { fail x }"), "(fn (x) -> ! {(fail x)})");
    assert_eq!(
        body("fc(x) ! str { fail x }"),
        "(fn (x) -> void ! str {(fail x)})"
    );
    assert_eq!(body("fc(x): int ! str { x }"), "(fn (x) -> int ! str {x})");
    assert_eq!(body("own fc(x) { x }"), "(own fn (x) {x})");
    assert_eq!(body("shared own fc(x) { x }"), "(shared (own fn (x) {x}))");
    assert_eq!(
        body("xs.map(fc(x) { x })"),
        "(call (. xs map) (fn (x) {x}))"
    );
    assert_eq!(body("f(own fc() { })"), "(call f (own fn () {}))");
    // A function type takes a following `: T` greedily.
    assert_eq!(
        body("fix f: fc(int, int): bool = g"),
        "(let f: fn(int, int) -> bool g)"
    );
    assert_eq!(
        body("fix f: fc(int): str? = g"),
        "(let f: fn(int) -> str? g)"
    );
    assert_eq!(body("fix f: fc() = g"), "(let f: fn() g)");
    assert_eq!(
        body("fix f: fc(mut int) ! = g"),
        "(let f: fn(mut int) -> ! g)"
    );
    assert_eq!(
        body("fix f: fc(int) ! str = g"),
        "(let f: fn(int) -> void ! str g)"
    );
    assert_eq!(
        body("fix f: extern fc(int): int = g"),
        "(let f: fn(int) -> int g)"
    );
    assert_eq!(body("fix f: fc(int)? = g"), "(let f: fn(int)? g)");
    assert_eq!(
        body("fix f: [fc(int): int] = g"),
        "(let f: List<fn(int) -> int> g)"
    );
    assert_eq!(
        body("fix f: fc(fc(int): int): fc(): int = g"),
        "(let f: fn(fn(int) -> int) -> fn() -> int g)"
    );
    // A map whose key is a function type has to use the long form.
    assert_eq!(
        body("fix m: Map<fc(int), str> = g"),
        "(let m: Map<fn(int), str> g)"
    );
    assert_eq!(
        body("fix m: {str: fc(int): str} = g"),
        "(let m: Map<str, fn(int) -> str> g)"
    );
}

#[test]
fn map_key_function_type_says_to_write_the_long_form() {
    let (_, d) = module_of("fc main() {\n    fix m: {fc(int): str} = g\n}");
    let errs: Vec<_> = d.list().iter().filter(|d| d.is_error()).collect();
    assert_eq!(errs.len(), 1, "{:?}", d.list());
    assert_eq!(errs[0].code, "E0201");
    let help = errs[0].help.as_deref().unwrap_or("");
    assert!(help.contains("`Map<fc(int), str>`"), "{help}");
    // If no function type is involved, the error is the plain one.
    let (_, d) = module_of("fc main() {\n    fix m: {str int} = g\n}");
    assert_eq!(d.list().len(), 1);
    assert_eq!(d.list()[0].code, "E0201");
    assert!(d.list()[0].help.is_none());
}

#[test]
fn fix_forms() {
    assert_eq!(body("fix x = 1"), "(let x 1)");
    assert_eq!(body("fix (a, b) = p"), "(let (a, b) p)");
    assert_eq!(
        body("fix x = f() else { return }"),
        "(let x (else (call f) {(return)}))"
    );
    assert_eq!(body("fix x: [int] = mut ys"), "(let x: List<int> mut ys)");
    assert_eq!(body("var x = 1"), "(var x 1)");
    assert_eq!(
        body("loop i in 0..3 {\nfix j = i\n}"),
        "(loop i in (.. 0 3) {(let j i)})"
    );
}

#[test]
fn short_types() {
    let ty = |t: &str| {
        let out = body(&format!("fix x: {t} = y"));
        out["(let x: ".len()..out.len() - " y)".len()].to_string()
    };
    assert_eq!(ty("[int]"), "List<int>");
    assert_eq!(ty("[[int]]"), "List<List<int>>");
    assert_eq!(ty("{str: int}"), "Map<str, int>");
    assert_eq!(ty("{str: [int]}"), "Map<str, List<int>>");
    assert_eq!(ty("{str: {int: [bool]}}"), "Map<str, Map<int, List<bool>>>");
    assert_eq!(ty("[{str: int}]"), "List<Map<str, int>>");
    assert_eq!(ty("[int; 3]"), "[int; 3]");
    assert_eq!(ty("[[int]; 3]"), "[List<int>; 3]");
    assert_eq!(ty("[int]?"), "List<int>?");
    assert_eq!(ty("{str: int}?"), "Map<str, int>?");
    assert_eq!(ty("[int]!"), "List<int> !");
    assert_eq!(ty("[int] ! str"), "List<int> ! str");
    assert_eq!(ty("[(int, str)]"), "List<(int, str)>");
    assert_eq!(ty("[*u8]"), "List<*u8>");
    assert_eq!(ty("[\n  int\n]"), "List<int>");
    assert_eq!(ty("{\n  str:\n  int\n}"), "Map<str, int>");
    // The long forms remain valid, and short forms work as type arguments.
    assert_eq!(ty("List<int>"), "List<int>");
    assert_eq!(ty("Seq<{str: int}>"), "Seq<Map<str, int>>");
    assert_eq!(ty("Set<[int]>"), "Set<List<int>>");
    assert_eq!(body("f<{str: int}>(x)"), "(call f<Map<str, int>> x)");
    assert_eq!(body("x as [int]"), "(as x List<int>)");
    // `[` and `{` start a type only where a type is expected.
    assert_eq!(body("[int]"), "[int]");
    assert_eq!(body("fix m = {k: v}"), "(let m {k: v})");
}

/// Every type node of a module, in visiting order.
fn types_of(m: &Module) -> Vec<TypeExpr> {
    use zex_syntax::ast::{ExprKind, TypeArg, TypeExprKind};
    fn ty(t: &TypeExpr, out: &mut Vec<TypeExpr>) {
        out.push(t.clone());
        match &t.kind {
            TypeExprKind::Path { args, .. } => {
                for a in args {
                    if let TypeArg::Type(_, t) = a {
                        ty(t, out);
                    }
                }
            }
            TypeExprKind::Optional(t) | TypeExprKind::Pointer(t) => ty(t, out),
            TypeExprKind::Result { ok, err } => {
                ty(ok, out);
                if let Some(e) = err {
                    ty(e, out);
                }
            }
            TypeExprKind::Array { elem, .. } => ty(elem, out),
            _ => {}
        }
    }
    let mut out = Vec::new();
    for it in &m.items {
        let Item {
            kind: ItemKind::Fn(f),
            ..
        } = it
        else {
            continue;
        };
        for p in &f.params {
            if let Some(t) = &p.ty {
                ty(t, &mut out);
            }
        }
        if let Some(zex_syntax::ast::RetType::Type(t)) = &f.ret {
            ty(t, &mut out);
        }
        for s in f.body.iter().flat_map(|b| &b.stmts) {
            match &s.kind {
                StmtKind::Let { ty: Some(t), .. } => ty(t, &mut out),
                StmtKind::Expr(e) => {
                    if let ExprKind::As { ty: t, .. } = &e.kind {
                        ty(t, &mut out);
                    }
                }
                _ => {}
            }
        }
    }
    out
}

#[test]
fn short_and_long_forms_give_the_same_tree() {
    let short = "fc f(a: [int], b: {str: [int]}): [int] {\n    fix c: {[int]: bool}? = d\n}";
    let long =
        "fc f(a: List<int>, b: Map<str, List<int>>): List<int> {\n    fix c: Map<List<int>, bool>? = d\n}";
    let (ts, es, _, ns) = parse_cfg(short, Dialect::Current, BuildCfg::default());
    let (tl, el, _, nl) = parse_cfg(long, Dialect::Current, BuildCfg::default());
    assert!(es.is_empty() && el.is_empty(), "{es:?} {el:?}");
    assert_eq!(ts, tl);
    // Same number of node ids, handed out in the same order.
    assert_eq!(ns, nl);
    let (ms, _) = module_of(short);
    let (ml, _) = module_of(long);
    let (ss, ll) = (types_of(&ms), types_of(&ml));
    assert_eq!(ss.len(), ll.len());
    for (s, l) in ss.iter().zip(&ll) {
        assert_eq!(s.id, l.id);
        assert!(!l.is_short_form(), "{l:?}");
    }
    // Exactly the List and Map nodes written in short form are marked as such.
    let marked: Vec<String> = ss
        .iter()
        .filter(|t| t.is_short_form())
        .map(|t| short[t.span.lo as usize..t.span.hi as usize].to_string())
        .collect();
    assert_eq!(
        marked,
        vec![
            "[int]",
            "{str: [int]}",
            "[int]",
            "[int]",
            "{[int]: bool}",
            "[int]"
        ]
    );
}

#[test]
fn short_form_mark() {
    let marked = |t: &str| {
        let (m, d) = module_of(&format!("fc f(x: {t}) {{ }}"));
        assert!(d.list().is_empty(), "{:?}", d.list());
        types_of(&m)[0].is_short_form()
    };
    assert!(marked("[int]"));
    assert!(marked("{str: int}"));
    assert!(!marked("List<int>"));
    assert!(!marked("Map<str, int>"));
    assert!(!marked("List"));
    assert!(!marked("[int; 3]"));
    assert!(!marked("Set<int>"));
    assert!(!marked("[int]?"));
}

/// Each old form used in the current spelling gives one error with its own code. The
/// parser recovers by reading the old word as the new one, so the tree is the same.
#[test]
fn old_forms_give_one_error_each() {
    let cases: &[(&str, &str, &[&str])] = &[
        // E0216: `fn` everywhere a function can start.
        ("fn main() { }", "fc main() { }", &["E0216 1:1"]),
        ("pub fn f() { }", "pub fc f() { }", &["E0216 1:5"]),
        (
            "type T {\n    fn m(self) { }\n}",
            "type T {\n    fc m(self) { }\n}",
            &["E0216 2:5"],
        ),
        (
            "type T {\n    pub fn m(self) { }\n}",
            "type T {\n    pub fc m(self) { }\n}",
            &["E0216 2:9"],
        ),
        (
            "type T {\n    unsafe fn m(self) { }\n}",
            "type T {\n    unsafe fc m(self) { }\n}",
            &["E0216 2:12"],
        ),
        (
            "interface I {\n    fn m(self)\n}",
            "interface I {\n    fc m(self)\n}",
            &["E0216 2:5"],
        ),
        (
            "interface I {\n    unsafe fn m(self)\n}",
            "interface I {\n    unsafe fc m(self)\n}",
            &["E0216 2:12"],
        ),
        ("unsafe fn f() { }", "unsafe fc f() { }", &["E0216 1:8"]),
        (
            "extern \"C\" fn puts(s: *u8)",
            "extern \"C\" fc puts(s: *u8)",
            &["E0216 1:12"],
        ),
        (
            "extern \"C\" {\n    fn puts(s: *u8)\n}",
            "extern \"C\" {\n    fc puts(s: *u8)\n}",
            &["E0216 2:5"],
        ),
        (
            "fc f() { g(fn(x) { x }) }",
            "fc f() { g(fc(x) { x }) }",
            &["E0216 1:12"],
        ),
        (
            "fc f() { g(own fn(x) { x }) }",
            "fc f() { g(own fc(x) { x }) }",
            &["E0216 1:16"],
        ),
        (
            "fc f(g: fn(int)) { }",
            "fc f(g: fc(int)) { }",
            &["E0216 1:9"],
        ),
        (
            "fc f(g: extern fn(int)) { }",
            "fc f(g: extern fc(int)) { }",
            &["E0216 1:16"],
        ),
        (
            "fc f() { print(\"{g(fn() { 1 })}\") }",
            "fc f() { print(\"{g(fc() { 1 })}\") }",
            &["E0216 1:20"],
        ),
        // E0217: `let` in every kind of binding.
        (
            "fc f() { let x = 1 }",
            "fc f() { fix x = 1 }",
            &["E0217 1:10"],
        ),
        (
            "fc f() { let (a, b) = p }",
            "fc f() { fix (a, b) = p }",
            &["E0217 1:10"],
        ),
        (
            "fc f() { let x = g() else { return } }",
            "fc f() { fix x = g() else { return } }",
            &["E0217 1:10"],
        ),
        (
            "fc f() { let x: [int] = y }",
            "fc f() { fix x: [int] = y }",
            &["E0217 1:10"],
        ),
        // E0218: `=>` in a match arm.
        (
            "fc f() { match x { _ => 1 } }",
            "fc f() { match x { _ -> 1 } }",
            &["E0218 1:22"],
        ),
        (
            "fc f() { match x {\n    0 => 1\n    n if n > 1 => { n }\n} }",
            "fc f() { match x {\n    0 -> 1\n    n if n > 1 -> { n }\n} }",
            &["E0218 2:7", "E0218 3:16"],
        ),
        // E0219: `->` after a signature, with each kind of return type.
        ("fc f() -> int { 1 }", "fc f(): int { 1 }", &["E0219 1:8"]),
        ("fc f() -> ! { }", "fc f() ! { }", &["E0219 1:8"]),
        ("fc f() -> ! str { }", "fc f() ! str { }", &["E0219 1:8"]),
        (
            "fc f() -> int ! str { 1 }",
            "fc f(): int ! str { 1 }",
            &["E0219 1:8"],
        ),
        ("fc f() -> int! { 1 }", "fc f(): int! { 1 }", &["E0219 1:8"]),
        (
            "fc f() -> [int] { 1 }",
            "fc f(): [int] { 1 }",
            &["E0219 1:8"],
        ),
        (
            "interface I {\n    fc m(self) -> int\n}",
            "interface I {\n    fc m(self): int\n}",
            &["E0219 2:16"],
        ),
        (
            "fc f() { g(fc(x) -> int { x }) }",
            "fc f() { g(fc(x): int { x }) }",
            &["E0219 1:18"],
        ),
        (
            "fc f(g: fc(int) -> int) { }",
            "fc f(g: fc(int): int) { }",
            &["E0219 1:17"],
        ),
        (
            "fc f(g: fc(int) -> !) { }",
            "fc f(g: fc(int) !) { }",
            &["E0219 1:17"],
        ),
        // All four at once: exactly one error per old word.
        (
            "fn f() -> int {\n    let x = match 1 { _ => 2 }\n    x\n}",
            "fc f(): int {\n    fix x = match 1 { _ -> 2 }\n    x\n}",
            &["E0216 1:1", "E0217 2:5", "E0219 1:8", "E0218 2:25"],
        ),
    ];
    for (old, new, want) in cases {
        let (t_old, e_old, _) = parse_in(old, Dialect::Current);
        assert_eq!(&e_old, want, "for {old:?}");
        let t_new = tree_in(new, Dialect::Current);
        assert_eq!(t_old, t_new, "for {old:?}");
    }
    // `const fn` is still unsupported, and `fn` is reported only once.
    let (_, e, _) = parse_in("const fn sq(n: int) { }\nprint(1)", Dialect::Current);
    assert_eq!(only_codes(&e), vec!["E0216", "E0904", "E0206"]);
    // `=>` outside a match arm is just an unexpected token.
    let (_, e, _) = parse_in("fc f() { x => 1 }", Dialect::Current);
    assert_eq!(only_codes(&e), vec!["E0209"]);
}

/// Old-spelling source parsed as `Legacy` gives the same tree as its
/// translation in the current spelling.
#[test]
fn legacy_reads_the_old_spelling() {
    let pairs: &[(&str, &str)] = &[
        (
            "pub fn add<T: Num>(a: T, b: T = 1) -> T { a + b }",
            "pub fc add<T: Num>(a: T, b: T = 1): T { a + b }",
        ),
        ("fn f() -> int ! str { 0 }", "fc f(): int ! str { 0 }"),
        ("fn g() -> ! { }", "fc g() ! { }"),
        ("fn g() -> ! str { }", "fc g() ! str { }"),
        ("fn g() -> int! { 1 }", "fc g(): int! { 1 }"),
        (
            "fn f(m: Map<str, List<int>>) -> List<int> { m }",
            "fc f(m: Map<str, List<int>>): List<int> { m }",
        ),
        (
            "type P: Shape {\n    x: int\n    fn area(self) -> int { self.x }\n    unsafe fn u(self) { }\n}",
            "type P: Shape {\n    x: int\n    fc area(self): int { self.x }\n    unsafe fc u(self) { }\n}",
        ),
        (
            "interface Shape {\n    fn area(self) -> int\n    fn twice(self) -> int { 2 }\n}",
            "interface Shape {\n    fc area(self): int\n    fc twice(self): int { 2 }\n}",
        ),
        ("extern \"C\" {\n    fn puts(s: *u8) -> i32\n}", "extern \"C\" {\n    fc puts(s: *u8): i32\n}"),
        (
            "fn main() {\n    let x = f() else { return }\n    let (a, b) = p\n    var y = 1\n    \
             let s = match x {\n        0 => \"a\"\n        n if n > 1 => { \"b\" }\n        _ => \"c\"\n    }\n    \
             let g = own fn(x: int) -> int { x }\n    let h: fn(int, int) -> bool = cmp\n    \
             let k: fn(int) -> ! str = e\n    xs.map(fn(x) { x })\n    print(\"{xs.map(fn(x) -> int { x })}\")\n}",
            "fc main() {\n    fix x = f() else { return }\n    fix (a, b) = p\n    var y = 1\n    \
             fix s = match x {\n        0 -> \"a\"\n        n if n > 1 -> { \"b\" }\n        _ -> \"c\"\n    }\n    \
             fix g = own fc(x: int): int { x }\n    fix h: fc(int, int): bool = cmp\n    \
             fix k: fc(int) ! str = e\n    xs.map(fc(x) { x })\n    print(\"{xs.map(fc(x): int { x })}\")\n}",
        ),
        // `fc` and `fix` were valid names in the old spelling; migration adds `_`.
        ("fn fc(fix: int) -> int { fix }", "fc fc_(fix_: int): int { fix_ }"),
    ];
    for (old, new) in pairs {
        let t_old = tree_in(old, Dialect::Legacy);
        let t_new = tree_in(new, Dialect::Current);
        if old.contains("fn fc(") {
            assert_eq!(t_old.replace("fc", "fc_").replace("fix", "fix_"), t_new);
        } else {
            assert_eq!(t_old, t_new, "for {old:?}");
        }
    }
    // Legacy is exactly the old grammar and accepts none of the new forms.
    for src in [
        "fn f(): int { 1 }",
        "fn f() ! { }",
        "fn main() { match x { _ -> 1 } }",
        "fn main() { let x: [int] = y }",
        "fn main() { let x: {str: int} = y }",
    ] {
        let (_, e, _) = parse_in(src, Dialect::Legacy);
        assert!(!e.is_empty(), "{src:?} parsed as Legacy");
        assert!(e.iter().all(|e| e.starts_with("E02")), "{src:?}: {e:?}");
    }
}

/// The long forms in `src` as (kind, text of `open`, text of `comma`, offset of `close`).
fn long_forms(
    src: &str,
    dialect: Dialect,
    cfg: BuildCfg,
) -> Vec<(ShortKind, String, Option<String>, u32)> {
    let (_, _, long, _) = parse_cfg(src, dialect, cfg);
    long.iter()
        .map(|l| {
            let text = |s: zex_syntax::Span| src[s.lo as usize..s.hi as usize].to_string();
            assert_eq!(text(l.close), ">", "{l:?}");
            assert_eq!(l.close.hi, l.close.lo + 1);
            if let Some(c) = l.comma {
                assert_eq!(text(c), ",");
            }
            (l.kind, text(l.open), l.comma.map(text), l.close.lo)
        })
        .collect()
}

#[test]
fn long_forms_and_their_spans() {
    use ShortKind::{List, Map};
    for d in [Dialect::Current, Dialect::Legacy] {
        let kw = if d == Dialect::Current { "fc" } else { "fn" };
        let lf = |s: &str| long_forms(&s.replace("FN", kw), d, BuildCfg::default());
        // `>>` is split, one `>` for each list.
        let src = "FN f(x: List<List<int>>) { }";
        let at = src.find(">>").unwrap() as u32;
        assert_eq!(
            lf(src),
            vec![
                (List, "List<".into(), None, at),
                (List, "List<".into(), None, at + 1)
            ]
        );
        // A map type that spans two lines.
        let src = "FN f(m: Map<str,\n  int>) { }";
        assert_eq!(
            lf(src),
            vec![(
                Map,
                "Map<".into(),
                Some(",".into()),
                src.find('>').unwrap() as u32
            )]
        );
        // `>>=` and `>=` are split too.
        let src = "FN f() { var x: Map<str, List<int>>= y\nvar z: List<int>= w }";
        let a = src.find(">>=").unwrap() as u32;
        let b = src.rfind(">=").unwrap() as u32;
        assert_eq!(
            lf(src),
            vec![
                (List, "List<".into(), None, a),
                (Map, "Map<".into(), Some(",".into()), a + 1),
                (List, "List<".into(), None, b)
            ]
        );
        // Only plain `List` and `Map` with all their type arguments, and only where a type goes.
        assert_eq!(
            lf("FN f(a: Set<int>, b: std.List<int>, c: List, d: Map<int>) { }"),
            vec![]
        );
        assert_eq!(lf("FN f() { g(List<int>.new(), Map<str, int>()) }"), vec![]);
        // A type argument inside an expression counts as a type position.
        let src = "FN f() { g(List<List<int>>.new()) }";
        assert_eq!(
            lf(src),
            vec![(List, "List<".into(), None, src.find(">>").unwrap() as u32)]
        );
        // If a `<` turns out to be a comparison, long forms recorded after it are dropped.
        assert_eq!(lf("FN f() { g(a < List<int>, b > c) }"), vec![]);
        // `as`, `static`, `const`, fields, aliases, generics, returns, interpolations.
        let src = "type A = List<int>\ntype B {\n    m: Map<str, int>\n}\n\
                   static S: List<int> = x\nconst C: List<int> = y\n\
                   FN f<T: Seq<List<int>>>(x: T) { print(\"{x as List<int>}\") }";
        let n = lf(src).len();
        assert_eq!(n, 6, "{:?}", lf(src));
    }
    // Long forms are also found in code that `@if` or `const if` excludes from the build.
    let cfg = BuildCfg::default();
    let src = "@if(build.test)\nfc f(x: List<int>) { }\n\
               fc g() {\n    const if build.test { fix a: Map<str, int> = b } else { fix c: List<str> = d }\n}\n\
               type T {\n    @if(build.test)\n    fc m(self): List<int> { x }\n}";
    let (tree, errs, long, _) = parse_cfg(src, Dialect::Current, cfg);
    assert!(errs.is_empty(), "{errs:?}");
    assert!(!tree.contains("fn f"), "{tree}");
    assert!(!tree.contains("fn m"), "{tree}");
    let kinds: Vec<ShortKind> = long.iter().map(|l| l.kind).collect();
    assert_eq!(
        kinds,
        vec![
            ShortKind::List,
            ShortKind::Map,
            ShortKind::List,
            ShortKind::List
        ]
    );
    // Short forms are not reported as long forms.
    let (_, _, long, _) = parse_cfg("fc f(x: [int], y: {str: [int]}) { }", Dialect::Current, cfg);
    assert!(long.is_empty());
}

#[test]
fn hostile_inputs_in_both_spellings() {
    for d in [Dialect::Current, Dialect::Legacy] {
        for src in [
            "fn fn fn let let => => -> -> fc fix fc fix",
            "fc f() -> -> -> { } fn g() ! ! ! { }",
            "fc f(): { fc f(): [ fc(): {",
            "fix x: {{{{{{[[[[[[ = 1",
            "fix x: {fc(int): str} = 1 fix y: {fc(): {fc(): str}: int} = 2",
            "match x { => -> => -> }",
            "type T { fn fc fix let }",
            "\"{fn}{let}{=>}{fc}{fix}{\"{fn(x) -> int { x }}\"}\"",
            "fc f(x: List<List<List<int>>>>>>>= y) { }",
        ] {
            parse_in(src, d);
            parse_in(&format!("fc main() {{ {src} }}"), d);
            parse_in(&format!("fn main() {{ {src} }}"), d);
        }
        let kw = if d == Dialect::Current { "fc" } else { "fn" };
        let deep = format!(
            "{kw} f(x: {}int{}) {{ }}",
            "[".repeat(100_000),
            "]".repeat(100_000)
        );
        let (_, e, _) = parse_in(&deep, d);
        assert!(
            only_codes(&e).contains(&"E0210"),
            "{:?}",
            &e[..e.len().min(3)]
        );
        let deep = format!(
            "{kw} f(x: {}int{}) {{ }}",
            "{str: ".repeat(100_000),
            "}".repeat(100_000)
        );
        let (_, e, _) = parse_in(&deep, d);
        assert!(!e.is_empty());
        let many_fn = "fn ".repeat(100_000);
        parse_in(&many_fn, d);
    }
    // Truncate a program in the current spelling at every byte.
    let prog =
        "fc main(): int ! str {\n    fix xs: [int] = [1, 2]\n    fix m: {str: [int]} = {}\n    \
                loop x in xs { print(\"{x:>3}\") }\n    match xs.len() { 0 -> none, n -> n }\n    \
                fix f = fc(a: int): bool { a > 0 }\n}\n";
    for i in 0..prog.len() {
        if prog.is_char_boundary(i) {
            parse_in(&prog[..i], Dialect::Current);
            parse_in(&prog[..i], Dialect::Legacy);
        }
    }
}

/// One part of an explanation: the text after `Example:` or `Corrected:`.
fn explain_part(text: &str, head: &str) -> Option<String> {
    let at = text.find(&format!("\n\n{head}:\n"))?;
    let mut out = String::new();
    for l in text[at + head.len() + 4..].lines() {
        match l.strip_prefix("    ") {
            Some(l) => out.push_str(l),
            None if l.is_empty() => {}
            None => break,
        }
        out.push('\n');
    }
    Some(out)
}

/// Splits an example into Zex files, each a whole module. Top-level lines that don't
/// start a declaration are wrapped in `fc main`, as the `zex explain` test does.
/// Returns nothing for shell commands (`$ zex build`).
fn example_files(example: &str) -> Vec<String> {
    if example.starts_with("$ ") {
        return Vec::new();
    }
    const DECLS: &[&str] = &[
        "fc ",
        "type ",
        "import ",
        "test ",
        "const ",
        "extern ",
        "static ",
        "@",
        "interface ",
        "unsafe interface ",
        "pub ",
        "unsafe fc",
        "fn ",
        "unsafe fn",
        "view ",
    ];
    let mut files: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut zex = true;
    for l in example.lines() {
        let name = l.strip_prefix("// ").or(l.strip_prefix("# "));
        if let Some(n) =
            name.filter(|n| !n.contains(' ') && (n.ends_with(".zex") || *n == "zex.toml"))
        {
            if zex && !cur.trim().is_empty() {
                files.push(std::mem::take(&mut cur));
            }
            cur.clear();
            zex = n.ends_with(".zex");
            continue;
        }
        cur.push_str(l);
        cur.push('\n');
    }
    if zex && !cur.trim().is_empty() {
        files.push(cur);
    }
    let whole = example.starts_with("// src/") || example.starts_with("# zex.toml");
    files
        .into_iter()
        .map(|f| {
            if whole {
                return f;
            }
            let (mut top, mut body, mut in_top) = (String::new(), String::new(), None);
            for l in f.lines() {
                let goes_on =
                    l.is_empty() || l.starts_with([' ', '}', ')', '|']) || l.starts_with("//");
                if in_top.is_none() || !goes_on {
                    in_top = Some(DECLS.iter().any(|d| l.starts_with(d)));
                }
                let to = if in_top == Some(true) {
                    &mut top
                } else {
                    &mut body
                };
                to.push_str(l);
                to.push('\n');
            }
            if !body.trim().is_empty() {
                top.push_str(&format!("\nfc main() {{\n{body}}}\n"));
            }
            top
        })
        .collect()
}

/// The examples in `zex explain` use the current spelling: old words appear only
/// in the examples of E0216 to E0219, every correction parses without errors,
/// and every syntax example gives the code it documents.
#[test]
fn explain_examples_are_in_the_current_spelling() {
    // Not parseable programs: too many brackets to print, an internal compiler
    // error (E0441), a command line (E1101). Same idea as `NOT_CHECKED` in explain.rs.
    let not_checked = [
        "E0210", "E0215", "E0441", "E0805", "E0909", "E1101", "E1102",
    ];
    // E02xx codes reported by the checker rather than the parser.
    let checker = ["E0214"];
    let old_codes = ["E0216", "E0217", "E0218", "E0219"];
    let mut bad = Vec::new();
    for r in zex_syntax::codes::RESERVED {
        assert!(zex_syntax::codes::lookup(r).is_none(), "{r} is reserved");
    }
    for c in zex_syntax::codes::CODES {
        let (Some(wrong), Some(right)) = (
            explain_part(c.explain, "Example"),
            explain_part(c.explain, "Corrected"),
        ) else {
            bad.push(format!("{}: no Example or Corrected", c.code));
            continue;
        };
        for (which, text) in [("example", &wrong), ("correction", &right)] {
            if which == "example" && old_codes.contains(&c.code) {
                continue;
            }
            let (t, _) = toks(text);
            if t.iter()
                .any(|t| matches!(t, Tok::Kw(Kw::Fn | Kw::Let) | Tok::FatArrow))
            {
                bad.push(format!("{}: old word in the {which}", c.code));
            }
            for f in example_files(text) {
                let (_, e, _) = parse_in(&f, Dialect::Current);
                if e.iter().any(|e| old_codes.iter().any(|c| e.starts_with(c))) {
                    bad.push(format!("{}: old spelling in the {which}: {e:?}", c.code));
                }
            }
        }
        if not_checked.contains(&c.code) {
            continue;
        }
        for f in example_files(&right) {
            let (_, e, _) = parse_in(&f, Dialect::Current);
            let e: Vec<&String> = e.iter().filter(|e| !e.starts_with('W')).collect();
            if !e.is_empty() {
                bad.push(format!("{}: the correction gives {e:?}\n{f}", c.code));
            }
        }
        if (c.code.starts_with("E01") || c.code.starts_with("E02")) && !checker.contains(&c.code) {
            let said: Vec<String> = example_files(&wrong)
                .iter()
                .flat_map(|f| parse_in(f, Dialect::Current).1)
                .collect();
            if !said.iter().any(|e| e.starts_with(c.code)) {
                bad.push(format!(
                    "{}: the example does not give it: {said:?}",
                    c.code
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Long chains of type prefixes stop at the nesting limit with E0210 instead of
/// overflowing the 512 MiB stack the CLI gives the compiler, in both spellings.
#[test]
fn long_type_chains_stop_at_the_nesting_limit() {
    let cases: Vec<(Dialect, String)> = vec![
        (
            Dialect::Current,
            format!("fc f(x: {}int) {{ }}", "*".repeat(400_000)),
        ),
        (
            Dialect::Current,
            format!("fc f(x: {}int) {{ }}", "shared ".repeat(590_000)),
        ),
        (
            Dialect::Current,
            format!("fc f(x: {}int) {{ }}", "weak ".repeat(590_000)),
        ),
        (
            Dialect::Current,
            format!("fc f(x: {}int) {{ }}", "fc() ! ".repeat(300_000)),
        ),
        (
            Dialect::Current,
            format!("fc f(x: int ! {}int) {{ }}", "fc() ! ".repeat(300_000)),
        ),
        (
            Dialect::Legacy,
            format!("fn f(x: {}int) {{ }}", "*".repeat(590_000)),
        ),
        (
            Dialect::Legacy,
            format!("fn f(x: {}int) {{ }}", "fn() -> ! ".repeat(400_000)),
        ),
    ];
    for (d, src) in cases {
        let what = src[..20].to_string();
        let errs = std::thread::Builder::new()
            .stack_size(512 << 20)
            .spawn(move || {
                let mut sm = SourceMap::new();
                let f = sm.add("t.zex".into(), src.clone());
                let mut diags = Diags::default();
                let mut next = 0;
                parse_source(&src, f, &mut next, &mut diags, BuildCfg::default(), d);
                codes(&sm, &diags)
            })
            .unwrap()
            .join()
            .unwrap();
        assert!(
            only_codes(&errs).contains(&"E0210"),
            "{what} ({d:?}): {errs:?}"
        );
    }
}

/// A long form is not reported if its short form would parse differently: a `Map`
/// as the error type right after `!`, where `{` would open the body, and a `Map`
/// whose key is a function type, which would take the `: V` as its return type.
#[test]
fn long_forms_that_cannot_be_short_are_not_reported() {
    use ShortKind::{List, Map};
    let cfg = BuildCfg::default();
    for d in [Dialect::Current, Dialect::Legacy] {
        let (kw, bang, colon) = match d {
            Dialect::Current => ("fc", " !", ":"),
            Dialect::Legacy => ("fn", " -> !", " ->"),
        };
        let kinds = |s: &str| -> Vec<ShortKind> {
            let s = s
                .replace("FN", kw)
                .replace(" BANG", bang)
                .replace("COLON", colon);
            long_forms(&s, d, cfg).into_iter().map(|l| l.0).collect()
        };
        assert_eq!(kinds("FN f() BANG Map<str, int> { }"), vec![]);
        assert_eq!(kinds("FN f()COLON int ! Map<str, int> { }"), vec![]);
        assert_eq!(kinds("FN f(x: int ! Map<str, int>?) { }"), vec![]);
        assert_eq!(kinds("FN f(x: fc_t ! Map<str, int>) { }"), vec![]);
        // Types inside it, and a `List` in that position, are still reported.
        assert_eq!(kinds("FN f() BANG Map<str, List<int>> { }"), vec![List]);
        assert_eq!(kinds("FN f() BANG List<int> { }"), vec![List]);
        assert_eq!(kinds("FN f(x: Map<str, int> ! str) { }"), vec![Map]);
        // Function type keys. One that already has a return type reads back correctly.
        assert_eq!(kinds("FN f(m: Map<FN(int), str>) { }"), vec![]);
        assert_eq!(kinds("FN f(m: Map<FN(int)COLON int, str>) { }"), vec![Map]);
        assert_eq!(kinds("FN f(m: Map<str, FN(int)>) { }"), vec![Map]);
        assert_eq!(kinds("FN f(m: Map<FN(int), List<str>>) { }"), vec![List]);
    }
    // Whatever is reported parses to the same tree in its short form.
    let long = "fc f() ! List<int> { }\nfc g(m: Map<str, fc(int)>): Map<str, int> ! str { m }";
    let short = "fc f() ! [int] { }\nfc g(m: {str: fc(int)}): {str: int} ! str { m }";
    assert_eq!(long_forms(long, Dialect::Current, cfg).len(), 3);
    assert_eq!(
        tree_in(long, Dialect::Current),
        tree_in(short, Dialect::Current)
    );
}

/// A closure with `: T` directly inside an interpolation. The `:` starts
/// the format spec, like any top-level `:` there, and E0111 suggests
/// putting the closure in parentheses.
#[test]
fn closure_return_type_in_an_interpolation() {
    let help_of = |src: &str, d: Dialect| -> Vec<(String, Option<String>)> {
        let mut sm = SourceMap::new();
        let f = sm.add("t.zex".into(), src.into());
        let mut diags = Diags::default();
        lex_dialect(src, f, &mut diags, d);
        diags
            .list()
            .iter()
            .map(|x| (x.code.to_string(), x.help.clone()))
            .collect()
    };
    for src in [
        "\"{fc(x): int { x }(1)}\"",
        "\"{ own fc(x): int { x }(1)}\"",
        "\"{fc(): str { s }()}\"",
    ] {
        let said = help_of(src, Dialect::Current);
        assert_eq!(said.len(), 1, "{src}: {said:?}");
        assert_eq!(said[0].0, "E0111");
        let help = said[0].1.as_deref().unwrap_or("");
        assert!(help.contains("parentheses"), "{src}: {help}");
    }
    // Other invalid formats, and the old spelling, don't get that suggestion.
    for (src, d) in [
        ("\"{x:>q}\"", Dialect::Current),
        ("\"{fcx(1): int}\"", Dialect::Current),
        ("\"{fc(1): int}\"", Dialect::Legacy),
    ] {
        let said = help_of(src, d);
        assert_eq!(said.len(), 1, "{src}: {said:?}");
        assert_eq!(said[0].0, "E0111");
        assert!(said[0].1.is_none(), "{src}: {said:?}");
    }
    // In parentheses, or nested inside a call, it parses as a closure.
    assert_eq!(
        body("\"{(fc(x): int { x })(1)}\""),
        "(str {(call (fn (x) -> int {x}) 1)})"
    );
    assert_eq!(
        body("\"{xs.map(fc(x): int { x })}\""),
        "(str {(call (. xs map) (fn (x) -> int {x}))})"
    );
}

/// With a `:` after the signature but no type before the body, the error asks for a
/// type there, not for the `:` of a map.
#[test]
fn forgotten_return_type_after_colon() {
    for src in [
        "fc f(x: int): { x }",
        "fc main() { g(fc(x): { x }) }",
        "fc f(): {\n    1\n}",
    ] {
        let (_, d) = module_of(src);
        assert_eq!(d.list().len(), 1, "{src}: {:?}", d.list());
        assert_eq!(d.list()[0].code, "E0201");
        assert!(
            d.list()[0].label.contains("a type after the `:`"),
            "{:?}",
            d.list()[0]
        );
        let at = d.list()[0].span.lo as usize;
        assert_eq!(&src[at..at + 1], "{");
    }
    // A map type in that position still works.
    assert_eq!(
        tree_in("fc f(): {str: int} { m }", Dialect::Current),
        "(fn f () -> Map<str, int> {m})"
    );
}

/// A map key that ends in a function type keeps the long form, even behind `*`,
/// `shared`, `weak`, the error side of `!` or a function's return type. Any other
/// key is reported, and its short form gives the same tree.
#[test]
fn map_keys_that_end_in_a_function_type_stay_long() {
    let cfg = BuildCfg::default();
    let n = |src: &str, d: Dialect| long_forms(src, d, cfg).len();
    for key in [
        "*fn(int)",
        "shared fn(int)",
        "weak fn(int)",
        "int ! fn(int)",
        "fn() -> fn(int)",
        "fn() -> *fn(int)",
        "*shared fn() -> int ! fn(int)",
    ] {
        let src = format!("fn f(m: Map<{key}, str>) {{ }}");
        assert_eq!(n(&src, Dialect::Legacy), 0, "{src}");
    }
    // The old `fn(int)!` is a Result. Migration writes it as `(fc(int))!`, which works
    // as a short key, so it is reported just like `(fc(int))!` below.
    assert_eq!(n("fn f(m: Map<fn(int)!, str>) { }", Dialect::Legacy), 1);
    for key in [
        "*fc(int)",
        "shared fc(int)",
        "weak fc(int)",
        "int ! fc(int)",
        "fc(): fc(int)",
    ] {
        let src = format!("fc f(m: Map<{key}, str>) {{ }}");
        assert_eq!(n(&src, Dialect::Current), 0, "{src}");
    }
    // These end in `?`, `)`, a signature's `!`, or a plain type. They are reported,
    // and the short form gives the same tree.
    for (key, short) in [
        ("fc(int)?", "{fc(int)?: str}"),
        ("(fc(int), int)", "{(fc(int), int): str}"),
        ("fc(int) !", "{fc(int) !: str}"),
        ("*fc(int): int", "{*fc(int): int: str}"),
        ("fc(): int!", "{fc(): int!: str}"),
        ("shared int", "{shared int: str}"),
        // A function or an error, using grouping parentheses.
        ("(fc(int))!", "{(fc(int))!: str}"),
        ("(*fc(int)) ! str", "{(*fc(int)) ! str: str}"),
    ] {
        let long = format!("fc f(m: Map<{key}, str>) {{ }}");
        assert_eq!(n(&long, Dialect::Current), 1, "{long}");
        let short = format!("fc f(m: {short}) {{ }}");
        assert_eq!(
            tree_in(&long, Dialect::Current),
            tree_in(&short, Dialect::Current)
        );
    }
}

/// After a signature's `:`, only a `{` that can't start a map type gives "expected
/// a type after the `:`". A malformed map type keeps its own error.
#[test]
fn broken_map_type_after_a_signature_keeps_its_error() {
    let errs = |src: &str| {
        let (_, d) = module_of(src);
        d.list()
            .iter()
            .map(|e| (e.code, e.span.lo as usize, e.label.clone()))
            .collect::<Vec<_>>()
    };
    let says_type =
        |e: &[(&str, usize, String)]| e.iter().any(|x| x.2.contains("a type after the `:`"));
    let e = errs("fc f(): {str: int");
    assert!(e.iter().any(|x| x.0 == "E0202"), "{e:?}");
    assert!(!says_type(&e), "{e:?}");
    let src = "fc f(): {str: in t} { }";
    let e = errs(src);
    assert!(!says_type(&e), "{e:?}");
    assert_eq!(e[0].1, src.find("in t").unwrap(), "{e:?}");
    let src = "fc f(): {str: [int} { }";
    let e = errs(src);
    assert!(!says_type(&e), "{e:?}");
    assert_eq!(e[0].1, src.find('}').unwrap(), "{e:?}");
    let e = errs(&format!("fc f(): {}", "{".repeat(1_000_000)));
    assert!(
        e.iter().any(|x| x.0 == "E0210"),
        "{:?}",
        &e[..e.len().min(3)]
    );
    assert!(!says_type(&e));
    // A function type as the key keeps its own help text.
    let (_, d) = module_of("fc f(): {fc(int): str} { }");
    assert!(
        d.list()[0]
            .help
            .as_deref()
            .unwrap_or("")
            .contains("Map<fc(int), str>"),
        "{:?}",
        d.list()
    );
    // The type was forgotten: the body holds a name, or nothing that looks like a type.
    for src in [
        "fc f(): { x }",
        "fc f(): { }",
        "fc f(): { 1 }",
        "fc f(): { x.y() }",
    ] {
        let e = errs(src);
        assert_eq!(e.len(), 1, "{src}: {e:?}");
        assert!(says_type(&e), "{src}: {e:?}");
        assert_eq!(e[0].1, src.find('{').unwrap());
    }
}

/// A function type in an interpolation, `"{x as fc(): int}"`, gets the same help.
#[test]
fn function_type_in_an_interpolation_gets_the_help() {
    let said = |src: &str| {
        let mut sm = SourceMap::new();
        let f = sm.add("t.zex".into(), src.into());
        let mut diags = Diags::default();
        lex_dialect(src, f, &mut diags, Dialect::Current);
        diags
            .list()
            .iter()
            .map(|x| (x.code, x.help.clone()))
            .collect::<Vec<_>>()
    };
    for src in ["\"{x as fc(): int}\"", "\"{f(x) as fc (int): int}\""] {
        let s = said(src);
        assert_eq!(s.len(), 1, "{src}: {s:?}");
        assert!(
            s[0].1.as_deref().unwrap_or("").contains("parentheses"),
            "{src}: {s:?}"
        );
    }
    for src in [
        "\"{fcx(1): int}\"",
        "\"{afc(1): int}\"",
        "\"{x.fc_(1): int}\"",
    ] {
        let s = said(src);
        assert_eq!(s.len(), 1, "{src}: {s:?}");
        assert!(s[0].1.is_none(), "{src}: {s:?}");
    }
}

/// Where a type is expected, `!` after a function type belongs to that function.
/// "A function or an error" needs grouping parentheses, and parentheses around a
/// single type mean just that type.
#[test]
fn grouping_parentheses_in_types() {
    let ty = |t: &str| {
        let out = body(&format!("fix x: {t} = y"));
        out["(let x: ".len()..out.len() - " y)".len()].to_string()
    };
    // A function that may fail: the `!` binds to the function.
    assert_eq!(ty("fc(int) !"), "fn(int) -> !");
    assert_eq!(ty("fc(int): str!"), "fn(int) -> str !");
    assert_eq!(ty("fc(int): str ! E"), "fn(int) -> str ! E");
    // A function, or an error.
    assert_eq!(ty("(fc(int))!"), "fn(int) !");
    assert_eq!(ty("(fc(int)) ! E"), "fn(int) ! E");
    assert_eq!(ty("((int))"), "int");
    assert_eq!(ty("(int)?"), "int?");
    assert_eq!(ty("[(fc(int))!]"), "List<fn(int) !>");
    assert_eq!(ty("(fc(int))?"), "fn(int)?");
    assert_eq!(ty("([int])"), "List<int>");
    // With grouping parentheses, a map with a function key can use the short form.
    // It is the same type as the long form, which error messages still suggest.
    assert_eq!(ty("{(fc(int)): str}"), ty("Map<fc(int), str>"));
    assert_eq!(ty("{(fc(int)): str}"), "Map<fn(int), str>");
    // A tuple stays a tuple; `(T,)` and `()` are still not types.
    assert_eq!(ty("(int, str)"), "(int, str)");
    assert_eq!(ty("((int), (str))"), "(int, str)");
    assert_eq!(only_codes(&body_errs("fix x: (int,) = y")), vec!["E0201"]);
    assert_eq!(only_codes(&body_errs("fix x: () = y")), vec!["E0201"]);
    // Same tree, same ids and same inner type span as the old `fn(int)!` in
    // Legacy. A short form inside parentheses is still marked as one.
    let old = "fn f(g: fn(int)!, h: List<int>) { }";
    let new = "fc f(g: (fc(int))!, h: ([int])) { }";
    let (to, eo, _, no) = parse_cfg(old, Dialect::Legacy, BuildCfg::default());
    let (tn, en, _, nn) = parse_cfg(new, Dialect::Current, BuildCfg::default());
    assert!(eo.is_empty() && en.is_empty(), "{eo:?} {en:?}");
    assert_eq!(to, tn);
    assert_eq!(no, nn);
    let (m, _) = module_of(new);
    let ts = types_of(&m);
    let text = |t: &TypeExpr| new[t.span.lo as usize..t.span.hi as usize].to_string();
    let texts: Vec<String> = ts.iter().map(text).collect();
    assert_eq!(texts, vec!["(fc(int))!", "fc(int)", "[int]", "int"]);
    assert!(ts[2].is_short_form());
    // Legacy keeps the old grammar, where a single type in parentheses is an error.
    let (_, e, _) = parse_in("fn f(g: (int)) { }", Dialect::Legacy);
    assert_eq!(only_codes(&e), vec!["E0201"]);
}

// ------------------------------------------- look-aheads and line ends
//
// These compare printed trees, in the old spelling (which `zex fmt --migrate` reads) and the new.

const MODE_HEAD_OLD: &str = "fn mk() -> List<int> { [1, 2] }
fn take(own xs: List<int>) -> int { xs.len() }
fn grow(mut xs: List<int>) { xs.push(1) }
fn call(f: fn() -> int) -> int { f() }
";

const MODE_HEAD_NEW: &str = "fc mk(): [int] { [1, 2] }
fc take(own xs: [int]): int { xs.len() }
fc grow(mut xs: [int]) { xs.push(1) }
fc call(f: fc(): int): int { f() }
";

fn mode_main(d: Dialect, body: &str) -> String {
    match d {
        Dialect::Legacy => {
            format!("{MODE_HEAD_OLD}fn main() {{\n    var xs = mk()\n    {body}\n}}\n")
        }
        Dialect::Current => {
            format!("{MODE_HEAD_NEW}fc main() {{\n    var xs = mk()\n    {body}\n}}\n")
        }
    }
}

fn plain_main(d: Dialect, body: &str) -> String {
    let kw = if d == Dialect::Legacy { "fn" } else { "fc" };
    format!("{kw} main() {{\n    {body}\n}}\n")
}

/// Checks that `given` parses in `d` without errors, to the same tree and codes as
/// `one`. Warnings, such as W0001 for an unknown annotation, must match too. Any
/// mismatch is added to `wrong`.
fn reads_as(given: &str, one: &str, d: Dialect, wrong: &mut Vec<String>) {
    let (tg, eg, _) = parse_in(given, d);
    let (to, eo, _) = parse_in(one, d);
    let errors = |e: &[String]| e.iter().any(|x| x.starts_with('E'));
    if errors(&eg) || errors(&eo) || only_codes(&eg) != only_codes(&eo) {
        wrong.push(format!("{given:?} {eg:?} | {one:?} {eo:?} ({d:?})"));
    } else if tg != to {
        wrong.push(format!("{given:?} ({d:?}): {tg}\n  and not: {to}"));
    }
}

/// `zex fmt --migrate` must not change the tree of an old program.
fn moves_with_its_tree(old: &str, wrong: &mut Vec<String>) {
    match zex_syntax::migrate::migrate(old) {
        Ok((new, _)) => {
            let (to, eo, _) = parse_in(old, Dialect::Legacy);
            let (tn, en, _) = parse_in(&new, Dialect::Current);
            if !eo.is_empty() || !en.is_empty() || to != tn {
                wrong.push(format!("{old:?} moved to {new:?}: {eo:?} {en:?}"));
            }
        }
        Err(e) => wrong.push(format!("{old:?} not moved: {e}")),
    }
}

/// Inside `(...)` and `[...]` line ends are ignored, also after a mode word:
/// `own`, a line end and `fc` make an `own` closure, exactly as on one line.
/// The mistake to guard against is reading `own` as the mode of an argument
/// that is a closure without `own`.
#[test]
fn a_line_end_after_own_before_fn() {
    let mut wrong = Vec::new();
    let old = [
        // As an argument.
        (
            "print(call(own \nfn() -> int { 1 }))",
            "print(call(own fn() -> int { 1 }))",
        ),
        // In parentheses.
        (
            "let f = (own \nfn() -> int { 1 })\n    print(f())",
            "let f = (own fn() -> int { 1 })\n    print(f())",
        ),
        // In a list.
        (
            "let f = [own \nfn() -> int { 1 }]",
            "let f = [own fn() -> int { 1 }]",
        ),
        // After `shared`.
        (
            "let f = (shared own \nfn() -> int { 1 })",
            "let f = (shared own fn() -> int { 1 })",
        ),
        // `const`, a line end and `if` form `const if` in the same way.
        (
            "print((const \nif true { 1 } else { 2 }))",
            "print((const if true { 1 } else { 2 }))",
        ),
        // With a comment in between.
        (
            "print(call(own // c\nfn() -> int { 1 }))",
            "print(call(own fn() -> int { 1 }))",
        ),
    ];
    let new = [
        (
            "print(call(own \nfc(): int { 1 }))",
            "print(call(own fc(): int { 1 }))",
        ),
        (
            "fix f = (own \nfc(): int { 1 })\n    print(f())",
            "fix f = (own fc(): int { 1 })\n    print(f())",
        ),
        (
            "fix f = [own \nfc(): int { 1 }]",
            "fix f = [own fc(): int { 1 }]",
        ),
        (
            "fix f = (shared own \nfc(): int { 1 })",
            "fix f = (shared own fc(): int { 1 })",
        ),
        (
            "print((const \nif true { 1 } else { 2 }))",
            "print((const if true { 1 } else { 2 }))",
        ),
        (
            "print(call(own // c\nfc(): int { 1 }))",
            "print(call(own fc(): int { 1 }))",
        ),
    ];
    for (g, o) in old {
        let (g, o) = (mode_main(Dialect::Legacy, g), mode_main(Dialect::Legacy, o));
        reads_as(&g, &o, Dialect::Legacy, &mut wrong);
        moves_with_its_tree(&g, &mut wrong);
    }
    for (g, o) in new {
        let d = Dialect::Current;
        reads_as(&mode_main(d, g), &mode_main(d, o), d, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A line end after a mode word in every other position. Inside brackets
/// it is ignored; in a block it ends the statement, so the value is
/// missing and that is an error.
#[test]
fn a_line_end_after_a_mode_word() {
    let mut wrong = Vec::new();
    for d in [Dialect::Legacy, Dialect::Current] {
        let legacy = d == Dialect::Legacy;
        let (fix, fc, list, arrow) = if legacy {
            ("let", "fn", "List<int>", "=>")
        } else {
            ("fix", "fc", "[int]", "->")
        };
        let ret = |t: &str| {
            if legacy {
                format!(" -> {t}")
            } else {
                format!(": {t}")
            }
        };
        let int = ret("int");
        let in_brackets = [
            "print(take(own \nxs))".to_string(),
            "grow(mut \nxs)".to_string(),
            format!("{fix} s = (shared own \nmk())"),
            format!("{fix} f = {fc}(own \nx: {list}){int} {{ x.len() }}"),
            format!("{fix} g = {fc}(mut \nx: {list}) {{ x.push(1) }}"),
            format!("print((match own \nxs {{ _ {arrow} 1 }}))"),
            format!("print((match mut \nxs {{ _ {arrow} 1 }}))"),
        ];
        for g in in_brackets {
            let o = g.replace(" \n", " ");
            reads_as(&mode_main(d, &g), &mode_main(d, &o), d, &mut wrong);
        }
        let items = [
            format!("{fc} t(own \nxs: {list}){int} {{ xs.len() }}\n"),
            format!("{fc} t(mut \nxs: {list}) {{ xs.push(1) }}\n"),
            format!("{fc} c(f: {fc}(own \n{list}){int}){int} {{ f([1]) }}\n"),
            format!("{fc} c(f: {fc}(mut \n{list})) {{}}\n"),
        ];
        for g in items {
            reads_as(&g, &g.replace(" \n", " "), d, &mut wrong);
        }
        let closure = format!("{fc}(){int} {{ 1 }}");
        let in_a_block = [
            format!("{fix} v = own \nxs"),
            format!("{fix} v = mut \nxs"),
            format!("{fix} v = own \n{closure}"),
            format!("{fix} v = shared own \n{closure}"),
            format!("{fix} v = match own \nxs {{ _ {arrow} 1 }}"),
            "loop x in own \nxs { print(x) }".to_string(),
            "loop x in mut \nxs { print(x) }".to_string(),
        ];
        for g in in_a_block {
            let text = mode_main(d, &g);
            // It has to be an error, not just a warning.
            if !parse_in(&text, d).1.iter().any(|x| x.starts_with('E')) {
                wrong.push(format!("{text:?} is taken ({d:?})"));
            }
            // The line end is the only thing wrong: joined, the line parses.
            let one = mode_main(d, &g.replace(" \n", " "));
            let e = parse_in(&one, d).1;
            if !e.is_empty() {
                wrong.push(format!("{one:?} is refused: {e:?}"));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A line end after `.` is ignored, so `x as io.`, a line end and `Failure` is the
/// cast `x as io.Failure`. The same holds when the next line starts with `.Failure`.
/// It must not be parsed as `(x as io).Failure`, which would be a field access on
/// the result of the cast.
#[test]
fn a_line_end_after_a_dot_in_a_cast() {
    let mut wrong = Vec::new();
    for d in [Dialect::Legacy, Dialect::Current] {
        let fix = if d == Dialect::Legacy { "let" } else { "fix" };
        let main = |body: String| plain_main(d, &body);
        let given = main(format!("{fix} f = err as io.\n        Failure"));
        for (other, same) in [
            (format!("{fix} f = err as io.Failure"), true),
            (format!("{fix} f = err as io\n        .Failure"), true),
            (format!("{fix} f = (err as io).Failure"), false),
        ] {
            let other = main(other);
            let (tg, eg, _) = parse_in(&given, d);
            let (to, eo, _) = parse_in(&other, d);
            if !eg.is_empty() || !eo.is_empty() || (tg == to) != same {
                wrong.push(format!("{given:?} and {other:?} ({d:?}): {tg} | {to}"));
            }
        }
        reads_as(
            &main("g(err as io.\nFailure)".into()),
            &main("g(err as io.Failure)".into()),
            d,
            &mut wrong,
        );
        if d == Dialect::Legacy {
            moves_with_its_tree(&given, &mut wrong);
        }
    }
    // Check the tree itself, not just that both forms agree.
    let t = tree_in(
        &plain_main(Dialect::Current, "fix f = err as io.\n    Failure"),
        Dialect::Current,
    );
    assert!(t.contains("(as err io.Failure)"), "{t}");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The parser's other look-aheads treat line ends the same way: one
/// inside `(...)`, or after a `.`, gives the same tree as the
/// program written on one line.
#[test]
fn a_line_end_in_a_look_ahead() {
    let mut wrong = Vec::new();
    for d in [Dialect::Legacy, Dialect::Current] {
        let legacy = d == Dialect::Legacy;
        let (fix, fc, arrow) = if legacy {
            ("let", "fn", "=>")
        } else {
            ("fix", "fc", "->")
        };
        let main = |body: String| plain_main(d, &body);
        for (given, one) in [
            // A named argument.
            (main("f(a\n: 1)".into()), main("f(a: 1)".into())),
            (
                main(format!("f({fc}() {{ h(x\n: 1) }})")),
                main(format!("f({fc}() {{ h(x: 1) }})")),
            ),
            // A named sub-pattern.
            (
                main(format!(
                    "f(match v {{ Some(x\n: p) {arrow} 1, _ {arrow} 2 }})"
                )),
                main(format!(
                    "f(match v {{ Some(x: p) {arrow} 1, _ {arrow} 2 }})"
                )),
            ),
            // A path in a pattern.
            (
                main(format!("f(match v {{ A.\nB(x) {arrow} 1, _ {arrow} 2 }})")),
                main(format!("f(match v {{ A.B(x) {arrow} 1, _ {arrow} 2 }})")),
            ),
            // A value as a type argument.
            (
                main("f(g<N\n+ 1>(x))".into()),
                main("f(g<N + 1>(x))".into()),
            ),
            // `with x = ...` inside brackets.
            (
                main("f(with x\n= y { 1 })".into()),
                main("f(with x = y { 1 })".into()),
            ),
            // Paths in types and annotations.
            (
                main(format!("{fix} x: a.\nb = 1")),
                main(format!("{fix} x: a.b = 1")),
            ),
            (
                main(format!("f({fc}() {{ {fix} v: m.\nT = 1 }})")),
                main(format!("f({fc}() {{ {fix} v: m.T = 1 }})")),
            ),
            (
                format!("{fc} f(x: a.\nb) {{}}\n"),
                format!("{fc} f(x: a.b) {{}}\n"),
            ),
            (
                format!("@a.\nb\n{fc} f() {{}}\n"),
                format!("@a.b\n{fc} f() {{}}\n"),
            ),
        ] {
            reads_as(&given, &one, d, &mut wrong);
        }
        // `group`, a line end and `{` inside brackets start a group, as on one line.
        let (given, one) = (main("f(group\n{ })".into()), main("f(group { })".into()));
        reads_as(&given, &one, d, &mut wrong);
    }
    // The same goes for `select`, which exists only in the current spelling.
    let d = Dialect::Current;
    let main = |s: &str| plain_main(d, s);
    reads_as(
        &main("f(select\n{ v = c.recv() -> v })"),
        &main("f(select { v = c.recv() -> v })"),
        d,
        &mut wrong,
    );
    // `else ->` on its own line is a separate arm, not an `else` for the arm before it.
    let arms = [
        (
            "v = c.recv() -> v\nelse -> 1",
            "v = c.recv() -> v, else -> 1",
        ),
        (
            "c.recv() -> { 1 }\nafter 1s -> 2",
            "c.recv() -> { 1 }, after 1s -> 2",
        ),
        (
            "c.recv() -> a\nelse 2\nelse -> 1",
            "c.recv() -> a else 2, else -> 1",
        ),
    ];
    for (given, one) in arms {
        let of = |arms: &str| main(&format!("fix x = select {{\n{arms}\n}}"));
        reads_as(&of(given), &of(one), d, &mut wrong);
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// A guard ending in a cast to a function type: `_ if f as fc() -> 1`. The arm's
/// `->` directly follows `fc()`, where it looks like the old return type arrow. We
/// report an error rather than guess: E0219 suggests parentheses around the cast,
/// and `_ if (f as fc()) -> 1` parses as the arm.
#[test]
fn a_cast_to_a_function_type_ends_a_guard() {
    let main = |arm: &str| {
        format!("fc main() {{\n    match v {{\n        {arm}\n        _ -> 2\n    }}\n}}\n")
    };
    let first = |src: &str| {
        let (_, d) = module_of(src);
        let x = d.list().first().expect("an error");
        (x.code, x.help.clone().unwrap_or_default())
    };
    let parens = "write the cast to a function type in parentheses: `_ if (f as fc()) -> 1`";
    // The error comes with the help for this case.
    let (code, help) = first(&main("_ if f as fc() -> 1"));
    assert_eq!(code, "E0219");
    assert!(help.contains(parens), "{help}");
    let (code, help) = first(&main("_ if ok && f as fc(int) -> 1"));
    assert_eq!(code, "E0219");
    assert!(help.contains(parens), "{help}");
    // With parentheses it parses as an arm with the cast in its guard.
    let (m, d) = module_of(&main("_ if (f as fc()) -> 1"));
    assert!(d.list().is_empty(), "{:?}", d.list());
    let t = printer::module(&m);
    assert!(t.contains("(as f "), "{t}");
    // Everywhere else E0219 keeps its usual help: in brackets inside a guard,
    // in a parameter of the cast's function type, in the cast's type
    // arguments, in the condition of an `if` inside a guard, in an arm's
    // value, and in a signature.
    for src in [
        main("_ if g(f as fc() -> int) -> 1"),
        main("_ if (f as fc(fc() -> int)) -> 1"),
        main("_ if f as Box<fc() -> int> -> 1"),
        main("_ if f as fc(): Box<fc() -> int> -> 1"),
        main("_ if if g as fc() -> int { a } else { b } -> 1"),
        main("_ -> f as fc() -> int"),
        "fc f() -> int { 1 }\n".to_string(),
    ] {
        let (code, help) = first(&src);
        assert_eq!(code, "E0219", "{src}");
        assert!(!help.contains("parentheses"), "{src}: {help}");
    }
}
