//! Converts source from the legacy syntax to the current one (`zex fmt --migrate`).
//!
//! Legacy code uses `fn`, `let`, `=>` in `match` and `-> T` after a signature. The
//! current syntax has `fc`, `fix`, `->` and `: T` / `! E` instead, and in type
//! positions writes `List<T>` and `Map<K, V>` as `[T]` and `{K: V}`.
//!
//! This is purely text in, text out, no file I/O. Edits only ever replace tokens
//! and the whitespace between a `)` and the `->` that follows, so line counts never
//! change, and comments and string text are left alone. Code inside an
//! interpolation does get converted.

use crate::build::BuildCfg;
use crate::diag::Diags;
use crate::lexer::lex_dialect;
use crate::limits;
use crate::parser::{parse_source, Dialect, LongForm, ShortKind};
use crate::span::{FileId, SourceFile};
use crate::token::{Kw, StrPiece, Tok, Token};

/// Replaces bytes `lo..hi` of the input with `text`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub lo: u32,
    pub hi: u32,
    pub text: String,
}

/// The kind of file: a program, a file from `tests/attack` holding several (each introduced
/// by a `//# name` line), or Markdown with programs in ```` ```zex ```` blocks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    Zex,
    Zexs,
    Markdown,
}

/// The result of migrating one file.
#[derive(Clone, Debug, Default)]
pub struct Migrated {
    pub text: String,
    /// In input order, never overlapping.
    pub edits: Vec<Edit>,
    /// Positions where an identifier `fc` or `fix` was renamed, with the old name.
    pub renames: Vec<(u32, &'static str)>,
    /// Messages for the user, each with a byte offset into the input.
    pub notes: Vec<(u32, String)>,
}

/// Migrates a single legacy program. If it doesn't parse as legacy code (the ones
/// in `tests/fail` may not), only the token edits are applied and nothing is
/// renamed. If on top of that it uses `fc` or `fix` as a name, it's a mix of both
/// syntaxes and is left untouched. [`migrate_file`] adds a note in those cases.
pub fn migrate(src: &str) -> Result<(String, Vec<Edit>), String> {
    let u = unit(src, Mode::Migrate).map_err(|r| r.say(src))?;
    Ok((u.text, u.edits))
}

/// Rewrites `List<T>` and `Map<K, V>` in type positions as `[T]` and `{K:
/// V}`, for a program in the current syntax. Fails if the program doesn't
/// parse. Idempotent.
pub fn canonical(src: &str) -> Result<(String, Vec<Edit>), String> {
    let u = unit(src, Mode::Canonical).map_err(|r| r.say(src))?;
    if u.broken {
        let (at, msg) = u.error.unwrap_or((0, "it does not parse".into()));
        return Err(Refusal::new(at, msg).say(src));
    }
    Ok((u.text, u.edits))
}

/// Applies [`migrate`] to every ```` ```zex ```` block of a Markdown file. Blocks that
/// don't parse on their own get only the token edits, plus a note with the line number.
pub fn migrate_markdown(src: &str) -> Result<(String, Vec<Edit>, Vec<String>), String> {
    markdown_api(src, Mode::Migrate)
}

/// Applies [`canonical`] to every ```` ```zex ```` block of a Markdown file. Blocks
/// that don't parse on their own are left alone, with a note giving the line number.
pub fn canonical_markdown(src: &str) -> Result<(String, Vec<Edit>, Vec<String>), String> {
    markdown_api(src, Mode::Canonical)
}

/// Runs `zex fmt --migrate` on one file. Errors have the form `line:col: message`. A
/// program counts as legacy if it has a `fn`, `let` or `=>` token, or only parses as
/// legacy code; it then goes through [`migrate`]. Anything else is current syntax and
/// only gets the short forms of [`canonical`], which makes a second run a no-op. A
/// program that's left alone, entirely or in part, gets a note with its first error.
pub fn migrate_file(src: &str, kind: FileKind) -> Result<Migrated, String> {
    if src.len() as u64 > limits::FILE_BYTES {
        return Err("1:1: the file is larger than 4 MB".into());
    }
    let mut notes = Vec::new();
    let units = match kind {
        FileKind::Zex => vec![(0, src.len(), None)],
        FileKind::Zexs => zexs_parts(src),
        FileKind::Markdown => {
            let (blocks, skipped) = fenced_blocks(src).map_err(|r| r.say(src))?;
            for at in skipped {
                notes.push((at, SKIPPED.to_string()));
            }
            blocks
        }
    };
    let mut out = Migrated {
        notes,
        ..Migrated::default()
    };
    let sf = SourceFile::new(String::new(), src.to_string());
    for (lo, hi, fence) in units {
        let part = &src[lo..hi];
        // No legacy tokens, yet it parses only as legacy code: it must be using `fc` or
        // `fix` as a name, and nothing else from the legacy syntax.
        let old =
            is_old(part) || (!parses(part, Dialect::Current) && parses(part, Dialect::Legacy));
        let mode = match old {
            true => Mode::Migrate,
            false => Mode::Canonical,
        };
        let u = unit(part, mode).map_err(|r| r.shift(lo).say(src))?;
        let what = match (fence, kind) {
            (Some(_), _) => "this block",
            (None, FileKind::Zexs) => "this program",
            (None, _) => "the file",
        };
        if let Some(n) = left_note(&u, mode, what, &sf, lo) {
            out.notes.push((fence.unwrap_or(lo as u32), n));
        }
        let at = |p: u32| p + lo as u32;
        out.edits.extend(u.edits.into_iter().map(|e| Edit {
            lo: at(e.lo),
            hi: at(e.hi),
            text: e.text,
        }));
        out.renames
            .extend(u.renames.into_iter().map(|(p, n)| (at(p), n)));
    }
    out.notes.sort_by_key(|n| n.0);
    out.text = apply(src, &out.edits).map_err(|r| r.say(src))?;
    Ok(out)
}

/// Whether a program is legacy code, i.e. has a `fn`, `let` or `=>` token.
pub fn is_old(src: &str) -> bool {
    let mut diags = Diags::default();
    let toks = lex_dialect(src, FileId(0), &mut diags, Dialect::Legacy);
    let mut old = false;
    walk(&toks, &mut |t| {
        old |= matches!(t.tok, Tok::Kw(Kw::Fn | Kw::Let) | Tok::FatArrow);
    });
    old
}

// ---- one program

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// Legacy syntax in, current syntax out
    Migrate,
    /// Current syntax in, short type forms out
    Canonical,
}

