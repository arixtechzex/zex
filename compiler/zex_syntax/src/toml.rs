//! The subset of TOML used by `zex.toml` and `zex.lock`: tables, strings, integers,
//! booleans, arrays and inline tables.

use std::collections::HashSet;

use crate::span::{FileId, Span};

/// Maximum nesting of values. The file may come from an untrusted source.
const MAX_DEPTH: u32 = 64;

#[derive(Clone, Debug)]
pub struct Key {
    pub text: String,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum Val {
    Str(String),
    Int(i64),
    Bool(bool),
    Array(Vec<Value>),
    Table(Vec<(Key, Value)>),
}

#[derive(Clone, Debug)]
pub struct Value {
    pub val: Val,
    pub span: Span,
}

/// A `[path]` header and the entries below it. The first table has no path and
/// holds everything before the first header.
#[derive(Clone, Debug)]
pub struct Table {
    pub path: Vec<Key>,
    pub span: Span,
    pub entries: Vec<(Key, Value)>,
}

/// What went wrong, and where.
pub type Fail = (Span, String);

/// Parses a file into its tables.
pub fn parse(text: &str, file: FileId) -> Result<Vec<Table>, Fail> {
    let mut p = Parser {
        s: text,
        i: 0,
        file,
        depth: 0,
    };
    p.tables()
}

/// Formats a string as a TOML literal, quotes included.
pub fn quote(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

struct Parser<'a> {
    s: &'a str,
    i: usize,
    file: FileId,
    depth: u32,
}

impl Parser<'_> {
    fn span(&self, from: usize) -> Span {
        Span::new(self.file, from as u32, self.i as u32)
    }

    fn fail<T>(&self, msg: impl Into<String>) -> Result<T, Fail> {
        let n = self.peek().map_or(0, char::len_utf8);
        let at = Span::new(self.file, self.i as u32, (self.i + n) as u32);
        Err((at, msg.into()))
    }

    fn peek(&self) -> Option<char> {
        self.s[self.i..].chars().next()
    }

    fn next(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.i += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        let yes = self.peek() == Some(c);
        if yes {
            self.i += c.len_utf8();
        }
        yes
    }

    /// Skips whitespace and, with `lines`, also newlines and comments.
    fn skip(&mut self, lines: bool) {
        while let Some(c) = self.peek() {
            match c {
                ' ' | '\t' => {}
                '\r' | '\n' if lines => {}
                '#' if lines => {
                    while self.peek().is_some_and(|c| c != '\n') {
                        self.next();
                    }
                    continue;
                }
                _ => break,
            }
            self.next();
        }
    }

    fn end_of_line(&mut self) -> Result<(), Fail> {
        self.skip(false);
        match self.peek() {
            None | Some('\n' | '#') => {}
            Some('\r') if self.s[self.i..].starts_with("\r\n") => {}
            _ => return self.fail("expected the end of the line"),
        }
        self.skip(true);
        Ok(())
    }

    fn tables(&mut self) -> Result<Vec<Table>, Fail> {
        let mut out = vec![Table {
            path: Vec::new(),
            span: self.span(0),
            entries: Vec::new(),
        }];
        let (mut paths, mut keys) = (HashSet::new(), HashSet::new());
        self.skip(true);
        while self.peek().is_some() {
            if self.peek() == Some('[') {
                let from = self.i;
                self.next();
                if self.peek() == Some('[') {
                    return self.fail("lists of tables (`[[name]]`) are not used in `zex.toml`");
                }
                let mut path = Vec::new();
                loop {
                    self.skip(false);
                    path.push(self.key()?);
                    self.skip(false);
                    if !self.eat('.') {
                        break;
                    }
                }
                if !self.eat(']') {
                    return self.fail("expected `]`");
                }
                let span = self.span(from);
                let names: Vec<String> = path.iter().map(|k| k.text.clone()).collect();
                if !paths.insert(names) {
                    let name = &self.s[from..self.i];
                    return Err((span, format!("the table `{name}` is written twice")));
                }
                self.end_of_line()?;
                keys.clear();
                out.push(Table {
                    path,
                    span,
                    entries: Vec::new(),
                });
                continue;
            }
            let e = self.entry()?;
            self.end_of_line()?;
            if let Some(t) = out.last_mut() {
                add(&mut t.entries, &mut keys, e)?;
            }
        }
        Ok(out)
    }

    fn entry(&mut self) -> Result<(Key, Value), Fail> {
        let k = self.key()?;
        self.skip(false);
        if self.peek() == Some('.') {
            return self.fail("keys with a `.` are not used in `zex.toml`; write a table");
        }
        if !self.eat('=') {
            return self.fail("expected `=` after the key");
        }
        self.skip(false);
        let v = self.value()?;
        Ok((k, v))
    }

