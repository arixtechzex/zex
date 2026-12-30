//! Front-end build cache. If the sources, flags, target and both compilers match
//! the last build, we skip everything, including generating C, and just replay the
//! warnings that build printed.

use std::fmt::Write;
use std::fs;
use std::path::{Path, PathBuf};

use zex_build::{fnv, libs::Lib, Exe, Options};

/// A finished build.
pub struct Built {
    pub exe: Exe,
    /// `file_id` of the executable.
    pub id: String,
    /// Warnings, exactly as printed.
    pub said: String,
    pub tests: Vec<Test>,
}

/// One test, in test-number order.
pub struct Test {
    pub file: PathBuf,
    pub module: String,
    pub name: String,
    pub loc: String,
}

const FIRST: &str = "zex front 5";

fn hash(bytes: &[u8]) -> String {
    // Two hashes with different seeds: 64 bits alone could collide.
    let more = [b".", bytes].concat();
    format!("{:016x}{:016x}", fnv(bytes), fnv(&more))
}

fn stamp(o: &Options) -> PathBuf {
    o.front()
}

/// Hashes everything a build depends on apart from its sources: the request
/// (`what`) and the contents of `files`. `None` if there's no C compiler.
pub fn key(o: &Options, what: &str, files: &[PathBuf]) -> Option<String> {
    let cc = zex_build::target::cc_for(o.target.as_deref(), o.release).ok()?;
    let zex = std::env::current_exe().ok()?;
    let mut s = format!(
        "{}\n{}\n{}\n{}\n{}\n{:?}\n{}\n{}\n{}{what}",
        zex.display(),
        zex_build::file_id(&zex)?,
        cc.shown(),
        cc.which(),
        cc.version,
        o.cflags,
        zex_cgen::threads_forced(),
        std::env::current_dir().ok()?.display(),
        zex_build::env(),
    );
    for f in files {
        if let Ok(b) = fs::read(f) {
            let _ = write!(s, "\n{} {}", hash(&b), f.display());
        }
    }
    Some(hash(s.as_bytes()))
}

/// Looks up the build for `key`; `None` if any of its inputs changed.
pub fn load(o: &Options, key: &str) -> Option<Built> {
    // Only trust a stamp that nobody but this user could have written.
    let text = String::from_utf8(zex_build::read_own(&stamp(o))?).ok()?;
    let mut lines = text.split_inclusive('\n').map(|l| l.trim_end_matches('\n'));
    if lines.next()? != FIRST || lines.next()? != key {
        return None;
    }
    let id = lines.next()?.to_string();
    if zex_build::file_id(&o.made())? != id || !zex_build::own_file(&o.made()) {
        return None;
    }
    let mut tests = Vec::new();
    let mut libs = Vec::new();
    let mut at = 0;
    for l in text.split_inclusive('\n') {
        at += l.len();
        let l = l.trim_end_matches('\n');
        if l == "said" {
            if !same_libs(o, &libs) {
                return None;
            }
            return Some(Built {
                exe: o.built(),
                id,
                said: text[at..].to_string(),
                tests,
            });
        }
        if let Some((h, p)) = l.strip_prefix("file ").and_then(|l| l.split_once(' ')) {
            if hash(&fs::read(p).ok()?) != h {
                return None;
            }
        } else if let Some(l) = l.strip_prefix("lib ") {
            let mut p = l.split('\t');
            libs.push(Lib {
                name: p.next()?.into(),
                hash: p.next()?.into(),
                stat: p.next()?.into(),
                path: p.next()?.into(),
            });
        } else if let Some((h, l)) = l.strip_prefix("header ").and_then(|l| l.split_once(' ')) {
            // Unchanged stat: skip rereading the file.
            let (stat, p) = l.split_once(' ')?;
            if !zex_build::same_text(Path::new(p), h, stat) {
                return None;
            }
        } else if let Some(l) = l.strip_prefix("test ") {
            let mut p = l.split('\t').map(String::from);
            tests.push(Test {
                file: PathBuf::from(p.next()?),
                module: p.next()?,
                loc: p.next()?,
                name: unescape(&p.next()?),
            });
        }
    }
    None
}

/// Whether `libs` are still the files we linked against.
fn same_libs(o: &Options, libs: &[Lib]) -> bool {
    libs.is_empty()
        || zex_build::target::cc_for(o.target.as_deref(), o.release)
            .is_ok_and(|cc| zex_build::libs::same(libs, &cc, o.target.as_deref()))
}

/// Records a build made from `files` and the headers in `heard` (each with
/// its hash). Errors are ignored: without the record the next build is
/// slower, nothing worse.
pub fn save(
    o: &Options,
    key: &str,
    files: &[(&Path, &[u8])],
    heard: &[(PathBuf, String, String)],
    b: &Built,
) {
    let mut s = format!("{FIRST}\n{key}\n{}\n", b.id);
    let plain = |p: &Path| p.to_str().is_some_and(|p| !p.contains(['\n', '\t']));
    for (p, text) in files {
        if !plain(p) {
            return;
        }
        let _ = writeln!(s, "file {} {}", hash(text), p.display());
    }
    for l in &o.libs {
        if !plain(&l.path) {
            return;
        }
        let _ = writeln!(
            s,
            "lib {}\t{}\t{}\t{}",
            l.name,
            l.hash,
            l.stat,
            l.path.display()
        );
    }
    for (p, h, stat) in heard {
        if !plain(p) {
            return;
        }
        let _ = writeln!(s, "header {h} {stat} {}", p.display());
    }
    for t in &b.tests {
        if !plain(&t.file) {
            return;
        }
        let name = escape(&t.name);
        let _ = writeln!(
            s,
            "test {}\t{}\t{}\t{name}",
            t.file.display(),
            t.module,
            t.loc
        );
    }
    let _ = write!(s, "said\n{}", b.said);
    let _ = zex_pkg::trust::put(&stamp(o), s.as_bytes());
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('\n', "\\n")
        .replace('\t', "\\t")
}

fn unescape(s: &str) -> String {
    let mut out = String::new();
    let mut cs = s.chars();
    while let Some(c) = cs.next() {
        out.push(match c {
            '\\' => match cs.next() {
                Some('n') => '\n',
                Some('t') => '\t',
                Some(c) => c,
                None => '\\',
            },
            c => c,
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_come_back() {
        for s in ["", "a b", "a\tb\nc", "\\n", "\\\\\n"] {
            assert_eq!(unescape(&escape(s)), s);
            assert!(!escape(s).contains(['\n', '\t']));
        }
    }
}
