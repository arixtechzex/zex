//! Tokenizes the output of `cc -E` and splits it into top-level declarations.
//!
//! The split relies only on brackets, never on how the parser reads a declaration.
//! So if we don't understand one, we lose only that one.

use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};

use crate::limits;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Ident,
    Num,
    Str,
    Char,
    Punct,
}

#[derive(Clone, Copy, Debug)]
pub struct Tok<'a> {
    pub kind: Kind,
    pub text: &'a [u8],
}

/// A top-level declaration, without its `;` and without any function body.
pub struct Decl<'a> {
    pub toks: Vec<Tok<'a>>,
    /// File it starts in, see `Reader::files`.
    pub file: u32,
    /// Its position, counted from the start of the text.
    pub pos: usize,
    /// Whether its tokens come from different files.
    pub mixed: bool,
    /// `#pragma pack(n)` in effect at its start.
    pub pack: Option<u64>,
    /// Set if it can't be read, no matter what's in it.
    pub lost: Option<String>,
    /// Whether it was a function with a body.
    pub body: bool,
}

/// The last `#define` of a name.
pub struct Macro<'a> {
    pub file: u32,
    /// Whether it takes parameters.
    pub call: bool,
    /// Its replacement text.
    pub text: &'a [u8],
}

/// A limit was exceeded, so the whole header is refused.
pub struct Limit(pub String);

/// `#pragma`s that don't change the meaning of any declaration.
const HARMLESS: &[&str] = &[
    "GCC diagnostic",
    "GCC visibility",
    "GCC system_header",
    "GCC warning",
    "GCC error",
    "GCC poison",
    "GCC dependency",
    "GCC unroll",
    "GCC ivdep",
    "GCC push_options",
    "GCC pop_options",
    "GCC target",
    "clang diagnostic",
    "clang system_header",
    "clang assume_nonnull",
    "clang arc_cf_code_audited",
    "clang loop",
    "STDC",
    "once",
    "mark",
    "message",
    "region",
    "endregion",
    "warning",
    "comment",
    "omp",
    "unused",
];

pub struct Reader<'a> {
    text: &'a [u8],
    at: usize,
    /// Nothing but whitespace since the start of the line.
    fresh: bool,
    file: u32,
    /// File names from the line markers.
    pub files: Vec<Vec<u8>>,
    by_name: HashMap<Vec<u8>, u32>,
    /// First file entered after `watch` was set, i.e. the header we were asked for.
    pub main: Option<u32>,
    pub watch: bool,
    /// Files that were actually entered, not just named by `#line`.
    pub entered: Vec<u32>,
    pub macros: HashMap<&'a [u8], Macro<'a>>,
    /// Positions of the `#define` and `#undef` lines, which only the reader needs.
    pub defines: Vec<(usize, usize)>,
    pack: Option<u64>,
    packs: Vec<Option<u64>>,
    /// Functions that a `#pragma` gives another name for the linker.
    pub renamed: Vec<String>,
    /// An unknown `#pragma` that might affect what comes after it.
    strange: Option<String>,
    decls: usize,
}

