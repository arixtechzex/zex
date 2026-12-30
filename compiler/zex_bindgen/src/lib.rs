//! `zex bindgen` (spec §23): generates declarations for a C library from its
//! header. The machine's C compiler expands the header and checks the result.
//! Nothing from the library ever runs.
//!
//! The header is untrusted input. None of its text ends up in the output except
//! names that are valid Zex identifiers, and single-line comments.

mod cc;
mod eval;
mod files;
mod lex;
mod limits;
mod macros;
mod parse;
#[cfg(test)]
mod tests;
mod types;
mod write;

use std::collections::HashSet;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use zex_fmt::Refused;

pub use cc::memory_limit;
use cc::Failed;

/// Given the C compiler's name, exit status and output, says what to report if it
/// was cut short. `None` if it just rejected its input.
pub type Stopped = fn(&str, ExitStatus, &[u8]) -> Option<Problem>;

#[derive(Clone, Debug, Default)]
pub struct Options {
    pub header: PathBuf,
    /// `--link <name>`, for `@link`.
    pub link: Vec<String>,
    /// `--include <pattern>`: also translate the declarations in these files.
    pub include: Vec<String>,
    /// `--allow <prefix>` and `--block <prefix>`, matched against names.
    pub allow: Vec<String>,
    pub block: Vec<String>,
    /// `--enum-choice <name>`: an `enum` to turn into a choice type.
    pub enum_choice: Vec<String>,
    /// Off with `--no-verify`.
    pub verify: bool,
    /// The C compiler, plus flags that go before all others (`-I`, `-D`).
    pub cc: String,
    pub cflags: Vec<String>,
    /// The complete environment for the C compiler, or `None` to inherit ours. `zex`
    /// passes the same one it gives all its tools.
    pub env: Option<Vec<(OsString, OsString)>>,
    pub stopped: Option<Stopped>,
    /// The command as typed and the version of `zex`, for the header comment.
    pub command: String,
    pub version: String,
}

pub struct Output {
    /// The generated Zex source, formatted.
    pub text: String,
    /// Lists what was translated and what wasn't, with reasons. Goes to stderr.
    pub summary: String,
}

/// An `E12xx` error, or whatever [`Options::stopped`] returned, and its text.
pub struct Problem {
    pub code: &'static str,
    pub message: String,
    pub help: Option<String>,
}

fn problem(code: &'static str, message: impl Into<String>) -> Problem {
    Problem {
        code,
        message: message.into(),
        help: None,
    }
}

pub fn run(o: &Options) -> Result<Output, Problem> {
    let path = quotable(&o.header)?;
    let hash = hash(&o.header)?;
    let x = cc::expand(o, path).map_err(|e| refused(o, &[], e))?;
    let mut r = lex::Reader::new(&x.text);
    let read = parse::read(&mut r);
    // Do this first, because compiler messages can quote the files.
    files::check(o, &x.search, &lex::entered(&x.text))?;
    if let Some(said) = x.refused {
        return Err(refused(o, &x.search, Failed::Refused(said)));
    }
    let mut unit = read.map_err(|l| problem("E1202", l.0))?;
    let wanted = wanted(o, &r)?;
    let keep = |n: &str| write::keep(o, n);
    let list = macros::candidates(&r, &wanted, &keep);
    let names: Vec<&str> = list
        .iter()
        .filter(|c| c.why.is_none())
        .map(|c| c.name)
        .collect();
    let texts = match names.is_empty() {
        true => Vec::new(),
        false => {
            let mark = format!("zex_{}", zex_pkg::sha256::hex(&x.text));
            cc::constants(o, path, &names, &mark).map_err(|e| refused(o, &x.search, e))?
        }
    };
    let values = macros::values(&mut unit, &list, &texts);
    let write = |u: &_| write::write(u, &values, &wanted, o).map_err(|m| problem("E1204", m));
    let mut made = write(&unit)?;
    if made.done == [0; 3] && made.lost.is_empty() {
        return Err(Problem {
            help: Some("`--include <pattern>` takes the declarations of other files too, such as `_string.h` for `string.h`; `--allow` and `--block` leave names out".into()),
            ..problem("E1204", format!("`{path}` itself declares nothing that is asked for"))
        });
    }
    // Each of these takes a line.
    let code = |l: &&str| !l.trim_start().starts_with("//");
    if made.text.lines().filter(code).count() > limits::RESULT {
        let n = limits::RESULT;
        return Err(Problem {
            help: Some("`--allow <prefix>` and `--block <prefix>` leave names out".into()),
            ..problem(
                "E1202",
                format!("more than {n} declarations and fields come of it"),
            )
        });
    }
    if o.verify {
        let c = without_macros(&r, &x.text);
        let others = verify(o, &x, &c, unit.prefix, &made)?;
        if !others.is_empty() {
            others.iter().for_each(|n| unit.other_name(n));
            made = write(&unit)?;
            if !verify(o, &x, &c, unit.prefix, &made)?.is_empty() {
                let m = "the names for the linker are not the same every time";
                return Err(problem("E1203", m));
            }
        }
    }
    let name = o.header.file_name().unwrap_or_default();
    let source = laid_out(format!(
        "// Made by zex {}: {}\n// From {}, sha256 {hash}. Do not change it: run the command again.\n\n{}",
        shown(&o.version, 40),
        shown(&o.command, 1000),
        shown(&name.to_string_lossy(), 200),
        made.text
    ))?;
    zex_takes(&source)?;
    let count = |n: usize, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let mut summary = format!(
        "{path}: {}, {} and {}; {} not translated\n",
        count(made.done[0], "function"),
        count(made.done[1], "type"),
        count(made.done[2], "constant"),
        made.lost.len()
    );
    for (n, why) in &made.lost {
        summary.push_str(&format!("    {n}: {why}\n"));
    }
    Ok(Output {
        text: source,
        summary,
    })
}

