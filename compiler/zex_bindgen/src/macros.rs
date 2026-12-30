//! Macros that expand to a constant.

use std::collections::{HashMap, HashSet};

use crate::eval;
use crate::lex::{Kind, Reader, Tok};
use crate::limits;
use crate::parse::{Parser, Unit};
use crate::types::Num;

pub enum Value {
    Int(eval::Val),
    /// In a notation that Zex and C share.
    Float(String, Num),
    Text(String),
}

pub struct Constant<'a> {
    pub name: &'a str,
    /// The value and the C it came from, or why there isn't one.
    pub value: Result<(Value, String), String>,
}

/// A macro that might be a constant, or the reason it isn't.
pub struct Candidate<'a> {
    pub name: &'a str,
    pub why: Option<&'static str>,
    /// Whether its whole text comes from files we translate.
    own: bool,
}

/// Macros that depend on the place or the day.
const HERE: &[&str] = &[
    "__LINE__",
    "__COUNTER__",
    "__INCLUDE_LEVEL__",
    "__DATE__",
    "__TIME__",
    "__TIMESTAMP__",
    "__FILE__",
    "__FILE_NAME__",
    "__BASE_FILE__",
    "__VERSION__",
];

/// The macros in the `wanted` files that `keep` accepts,
/// sorted by name.
pub fn candidates<'a>(
    r: &Reader<'a>,
    wanted: &HashSet<u32>,
    keep: &dyn Fn(&str) -> bool,
) -> Vec<Candidate<'a>> {
    let mut users: HashMap<&'a [u8], Vec<&'a [u8]>> = HashMap::new();
    for (name, m) in &r.macros {
        let mut words = Reader::new(m.text);
        while let Some(t) = words.token() {
            if t.kind == Kind::Ident {
                users.entry(t.text).or_default().push(name);
            }
        }
    }
    // All macros that use one of `from`, directly or not.
    let lead = |from: Vec<&'a [u8]>| {
        let mut open = from;
        let mut seen: HashSet<&[u8]> = open.iter().copied().collect();
        while let Some(n) = open.pop() {
            for u in users.get(n).into_iter().flatten() {
                if seen.insert(u) {
                    open.push(u);
                }
            }
        }
        seen
    };
    let here = lead(HERE.iter().map(|s| s.as_bytes()).collect());
    let own = |n: &[u8]| {
        let m = r.macros.get(n);
        m.is_none_or(|m| wanted.contains(&m.file))
    };
    // `##` creates names that we can't see here.
    let pastes = |t: &[u8]| t.windows(2).any(|w| matches!(w, b"##" | b"%:" | b"??"));
    let others = users.keys().copied().filter(|n| !own(n));
    let makers = r.macros.iter().filter(|(_, m)| pastes(m.text));
    let foreign = lead(others.chain(makers.map(|(n, _)| *n)).collect());
    let mut out = Vec::new();
    for (name, m) in &r.macros {
        let Ok(text) = std::str::from_utf8(name) else {
            continue;
        };
        // Macros without a text are for `#ifdef`.
        if !wanted.contains(&m.file) || m.text.is_empty() || !keep(text) {
            continue;
        }
        let why = if m.call {
            Some("a macro with parameters")
        } else if here.contains(name) {
            Some("its value depends on where or when it is used")
        } else {
            None
        };
        out.push(Candidate {
            name: text,
            why,
            own: !foreign.contains(name),
        });
    }
    out.sort_by_key(|c| c.name);
    out
}

/// The values of those that are constants. `texts` has the expansion of each
/// candidate without a `why`, from `cc::constants`.
pub fn values<'a>(
    u: &mut Unit<'a>,
    list: &[Candidate<'a>],
    texts: &'a [Option<Vec<u8>>],
) -> Vec<Constant<'a>> {
    let mut texts = texts.iter();
    let mut out = Vec::new();
    for c in list {
        let value = match c.why {
            Some(why) => Err(why.into()),
            None => value(u, c.own, texts.next().and_then(|t| t.as_deref())),
        };
        out.push(Constant {
            name: c.name,
            value,
        });
    }
    out
}