    fn key(&mut self) -> Result<Key, Fail> {
        let from = self.i;
        if self.peek() == Some('"') {
            let text = self.string()?;
            return Ok(Key {
                text,
                span: self.span(from),
            });
        }
        while self
            .peek()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
        {
            self.next();
        }
        if self.i == from {
            return self.fail("expected a key");
        }
        Ok(Key {
            text: self.s[from..self.i].to_string(),
            span: self.span(from),
        })
    }

    fn string(&mut self) -> Result<String, Fail> {
        let from = self.i;
        let plain = self.next() == Some('\'');
        let quote = if plain { '\'' } else { '"' };
        if self.s[from..].starts_with("\"\"\"") || self.s[from..].starts_with("'''") {
            return self.fail("texts of several lines are not used in `zex.toml`");
        }
        let mut out = String::new();
        loop {
            let at = self.i;
            match self.next() {
                None | Some('\n') => {
                    self.i = at;
                    return Err((self.span(from), "this text has no closing quote".into()));
                }
                Some(c) if c == quote => return Ok(out),
                Some('\\') if !plain => {
                    let c = self.next();
                    out.push(match c {
                        Some('n') => '\n',
                        Some('t') => '\t',
                        Some('r') => '\r',
                        Some('b') => '\u{8}',
                        Some('f') => '\u{c}',
                        Some(c @ ('"' | '\\')) => c,
                        Some(u @ ('u' | 'U')) => {
                            let n = if u == 'u' { 4 } else { 8 };
                            let hex = self.s.get(self.i..self.i + n).unwrap_or_default();
                            self.i += hex.len();
                            // Hex digits only: `from_str_radix` would also accept a sign.
                            // `from_u32` rejects surrogates and anything above U+10FFFF.
                            let digits =
                                hex.len() == n && hex.bytes().all(|b| b.is_ascii_hexdigit());
                            let code = digits.then(|| u32::from_str_radix(hex, 16).ok());
                            match code.flatten().and_then(char::from_u32) {
                                Some(c) => c,
                                None => return Err((self.span(at), "not a character".into())),
                            }
                        }
                        _ => return Err((self.span(at), "unknown escape in a text".into())),
                    });
                }
                Some(c) => out.push(c),
            }
        }
    }

    fn value(&mut self) -> Result<Value, Fail> {
        if self.depth == MAX_DEPTH {
            return self.fail("values are nested too deep here");
        }
        self.depth += 1;
        let v = self.value_inside();
        self.depth -= 1;
        v
    }

    fn value_inside(&mut self) -> Result<Value, Fail> {
        let from = self.i;
        let val = match self.peek() {
            Some('"' | '\'') => Val::Str(self.string()?),
            Some('[') => {
                self.next();
                let mut xs = Vec::new();
                loop {
                    self.skip(true);
                    if self.eat(']') {
                        break;
                    }
                    xs.push(self.value()?);
                    self.skip(true);
                    if !self.eat(',') && self.peek() != Some(']') {
                        return self.fail("expected `,` or `]`");
                    }
                }
                Val::Array(xs)
            }
            Some('{') => {
                self.next();
                let (mut xs, mut keys) = (Vec::new(), HashSet::new());
                self.skip(false);
                while !self.eat('}') {
                    add(&mut xs, &mut keys, self.entry()?)?;
                    self.skip(false);
                    if self.eat(',') {
                        self.skip(false);
                    } else if self.peek() != Some('}') {
                        return self.fail("expected `,` or `}`");
                    }
                }
                Val::Table(xs)
            }
            _ => {
                let word = |c: char| c.is_ascii_alphanumeric() || "+-_.:".contains(c);
                while self.peek().is_some_and(word) {
                    self.next();
                }
                match &self.s[from..self.i] {
                    "" => return self.fail("expected a value"),
                    "true" | "false" => Val::Bool(&self.s[from..self.i] == "true"),
                    w => match w.replace('_', "").parse() {
                        Ok(n) => Val::Int(n),
                        Err(_) => {
                            let msg = format!("`{w}` is not a value; a text needs quotes");
                            return Err((self.span(from), msg));
                        }
                    },
                }
            }
        };
        Ok(Value {
            val,
            span: self.span(from),
        })
    }
}

/// Adds an entry. `keys` is the set of keys already in `to`, which keeps this fast
/// for files with a huge number of them.
fn add(
    to: &mut Vec<(Key, Value)>,
    keys: &mut HashSet<String>,
    e: (Key, Value),
) -> Result<(), Fail> {
    if !keys.insert(e.0.text.clone()) {
        let msg = format!("the key `{}` is written twice", e.0.text);
        return Err((e.0.span, msg));
    }
    to.push(e);
    Ok(())
}