/// The files whose declarations get translated.
fn wanted(o: &Options, r: &lex::Reader<'_>) -> Result<HashSet<u32>, Problem> {
    // No main file means that the header is empty.
    let mut out = HashSet::from([r.main.unwrap_or(u32::MAX)]);
    for p in &o.include {
        let before = out.len();
        for (i, f) in r.files.iter().enumerate() {
            let is = std::str::from_utf8(f).is_ok_and(|f| files::matches(p, f));
            if is && r.entered.contains(&(i as u32)) {
                out.insert(i as u32);
            }
        }
        if out.len() == before {
            let m = format!("no other file that is included is like `{}`", shown(p, 200));
            return Err(problem("E1204", m));
        }
    }
    Ok(out)
}

/// The header's path, if it can be written inside `#include "..."`.
fn quotable(p: &Path) -> Result<&str, Problem> {
    let bad = |c: char| c.is_control() || c == '"' || c == '\\';
    match p.to_str() {
        Some(s) if !s.is_empty() && !s.contains(bad) => Ok(s),
        _ => Err(problem(
            "E1201",
            "a path with `\"`, `\\`, control characters or bytes that are not UTF-8 has no place in an `#include`",
        )),
    }
}

/// SHA-256 of the file. It must be a regular file, since others may never end.
fn hash(p: &Path) -> Result<String, Problem> {
    let shown = shown(&p.to_string_lossy(), 1000);
    let fail = |e: std::io::Error| problem("E1201", format!("cannot read `{shown}`: {e}"));
    if !std::fs::metadata(p).map_err(fail)?.is_file() {
        return Err(problem("E1201", format!("`{shown}` is not a file")));
    }
    let mut bytes = Vec::new();
    let f = std::fs::File::open(p).map_err(fail)?;
    let most = limits::BYTES as u64;
    f.take(most + 1).read_to_end(&mut bytes).map_err(fail)?;
    if bytes.len() as u64 > most {
        return Err(problem("E1202", format!("it has more than {most} bytes")));
    }
    Ok(zex_pkg::sha256::hex(&bytes))
}

/// The C compiler rejected the header itself.
fn refused(o: &Options, search: &[PathBuf], f: Failed) -> Problem {
    let help = "`-I <directory>` says where other headers are, `-D <name>` sets a macro";
    says(o, search, f, "E1201", help)
}

/// Turns the compiler's output into an error. The output can quote files, so each
/// file it mentions has to be one that a header may read.
fn says(o: &Options, search: &[PathBuf], f: Failed, code: &'static str, help: &str) -> Problem {
    let said = match f {
        Failed::Other(p) => return p,
        Failed::Refused(said) => said,
    };
    if let Err(p) = files::check(o, search, &said.blamed) {
        return p;
    }
    Problem {
        help: Some(help.into()),
        ..problem(code, format!("`{}` says:\n{}", o.cc, said.lines))
    }
}

/// Uses the text we already read, not the files again. The macro lines were only
/// there for the reader.
fn without_macros(r: &lex::Reader<'_>, text: &[u8]) -> Vec<u8> {
    let mut c = Vec::with_capacity(text.len());
    let mut from = 0;
    for (a, b) in &r.defines {
        c.extend_from_slice(text.get(from..*a).unwrap_or_default());
        c.push(b'\n');
        from = *b;
    }
    c.extend_from_slice(text.get(from..).unwrap_or_default());
    c.push(b'\n');
    c
}

