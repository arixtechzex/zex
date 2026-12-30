use super::*;

fn lines(s: &str) -> usize {
    s.bytes().filter(|&b| b == b'\n').count()
}

/// `migrate`, with the checks every result must pass: the lines stay, the edits
/// give the text, and `canonical` has nothing left to do.
fn mig(src: &str) -> String {
    let (out, edits) = migrate(src).unwrap_or_else(|e| panic!("refused: {e}\n{src}"));
    assert_eq!(lines(&out), lines(src));
    assert_eq!(apply(src, &edits).ok().as_deref(), Some(out.as_str()));
    if parse(src, Dialect::Legacy).is_ok() {
        let (again, more) = canonical(&out).unwrap_or_else(|e| panic!("{e}\n{out}"));
        assert_eq!(again, out);
        assert!(more.is_empty());
    }
    out
}

#[test]
fn migrate_keywords() {
    let src = "fn main() {\n    let x = 1\n    var y = x\n    print(y)\n}\n";
    let want = "fc main() {\n    fix x = 1\n    var y = x\n    print(y)\n}\n";
    assert_eq!(mig(src), want);
}

#[test]
fn migrate_match_arms() {
    let src = "fn f(x: int) -> str {\n    match x {\n        1 => \"one\",\n        _ => { \"many\" }\n    }\n}\n";
    let want = "fc f(x: int): str {\n    match x {\n        1 -> \"one\",\n        _ -> { \"many\" }\n    }\n}\n";
    assert_eq!(mig(src), want);
}