impl<'a> Reader<'a> {
    pub fn new(text: &'a [u8]) -> Reader<'a> {
        Reader {
            text,
            at: 0,
            fresh: true,
            file: 0,
            files: vec![Vec::new()],
            by_name: HashMap::from([(Vec::new(), 0)]),
            main: None,
            watch: false,
            entered: Vec::new(),
            macros: HashMap::new(),
            defines: Vec::new(),
            pack: None,
            packs: Vec::new(),
            renamed: Vec::new(),
            strange: None,
            decls: 0,
        }
    }

    /// The next declaration, or `None` at the end.
    pub fn next(&mut self) -> Result<Option<Decl<'a>>, Limit> {
        /// Where in `struct <attributes> <tag> {` the last token was.
        #[derive(PartialEq)]
        enum Tag {
            No,
            Kw,
            Name,
            /// After the `:` of `enum E : unsigned char {`.
            Base,
        }
        let mut d = Decl {
            toks: Vec::new(),
            file: 0,
            pos: self.decls,
            mixed: false,
            pack: None,
            lost: None,
            body: false,
        };
        let (mut depth, mut tag, mut init, mut body) = (0usize, Tag::No, false, false);
        let (mut any, mut attr) = (false, false);
        while let Some(t) = self.token() {
            if !any {
                any = true;
                d.file = self.file;
                d.pack = self.pack;
            }
            // Text from other files mustn't show up in the output.
            d.mixed |= d.file != self.file;
            if t.kind == Kind::Punct {
                match t.text {
                    b";" if depth == 0 => break,
                    b"{" if depth == 0 && !init && tag == Tag::No => body = true,
                    b"=" if depth == 0 => init = true,
                    _ => {}
                }
            }
            if depth == 0 {
                let args = std::mem::replace(
                    &mut attr,
                    matches!(t.text, b"__attribute__" | b"__attribute" | b"__declspec"),
                );
                tag = match (t.kind, t.text, tag) {
                    (Kind::Ident, b"struct" | b"union" | b"enum", k) if k != Tag::Base => Tag::Kw,
                    (Kind::Ident, _, k) if attr => k,
                    (Kind::Ident, _, Tag::Kw) => Tag::Name,
                    (Kind::Punct, b"(", k) if args => k,
                    (Kind::Punct, b"[", Tag::Kw) => Tag::Kw,
                    (Kind::Punct, b":", Tag::Name | Tag::Kw) => Tag::Base,
                    (_, t, Tag::Base) if t != b"{" => Tag::Base,
                    _ => Tag::No,
                };
            }
            let end = match (t.kind, t.text) {
                (Kind::Punct, b"(" | b"[" | b"{") => {
                    depth += 1;
                    if depth > limits::NESTING && !body {
                        let n = limits::NESTING;
                        return Err(Limit(format!("brackets are nested more than {n} deep")));
                    }
                    false
                }
                (Kind::Punct, b")" | b"]" | b"}") => {
                    let last = depth <= 1;
                    depth = depth.saturating_sub(1);
                    last && t.text == b"}" && (body || d.toks.is_empty())
                }
                _ => false,
            };
            if end {
                break;
            }
            if body {
                continue;
            }
            if d.toks.len() < limits::TOKENS {
                d.toks.push(t);
            } else if d.lost.is_none() {
                d.lost = Some("it is too long".into());
            }
        }
        if !any {
            return Ok(None);
        }
        if d.mixed {
            d.lost = Some("a part of it is from another file".into());
        } else if d.pack != self.pack {
            d.lost = Some("there is a `#pragma pack` in it".into());
        } else if d.lost.is_none() {
            d.lost = self.strange.clone();
        }
        d.body = body;
        self.decls += 1;
        if self.decls > limits::DECLS {
            let n = limits::DECLS;
            return Err(Limit(format!("it has more than {n} declarations")));
        }
        Ok(Some(d))
    }

    fn peek(&self, n: usize) -> u8 {
        self.text.get(self.at + n).copied().unwrap_or(0)
    }