/// Has the C compiler compare our reading of the header with what the header really
/// says. Returns the functions that have a different name in the library: there are
/// several ways to rename one, and all of them show in the assembly.
fn verify(
    o: &Options,
    x: &cc::Expanded,
    c: &[u8],
    prefix: &str,
    made: &write::Made,
) -> Result<Vec<String>, Problem> {
    let mut all = [c, made.check.as_bytes()].concat();
    // The header can contain `asm` of its own, but it can't know this name.
    let table = format!("zex_{}", zex_pkg::sha256::hex(c));
    if !made.fns.is_empty() {
        let list: Vec<String> = made.fns.iter().map(|n| format!("(void *)&{n}")).collect();
        all.extend(format!("\nvoid *const {table}[] = {{\n{}\n}};\n", list.join(",\n")).bytes());
    }
    let asm = match cc::check(o, x.make, all) {
        Ok(asm) => asm,
        Err(f) => {
            // Maybe the header itself is broken.
            if matches!(f, Failed::Refused(_)) {
                cc::check(o, x.make, c.to_vec()).map_err(|e| refused(o, &x.search, e))?;
            }
            let help = "`--block <prefix>` leaves declarations out";
            return Err(says(o, &x.search, f, "E1203", help));
        }
    };
    let names = cc::symbols(&asm, &format!("{prefix}{table}"), made.fns.len());
    if names.len() != made.fns.len() {
        let m = format!(
            "cannot find the names for the linker in what `{}` made",
            o.cc
        );
        return Err(Problem {
            help: Some("`--no-verify` does without them".into()),
            ..problem("E1203", m)
        });
    }
    let other = |(n, s): &(&String, &[u8])| s.strip_prefix(prefix.as_bytes()) != Some(n.as_bytes());
    let others = made.fns.iter().zip(names).filter(other);
    Ok(others.map(|(n, _)| n.clone()).collect())
}

fn laid_out(source: String) -> Result<String, Problem> {
    if source.len() > zex_fmt::MAX_BYTES {
        return Err(Problem {
            help: Some("`--allow <prefix>` takes a part of it".into()),
            ..problem("E1202", "the result is too large for one file of Zex")
        });
    }
    match zex_fmt::format("bindgen.zex", &source) {
        Ok(s) => Ok(s),
        Err(Refused::Internal(why)) => Err(own_fault(&why)),
        Err(Refused::Syntax(sm, d)) => Err(own_fault(&said(&sm, &d))),
    }
}

/// Zex has to accept the result too. If it wouldn't, something
/// went wrong in here.
fn zex_takes(source: &str) -> Result<(), Problem> {
    use zex_check::{check, load_program, Files, Mode, Sources};

    struct One<'a>(&'a str);
    impl Files for One<'_> {
        fn read(&self, _: &Path) -> std::io::Result<String> {
            Ok(self.0.into())
        }
        fn exists(&self, _: &Path) -> bool {
            true
        }
    }
    let from = Sources {
        files: &One(source),
        ..Sources::default()
    };
    let path = Path::new("bindgen.zex");
    let (loaded, diags) = load_program(path, None, from, Mode::Check, Default::default())
        .map_err(|m| problem("E1203", m))?;
    if diags.has_errors() {
        return Err(own_fault(&said(&loaded.sm, &diags)));
    }
    match check(loaded, Mode::Check) {
        (Err(sm), d) => Err(own_fault(&said(&sm, &d))),
        _ => Ok(()),
    }
}

fn said(sm: &zex_syntax::SourceMap, d: &zex_syntax::Diags) -> String {
    d.list().iter().take(3).map(|d| d.render(sm)).collect()
}

/// Never output anything that Zex rejects.
fn own_fault(said: &str) -> Problem {
    Problem {
        help: Some("this is a bug in `zex`; `--block <prefix>` leaves declarations out".into()),
        ..problem(
            "E1203",
            format!("zex does not take its own result:\n{said}"),
        )
    }
}

/// `s` on one line of at most `most` characters, without any that affect how the
/// rest is displayed. Safe for comments and terminals.
fn shown(s: &str, most: usize) -> String {
    let mut out = String::new();
    for (i, c) in s.chars().enumerate() {
        if i == most {
            out.push_str("...");
            break;
        }
        if c == ' ' || c.is_ascii_graphic() || c.is_alphanumeric() {
            out.push(c);
        } else {
            out.push_str(&format!("\\u{{{:x}}}", c as u32));
        }
    }
    out
}
