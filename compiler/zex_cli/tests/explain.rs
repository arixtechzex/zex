//! Every code in `zex explain` comes with a wrong program and a
//! corrected one. Both are checked here: the first must give that code,
//! the second must give no error.

use std::path::{Path, PathBuf};
use std::process::Command;
use zex_guard::Guarded;

mod common;

/// Codes without a program to check: too many brackets or too large a file to print,
/// an internal compiler error, and a problem with the machine's C compiler
/// (`stack_probes` in `suite.rs` tests E1101). `zex check` runs the checks on ZIR just
/// like a build, so E0737 is tested here as well.
const NOT_CHECKED: &[&str] = &["E0210", "E0215", "E0441", "E1101"];

/// Some examples are shell commands. Those codes are tested in `m5_pkg.rs`, `m5_bindgen.rs`
/// and `switches.rs` (E0805, E1102).
fn is_command(example: &str) -> bool {
    example.starts_with("$ ")
}

const DECLARATIONS: &[&str] = &[
    "fc ",
    // The example for E0216 uses the old spelling.
    "fn ",
    "type ",
    "annotation ",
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
];

/// The section of the text after `head`, without its indentation.
fn part(text: &str, head: &str) -> Option<String> {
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
    Some(out.trim_end().to_string())
}

/// The files of an example. A line such as `// src/main.zex` or `# zex.toml` starts a new file.
/// Without such lines, the statements belong to `main`.
fn files(example: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    for l in example.lines() {
        let name = l.strip_prefix("// ").or(l.strip_prefix("# "));
        match name.filter(|n| !n.contains(' ') && (n.ends_with(".zex") || *n == "zex.toml")) {
            Some(n) => out.push((n.to_string(), String::new())),
            None => match out.last_mut() {
                Some((_, text)) => text.extend([l, "\n"]),
                None => break,
            },
        }
    }
    let mut add = |name: &str, text: &str| {
        if !out.iter().any(|(n, _)| n == name) {
            out.push((name.to_string(), text.to_string()));
        }
    };
    if example.starts_with("// src/") || example.starts_with("# zex.toml") {
        add(
            "zex.toml",
            "[package]\nname = \"shop\"\nversion = \"0.1.0\"\n",
        );
        if !example.contains("// src/lib.zex") {
            add("src/main.zex", "fc main() { }\n");
        }
        return out;
    }
    // An unindented line decides whether this is a declaration, and the
    // lines after it belong to it.
    let (mut top, mut body, mut in_top) = (String::new(), String::new(), None);
    let mut comments = String::new();
    for l in example.lines() {
        if l.starts_with("//") {
            comments.extend([l, "\n"]);
            continue;
        }
        let goes_on = l.is_empty() || l.starts_with([' ', '}', ')', '|']);
        if in_top.is_none() || !goes_on {
            in_top = Some(DECLARATIONS.iter().any(|d| l.starts_with(d)));
        }
        let to = if in_top == Some(true) {
            &mut top
        } else {
            &mut body
        };
        to.extend([comments.as_str(), l, "\n"]);
        comments.clear();
    }
    if !body.is_empty() || !top.contains("fc main") {
        top.push_str(&format!("\nfc main() {{\n{body}}}\n"));
    }
    vec![("example.zex".to_string(), top)]
}

/// The output of `zex check` for the example, and whether it succeeded.
fn check(example: &str, dir: &Path, strict: bool) -> (bool, String) {
    let _ = std::fs::remove_dir_all(dir);
    let files = files(example);
    for (name, text) in &files {
        let p = dir.join(name);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
    let mut c = Command::new(env!("CARGO_BIN_EXE_zex"));
    c.arg("check").current_dir(dir);
    if strict {
        c.arg("--strict");
    }
    if files.len() == 1 {
        c.arg(&files[0].0);
    }
    let out = c.guarded().unwrap();
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[test]
fn every_example_and_its_correction() {
    common::gate_env();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("explain");
    let mut bad = Vec::new();
    for c in zex_syntax::codes::CODES {
        let code = c.code;
        let (Some(wrong), Some(right)) = (part(c.explain, "Example"), part(c.explain, "Corrected"))
        else {
            bad.push(format!("{code}: needs `Example:` and `Corrected:`"));
            continue;
        };
        if NOT_CHECKED.contains(&code) {
            continue;
        }
        let strict = code == "W0004";
        let (_, said) = check(&wrong, &dir, strict);
        if !is_command(&wrong) && !said.contains(&format!("[{code}]")) {
            bad.push(format!(
                "{code}: the example does not give it\n{wrong}\n{said}"
            ));
        }
        let (ok, said) = check(&right, &dir, strict);
        if !is_command(&right) && (!ok || said.contains(&format!("[{code}]"))) {
            bad.push(format!("{code}: the correction is wrong\n{right}\n{said}"));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// The explanation of E0906 lists the modules a program can import. It must name every one of
/// them and no other module from `lib/core` or `lib/std`. New users rely on this list, and it is
/// easy to forget when the library grows.
#[test]
fn the_modules_named_by_e0906_are_those_that_can_be_imported() {
    common::gate_env();
    let c = zex_syntax::codes::CODES
        .iter()
        .find(|c| c.code == "E0906")
        .unwrap();
    let text = c.explain.split("\n\nExample:").next().unwrap();
    let named: Vec<String> = text
        .split(|ch: char| !(ch.is_ascii_lowercase() || ch.is_ascii_digit() || "._".contains(ch)))
        .filter(|w| w.starts_with("core.") || w.starts_with("std."))
        .map(|w| w.trim_end_matches('.').to_string())
        .collect();
    assert!(named.len() >= 5, "{named:?}");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut all = named.clone();
    for part in ["core", "std"] {
        for e in std::fs::read_dir(root.join("lib").join(part)).unwrap() {
            let p = e.unwrap().path();
            if p.extension().is_some_and(|x| x == "zex") {
                let m = format!("{part}.{}", p.file_stem().unwrap().to_string_lossy());
                if !all.contains(&m) {
                    all.push(m);
                }
            }
        }
    }
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("explain_e0906");
    let mut bad = Vec::new();
    for m in &all {
        let (ok, said) = check(
            &format!("// main.zex\nimport {m}\n\nfc main() {{ }}"),
            &dir,
            false,
        );
        match (named.contains(m), ok) {
            (true, false) => bad.push(format!("{m} is named but cannot be imported: {said}")),
            (false, true) => bad.push(format!("{m} can be imported but is not named")),
            (false, false) if !said.contains("[E0906]") => {
                bad.push(format!("{m}: refused with another code: {said}"))
            }
            _ => {}
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}