    pub fn token(&mut self) -> Option<Tok<'a>> {
        loop {
            let c = *self.text.get(self.at)?;
            match c {
                b'\n' => {
                    self.at += 1;
                    self.fresh = true;
                }
                b'#' if self.fresh => self.directive(),
                _ if c <= b' ' => self.at += 1,
                _ => break,
            }
        }
        self.fresh = false;
        let (text, from) = (self.text, self.at);
        let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_' || c == b'$' || c >= 0x80;
        let c = self.peek(0);
        let kind = if c.is_ascii_digit() || (c == b'.' && self.peek(1).is_ascii_digit()) {
            loop {
                let c = self.peek(0);
                let exp = matches!(c, b'e' | b'E' | b'p' | b'P');
                if exp && matches!(self.peek(1), b'+' | b'-') {
                    self.at += 2;
                } else if word(c) || c == b'.' || (c == b'\'' && word(self.peek(1))) {
                    self.at += 1;
                } else {
                    break;
                }
            }
            Kind::Num
        } else if word(c) {
            while word(self.peek(0)) {
                self.at += 1;
            }
            let w = &text[from..self.at];
            if matches!(w, b"R" | b"LR" | b"uR" | b"UR" | b"u8R") && self.peek(0) == b'"' {
                self.raw();
                Kind::Char
            } else {
                Kind::Ident
            }
        } else if c == b'"' || c == b'\'' {
            self.at += 1;
            loop {
                match self.peek(0) {
                    b'\\' => self.at += 2,
                    b'\n' => break,
                    0 if self.at >= text.len() => break,
                    x => {
                        self.at += 1;
                        if x == c {
                            break;
                        }
                    }
                }
            }
            if c == b'"' {
                Kind::Str
            } else {
                Kind::Char
            }
        } else {
            return Some(self.punct());
        };
        self.at = self.at.min(text.len());
        Some(Tok {
            kind,
            text: &text[from..self.at],
        })
    }

    /// Skips `R"x(...)x"`, starting at the first `"`. It can span lines and contain
    /// anything. We don't use it.
    fn raw(&mut self) {
        let rest = &self.text[self.at + 1..];
        let open = rest.iter().take(17).position(|c| *c == b'(');
        let Some(n) = open else {
            self.at += 1;
            return;
        };
        let close = [b")", &rest[..n], b"\""].concat();
        let body = rest[n..].windows(close.len()).position(|w| w == close);
        self.at += 1 + body.map_or(rest.len(), |at| n + at + close.len());
    }

    fn punct(&mut self) -> Tok<'a> {
        const LONG: &[&[u8]] = &[
            b"...", b"<<=", b">>=", b"->", b"++", b"--", b"<<", b">>", b"<=", b">=", b"==", b"!=",
            b"&&", b"||", b"::",
        ];
        // Digraphs for brackets; `%:` can't start a directive any more.
        const SAME: &[(&[u8], &[u8])] =
            &[(b"<:", b"["), (b":>", b"]"), (b"<%", b"{"), (b"%>", b"}")];
        let rest = &self.text[self.at..];
        let (n, text) = if let Some((a, b)) = SAME.iter().find(|x| rest.starts_with(x.0)) {
            (a.len(), *b)
        } else {
            let n = LONG.iter().find(|x| rest.starts_with(x));
            let n = n.map_or(1, |x| x.len());
            (n, &rest[..n])
        };
        self.at += n;
        Tok {
            kind: Kind::Punct,
            text,
        }
    }

    /// `# 12 "file" 1 3`, `#line 12 "file"`, `#pragma ...`, starting at the `#`.
    fn directive(&mut self) {
        let rest = &self.text[self.at + 1..];
        let n = rest.iter().position(|c| *c == b'\n').unwrap_or(rest.len());
        let from = self.at;
        self.at += 1 + n;
        let line = rest[..n].trim_ascii();
        if let Some(p) = line.strip_prefix(b"pragma") {
            return self.pragma(p);
        }
        for w in [&b"define "[..], b"undef "] {
            if let Some(m) = line.strip_prefix(w) {
                self.defines.push((from, self.at));
                return self.define(m, w == b"undef ");
            }
        }
        let line = line.strip_prefix(b"line").unwrap_or(line).trim_ascii();
        let digits = line.iter().take_while(|c| c.is_ascii_digit()).count();
        let name = line[digits..].trim_ascii();
        let (b'0'..=b'9', Some(b'"')) = (line.first().unwrap_or(&0), name.first()) else {
            return;
        };
        let (name, flags) = unquote(name);
        let next = self.files.len() as u32;
        self.file = *self.by_name.entry(name).or_insert_with_key(|k| {
            self.files.push(k.clone());
            next
        });
        let enters = flags
            .split(|c| *c == b' ')
            .find(|f| !f.is_empty())
            .is_some_and(|f| f == b"1");
        if enters {
            self.entered.push(self.file);
        }
        if self.watch && enters && self.main.is_none() {
            self.main = Some(self.file);
        }
    }

    /// `NAME text` or `NAME(a, b) text`.
    fn define(&mut self, m: &'a [u8], undef: bool) {
        let word = |c: &u8| c.is_ascii_alphanumeric() || *c == b'_';
        let n = m.iter().position(|c| !word(c)).unwrap_or(m.len());
        let (name, rest) = m.split_at(n);
        if undef {
            self.macros.remove(name);
            return;
        }
        let m = Macro {
            file: self.file,
            call: rest.first() == Some(&b'('),
            text: rest.trim_ascii(),
        };
        self.macros.insert(name, m);
    }

    /// `pack(2)`, `pack(push, 2)`, `pack(pop)`, `pack()`.
    fn pack(&mut self, p: &str) {
        let inner = p.split_once('(').and_then(|x| x.1.split_once(')'));
        for w in inner.map_or("", |x| x.0).split(',').map(str::trim) {
            match w {
                "push" => self.packs.push(self.pack),
                "pop" => self.pack = self.packs.pop().flatten(),
                "" | "0" => self.pack = None,
                // A label for the stack entry, or a number.
                w => self.pack = w.parse().ok().or(self.pack),
            }
        }
    }

    fn pragma(&mut self, p: &[u8]) {
        let p = String::from_utf8_lossy(p);
        let t = p.trim_start();
        if t.strip_prefix("pack")
            .is_some_and(|r| r.trim_start().starts_with('('))
        {
            return self.pack(t);
        }
        let words: Vec<&str> = p.split_whitespace().take(3).collect();
        let p = words.join(" ");
        if let ["redefine_extname", name, ..] = words[..] {
            self.renamed.push(name.into());
        }
        if self.strange.is_some() || HARMLESS.iter().any(|h| p.starts_with(h)) {
            return;
        }
        // Only quote it if it's from the header we were asked for.
        self.strange = Some(match self.main == Some(self.file) {
            true => format!(
                "it comes after `#pragma {}`",
                words.iter().take(2).copied().collect::<Vec<_>>().join(" ")
            ),
            false => "it comes after a `#pragma` of another file".into(),
        });
    }
}