fn value<'a>(
    u: &mut Unit<'a>,
    own: bool,
    text: Option<&'a [u8]>,
) -> Result<(Value, String), String> {
    if text.is_some_and(|t| t.len() > limits::MACRO) {
        return Err(format!("it stands for more than {} bytes", limits::MACRO));
    }
    let toks = text.map(tokens).unwrap_or_default();
    if toks.is_empty() {
        return Err("it stands for nothing that has a value".into());
    }
    let c: Vec<_> = toks.iter().map(|t| t.shown()).collect();
    let c = c.join(" ");
    if toks.iter().all(|t| t.kind == Kind::Str) {
        // Don't show text from other files.
        return match own {
            true => Ok((Value::Text(string(&toks)?), c)),
            false => Err("a text that is not only from this file".into()),
        };
    }
    if let Some((v, n)) = float(&toks) {
        return Ok((Value::Float(v, n), c));
    }
    let mut p = Parser::new(u, &toks);
    match p.value() {
        Ok(v) if p.peek().is_none() => Ok((Value::Int(v), c)),
        // The reason can quote the text.
        Err(why) if own => Err(format!("it is not a constant: {why}")),
        _ => Err("it is not a constant".into()),
    }
}

pub fn tokens(text: &[u8]) -> Vec<Tok<'_>> {
    let mut r = Reader::new(text);
    let mut out = Vec::new();
    while let Some(t) = r.token() {
        // Nobody writes a constant longer than this.
        if out.len() == 1000 {
            return Vec::new();
        }
        out.push(t);
    }
    out
}

/// Joins adjacent string literals. Only accepts characters that are written the
/// same way in C and stand for one character.
fn string(toks: &[Tok<'_>]) -> Result<String, String> {
    let mut out = Vec::new();
    for t in toks {
        let odd = || "a text with characters that are not read".to_string();
        let inner = t
            .text
            .strip_prefix(b"\"")
            .and_then(|s| s.strip_suffix(b"\""));
        let mut cs = inner.ok_or_else(odd)?.iter();
        while let Some(c) = cs.next() {
            let c = match c {
                b'\\' => match cs.next() {
                    Some(b'n') => b'\n',
                    Some(b't') => b'\t',
                    Some(b'r') => b'\r',
                    Some(c @ (b'\\' | b'"' | b'\'')) => *c,
                    _ => return Err(odd()),
                },
                c if *c >= b' ' && *c != 0x7f => *c,
                _ => return Err(odd()),
            };
            out.push(c);
        }
    }
    String::from_utf8(out).map_err(|_| "a text that is not UTF-8".into())
}

/// `1.5`, `(-1e10f)`.
fn float(toks: &[Tok<'_>]) -> Option<(String, Num)> {
    let mut t = toks;
    while let [a, inner @ .., b] = t {
        if !(a.is("(") && b.is(")")) {
            break;
        }
        t = inner;
    }
    let (minus, t) = match t {
        [m, t] if m.is("-") => ("-", t),
        [t] => ("", t),
        _ => return None,
    };
    let s = t.shown().to_ascii_lowercase();
    if t.kind != Kind::Num || s.starts_with("0x") || !s.contains(['.', 'e']) {
        return None;
    }
    let (digits, single) = match s.strip_suffix('f') {
        Some(d) => (d, true),
        None => (&s[..], false),
    };
    if !digits
        .chars()
        .all(|c| c.is_ascii_digit() || ".e+-".contains(c))
    {
        return None;
    }
    let v: f64 = digits.parse().ok().filter(|v: &f64| v.is_finite())?;
    if !single {
        return Some((format!("{minus}{v:?}"), Num::Double));
    }
    // Zex parses the text as the larger type first, and that has to give the same result.
    let v: f32 = digits.parse().ok().filter(|v: &f32| v.is_finite())?;
    let s = format!("{v:?}");
    let same = s.parse::<f64>().is_ok_and(|x| x as f32 == v);
    same.then(|| (format!("{minus}{s}"), Num::Float))
}
