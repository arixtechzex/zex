//! Which files a header may read. The preprocessor opens anything a header names,
//! but only headers may contribute to the result.

use std::path::{Path, PathBuf};

use crate::{limits, problem, shown, Options, Problem};

/// Checks every file that was entered. It has to be in an include directory, or
/// below the directory of the header we were asked for.
pub fn check(o: &Options, search: &[PathBuf], entered: &[PathBuf]) -> Result<(), Problem> {
    let real = |p: &Path| std::fs::canonicalize(p).ok();
    let mut dirs: Vec<PathBuf> = search.iter().filter_map(|d| real(d)).collect();
    let parent = |p: &Path| match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => real(d),
        _ => real(Path::new(".")),
    };
    dirs.extend(parent(&o.header));
    dirs.extend(real(&o.header).and_then(|p| parent(&p)));
    let mut left = limits::BYTES as u64;
    for f in entered {
        let name = shown(&f.to_string_lossy(), 1000);
        let is = real(f).filter(|p| p.is_file() && dirs.iter().any(|d| p.starts_with(d)));
        let Some(path) = is else {
            let help = "`-I <directory>` names another directory for headers";
            return Err(Problem {
                help: Some(help.into()),
                ..problem(
                    "E1201",
                    format!("it includes `{name}`, which is in no directory for headers"),
                )
            });
        };
        let text = std::fs::read(&path)
            .map_err(|e| problem("E1201", format!("cannot read `{name}`: {e}")))?;
        left = left.saturating_sub(text.len() as u64);
        if left == 0 {
            return Err(problem("E1202", "its files have more than 256 MB"));
        }
        // Never in a real header, and compilers disagree on what they mean.
        if text.iter().any(|c| matches!(c, 0 | 0x0b)) {
            let m = format!("`{name}` has a zero byte or a vertical tab in it");
            return Err(problem("E1201", m));
        }
        if embeds(&text) {
            let m = format!("`{name}` has an `#embed`, which reads any file of the machine");
            return Err(problem("E1201", m));
        }
    }
    Ok(())
}

/// Whether there's an `#embed`. The preprocessor replaces it with numbers and
/// leaves no trace of where they came from, so look for it beforehand. Macros can't
/// produce directives. Things that merely look like one count as well.
pub fn embeds(text: &[u8]) -> bool {
    // A line ending in `\` continues on the next. Compilers disagree on what may stand
    // between the two, and on what ends a line.
    let mut s = Vec::with_capacity(text.len());
    let mut at = 0;
    while let Some(&c) = text.get(at) {
        let n = match &text[at..] {
            [b'\\', ..] => 1,
            [b'?', b'?', b'/', ..] => 3,
            _ => 0,
        };
        at += n.max(1);
        if n == 0 {
            s.push(c);
            continue;
        }
        while text.get(at).is_some_and(|c| *c <= b' ') {
            at += 1;
        }
    }
    let word = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_' || *c == b'"';
    // The next `*/`, and the next stretch without a word. Later positions reuse them.
    let (mut close, mut gap) = (0, 0..0);
    let mut at = 0;
    while at < s.len() {
        let rest = &s[at..];
        at += 1;
        let n = match rest {
            [b'#', ..] => 1,
            [b'%', b':', ..] => 2,
            [b'?', b'?', b'=', ..] => 3,
            _ => continue,
        };
        let mut i = at - 1 + n;
        for round in 0.. {
            if !gap.contains(&i) {
                gap = i..i;
            }
            // Whatever stands in between, keep looking.
            while gap.end < s.len() && !word(&s[gap.end]) && !s[gap.end..].starts_with(b"/*") {
                gap.end += 1;
            }
            i = gap.end;
            if !s[i..].starts_with(b"/*") {
                break;
            }
            // Nobody writes this except to hide something.
            if round == 16 {
                return true;
            }
            if close < i + 2 {
                let end = s[i + 2..].windows(2).position(|w| w == b"*/");
                close = end.map_or(s.len(), |n| i + 2 + n);
            }
            i = (close + 2).min(s.len());
        }
        if s[i..].starts_with(b"embed") {
            return true;
        }
    }
    false
}

/// Whether `path`, or the rest of it starting at any directory, matches `pattern`.
/// `*` stands for any text and `?` for one character.
pub fn matches(pattern: &str, path: &str) -> bool {
    let rest = path.match_indices('/').map(|(i, _)| &path[i + 1..]);
    std::iter::once(path)
        .chain(rest)
        .any(|p| glob(pattern.as_bytes(), p.as_bytes()))
}

fn glob(p: &[u8], s: &[u8]) -> bool {
    let (mut i, mut k) = (0, 0);
    // Position of the last `*`, and how much it covers so far.
    let mut star = None;
    while k < s.len() {
        if p.get(i) == Some(&b'*') {
            star = Some((i, k));
            i += 1;
        } else if p.get(i).is_some_and(|c| *c == b'?' || *c == s[k]) {
            i += 1;
            k += 1;
        } else if let Some((a, b)) = star {
            star = Some((a, b + 1));
            i = a + 1;
            k = b + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == b'*')
}