/// Strips anything from a message that could be an address with a password in it.
/// The original is still in `zex.toml`, where the message points.
pub fn without_addresses(msg: &str) -> String {
    let parts = msg.split('`').enumerate().map(|(i, p)| match i % 2 {
        1 if p.contains(['@', ':']) => "...",
        _ => p,
    });
    parts.collect::<Vec<_>>().join("`")
}

/// File contents as shown in messages: anything that could be credentials in an
/// address is replaced with `*`. Nothing else moves.
pub fn stars(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for l in text.split_inclusive('\n') {
        match secret(l) {
            Some((a, b)) => {
                out.push_str(&l[..a]);
                out.extend(std::iter::repeat_n('*', b - a));
                out.push_str(&l[b..]);
            }
            None => out.push_str(l),
        }
    }
    out
}

/// The part of a line that could hold credentials: from the first `//`, or from the
/// start of the word if there's an `@` before that, up to the last `@`. A password
/// can contain any character, so this errs on the side of hiding too much.
pub fn secret(line: &str) -> Option<(usize, usize)> {
    let (first, at) = (line.find('@')?, line.rfind('@')?);
    let from = match line[..first].find("//") {
        Some(i) => i + 2,
        None => {
            let stops = |c: char| c.is_whitespace() || "\"'`=,{".contains(c);
            let stop = line[..first].char_indices().rfind(|(_, c)| stops(*c));
            stop.map_or(0, |(i, c)| i + c.len_utf8())
        }
    };
    (from < at).then_some((from, at))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn texts_come_back() {
        for s in ["", "a", "a\"b\\c", "x\ny\t\r", "\u{1}", "Xin chào"] {
            let t = parse(&format!("k = {}", quote(s)), FileId(0)).unwrap();
            assert!(matches!(&t[0].entries[0].1.val, Val::Str(x) if x == s));
        }
    }

    #[test]
    fn escapes_of_four_hex_digits() {
        let read = |s: &str| match parse(&format!("k = \"{s}\""), FileId(0)) {
            Ok(t) => match &t[0].entries[0].1.val {
                Val::Str(x) => Ok(x.clone()),
                _ => Err(String::new()),
            },
            Err((_, msg)) => Err(msg),
        };
        assert_eq!(read("\\u0076"), Ok("v".into()));
        assert_eq!(read("\\u00E9x"), Ok("\u{e9}x".into()));
        // A sign, a space or too few digits don't make a character.
        for bad in [
            "\\u+076", "\\u-076", "\\u+7", "\\u 076", "\\u07", "\\u07g6", "\\ud800",
        ] {
            assert_eq!(read(bad), Err("not a character".into()), "{bad}");
        }
    }

    #[test]
    fn all_the_escapes_of_toml() {
        // `\b`, `\f` and `\U` are valid TOML too.
        let read = |s: &str| match parse(&format!("k = \"{s}\""), FileId(0)) {
            Ok(t) => match &t[0].entries[0].1.val {
                Val::Str(x) => Ok(x.clone()),
                _ => Err(String::new()),
            },
            Err((_, msg)) => Err(msg),
        };
        assert_eq!(read("a\\bb\\fc"), Ok("a\u{8}b\u{c}c".into()));
        assert_eq!(read("\\U0001F600"), Ok("\u{1F600}".into()));
        assert_eq!(read("\\U00000076x"), Ok("vx".into()));
        assert_eq!(read("\\U0010FFFF"), Ok("\u{10FFFF}".into()));
        for bad in [
            "\\U+0001F60",
            "\\U-0001F60",
            "\\U 0001F60",
            "\\U0001F60",
            "\\U0001F60g",
            "\\U0000D800",
            "\\U00110000",
            "\\UFFFFFFFF",
        ] {
            assert_eq!(read(bad), Err("not a character".into()), "{bad}");
        }
        for bad in ["\\a", "\\e", "\\x41", "\\ ", "\\0"] {
            assert_eq!(read(bad), Err("unknown escape in a text".into()), "{bad}");
        }
    }

    #[test]
    fn depth_has_a_limit() {
        let deep = |n| format!("k = {}{}", "[".repeat(n), "]".repeat(n));
        assert!(parse(&deep(60), FileId(0)).is_ok());
        let (_, msg) = parse(&deep(100_000), FileId(0)).unwrap_err();
        assert_eq!(msg, "values are nested too deep here");
        let t = "k = ".to_string() + &"{ a = ".repeat(100_000);
        assert!(parse(&t, FileId(0)).is_err());
    }
}