#[test]
fn migrate_signatures() {
    let cases = [
        ("fn f(x: int) -> int { x }\n", "fc f(x: int): int { x }\n"),
        ("fn f(x: int)->int { x }\n", "fc f(x: int): int { x }\n"),
        ("fn f() -> int! { 1 }\n", "fc f(): int! { 1 }\n"),
        ("fn f() -> int ! E { 1 }\n", "fc f(): int ! E { 1 }\n"),
        ("fn f() -> ! E { }\n", "fc f() ! E { }\n"),
        ("fn f() -> ! { }\n", "fc f() ! { }\n"),
        ("fn f()->! { }\n", "fc f() ! { }\n"),
        ("fn f() -> !E { }\n", "fc f() !E { }\n"),
        ("fn f() { }\n", "fc f() { }\n"),
        (
            "fn f(\n    a: int,\n) -> int {\n    a\n}\n",
            "fc f(\n    a: int,\n): int {\n    a\n}\n",
        ),
        (
            "fn ap(f: fn(int) -> int) -> int { f(1) }\n",
            "fc ap(f: fc(int): int): int { f(1) }\n",
        ),
        (
            "fn main() {\n    let g = fn(x: int) -> int { x + 1 }\n    print(g(1))\n}\n",
            "fc main() {\n    fix g = fc(x: int): int { x + 1 }\n    print(g(1))\n}\n",
        ),
        (
            "interface S {\n    fn n(self) -> int\n}\n",
            "interface S {\n    fc n(self): int\n}\n",
        ),
        (
            "fn f() /* why */ -> int { 1 }\n",
            "fc f() /* why */ : int { 1 }\n",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(mig(src), want, "{src}");
    }
}

#[test]
fn migrate_short_forms() {
    let cases = [
        ("fn f(x: List<int>) { }\n", "fc f(x: [int]) { }\n"),
        ("fn f(x: List<List<int>>) { }\n", "fc f(x: [[int]]) { }\n"),
        (
            "fn f(x: Map<str, List<int>>) -> List<Map<str, int>> { [] }\n",
            "fc f(x: {str: [int]}): [{str: int}] { [] }\n",
        ),
        (
            "fn f(x: List<List<List<int>>>) { }\n",
            "fc f(x: [[[int]]]) { }\n",
        ),
        ("fn f(x: List<int>?) { }\n", "fc f(x: [int]?) { }\n"),
        ("fn f(x: Set<List<int>>) { }\n", "fc f(x: Set<[int]>) { }\n"),
        (
            "fn main() {\n    let m: Map<str, int> = Map()\n    let x = m as Map<str, int>\n}\n",
            "fc main() {\n    fix m: {str: int} = Map()\n    fix x = m as {str: int}\n}\n",
        ),
        (
            "fn f(m: Map<\n    str,\n    List<int>\n>) { }\n",
            "fc f(m: {\n    str:\n    [int]\n}) { }\n",
        ),
        ("fn f(x: [int; 3]) { }\n", "fc f(x: [int; 3]) { }\n"),
    ];
    for (src, want) in cases {
        assert_eq!(mig(src), want, "{src}");
    }
}

#[test]
fn migrate_leaves_expressions() {
    // `List<int>` before `(` or `.` in an expression is not a type position.
    let src = "fn main() {\n    let xs = List<int>()\n    print(xs.len())\n}\n";
    let want = "fc main() {\n    fix xs = List<int>()\n    print(xs.len())\n}\n";
    assert_eq!(mig(src), want);
    let src = "fn main() { print(f<List<int>>(1)) }\n";
    let want = "fc main() { print(f<[int]>(1)) }\n";
    assert_eq!(mig(src), want);
}

#[test]
fn migrate_interpolation() {
    let src = "fn main() {\n    print(\"{xs.map(fn(x) -> int { x })} and {ys.map(fn(y) { let z = y })}\")\n}\n";
    let want = "fc main() {\n    print(\"{xs.map(fc(x): int { x })} and {ys.map(fc(y) { fix z = y })}\")\n}\n";
    assert_eq!(mig(src), want);
    // Nested texts.
    let src = "fn main() { print(\"a {f(\"b {g(fn() -> int { 1 })}\")}\") }\n";
    let want = "fc main() { print(\"a {f(\"b {g(fc(): int { 1 })}\")}\") }\n";
    assert_eq!(mig(src), want);
}

#[test]
fn migrate_leaves_comments_and_texts() {
    let src = "// fn let => -> List<int>\n/* fn f() -> int\n let */\nfn main() {\n    print(\"fn let => ) -> int List<int>\") // let\n    print(r\"fn {let}\")\n    print(c\"let\")\n    print(\"\"\"\n        fn let\n        \"\"\")\n}\n";
    let want = "// fn let => -> List<int>\n/* fn f() -> int\n let */\nfc main() {\n    print(\"fn let => ) -> int List<int>\") // let\n    print(r\"fn {let}\")\n    print(c\"let\")\n    print(\"\"\"\n        fn let\n        \"\"\")\n}\n";
    assert_eq!(mig(src), want);
}

#[test]
fn migrate_renames_fc_and_fix() {
    let src = "fn fc(x: int) -> int { x }\nfn main() {\n    let fix = fc(1)\n    print(\"{fc(fix)}\")\n}\n";
    let want = "fc fc_(x: int): int { x }\nfc main() {\n    fix fix_ = fc_(1)\n    print(\"{fc_(fix_)}\")\n}\n";
    assert_eq!(mig(src), want);
    let m = migrate_file(src, FileKind::Zex).unwrap();
    let names: Vec<_> = m.renames.iter().map(|r| r.1).collect();
    assert_eq!(names, ["fc", "fix", "fc", "fc", "fix"]);
    assert_eq!(m.renames[0].0, 3);
}

#[test]
fn migrate_refuses_a_rename_that_clashes() {
    let src = "fn fc_() { }\nfn fc() { }\n";
    let e = migrate(src).unwrap_err();
    assert!(e.starts_with("1:4: `fc` is a keyword now"), "{e}");
    assert!(migrate_file(src, FileKind::Zex).is_err());
    // `fix_` alone is no clash, nor is `fc_` when nothing is renamed `fc_`.
    assert_eq!(
        mig("fn fc_() { let fix_ = 1 }\n"),
        "fc fc_() { fix fix_ = 1 }\n"
    );
    assert!(migrate("fn fix_() { }\nfn f() { let fix = 1 }\n").is_err());
}

#[test]
fn migrate_broken_file() {
    let src = "fn main( {\n    let x: List<int> = 1 => 2\n}\n";
    let want = "fc main( {\n    fix x: List<int> = 1 -> 2\n}\n";
    assert_eq!(mig(src), want);
    assert!(canonical(want).is_err());
    let m = migrate_file(src, FileKind::Zex).unwrap();
    assert_eq!(m.text, want);
    assert_eq!(m.notes.len(), 1);
    assert!(m.notes[0].1.contains("token edits only"));
    // The second run leaves it, and says nothing.
    let m2 = migrate_file(&m.text, FileKind::Zex).unwrap();
    assert_eq!(m2.text, want);
    assert!(m2.edits.is_empty());
    assert!(m2.notes[0].1.contains("does not parse") && m2.notes[0].1.contains("left as is"));
    // A text that is never closed.
    let src = "fn main() {\n    let s = \"abc\n}\n";
    assert_eq!(mig(src), "fc main() {\n    fix s = \"abc\n}\n");
}

#[test]
fn migrate_refuses_what_would_not_parse() {
    // In the decided spelling the `:` of a closure at the top of an interpolation
    // starts a format: the tool says so rather than writing a wrong program.
    let src = "fn main() { print(\"{fn(x: int) -> int { x }}\") }\n";
    let e = migrate(src).unwrap_err();
    assert!(e.contains("does not parse"), "{e}");
}

#[test]
fn canonical_rewrites_and_is_idempotent() {
    let src = "fc f(x: List<int>, m: Map<str, List<int>>): List<int> { x }\n";
    let (out, edits) = canonical(src).unwrap();
    assert_eq!(out, "fc f(x: [int], m: {str: [int]}): [int] { x }\n");
    assert_eq!(edits.len(), 9);
    let (again, none) = canonical(&out).unwrap();
    assert_eq!(again, out);
    assert!(none.is_empty());
    // A file that does not parse is refused.
    assert!(canonical("fc f( {\n").is_err());
    // The old spelling is not the decided one.
    assert!(canonical("fn f() => { }\n").is_err());
}

#[test]
fn migrate_file_old_then_new() {
    let src = "fn f(x: List<int>) -> int { let y = x.len()\n y }\n";
    let m = migrate_file(src, FileKind::Zex).unwrap();
    assert_eq!(m.text, "fc f(x: [int]): int { fix y = x.len()\n y }\n");
    let m2 = migrate_file(&m.text, FileKind::Zex).unwrap();
    assert_eq!(m2.text, m.text);
    assert!(m2.edits.is_empty());
    // NEW files only get the short forms, never the renaming.
    let new = "fc f(x: List<int>) { }\n";
    let m3 = migrate_file(new, FileKind::Zex).unwrap();
    assert_eq!(m3.text, "fc f(x: [int]) { }\n");
    assert!(m3.renames.is_empty());
}

#[test]
fn migrate_edits_are_exact() {
    let src = "fn f() -> List<int> { [] }\n";
    let m = migrate_file(src, FileKind::Zex).unwrap();
    let e: Vec<(u32, u32, &str)> = m
        .edits
        .iter()
        .map(|e| (e.lo, e.hi, e.text.as_str()))
        .collect();
    assert_eq!(e, [(0, 2, "fc"), (6, 9, ":"), (10, 15, "["), (18, 19, "]")]);
}

#[test]
fn markdown_blocks() {
    let src = "# Title\n\nfn in text, let it be.\n\n```zex\nfn main() -> int {\n    let xs: List<int> = []\n    0\n}\n```\n\n```rust\nfn main() -> i32 { let x = 1; x }\n```\n\n  ```zex\n  let x: List<int> = [] => 1\n  ```\n\n```\nfn plain() -> int\n```\n";
    let (out, edits, notes) = migrate_markdown(src).unwrap();
    let want = "# Title\n\nfn in text, let it be.\n\n```zex\nfc main(): int {\n    fix xs: [int] = []\n    0\n}\n```\n\n```rust\nfn main() -> i32 { let x = 1; x }\n```\n\n  ```zex\n  fix x: List<int> = [] -> 1\n  ```\n\n```\nfn plain() -> int\n```\n";
    assert_eq!(out, want);
    assert_eq!(lines(&out), lines(src));
    assert_eq!(apply(src, &edits).ok().as_deref(), Some(want));
    assert_eq!(notes.len(), 1);
    assert!(notes[0].starts_with("line 16:"), "{notes:?}");
    let m = migrate_file(src, FileKind::Markdown).unwrap();
    assert_eq!(m.text, want);
    assert_eq!(m.notes.len(), 1);
    assert_eq!(m.notes[0].0 as usize, src.find("  ```zex").unwrap());
    // Again: nothing changes.
    let m2 = migrate_file(&m.text, FileKind::Markdown).unwrap();
    assert_eq!(m2.text, want);
    assert!(m2.edits.is_empty());
    assert_eq!(m2.notes.len(), 1, "{:?}", m2.notes);
    let (c, _, _) = canonical_markdown(want).unwrap();
    assert_eq!(c, want);
    // A block never closed is refused.
    assert!(migrate_markdown("```zex\nfn f() { }\n").is_err());
    // Four backticks close only with four.
    let src = "````zex\nfn f() { }\n```\nlet\n````\n";
    let (out, _, notes) = migrate_markdown(src).unwrap();
    assert_eq!(out, "````zex\nfc f() { }\n```\nfix\n````\n");
    assert_eq!(notes.len(), 1);
}

#[test]
fn zexs_parts_one_by_one() {
    let src = "// fn before\n//# 01_a\n//! E0728 2:5\nfn f() -> List<int> { [] }\n//# 02_b\n//> 3\nfn main() {\n    let x = 3\n    print(x)\n}\n//# 03_broken\nfn g( { let y = 1 }\n//# 04_new\nfc h(x: List<int>) { }\n";
    let m = migrate_file(src, FileKind::Zexs).unwrap();
    let want = "// fn before\n//# 01_a\n//! E0728 2:5\nfc f(): [int] { [] }\n//# 02_b\n//> 3\nfc main() {\n    fix x = 3\n    print(x)\n}\n//# 03_broken\nfc g( { fix y = 1 }\n//# 04_new\nfc h(x: [int]) { }\n";
    assert_eq!(m.text, want);
    assert_eq!(m.notes.len(), 1);
    assert_eq!(m.notes[0].0 as usize, src.find("fn g(").unwrap());
    let m2 = migrate_file(&m.text, FileKind::Zexs).unwrap();
    assert_eq!(m2.text, want);
    assert!(m2.edits.is_empty());
    assert_eq!(m2.notes.len(), 1, "{:?}", m2.notes);
}

#[test]
fn migrate_odd_inputs() {
    for src in [
        "",
        "\n\n",
        "fn",
        "->",
        ") -> !",
        "fn f() ->",
        "fn f() -> !",
        "fn f(x: List<",
        "fn f(x: Map<int",
        "\"{",
        "\"{fn(",
        "fc fix fc_ fix_",
        "```zex",
        "\u{feff}fn f() { }",
        "fn f() {\r\n    let x = 1\r\n}\r\n",
        "fn é() -> List<int> { [] }",
    ] {
        let _ = migrate(src);
        let _ = canonical(src);
        let _ = migrate_markdown(src);
        for k in [FileKind::Zex, FileKind::Zexs, FileKind::Markdown] {
            if let Ok(m) = migrate_file(src, k) {
                assert_eq!(lines(&m.text), lines(src));
            }
        }
    }
    let big = "a".repeat(limits::FILE_BYTES as usize + 1);
    assert!(migrate(&big).is_err());
    assert!(migrate_file(&big, FileKind::Markdown).is_err());
}

#[test]
fn is_old_reads_interpolations() {
    assert!(is_old("fn f() { }"));
    assert!(is_old("x = \"{ys.map(fn(y) { y })}\""));
    assert!(is_old("match x { _ => 1 }"));
    assert!(!is_old("fc f() { fix x = 1 } // fn let =>\n\"fn\""));
}

// ------------------------------------------------------------ review fixes

/// `migrate_file` on one program, which must keep its lines.
fn mf(src: &str) -> Result<Migrated, String> {
    let r = migrate_file(src, FileKind::Zex);
    if let Ok(m) = &r {
        assert_eq!(lines(&m.text), lines(src));
    }
    r
}

#[test]
fn review_b1_mixed_spelling_is_left() {
    for src in [
        "fc main() {\n    let x = 1\n    fix y = 2\n    print(x + y)\n}\n",
        "fc main() {\n    fix n = 2\n    fix s = match n {\n        0 => \"zero\"\n        _ -> \"many\"\n    }\n    print(s)\n}\n",
        "fc helper(): int { 1 }\nfn main() {\n    print(helper())\n}\n",
    ] {
        let m = mf(src).unwrap();
        assert_eq!(m.text, src);
        assert!(m.edits.is_empty() && m.renames.is_empty());
        assert_eq!(m.notes.len(), 1, "{:?}", m.notes);
        assert!(m.notes[0].1.contains("mixed or broken spelling, left as is"), "{:?}", m.notes);
        assert_eq!(migrate(src).unwrap().0, src);
    }
    // Old-only broken programs still get the token edits.
    let m = mf("fn main( {\n    let x = 1\n}\n").unwrap();
    assert_eq!(m.text, "fc main( {\n    fix x = 1\n}\n");
}

#[test]
fn review_b2_text_checks_refuse() {
    // Interpolations over several lines of a `"""` text: the lexer's positions there
    // are not exact (an old bug), so a program with code to change there is refused.
    let wrong = "fn main() {\n    let x = \"a\"\n    let c = \"\"\"\n        {match x {\n        \"=>\"     => 3\n        _ => 4\n        }}\n        \"\"\"\n    let q = (\n}\n";
    let e = mf(wrong).unwrap_err();
    assert!(e.contains("interpolation"), "{e}");
    let parsed = wrong.replace("    let q = (\n", "    print(c)\n");
    assert!(mf(&parsed).is_err());
    assert!(migrate(&parsed).is_err());
    let e2 = "fn main() {\n    let x = 1\n    let c = \"\"\"\n        a {match x {\n            1 => \"one\"\n            _ => \"other\"\n        }} b\n        \"\"\"\n    print(c)\n}\n";
    assert!(mf(e2).is_err());
    // Nothing to change in it: fine.
    let calm = "fn main() {\n    let c = \"\"\"\n        a {f(\n          1)} b\n        \"\"\"\n}\nfn f(x: int) -> int { x }\n";
    let m = mf(calm).unwrap();
    assert!(m
        .text
        .starts_with("fc main() {\n    fix c = \"\"\"\n        a {f(\n          1)} b\n"));
}

#[test]
fn review_b3_extern_names_are_not_renamed() {
    for (src, name) in [
        ("import std.c.{c_int}\nextern \"C\" {\n    fn fix(x: c_int) -> c_int\n}\nfn main() { }\n", "fix"),
        ("extern \"C\" fn fc(x: int) -> int\nfn main() { print(fc(1)) }\n", "fc"),
        ("@export(\"x\") extern \"C\" fn fc(x: int) -> int { x }\nfn main() { }\n", "fc"),
        ("@export(\"y\")\npub extern \"C\" fn fix() { }\nfn main() { }\n", "fix"),
        ("@link(\"m\") extern \"C\" {\n    fn fc(x: f64) -> f64\n}\nfn main() { }\n", "fc"),
    ] {
        let e = mf(src).unwrap_err();
        assert!(e.contains(&format!("`{name}`")) && e.contains("C"), "{e}");
    }
    // Fields and parameters named `fc` are renamed as before.
    let src = "type P { fc: int }\nfn fix(fc: int) -> P { P(fc: fc) }\nfn main() { let p = fix(fc: 3)\n print(\"{p.fc}\") }\n";
    let m = mf(src).unwrap();
    assert!(
        m.text
            .starts_with("type P { fc_: int }\nfc fix_(fc_: int): P"),
        "{}",
        m.text
    );
}

#[test]
fn review_s1_error_types_stay_long() {
    let cases = [
        (
            "fn e() -> int ! Map<str, int> { 1 }\n",
            "fc e(): int ! Map<str, int> { 1 }\n",
        ),
        (
            "fn p() -> ! Map<str, int> { 0 }\n",
            "fc p() ! Map<str, int> { 0 }\n",
        ),
        (
            "fn q() -> ! List<int> { 0 }\n",
            "fc q() ! List<int> { 0 }\n",
        ),
        (
            "fn e(f: fn() -> ! Map<str, int>) -> int { 1 }\n",
            "fc e(f: fc() ! Map<str, int>): int { 1 }\n",
        ),
        (
            "fn e() -> List<int> ! Map<str, List<int>> { [] }\n",
            "fc e(): [int] ! Map<str, [int]> { [] }\n",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(mig(src), want, "{src}");
        assert_eq!(mf(src).unwrap().text, want);
    }
    let new = "fc e(): int ! Map<str, int> { 1 }\nfc main() { }\n";
    assert_eq!(canonical(new).unwrap().0, new);
    assert_eq!(mf(new).unwrap().text, new);
}

#[test]
fn review_s2_function_keys_stay_long() {
    let cases = [
        (
            "fn a(m: Map<fn(int) -> str, int>) -> int { 0 }\n",
            "fc a(m: Map<fc(int): str, int>): int { 0 }\n",
        ),
        (
            "fn a(m: Map<fn(int), int>) -> int { 0 }\n",
            "fc a(m: Map<fc(int), int>): int { 0 }\n",
        ),
        (
            "fn a(m: Map<fn(int) -> List<int>, List<int>>) { }\n",
            "fc a(m: Map<fc(int): [int], [int]>) { }\n",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(mig(src), want, "{src}");
    }
    let new = "fc a(m: Map<fc(int), str>): int { 0 }\nfc main() { }\n";
    assert_eq!(canonical(new).unwrap().0, new);
    assert_eq!(mf(new).unwrap().text, new);
}

#[test]
fn review_s3_s4_notes() {
    // Parses in the old spelling only: taken as OLD.
    let m = mf("type P { fc: int; fix: str }\n").unwrap();
    assert_eq!(m.text, "type P { fc_: int; fix_: str }\n");
    assert_eq!(m.renames.len(), 2);
    // Broken in both spellings: left as is, with a note.
    let m = mf("type P { fc: int, fix: str }\n").unwrap();
    assert_eq!(m.text, "type P { fc: int, fix: str }\n");
    assert!(m.notes[0].1.contains("left as is"), "{:?}", m.notes);
    // A NEW program that does not parse is left, with a note and its first error.
    let src = "fc main( {\n    fix x = 1\n}\n";
    let m = mf(src).unwrap();
    assert_eq!(m.text, src);
    assert_eq!(m.notes.len(), 1);
    assert!(
        m.notes[0].1.contains("left as is") && m.notes[0].1.contains("1:10: [E"),
        "{:?}",
        m.notes
    );
    // The note of a token-only program has its first error too.
    let m = mf("fn main( {\n    let x = 1\n}\n").unwrap();
    assert!(m.notes[0].1.contains("1:10: [E"), "{:?}", m.notes);
    // In a `.zexs` part the position is that of the file.
    let m = migrate_file("//# a\nfn f() { }\n//# b\nfn g( { }\n", FileKind::Zexs).unwrap();
    assert!(m.notes[0].1.contains("4:7: [E"), "{:?}", m.notes);
}

#[test]
fn review_nit_fences_with_tab_or_quote() {
    let src = "\t```zex\n\tfn f() { }\n\t```\n\n> ```zex\n> fn g() { }\n> ```\n";
    let m = migrate_file(src, FileKind::Markdown).unwrap();
    assert_eq!(m.text, src);
    let at: Vec<u32> = m.notes.iter().map(|n| n.0).collect();
    assert_eq!(
        at,
        [0, src.find("> ```zex").unwrap() as u32],
        "{:?}",
        m.notes
    );
}

// ------------------------------------------------------------ review, round 2

#[test]
fn round2_s1_arrows_in_broken_programs() {
    let md = "```zex\nmatch p {\n    (0, y) -> y\n    (x, _) => x\n}\n```\n";
    let zex = "type P { a: int }\ntest \"t\" {\n    var p = (1, 2)\n    var r = match p {\n        (0, y) -> y\n        (x, _) => x\n    }\n}\n";
    let zexs = "//# one\ntest \"t\" {\n    var s = match 1 { f(x) -> 1, _ => 2 }\n}\n";
    for (src, kind) in [
        (md, FileKind::Markdown),
        (zex, FileKind::Zex),
        (zexs, FileKind::Zexs),
    ] {
        let m = migrate_file(src, kind).unwrap();
        assert_eq!(m.text, src);
        assert_eq!(m.notes.len(), 1, "{:?}", m.notes);
        assert!(
            m.notes[0].1.contains("mixed or broken spelling"),
            "{:?}",
            m.notes
        );
    }
    // The `->` of signatures is still rewritten in a broken program.
    let src = "fn f(x: int) -> int { x $ }\nfn g<T: A<B>>(x: T) -> T { x }\nfn h(k: fn(int) -> int) -> int {\n    let c = fn(x: int) -> ! E { }\n}\n";
    let want = "fc f(x: int): int { x $ }\nfc g<T: A<B>>(x: T): T { x }\nfc h(k: fc(int): int): int {\n    fix c = fc(x: int) ! E { }\n}\n";
    let m = mf(src).unwrap();
    assert_eq!(m.text, want);
    assert!(m.notes[0].1.contains("token edits only"), "{:?}", m.notes);
}

#[test]
fn round2_s2_calm_multiline_interpolations() {
    // Nothing to change in the interpolation: not refused.
    let new = "fc main() {\n    fix c = \"\"\"\n        n = {Map<str, int>()\n            .len()}\n        \"\"\"\n    print(c)\n}\n";
    let m = mf(new).unwrap();
    assert_eq!(m.text, new);
    assert!(m.notes.is_empty(), "{:?}", m.notes);
    let old = new.replace("fc main", "fn main").replace("fix c", "let c");
    assert_eq!(mf(&old).unwrap().text, new);
    // A long form the parser reports in it is refused.
    let long = "fc main() {\n    fix c = \"\"\"\n        n = {g(\n            fc(x: List<int>) { 1 })}\n        \"\"\"\n    print(c)\n}\n";
    let e = mf(long).unwrap_err();
    assert!(e.contains("interpolation"), "{e}");
    // So is a token to change.
    let old = "fn main() {\n    let c = \"\"\"\n        n = {g(\n            fn(x: int) { 1 })}\n        \"\"\"\n}\n";
    assert!(mf(old).unwrap_err().contains("interpolation"));
}

#[test]
fn round2_n1_function_keys_behind_a_prefix() {
    let cases = [
        (
            "fn a(m: Map<*fn(int) -> int, int>) { }\n",
            "fc a(m: Map<*fc(int): int, int>) { }\n",
        ),
        (
            "fn a(m: Map<shared fn(int) -> int, int>) { }\n",
            "fc a(m: Map<shared fc(int): int, int>) { }\n",
        ),
        (
            "fn a(m: Map<weak fn(int) -> int, int>) { }\n",
            "fc a(m: Map<weak fc(int): int, int>) { }\n",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(mig(src), want, "{src}");
    }
}

/// The tree of a program as the printer writes it.
fn tree(src: &str, dialect: Dialect) -> String {
    let mut diags = Diags::default();
    let cfg = BuildCfg::default();
    let (m, _) = parse_source(src, FileId(0), &mut 0, &mut diags, cfg, dialect);
    assert!(!diags.has_errors(), "{src}");
    crate::printer::module(&m)
}

#[test]
fn round2_function_type_results_are_grouped() {
    let cases = [
        ("fn a(f: fn(int)!) { }\n", "fc a(f: (fc(int))!) { }\n"),
        ("fn a(f: fn(int) ! E) { }\n", "fc a(f: (fc(int)) ! E) { }\n"),
        (
            "fn a(f: extern fn(int)!) { }\n",
            "fc a(f: (extern fc(int))!) { }\n",
        ),
        (
            "fn a(f: List<fn(int)!>) { }\n",
            "fc a(f: [(fc(int))!]) { }\n",
        ),
        (
            "fn a(f: Map<str, fn(int)!>) { }\n",
            "fc a(f: {str: (fc(int))!}) { }\n",
        ),
        (
            "fn a(f: Map<fn(int)!, int>) { }\n",
            "fc a(f: {(fc(int))!: int}) { }\n",
        ),
        (
            "fn a() {\n    let f: fn(fn(int)!) -> int! = g\n}\n",
            "fc a() {\n    fix f: fc((fc(int))!): int! = g\n}\n",
        ),
    ];
    for (src, want) in cases {
        assert_eq!(mig(src), want, "{src}");
        assert_eq!(
            tree(src, Dialect::Legacy),
            tree(want, Dialect::Current),
            "{src}"
        );
        assert_eq!(mf(want).unwrap().text, want);
    }
    // With `->` it is a function that may fail: no parentheses.
    assert_eq!(
        mig("fn a(f: fn(int) -> int!) { }\n"),
        "fc a(f: fc(int): int!) { }\n"
    );
}

#[test]
fn round3_s1_a_broken_old_file_that_parses_new_is_shortened_at_once() {
    // `(fn(int) -> int)` is a tuple of one in the old spelling and does not parse; in
    // the new one it groups, so after the token edits the file parses.
    let src = "type E { c: int }\n\
               fn a() -> int ! Map<str, List<int>> { 1 }\n\
               fn b() -> List<int>! { [] }\n\
               fn c(g: fn() -> !) -> Map<str, int> { Map<str, int>() }\n\
               fn d(m: Map<fn(int) -> int, fn() -> int>) -> int { 0 }\n\
               fn e(m: Map<str, fn(int) -> Map<int, int>>) -> int { 0 }\n\
               fn f(m: Map<(fn(int) -> int), int>) -> int { 0 }\n\
               fn g(m: List<fn(int) -> List<int>>) -> int { 0 }\n\
               fn h() -> ! List<Map<str, int>> { 0 }\n\
               fn main() { }\n";
    let want = "type E { c: int }\n\
                fc a(): int ! Map<str, [int]> { 1 }\n\
                fc b(): [int]! { [] }\n\
                fc c(g: fc() !): {str: int} { Map<str, int>() }\n\
                fc d(m: Map<fc(int): int, fc(): int>): int { 0 }\n\
                fc e(m: {str: fc(int): {int: int}}): int { 0 }\n\
                fc f(m: {(fc(int): int): int}): int { 0 }\n\
                fc g(m: [fc(int): [int]]): int { 0 }\n\
                fc h() ! List<{str: int}> { 0 }\n\
                fc main() { }\n";
    assert!(parse(src, Dialect::Legacy).is_err());
    let m = mf(src).unwrap();
    assert_eq!(m.text, want);
    assert_eq!(lines(&m.text), lines(src));
    assert_eq!(apply(src, &m.edits).ok().as_deref(), Some(want));
    assert!(
        m.notes[0].1.ends_with("token edits, then short forms"),
        "{:?}",
        m.notes
    );
    // A second run changes nothing, and so does `canonical`.
    let again = mf(want).unwrap();
    assert_eq!(again.text, want);
    assert!(again.edits.is_empty() && again.notes.is_empty());
    assert_eq!(canonical(want).unwrap().0, want);
    assert_eq!(migrate(src).unwrap().0, want);
    // In Markdown too.
    let md = format!("```zex\n{src}```\n");
    let (out, _, notes) = migrate_markdown(&md).unwrap();
    assert_eq!(out, format!("```zex\n{want}```\n"));
    assert_eq!(migrate_markdown(&out).unwrap().0, out);
    assert_eq!(notes.len(), 1);
}
