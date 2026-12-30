//! Checks the model of the task scheduler (`tests/model`): every interleaving of each small
//! scenario finishes, every bug planted in the model is found, and the runtime functions are
//! still the ones the model was compared with.
//!
//! Run with `cargo test --release -p zex_cli --test sched_model`. `ZEX_MODEL=<scenario or
//! fault>` selects a single one, and `--nocapture` shows the steps that lead to a failure.

#[path = "../../../tests/model/sched.rs"]
mod sched;

use std::path::{Path, PathBuf};

/// More states than any scenario has; the largest has 1,682,638.
const MOST: usize = 3_000_000;

fn wanted(name: &str) -> bool {
    std::env::var("ZEX_MODEL").map_or(true, |w| w == name)
}

#[test]
#[cfg_attr(debug_assertions, ignore = "minutes without --release")]
fn every_interleaving_ends() {
    let mut bad = Vec::new();
    for c in sched::scenarios().iter().filter(|c| wanted(c.name)) {
        match sched::check(c, MOST) {
            Ok((states, steps)) => println!("{}: {states} states, {steps} steps", c.name),
            Err((n, what, way)) => {
                bad.push(format!(
                    "{}: {what} ({n} states)\n{}",
                    c.name,
                    way.join("\n")
                ));
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// A model that accepts everything would pass too. Each planted fault is either a bug the
/// runtime once had, or the runtime with one step left out.
#[test]
#[cfg_attr(debug_assertions, ignore = "minutes without --release")]
fn every_planted_fault_is_found() {
    let mut bad = Vec::new();
    for (m, on, what) in sched::mutants() {
        let name = format!("{m:?}");
        if !wanted(&name) {
            continue;
        }
        let mut c = sched::scenarios()
            .into_iter()
            .find(|c| c.name == on)
            .unwrap();
        c.m = m;
        match sched::check(&c, MOST) {
            Err((n, e, way)) if !way.is_empty() => {
                println!(
                    "{name}: found in {on}, {n} states: {e} [{what}]\n{}",
                    way.join("\n")
                );
            }
            Err((_, e, _)) => bad.push(format!("{name}: {on}: {e}")),
            Ok(_) => bad.push(format!("{name}: NOT found in {on} [{what}]")),
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n"));
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The source of the C function `name`, from the line where its head starts to the `}` in
/// the first column, without comments and with whitespace collapsed. If there are
/// several, one per system, all of them.
fn function(file: &str, name: &str) -> Option<String> {
    let lines: Vec<&str> = file.lines().collect();
    let head = |l: &str| {
        l.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            && [' ', '*']
                .iter()
                .any(|c| l.contains(&format!("{c}{name}(")))
    };
    let mut all = Vec::new();
    for (i, _) in lines.iter().enumerate().filter(|(_, l)| head(l)) {
        let end = i + lines[i..].iter().position(|l| l.ends_with([';', '{']))?;
        if lines[end].ends_with(';') {
            continue; // only told of
        }
        let last = end + lines[end..].iter().position(|l| *l == "}")?;
        let mut text = lines[i..=last].join("\n");
        while let Some(at) = text.find("/*") {
            let to = at + text[at..].find("*/")? + 2;
            text.replace_range(at..to, " ");
        }
        all.push(text.split_whitespace().collect::<Vec<_>>().join(" "));
    }
    (!all.is_empty()).then(|| all.join("\n"))
}

/// The source of `Type.function` in a library file, from its `fc` line to the `}` in the same
/// column, without comments and with whitespace collapsed.
fn method(file: &str, name: &str) -> Option<String> {
    let (ty, name) = name.split_once('.')?;
    let lines: Vec<&str> = file.lines().collect();
    let is_type = |l: &str| {
        let l = l.strip_prefix("pub ").unwrap_or(l);
        l.strip_prefix("type ")
            .and_then(|l| l.strip_prefix(ty))
            .is_some_and(|l| l.starts_with(['<', ':', ' ']))
    };
    let from = lines.iter().position(|l| is_type(l))?;
    let to = from + lines[from..].iter().position(|l| *l == "}")?;
    let head = format!("fc {name}(");
    let at = from
        + lines[from..to].iter().position(|l| {
            let l = l.trim_start();
            l.strip_prefix("pub ").unwrap_or(l).starts_with(&head)
        })?;
    let last = if lines[at].ends_with('}') {
        at
    } else {
        at + lines[at..to].iter().position(|l| *l == "    }")?
    };
    let text = lines[at..=last]
        .iter()
        .map(|l| l.split("//").next().unwrap())
        .collect::<Vec<_>>()
        .join(" ");
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// FNV-1a, which is enough to notice a change. It isn't meant to resist tampering.
fn sum(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3)
    })
}

/// The model says nothing about code it wasn't compared with. If you change one of these
/// functions, first check its steps against the model, and only then record the new number.
#[test]
fn the_model_is_of_this_runtime() {
    let table = std::fs::read_to_string(root().join("tests/model/functions.txt")).unwrap();
    let mut bad = Vec::new();
    let mut count = 0;
    for l in table
        .lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let words: Vec<&str> = l.split_whitespace().collect();
        let (file, name, was) = (words[0], words[1], words[2]);
        let zex = file.ends_with(".zex");
        let dir = if zex { "lib/std" } else { "runtime" };
        let text = std::fs::read_to_string(root().join(dir).join(file)).unwrap();
        let text = if zex {
            method(&text, name)
        } else {
            function(&text, name)
        };
        let Some(text) = text else {
            bad.push(format!("{file}: there is no function `{name}`"));
            continue;
        };
        count += 1;
        let now = format!("{:016x}", sum(&text));
        if now != was {
            bad.push(format!("{file} {name} {now}: was {was}"));
        }
    }
    assert!(
        bad.is_empty(),
        "tests/model/sched.rs was not compared with these functions as they are now. Read \
         their steps in the model (README.md there), change it where the code does something \
         else, run this test with --release, and then write the new numbers into \
         tests/model/functions.txt:\n{}",
        bad.join("\n")
    );
    assert!(count >= 70, "only {count} functions");
}
