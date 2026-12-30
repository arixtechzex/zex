//! `zex fmt` (spec §39.3): the one layout for Zex source.

use std::borrow::Cow;

mod check;
mod layout;
mod print;
#[cfg(test)]
mod tests;

use zex_syntax::ast::Module;
use zex_syntax::build::BuildCfg;
use zex_syntax::extras::Extras;
use zex_syntax::parser::parse_module_extras;
use zex_syntax::token::Token;
use zex_syntax::{lexer, migrate, Diags, FileId, SourceMap, Span};

use check::Meaning;
use print::File;

/// Why a text wasn't formatted.
pub enum Refused {
    /// It has syntax errors.
    Syntax(SourceMap, Diags),
    /// The output failed one of the formatter's own checks; the text says which. This
    /// is a bug in `zex fmt`.
    Internal(String),
}

/// Size limit in bytes for both the input and the output. Positions in a text are
/// 32 bits, and the trees we compare need about a hundred times as much memory as
/// the text. A small text can produce a huge result, because each of its lines may
/// be nested thousands of blocks deep.
pub const MAX_BYTES: usize = 4 << 20;

/// Formats `text`; `name` is the file name for errors. The result has already
/// passed our own checks: it's the same program with the same comments, and
/// formatting it again changes nothing. The parser accepts very deep nesting, so to
/// handle any input this needs a stack as big as that of the `zex` command.
pub fn format(name: &str, text: &str) -> Result<String, Refused> {
    let wrong = |diags| {
        let mut sm = SourceMap::new();
        sm.add(name.into(), text.into());
        Refused::Syntax(sm, diags)
    };
    let too_long = |what| {
        let mut d = Diags::default();
        d.error("E0210", Span::new(FileId(0), 0, 0), what);
        wrong(d)
    };
    if text.len() > MAX_BYTES {
        return Err(too_long("this file is too long to be formatted"));
    }
    let given = Parsed::new(text);
    if given.diags.has_errors() {
        return Err(wrong(given.diags));
    }
    let mut meaning = Meaning::of(&given.file(text));
    // The lexer ignores these, and they don't make it into the output.
    let plain = one_line_end(text.trim_start_matches('\u{feff}')).into_owned();
    let mut parsed = given;
    if plain != text {
        parsed = same(&plain, &meaning)?;
    }
    let mut now = plain;
    if let Some(short) = short_types(&now) {
        // Only the words of those types differ; both have the same tree.
        parsed = Parsed::new(&short);
        let words = Meaning::of(&parsed.file(&short));
        meaning.take_words(&words);
        parsed = same(&short, &meaning)?;
        now = short;
    }
    // A second pass normally changes nothing. An oddly placed comment can take one
    // more. Whatever we return is always stable.
    let mut line = 0;
    for _ in 0..TRIES {
        let new = parsed.laid_out(&now).map_err(Refused::Internal)?;
        if new == now {
            return Ok(new);
        }
        if new.len() > MAX_BYTES {
            return Err(too_long(
                "too much of this file is too deep in blocks to be formatted",
            ));
        }
        parsed = same(&new, &meaning)?;
        line = 1 + now
            .lines()
            .zip(new.lines())
            .take_while(|(a, b)| a == b)
            .count();
        now = new;
    }
    Err(Refused::Internal(format!(
        "line {line} of the result changes each time it is formatted"
    )))
}

const TRIES: usize = 4;

/// The text with `List<T>` and `Map<K, V>` rewritten as `[T]` and `{K: V}` (spec
/// §4.1), or `None` if it has none. This changes nothing else: each piece it
/// removes is part of such a type. If the tool behind it can't do it (an
/// interpolation that spans lines), the long forms stay, which are just as valid.
fn short_types(text: &str) -> Option<String> {
    if !text.contains("List") && !text.contains("Map") {
        return None;
    }
    let (short, edits) = migrate::canonical(text).ok()?;
    let frame = |e: &migrate::Edit| {
        let old = text.get(e.lo as usize..e.hi as usize).unwrap_or("");
        let name = old.strip_suffix('<').map(str::trim_end);
        match e.text.as_str() {
            "[" => name == Some("List"),
            "{" => name == Some("Map"),
            "]" | "}" => old == ">",
            ":" => old == ",",
            _ => false,
        }
    };
    (!edits.is_empty() && edits.iter().all(frame)).then_some(short)
}

/// Normalizes line endings the way the lexer sees them, even inside strings.
fn one_line_end(text: &str) -> Cow<'_, str> {
    if !text.contains("\r\n") {
        return text.into();
    }
    let mut out = String::with_capacity(text.len());
    for line in text.split_inclusive('\n') {
        match line.strip_suffix('\n') {
            Some(l) => out.extend([l.trim_end_matches('\r'), "\n"]),
            None => out.push_str(line),
        }
    }
    out.into()
}

/// Parses a text that has to mean the same as another one.
fn same(text: &str, as_before: &Meaning) -> Result<Parsed, Refused> {
    let p = Parsed::new(text);
    if let Some(d) = p.diags.list().iter().find(|d| d.is_error()) {
        let mut sm = SourceMap::new();
        sm.add("the result".into(), text.into());
        return Err(Refused::Internal(format!(
            "it has an error: {}",
            d.render(&sm)
        )));
    }
    match as_before.differs(&Meaning::of(&p.file(text))) {
        Some(what) => Err(Refused::Internal(what.into())),
        None => Ok(p),
    }
}

struct Parsed {
    toks: Vec<Token>,
    module: Module,
    extras: Extras,
    diags: Diags,
}

impl Parsed {
    fn new(text: &str) -> Parsed {
        let mut extras = Extras {
            keep_all: true,
            ..Extras::default()
        };
        let (mut diags, mut next) = (Diags::default(), 0);
        // This only makes it accept more.
        let cfg = BuildCfg {
            lib: true,
            ..BuildCfg::default()
        };
        let file = FileId(0);
        let module = parse_module_extras(text, file, &mut next, &mut diags, cfg, Some(&mut extras));
        Parsed {
            toks: lexer::lex(text, file, &mut Diags::default()),
            module,
            extras,
            diags,
        }
    }

    /// A single pass, without the checks.
    fn laid_out(&self, src: &str) -> Result<String, String> {
        let (ops, groups) = print::print(&self.file(src))?;
        Ok(layout::lay_out(src, ops, &groups))
    }

    fn file<'a>(&'a self, src: &'a str) -> File<'a> {
        File {
            src,
            toks: &self.toks,
            module: &self.module,
            extras: &self.extras,
        }
    }
}