/// Replaces `\u1ec7` and `\U00001ec7` in names by the actual letters. gcc writes them
/// as escapes whatever the header has, clang doesn't. String literals are left alone.
pub fn letters(text: Vec<u8>) -> Vec<u8> {
    if !text.windows(2).any(|w| matches!(w, b"\\u" | b"\\U")) {
        return text;
    }
    let mut out = Vec::with_capacity(text.len());
    let (mut at, mut quote) = (0, None);
    while let Some(&c) = text.get(at) {
        if c == b'\\' {
            let letter = if quote.is_none() {
                letter(&text[at + 1..])
            } else {
                None
            };
            if let Some((c, n)) = letter {
                out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                at += 1 + n;
                continue;
            }
            // Take the next character along: `\"` doesn't end a string.
            if quote.is_some() && text.get(at + 1).is_some_and(|c| *c != b'\n') {
                out.extend_from_slice(&text[at..at + 2]);
                at += 2;
                continue;
            }
        }
        quote = match (quote, c) {
            (_, b'\n') => None,
            (None, b'"' | b'\'') => Some(c),
            (Some(q), _) if q == c => None,
            (q, _) => q,
        };
        out.push(c);
        at += 1;
    }
    out
}

/// For `u1ec7` or `U00001ec7`, the letter and the number of bytes used.
fn letter(s: &[u8]) -> Option<(char, usize)> {
    let n = match s.first()? {
        b'u' => 5,
        b'U' => 9,
        _ => return None,
    };
    let digits = s.get(1..n)?;
    if !digits.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let v = u32::from_str_radix(std::str::from_utf8(digits).ok()?, 16).ok()?;
    let c = char::from_u32(v).filter(|c| !c.is_ascii())?;
    Some((c, n))
}

/// All files the preprocessor opened. This looks at every single line, so a string
/// that starts earlier can't hide one.
pub fn entered(text: &[u8]) -> Vec<PathBuf> {
    const OWN: &[&str] = &["<built-in>", "<command line>", "<command-line>", "<stdin>"];
    let mut out = BTreeSet::new();
    for line in text.split(|c| *c == b'\n') {
        let Some(m) = line.strip_prefix(b"# ") else {
            continue;
        };
        let digits = m.iter().take_while(|c| c.is_ascii_digit()).count();
        let Some(name) = m[digits..].strip_prefix(b" ") else {
            continue;
        };
        if digits == 0 || !name.starts_with(b"\"") {
            continue;
        }
        let (name, flags) = unquote(name);
        if !flags.split(|c| *c == b' ').any(|f| f == b"1") {
            continue;
        }
        // If it isn't UTF-8, it won't be found later and is then refused.
        let name = String::from_utf8_lossy(&name).into_owned();
        if !OWN.contains(&&name[..]) || Path::new(&name).exists() {
            out.insert(name);
        }
    }
    out.into_iter().map(PathBuf::from).collect()
}

/// Decodes the string literal at the start of `s`. Also returns what follows it.
pub fn unquote(s: &[u8]) -> (Vec<u8>, &[u8]) {
    let (mut out, mut i) = (Vec::new(), 1);
    while let Some(&c) = s.get(i) {
        i += 1;
        match c {
            b'"' => break,
            b'\\' => {
                let c = s.get(i).copied().unwrap_or(b'\\');
                i += 1;
                if !(b'0'..=b'7').contains(&c) {
                    out.push(c);
                    continue;
                }
                let mut v = u32::from(c - b'0');
                for _ in 0..2 {
                    match s.get(i) {
                        Some(c @ b'0'..=b'7') => v = v * 8 + u32::from(c - b'0'),
                        _ => break,
                    }
                    i += 1;
                }
                out.push(v as u8);
            }
            _ => out.push(c),
        }
    }
    (out, s.get(i..).unwrap_or_default())
}

impl<'a> Tok<'a> {
    pub fn is(&self, s: &str) -> bool {
        self.text == s.as_bytes() && matches!(self.kind, Kind::Ident | Kind::Punct)
    }

    /// The token for display: on one line, printable characters only.
    pub fn shown(&self) -> Cow<'a, str> {
        String::from_utf8_lossy(self.text)
    }
}
