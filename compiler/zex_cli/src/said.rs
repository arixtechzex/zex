//! Diagnostics output: human-readable on stderr, or one JSON object per line on
//! stdout with `zex check --format json` (spec §39.4).

use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

use zex_syntax::diag::plain;
use zex_syntax::{codes, Diagnostic, Diags, SourceMap};

/// More than anyone will read. A generated file can have millions.
const MOST: usize = 1000;

static JSON: AtomicBool = AtomicBool::new(false);

/// Makes a file name safe to print; it can contain anything.
pub fn name(p: &std::path::Path) -> String {
    plain(&p.display().to_string()).replace('\n', "\u{fffd}")
}

/// Strips `--format <how>` from the arguments of `zex check`.
pub fn take_format(args: &mut Vec<String>) -> Result<(), &'static str> {
    while let Some(i) = args.iter().position(|a| a == "--format") {
        match args.get(i + 1).map(String::as_str) {
            Some("json") => JSON.store(true, Relaxed),
            Some("text") => JSON.store(false, Relaxed),
            _ => return Err("`--format` takes `json` or `text`"),
        }
        args.drain(i..i + 2);
    }
    Ok(())
}

/// Prints the diagnostics and returns what was printed.
pub fn show(sm: &SourceMap, diags: &Diags) -> String {
    if JSON.load(Relaxed) {
        diags.list().iter().for_each(|d| print!("{}", json(sm, d)));
        return String::new();
    }
    let mut s: String = diags
        .list()
        .iter()
        .take(MOST)
        .map(|d| d.render(sm))
        .collect();
    if let Some(n) = diags.list().len().checked_sub(MOST + 1) {
        let _ = writeln!(s, "note: {} more are not shown", n + 1);
    }
    eprint!("{s}");
    s
}

/// Prints the error count. JSON output doesn't need one.
pub fn count(diags: &Diags) {
    if !JSON.load(Relaxed) {
        eprint!("{}", crate::summary(diags));
    }
}

/// Reports an error that has no source location.
pub fn error(code: Option<&str>, message: &str, help: Option<&str>) {
    if JSON.load(Relaxed) {
        let mut s = format!(
            "{{\"level\":\"error\",\"code\":{},\"message\":{}",
            opt(code),
            text(message)
        );
        let _ = writeln!(s, ",\"help\":{}}}", opt(help));
        print!("{s}");
        return;
    }
    match code {
        None => eprintln!("error: {}", plain(message)),
        Some(c) => eprintln!(
            "error[{c}]: {}\n   = note: {}",
            codes::title(c),
            plain(message)
        ),
    }
    if let Some(h) = help {
        eprintln!("   = help: {}", plain(h));
    }
}

fn json(sm: &SourceMap, d: &Diagnostic) -> String {
    let file = sm.file(d.span.file);
    let ((l0, c0), (l1, c1)) = (file.line_col(d.span.lo), file.line_col(d.span.hi));
    let level = if d.is_error() { "error" } else { "warning" };
    let notes: Vec<String> = d.notes.iter().map(|n| text(n)).collect();
    format!(
        "{{\"level\":\"{level}\",\"code\":\"{}\",\"message\":{},\"label\":{},\"file\":{},\
         \"line\":{l0},\"column\":{c0},\"end_line\":{l1},\"end_column\":{c1},\
         \"notes\":[{}],\"help\":{}}}\n",
        d.code,
        text(codes::title(d.code)),
        text(&d.label),
        text(&file.name),
        notes.join(","),
        opt(d.help.as_deref()),
    )
}

fn opt(s: Option<&str>) -> String {
    s.map_or("null".into(), text)
}

fn text(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            // Everything `plain` replaces is below U+10000.
            c if plain(c.encode_utf8(&mut [0; 4])) == "\u{fffd}" || c == '\t' => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
