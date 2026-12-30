//! User-visible text from `zex` must not mention how the work on Zex is planned. "Not
//! supported in M2" means something only to the people who wrote it. This test checks every
//! string in the sources of the compiler and its tools, the library, and the runtime, which
//! prints messages when a program stops.

use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            sources(&p, out);
        } else if p
            .extension()
            .is_some_and(|x| ["rs", "zex", "c", "h"].iter().any(|k| x == *k))
        {
            out.push(p);
        }
    }
}

/// The string literals and the line each starts on. Comments are skipped, since only readers of
/// the source see them. With `rust`, `r#"..."#` counts as a string.
fn texts(s: &str, rust: bool) -> Vec<(usize, String)> {
    let c: Vec<char> = s.chars().collect();
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    let (mut i, mut line, mut out) = (0, 1, Vec::new());
    while i < c.len() {
        let from = i;
        let first = line;
        match c[i] {
            '/' if at(i + 1) == '/' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if at(i + 1) == '*' => {
                let mut deep = 0;
                while i < c.len() {
                    match (at(i), at(i + 1)) {
                        ('/', '*') => (deep, i) = (deep + 1, i + 2),
                        ('*', '/') => (deep, i) = (deep - 1, i + 2),
                        _ => i += 1,
                    }
                    if deep == 0 {
                        break;
                    }
                }
            }
            // A character literal rather than a lifetime.
            '\'' if at(i + 1) == '\\' => {
                i += 3;
                while i < c.len() && c[i] != '\'' {
                    i += 1;
                }
                i += 1;
            }
            '\'' if at(i + 2) == '\'' => i += 3,
            'r' if rust && matches!(at(i + 1), '"' | '#') => {
                let marks = c[i + 1..].iter().take_while(|x| **x == '#').count();
                if at(i + 1 + marks) != '"' {
                    i += 1;
                    continue;
                }
                i += marks + 2;
                while i < c.len() && !(c[i] == '"' && (1..=marks).all(|k| at(i + k) == '#')) {
                    i += 1;
                }
                i += 1 + marks;
                out.push((first, c[from..i.min(c.len())].iter().collect()));
            }
            '"' => {
                i += 1;
                while i < c.len() && c[i] != '"' {
                    i += if c[i] == '\\' { 2 } else { 1 };
                }
                i += 1;
                out.push((first, c[from..i.min(c.len())].iter().collect()));
            }
            _ => i += 1,
        }
        line += c[from..i.min(c.len())]
            .iter()
            .filter(|x| **x == '\n')
            .count();
    }
    out
}

/// The first planning term in `text`: `M` with a number from 1 to 13 as a separate word,
/// "milestone" or its Vietnamese equivalents, or a number after "stage".
fn part_of_the_plan(text: &str) -> Option<&str> {
    let words = text.split(|c: char| !(c.is_alphanumeric() || c == '_'));
    let mut before = "";
    for w in words {
        let number = w.strip_prefix('M').and_then(|n| n.parse::<u8>().ok());
        let digits = w.starts_with(|c: char| c.is_ascii_digit());
        if number.is_some_and(|n| (1..=13).contains(&n))
            || matches!(
                w.to_lowercase().as_str(),
                "milestone" | "milestones" | "mốc" | "chặng"
            )
            || (digits && matches!(before, "stage" | "Stage"))
        {
            return Some(w);
        }
        before = w;
    }
    None
}

#[test]
fn no_message_names_a_part_of_the_plan() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    for e in std::fs::read_dir(root.join("compiler")).unwrap() {
        let src = e.unwrap().path().join("src");
        if src.is_dir() {
            sources(&src, &mut files);
        }
    }
    for other in ["lib", "runtime"] {
        sources(&root.join(other), &mut files);
    }
    let (mut seen, mut bad) = (0, Vec::new());
    for f in &files {
        let s = std::fs::read_to_string(f).unwrap();
        for (line, t) in texts(&s, f.extension().unwrap() == "rs") {
            seen += 1;
            if let Some(w) = part_of_the_plan(&t) {
                bad.push(format!("{}:{line}: `{w}` in {t}", f.display()));
            }
        }
    }
    // Guards against passing only because no strings are found any more.
    assert!(files.len() > 50 && seen > 5000, "{} {seen}", files.len());
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

/// Checks that the search above finds what it should.
#[test]
fn the_search_finds_such_names() {
    let rust = concat!(
        "// M2 here\n/* M2 /* M3 */ */ let q = '\"'; let n = '\\'';\n",
        "f(\"not in M2\", r#\"a \"stage 0\" b\"#, 'M', \"\\\" M7\");\n",
        "g::<'a>(\"M14 AM2 M2x\", \"a later milestone\")"
    );
    let found = |s: &str, rust| -> Vec<(usize, String)> {
        let all = texts(s, rust).into_iter();
        all.filter_map(|(l, t)| Some((l, part_of_the_plan(&t)?.to_string())))
            .collect()
    };
    let want = [(3, "M2"), (3, "0"), (3, "M7"), (4, "milestone")];
    let want = want.map(|(l, w)| (l, w.to_string()));
    assert_eq!(found(rust, true), want);
    let zex = "// M2\n/// \"M3\"\npanic(\"mốc\")";
    assert_eq!(found(zex, false), [(3, "mốc".to_string())]);
}

/// Errors reported after type checking also have to write types the way the program does,
/// not the way ZIR does (`List<int>`).
/// The type checker already rejects the first program. What `zex_zir` alone says about it is
/// tested in `zir_borrow` (`views/d07_with_a_list.zex`).
#[test]
fn what_lowering_refuses_is_written_in_zex() {
    let owned = r#"interface Count { fc count(self): int }

view type Part<T>: Count {
    all: [T]
    fc count(self): int { self.all.len() }
}

fc keep(own c: Count): int { c.count() }

fc main() {
    fix all = [[1], [2]]
    print(keep(own Part(all: all)))
}
"#;
    let over_pause = r#"import std.rt

type Late: Drop {
    n: int
    fc drop(mut self) { rt.yield_now() }
}

type Num { n: int }
view type Peek { n: Num }

@thread_local static N: Num = Num(n: 7)

fc work() {
    var p: Peek? = none
    {
        fix late = [Late(n: 1)]
        p = Peek(n: N)
        print(late.len())
    }
    fix q = p
    if q != none { print(q.n.n) }
}

fc main() {
    group { spawn work() }
}
"#;
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("messages");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text, want) in [
        (
            "owned.zex",
            owned,
            "an interface value cannot own a view (Part<[int]>)",
        ),
        (
            "pause.zex",
            over_pause,
            "while the end of a value of type `[Late]` may pause the task",
        ),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
        let out = std::process::Command::new(env!("CARGO_BIN_EXE_zex"))
            .args(["build", "--emit", "zir", name])
            .current_dir(&dir)
            .env("ZEX_HOME", dir.join("home"))
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{name}: {said}");
        assert!(said.contains(want), "{name}: {said}");
    }
}