/// Why a program was rejected, and the byte offset.
struct Refusal {
    at: u32,
    msg: String,
}

impl Refusal {
    fn new(at: u32, msg: impl Into<String>) -> Refusal {
        Refusal {
            at,
            msg: msg.into(),
        }
    }
    fn shift(self, by: usize) -> Refusal {
        Refusal {
            at: self.at + by as u32,
            msg: self.msg,
        }
    }
    /// `line:col: message`, with positions counted like the compiler does.
    fn say(self, src: &str) -> String {
        let f = SourceFile::new(String::new(), src.to_string());
        let (l, c) = f.line_col(self.at);
        format!("{l}:{c}: {}", self.msg)
    }
}

/// The outcome for one program.
struct Unit {
    text: String,
    edits: Vec<Edit>,
    renames: Vec<(u32, &'static str)>,
    /// It didn't parse, so only the token edits were made (none in `Canonical` mode).
    broken: bool,
    /// It didn't parse, and has legacy tokens as well as a name `fc` or `fix`. Either
    /// it mixes the two syntaxes or there's a typo; leave it alone.
    mixed: bool,
    /// First parse error: its position and `[CODE] label`.
    error: Option<(u32, String)>,
    /// It didn't parse as legacy code but did after the token edits, so it got the
    /// short type forms as well.
    shortened: bool,
}

/// The note for a program that was left alone, entirely or in part. `what` is how
/// to refer to it; it starts at offset `lo` of `sf`.
fn left_note(u: &Unit, mode: Mode, what: &str, sf: &SourceFile, lo: usize) -> Option<String> {
    if !u.broken {
        return None;
    }
    let err = match &u.error {
        Some((at, msg)) => {
            let (l, c) = sf.line_col(at + lo as u32);
            format!("{l}:{c}: {msg}")
        }
        None => "an error".into(),
    };
    Some(match (u.mixed, mode) {
        (true, _) => format!("mixed or broken spelling, left as is; first error {err}"),
        (false, Mode::Migrate) if u.shortened => {
            format!("{what} does not parse ({err}): token edits, then short forms")
        }
        (false, Mode::Migrate) => format!("{what} does not parse ({err}): token edits only"),
        (false, Mode::Canonical) => format!("{what} does not parse ({err}): left as is"),
    })
}

/// First error of a parse: its position and `[CODE] label`.
fn first_error(diags: &Diags) -> Option<(u32, String)> {
    let d = diags.list().iter().find(|d| d.is_error())?;
    Some((d.span.lo, format!("[{}] {}", d.code, d.label)))
}

/// Whether `src` lexes and parses cleanly in the given dialect.
fn parses(src: &str, dialect: Dialect) -> bool {
    let mut diags = Diags::default();
    lex_dialect(src, FileId(0), &mut diags, dialect);
    !diags.has_errors() && parse(src, dialect).is_ok()
}

/// Parses `src` in the given dialect and returns its long type forms, or else the first error.
fn parse(src: &str, dialect: Dialect) -> Result<Vec<LongForm>, (u32, String)> {
    let mut diags = Diags::default();
    let cfg = BuildCfg {
        lib: true,
        ..BuildCfg::default()
    };
    let (_, long) = parse_source(src, FileId(0), &mut 0, &mut diags, cfg, dialect);
    match first_error(&diags) {
        Some(e) => Err(e),
        None if diags.has_errors() || diags.more > 0 => Err((0, "it does not parse".into())),
        None => Ok(long),
    }
}

fn unit(src: &str, mode: Mode) -> Result<Unit, Refusal> {
    if src.len() as u64 > limits::FILE_BYTES {
        return Err(Refusal::new(0, "the program is larger than 4 MB"));
    }
    let dialect = match mode {
        Mode::Migrate => Dialect::Legacy,
        Mode::Canonical => Dialect::Current,
    };
    let mut diags = Diags::default();
    let toks = lex_dialect(src, FileId(0), &mut diags, dialect);
    let lexed = !diags.has_errors();
    let parsed = match lexed {
        true => parse(src, dialect),
        false => Err(first_error(&diags).unwrap_or((0, "it does not lex".into()))),
    };
    let mut u = Unit {
        text: String::new(),
        edits: Vec::new(),
        renames: Vec::new(),
        broken: parsed.is_err(),
        mixed: false,
        error: parsed.as_ref().err().cloned(),
        shortened: false,
    };
    // Names `fc` and `fix` are only renamed if the program parses as legacy code.
    u.mixed = mode == Mode::Migrate && u.broken && has_names(&toks);
    if mode == Mode::Migrate && !u.mixed {
        let mut t = TokenEdits {
            src,
            edits: &mut u.edits,
            renames: &mut u.renames,
            names: [false; 2],
            broken: u.broken,
            mixed: false,
            shaky: None,
        };
        t.list(&toks)?;
        if t.mixed {
            u.edits.clear();
            u.mixed = true;
        } else {
            t.no_clash(&toks)?;
        }
        // A C name is a linker symbol. Renaming it would call a different function.
        if let Some(c) = c_names(&toks).first() {
            let name = match &c.tok {
                Tok::Ident(n) => n.as_str(),
                _ => "",
            };
            let msg = format!(
                "`{name}` is a keyword now and would be renamed `{name}_`, but it is a C name \
                 here (`extern`, `@export` or `@link`), and the program would link another \
                 symbol; rename it by hand"
            );
            return Err(Refusal::new(c.span.lo, msg));
        }
    }
    if let Ok(long) = &parsed {
        // Positions of long forms are wrong inside an interpolation that spans lines.
        let mut shaky = Vec::new();
        shaky_names(src, &toks, None, &mut shaky);
        shaky.sort_unstable();
        for l in long {
            let i = shaky.partition_point(|s| s.0 < l.open.lo);
            if let Some(&(lo, at)) = shaky.get(i) {
                if lo == l.open.lo {
                    return Err(Refusal::new(at, SHAKY));
                }
            }
        }
        let all = flat(&toks);
        for l in long.iter().filter(|l| shortens(&all, l)) {
            frame_edits(src, l, &mut u.edits)?;
        }
    }
    // At the same position, insertions go before replacements.
    u.edits.sort_by_key(|e| (e.lo, e.hi));
    u.text = apply(src, &u.edits)?;
    if !u.broken {
        // Input that parsed must still parse, now in the current syntax, with no long form
        // left that could have been shortened.
        let long = parse(&u.text, Dialect::Current).map_err(|(at, e)| {
            let e = Refusal::new(at, e).say(&u.text);
            let msg = format!("the result does not parse ({e}); this is a bug of the tool");
            Refusal::new(0, msg)
        })?;
        let toks = lex_dialect(&u.text, FileId(0), &mut Diags::default(), Dialect::Current);
        let all = flat(&toks);
        if long.iter().any(|l| shortens(&all, l)) {
            let msg = "a long form is left after the rewrite; this is a bug of the tool";
            return Err(Refusal::new(0, msg));
        }
    }
    if mode == Mode::Migrate && u.broken && !u.mixed && parses(&u.text, Dialect::Current) {
        // Broken only as legacy code: `(fn(int) -> int)`, for instance, is a tuple of one
        // there. Shorten the types too, or else a second run would.
        shorten(src, &mut u)?;
    }
    Ok(u)
}

/// Applies the short forms of [`canonical`] to a program that parses once its token
/// edits are made. `canonical` works on the edited text, so its edits are mapped
/// back to input positions. None of them may touch text written by a token edit.
fn shorten(src: &str, u: &mut Unit) -> Result<(), Refusal> {
    // Where each token edit's text ended up in the output: `(start, end, growth)`.
    let mut placed = Vec::with_capacity(u.edits.len());
    let mut grow = 0i64;
    for e in &u.edits {
        let start = e.lo as i64 + grow;
        grow += e.text.len() as i64 - (e.hi - e.lo) as i64;
        placed.push((start, start + e.text.len() as i64, grow));
    }
    // Maps an output offset, outside of any edited text, back to the input.
    let back = |p: u32| -> u32 {
        let p = p as i64;
        let i = placed.partition_point(|&(_, end, _)| end <= p);
        let grow = match i {
            0 => 0,
            _ => placed[i - 1].2,
        };
        (p - grow).max(0) as u32
    };
    let c = unit(&u.text, Mode::Canonical).map_err(|r| Refusal::new(back(r.at), r.msg))?;
    if c.edits.is_empty() {
        return Ok(());
    }
    let bug = |at| {
        Refusal::new(
            at,
            "the short forms and the token edits do not agree; this is a bug of the tool",
        )
    };
    let mut edits = Vec::with_capacity(u.edits.len() + c.edits.len());
    for e in c.edits {
        let (lo, hi) = (e.lo as i64, e.hi as i64);
        let i = placed.partition_point(|&(_, end, _)| end <= lo);
        if let Some(&(start, end, _)) = placed.get(i) {
            if start < hi || (start < lo && lo < end) {
                return Err(bug(back(e.lo)));
            }
        }
        edits.push(Edit {
            lo: back(e.lo),
            hi: back(e.hi),
            text: e.text,
        });
    }
    edits.append(&mut u.edits);
    edits.sort_by_key(|e| (e.lo, e.hi));
    let text = apply(src, &edits)?;
    if text != c.text {
        return Err(bug(0));
    }
    u.edits = edits;
    u.text = text;
    u.shortened = true;
    Ok(())
}

/// A program's tokens in source order, including those in interpolations but
/// without newlines and EOFs.
fn flat(toks: &[Token]) -> Vec<&Token> {
    let mut out = Vec::new();
    walk(toks, &mut |t| {
        if !matches!(t.tok, Tok::Newline | Tok::Eof) {
            out.push(t);
        }
    });
    out.sort_by_key(|t| t.span.lo);
    out
}

/// Whether a long form can be shortened. Not if it's an error type right after `!`,
/// where a `{` would start the function body. And not if it's a `Map` whose key is
/// a function type, even behind `*`, `shared` or `weak`: `fc(int): str` would take
/// the `:` for its return type.
fn shortens(all: &[&Token], l: &LongForm) -> bool {
    let i = all.partition_point(|t| t.span.lo < l.open.lo);
    if i > 0 && all[i - 1].tok == Tok::Bang {
        return false;
    }
    if l.kind != ShortKind::Map {
        return true;
    }
    // The key, past any leading `*`, `shared`, `weak` or `?`.
    let mut k = all.partition_point(|t| t.span.lo < l.open.hi);
    while all.get(k).is_some_and(|t| {
        matches!(
            t.tok,
            Tok::Star | Tok::Kw(Kw::Shared | Kw::Weak) | Tok::Question
        )
    }) {
        k += 1;
    }
    match all.get(k).map(|t| &t.tok) {
        // A legacy `fn(A)!` turns into `(fc(A))!`, which is fine as a key.
        Some(Tok::Kw(Kw::Fn | Kw::Extern)) => fn_type_result(all, k),
        Some(Tok::Kw(Kw::Fc)) => false,
        _ => true,
    }
}

/// Whether the legacy function type at `all[k]` (`fn(` or `extern fn(`) has no `->` and is followed
/// by `!`. That makes it the return type of another function type, to be written `(fc(A))!`.
fn fn_type_result(all: &[&Token], mut k: usize) -> bool {
    if all[k].tok == Tok::Kw(Kw::Extern) {
        k += 1;
    }
    if all.get(k).map(|t| &t.tok) != Some(&Tok::Kw(Kw::Fn))
        || all.get(k + 1).map(|t| &t.tok) != Some(&Tok::LParen)
    {
        return false;
    }
    let mut depth = 0usize;
    for (j, t) in all.iter().enumerate().skip(k + 1) {
        match t.tok {
            Tok::LParen => depth += 1,
            Tok::RParen => {
                depth -= 1;
                if depth == 0 {
                    return all.get(j + 1).is_some_and(|t| t.tok == Tok::Bang);
                }
            }
            _ => {}
        }
    }
    false
}

/// Shown when an interpolation spanning several lines of a `"""` string has code
/// that needs changing. The lexer strips the margin from those lines before reading
/// the code, so token positions in it come out too small, by the width of the margin
/// (a known bug). An edit could hit other text that happens to be spelled the same.
const SHAKY: &str = "this interpolation spans lines of a `\"\"\"` text and has code to change, \
     but the positions the lexer gives there are not exact; change it by hand";

/// Whether an interpolation spans several lines, which is only possible inside `"""`.
fn spans_lines(src: &str, span: crate::span::Span) -> bool {
    src.get(span.lo as usize..span.hi as usize)
        .is_some_and(|t| t.contains('\n'))
}

/// Finds the names `List` and `Map` inside interpolations that span lines, along with
/// where the interpolation starts. `inside` is the start of the one we're currently in.
fn shaky_names(src: &str, toks: &[Token], inside: Option<u32>, out: &mut Vec<(u32, u32)>) {
    for t in toks {
        match &t.tok {
            Tok::Ident(n) if n == "List" || n == "Map" => {
                if let Some(at) = inside {
                    out.push((t.span.lo, at));
                }
            }
            Tok::Str(pieces) => {
                for p in pieces {
                    if let StrPiece::Interp { tokens, span, .. } = p {
                        let here = inside.or(spans_lines(src, *span).then_some(span.lo));
                        // Recursion is bounded by `limits::TEXT_IN_TEXT`; the lexer goes no deeper.
                        shaky_names(src, tokens, here, out);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Uses of `fc` and `fix` as C names: declared in an `extern` block, with `extern
/// fn`, or after `@export` or `@link`. Takes a single pass over the tokens.
fn c_names(toks: &[Token]) -> Vec<&Token> {
    let v: Vec<&Token> = toks.iter().filter(|t| t.tok != Tok::Newline).collect();
    let tok = |k: usize| v.get(k).map(|t| &t.tok);
    let is_name = |k: usize| matches!(tok(k), Some(Tok::Ident(n)) if n == "fc" || n == "fix");
    let mut out = Vec::new();
    // Number of open `{`, and what it was where the `extern` block began.
    let mut depth = 0usize;
    let mut block: Option<usize> = None;
    // We've seen `@export`, `@link` or `extern` and are waiting for the declaration.
    let mut pending = false;
    let mut k = 0;
    while k < v.len() {
        match &v[k].tok {
            Tok::Kw(Kw::Extern) => {
                let mut j = k + 1;
                if matches!(tok(j), Some(Tok::Str(_))) {
                    j += 1;
                }
                if matches!(tok(j), Some(Tok::LBrace)) {
                    depth += 1;
                    block = Some(depth);
                    pending = false;
                    k = j;
                } else {
                    pending = true;
                }
            }
            Tok::LBrace => depth += 1,
            Tok::RBrace => {
                if block == Some(depth) {
                    block = None;
                }
                depth = depth.saturating_sub(1);
            }
            Tok::At => {
                if matches!(tok(k + 1), Some(Tok::Ident(n)) if n == "export" || n == "link") {
                    pending = true;
                }
                k += 2;
                if matches!(tok(k), Some(Tok::LParen)) {
                    let mut d = 0usize;
                    while let Some(t) = tok(k) {
                        match t {
                            Tok::LParen => d += 1,
                            Tok::RParen => d = d.saturating_sub(1),
                            _ => {}
                        }
                        if d == 0 {
                            break;
                        }
                        k += 1;
                    }
                    k += 1;
                }
                continue;
            }
            Tok::Kw(Kw::Fn | Kw::Type | Kw::Static | Kw::Var) => {
                if (pending || block == Some(depth)) && is_name(k + 1) {
                    out.push(v[k + 1]);
                }
                if v[k].tok != Tok::Kw(Kw::Static) {
                    pending = false;
                }
            }
            Tok::Kw(Kw::Pub | Kw::Unsafe | Kw::Const) | Tok::Str(_) => {}
            _ => pending = false,
        }
        k += 1;
    }
    out
}

/// Whether the legacy code uses `fc` or `fix` as an identifier, interpolations included.
fn has_names(toks: &[Token]) -> bool {
    let mut found = false;
    walk(toks, &mut |t| {
        found |= matches!(&t.tok, Tok::Ident(n) if n == "fc" || n == "fix");
    });
    found
}

/// Calls `f` on every token in source order, interpolations included.
fn walk<'t>(toks: &'t [Token], f: &mut impl FnMut(&'t Token)) {
    for t in toks {
        f(t);
        if let Tok::Str(pieces) = &t.tok {
            for p in pieces {
                if let StrPiece::Interp { tokens, .. } = p {
                    // Recursion is bounded by `limits::TEXT_IN_TEXT`; the lexer goes no deeper.
                    walk(tokens, f);
                }
            }
        }
    }
}

/// Whether the `(` at `open` starts the parameters of `fn`, `fn NAME` or `fn
/// NAME<...>`, or of a function type `fn(`. Scans backwards.
fn params_of_fn(toks: &[Token], open: usize) -> bool {
    let back = |mut i: usize| loop {
        if i == 0 {
            return None;
        }
        i -= 1;
        if toks[i].tok != Tok::Newline {
            return Some(i);
        }
    };
    let Some(mut i) = back(open) else {
        return false;
    };
    if matches!(toks[i].tok, Tok::Gt | Tok::Shr) {
        // Skip back over generic parameters to their `<`, within a fixed number of tokens.
        let mut depth = 0i32;
        for _ in 0..256 {
            depth += match toks[i].tok {
                Tok::Gt => 1,
                Tok::Shr => 2,
                Tok::Lt => -1,
                _ => 0,
            };
            if depth == 0 {
                break;
            }
            match back(i) {
                Some(j) => i = j,
                None => return false,
            }
        }
        if depth != 0 {
            return false;
        }
        let Some(j) = back(i) else {
            return false;
        };
        i = j;
    }
    match toks[i].tok {
        Tok::Kw(Kw::Fn) => true,
        Tok::Ident(_) | Tok::Kw(Kw::In) => back(i).is_some_and(|j| toks[j].tok == Tok::Kw(Kw::Fn)),
        _ => false,
    }
}

struct TokenEdits<'a> {
    src: &'a str,
    edits: &'a mut Vec<Edit>,
    renames: &'a mut Vec<(u32, &'static str)>,
    /// Whether `fc` and `fix`, respectively, were renamed.
    names: [bool; 2],
    /// The program doesn't parse as legacy code.
    broken: bool,
    /// Some `->` doesn't belong to a signature, so the program mixes both syntaxes.
    /// Only checked if it doesn't parse.
    mixed: bool,
    /// We're in an interpolation that spans lines and starts here. Edits aren't allowed.
    shaky: Option<u32>,
}

impl TokenEdits<'_> {
    fn text(&self, lo: u32, hi: u32) -> &str {
        self.src.get(lo as usize..hi as usize).unwrap_or("")
    }

    /// Replaces token `t`, whose text must be `old`.
    fn replace(&mut self, t: &Token, old: &str, new: &str) -> Result<bool, Refusal> {
        self.steady()?;
        // A wrong position would change some other text. Refuse, whatever the file.
        if self.text(t.span.lo, t.span.hi) != old {
            let msg = format!("cannot find `{old}` where the lexer read it");
            return Err(Refusal::new(t.span.lo, msg));
        }
        self.push(t.span.lo, t.span.hi, new);
        Ok(true)
    }

    /// A legacy function type without `->` but followed by `!` (`fn(A)!`, `fn(A) ! E`)
    /// is the return type of another function type. In the current syntax `fc(A)!`
    /// would be a fallible function, so we write `(fc(A))!`: a `(` goes before the `fn`
    /// or `extern` and a `)` after the one at `close` that ends its parameters.
    fn group_fn_result(
        &mut self,
        toks: &[Token],
        opens: &[Option<usize>],
        close: usize,
    ) -> Result<(), Refusal> {
        let real = |j: usize| toks[j].tok != Tok::Newline;
        let Some(open) = opens[close] else {
            return Ok(());
        };
        let Some(f) = (0..open).rev().find(|&j| real(j)) else {
            return Ok(());
        };
        let next = (close + 1..toks.len()).find(|&j| real(j));
        if toks[f].tok != Tok::Kw(Kw::Fn) || next.is_none_or(|n| toks[n].tok != Tok::Bang) {
            return Ok(());
        }
        let start = match (0..f).rev().find(|&j| real(j)) {
            Some(e) if toks[e].tok == Tok::Kw(Kw::Extern) => (e, "extern"),
            _ => (f, "fn"),
        };
        self.steady()?;
        let c = toks[close].span;
        for (s, want) in [(toks[start.0].span, start.1), (c, ")")] {
            if self.text(s.lo, s.hi) != want {
                let msg = format!("cannot find `{want}` where the lexer read it");
                return Err(Refusal::new(s.lo, msg));
            }
        }
        let lo = toks[start.0].span.lo;
        self.push(lo, lo, "(");
        self.push(c.hi, c.hi, ")");
        Ok(())
    }

    /// Rejects an edit inside an interpolation that spans lines (see [`SHAKY`]).
    fn steady(&self) -> Result<(), Refusal> {
        match self.shaky {
            Some(at) => Err(Refusal::new(at, SHAKY)),
            None => Ok(()),
        }
    }

    fn push(&mut self, lo: u32, hi: u32, text: &str) {
        self.edits.push(Edit {
            lo,
            hi,
            text: text.into(),
        });
    }

    /// Spaces and tabs only.
    fn blank(&self, lo: u32, hi: u32) -> bool {
        lo <= hi
            && self
                .src
                .get(lo as usize..hi as usize)
                .is_some_and(|s| s.bytes().all(|b| b == b' ' || b == b'\t'))
    }

    /// Makes the token edits for one token list: a file, or the code of
    /// one interpolation.
    fn list(&mut self, toks: &[Token]) -> Result<(), Refusal> {
        let real = |i: usize| toks[i].tok != Tok::Newline;
        // For each `)`, its matching `(`.
        let mut opens = vec![None; toks.len()];
        let mut stack = Vec::new();
        for (i, t) in toks.iter().enumerate() {
            match t.tok {
                Tok::LParen => stack.push(i),
                Tok::RParen => opens[i] = stack.pop(),
                _ => {}
            }
        }
        for (i, t) in toks.iter().enumerate() {
            if t.tok == Tok::RParen {
                self.group_fn_result(toks, &opens, i)?;
            }
            match &t.tok {
                Tok::Kw(Kw::Fn) => {
                    self.replace(t, "fn", "fc")?;
                }
                Tok::Kw(Kw::Let) => {
                    self.replace(t, "let", "fix")?;
                }
                Tok::FatArrow => {
                    self.replace(t, "=>", "->")?;
                }
                Tok::Ident(name) if name == "fc" || name == "fix" => {
                    let (k, old, new) = match name.as_str() {
                        "fc" => (0, "fc", "fc_"),
                        _ => (1, "fix", "fix_"),
                    };
                    if self.replace(t, old, new)? {
                        self.names[k] = true;
                        self.renames.push((t.span.lo, old));
                    }
                }
                Tok::Arrow => {
                    let before = (0..i).rev().find(|&j| real(j));
                    let after = (i + 1..toks.len()).find(|&j| real(j));
                    let (Some(b), Some(a)) = (before, after) else {
                        continue;
                    };
                    // In legacy code `->` always follows the `)` of a signature. If the program
                    // doesn't parse, any other `->` must be a `match` arm in the current syntax, so
                    // it mixes the two and we leave it alone.
                    let signature = toks[b].tok == Tok::RParen
                        && (!self.broken || opens[b].is_some_and(|o| params_of_fn(toks, o)));
                    if !signature {
                        self.mixed |= self.broken;
                        continue;
                    }
                    self.steady()?;
                    for (s, want) in [(t.span, "->"), (toks[b].span, ")")] {
                        if self.text(s.lo, s.hi) != want {
                            let msg = format!("cannot find `{want}` where the lexer read it");
                            return Err(Refusal::new(s.lo, msg));
                        }
                    }
                    let (paren, arrow, next) = (toks[b].span, t.span, toks[a].span);
                    let near = self.blank(paren.hi, arrow.lo);
                    let tight = self.blank(arrow.hi, next.lo);
                    if toks[a].tok == Tok::Bang {
                        // `) -> !` and `) -> ! E` become `) !` and `) ! E`.
                        match (near, tight) {
                            (true, true) => self.push(paren.hi, next.lo, " "),
                            (false, true) => self.push(arrow.lo, next.lo, ""),
                            _ => self.push(arrow.lo, arrow.hi, ""),
                        }
                    } else {
                        // `) -> T` becomes `): T`.
                        let colon = match arrow.hi == next.lo {
                            true => ": ",
                            false => ":",
                        };
                        match near {
                            true => self.push(paren.hi, arrow.hi, colon),
                            false => self.push(arrow.lo, arrow.hi, colon),
                        }
                    }
                }
                Tok::Str(pieces) => {
                    for p in pieces {
                        if let StrPiece::Interp { tokens, span, .. } = p {
                            let saved = self.shaky;
                            if spans_lines(self.src, *span) {
                                self.shaky = saved.or(Some(span.lo));
                            }
                            self.list(tokens)?;
                            self.shaky = saved;
                        }
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Renaming `fc` must not collide with an existing `fc_`, and likewise for `fix`.
    fn no_clash(&self, toks: &[Token]) -> Result<(), Refusal> {
        let mut clash = None;
        let [fc, fix] = self.names;
        walk(toks, &mut |t| {
            if let Tok::Ident(n) = &t.tok {
                if clash.is_none() && ((fc && n == "fc_") || (fix && n == "fix_")) {
                    clash = Some((t.span.lo, n.clone()));
                }
            }
        });
        match clash {
            None => Ok(()),
            Some((at, n)) => {
                let old = n.trim_end_matches('_');
                let msg = format!(
                    "`{old}` is a keyword now and would be renamed `{n}`, but the name `{n}` \
                     is used here already; rename one of them by hand"
                );
                Err(Refusal::new(at, msg))
            }
        }
    }
}

/// `List<` → `[`, `>` → `]`; `Map<` → `{`, `,` → `:`, `>` → `}`. The contents stay as they are.
fn frame_edits(src: &str, l: &LongForm, out: &mut Vec<Edit>) -> Result<(), Refusal> {
    let text = |s: crate::span::Span| src.get(s.lo as usize..s.hi as usize).unwrap_or("");
    let (name, open, close) = match l.kind {
        ShortKind::List => ("List", "[", "]"),
        ShortKind::Map => ("Map", "{", "}"),
    };
    let o = text(l.open);
    let ok = o.starts_with(name)
        && o.ends_with('<')
        && o[name.len()..o.len() - 1]
            .bytes()
            .all(|b| b == b' ' || b == b'\t')
        && text(l.close) == ">"
        && l.comma.is_some() == (l.kind == ShortKind::Map)
        && l.comma.is_none_or(|c| text(c) == ",");
    if !ok {
        let msg = format!("cannot find the long form `{name}<...>` where the parser read it");
        return Err(Refusal::new(l.open.lo, msg));
    }
    let mut push = |s: crate::span::Span, t: &str| {
        out.push(Edit {
            lo: s.lo,
            hi: s.hi,
            text: t.into(),
        })
    };
    push(l.open, open);
    if let Some(c) = l.comma {
        push(c, ":");
    }
    push(l.close, close);
    Ok(())
}

/// Applies edits sorted by `lo`. Fails if any overlap, or if the number of
/// lines would change.
fn apply(src: &str, edits: &[Edit]) -> Result<String, Refusal> {
    let mut out = String::with_capacity(src.len() + src.len() / 8);
    let mut at = 0usize;
    for e in edits {
        let (lo, hi) = (e.lo as usize, e.hi as usize);
        let Some(_) = src.get(lo..hi).filter(|_| lo >= at) else {
            return Err(Refusal::new(
                e.lo,
                "two edits overlap; this is a bug of the tool",
            ));
        };
        out.push_str(&src[at..lo]);
        out.push_str(&e.text);
        at = hi;
    }
    out.push_str(&src[at..]);
    let lines = |s: &str| s.bytes().filter(|&b| b == b'\n').count();
    if lines(&out) != lines(src) {
        return Err(Refusal::new(
            0,
            "the number of lines would change; this is a bug of the tool",
        ));
    }
    Ok(out)
}

// ---- files with several programs

/// Splits a `.zexs` file into programs the way `tests/attack` does: each starts
/// after a `//# name` line and runs up to the next `//# `. Anything before the
/// first is left alone.
fn zexs_parts(src: &str) -> Vec<(usize, usize, Option<u32>)> {
    let heads: Vec<usize> = src.match_indices("//# ").map(|(i, _)| i).collect();
    let mut out = Vec::new();
    for (k, &h) in heads.iter().enumerate() {
        let end = heads.get(k + 1).copied().unwrap_or(src.len());
        let Some(nl) = src[h..end].find('\n') else {
            continue;
        };
        out.push((h + nl + 1, end, None));
    }
    out
}

/// Finds the code in every ```` ```zex ```` block, as `(lo, hi, fence)` where `fence` is the start
/// of the opening line. An unclosed block is an error. Also returns the start of any line that
/// looks like such a fence but is indented with a tab or quoted with `>`; we don't process those.
/// with a tab or quoted with `>` begins: such a block is not read.
#[allow(clippy::type_complexity)]
fn fenced_blocks(src: &str) -> Result<(Vec<(usize, usize, Option<u32>)>, Vec<u32>), Refusal> {
    let mut out = Vec::new();
    let mut skipped = Vec::new();
    let zex_fence = |s: &str| {
        let n = s.chars().take_while(|&x| x == '`').count();
        let m = s.chars().take_while(|&x| x == '~').count();
        let n = n.max(m);
        n >= 3 && s[n..].split_whitespace().next() == Some("zex")
    };
    // (start of the fence line, start of the code, the fence, whether it's zex)
    let mut open: Option<(usize, usize, &str, bool)> = None;
    let mut pos = 0usize;
    for line in src.split_inclusive('\n') {
        let start = pos;
        pos += line.len();
        let body = line.trim_end_matches(['\n', '\r']);
        let trimmed = body.trim_start_matches(' ');
        let fence_len = |c: char| trimmed.chars().take_while(|&x| x == c).count();
        match open {
            None => {
                for c in ['`', '~'] {
                    let n = fence_len(c);
                    if n >= 3 {
                        let info = trimmed[n..].trim();
                        let zex = info.split_whitespace().next() == Some("zex");
                        open = Some((start, pos, &trimmed[..n], zex));
                        break;
                    }
                }
                if open.is_none() && zex_fence(body.trim_start_matches([' ', '\t', '>'])) {
                    skipped.push(start as u32);
                }
            }
            Some((fline, code, fence, zex)) => {
                let c = fence.chars().next().unwrap_or('`');
                let n = fence_len(c);
                if n >= fence.len() && trimmed[n..].trim().is_empty() {
                    if zex {
                        out.push((code, start, Some(fline as u32)));
                    }
                    open = None;
                }
            }
        }
    }
    if let Some((fline, _, _, true)) = open {
        return Err(Refusal::new(
            fline as u32,
            "this ```zex block is never closed",
        ));
    }
    Ok((out, skipped))
}

/// The note for a fence we don't process.
const SKIPPED: &str = "this ```zex block is indented with a tab or quoted with `>`: left as is";

fn markdown_api(src: &str, mode: Mode) -> Result<(String, Vec<Edit>, Vec<String>), String> {
    if src.len() as u64 > limits::FILE_BYTES {
        return Err("1:1: the file is larger than 4 MB".into());
    }
    let f = SourceFile::new(String::new(), src.to_string());
    let mut edits = Vec::new();
    let mut notes = Vec::new();
    let (blocks, skipped) = fenced_blocks(src).map_err(|r| r.say(src))?;
    for at in skipped {
        notes.push(format!("line {}: {SKIPPED}", f.line_col(at).0));
    }
    for (lo, hi, fence) in blocks {
        let u = unit(&src[lo..hi], mode).map_err(|r| r.shift(lo).say(src))?;
        if let Some(n) = left_note(&u, mode, "this block", &f, lo) {
            let line = f.line_col(fence.unwrap_or(0)).0;
            notes.push(format!("line {line}: {n}"));
        }
        edits.extend(u.edits.into_iter().map(|e| Edit {
            lo: e.lo + lo as u32,
            hi: e.hi + lo as u32,
            text: e.text,
        }));
    }
    let text = apply(src, &edits).map_err(|r| r.say(src))?;
    Ok((text, edits, notes))
}

#[cfg(test)]
mod tests;
