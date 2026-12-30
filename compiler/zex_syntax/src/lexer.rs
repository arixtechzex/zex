//! Lexer (spec §1 and Appendix A.1).
//!
//! `Newline` tokens are always emitted, with runs of blank lines collapsed into
//! one. It's up to the parser to decide which of them end a statement.

use crate::diag::{Diagnostic, Diags};
use crate::extras::{Comment, CommentKind, Place};
use crate::limits;
use crate::span::{FileId, Span};
use crate::token::{Align, Dialect, FmtKind, FormatSpec, Kw, StrPiece, Tok, Token};

/// Lexes a whole file in the current syntax.
pub fn lex(src: &str, file: FileId, diags: &mut Diags) -> Vec<Token> {
    lex_all(src, file, diags, Dialect::Current, None)
}

/// Lexes a whole file in the given `dialect`. In `Legacy`, `fc` and `fix` are ordinary names.
pub fn lex_dialect(src: &str, file: FileId, diags: &mut Diags, dialect: Dialect) -> Vec<Token> {
    lex_all(src, file, diags, dialect, None)
}

/// Lexes a whole file, optionally recording its comments.
pub fn lex_all(
    src: &str,
    file: FileId,
    diags: &mut Diags,
    dialect: Dialect,
    comments: Option<&mut Vec<Comment>>,
) -> Vec<Token> {
    let mut lx = Lexer {
        src,
        base: 0,
        file,
        pos: 0,
        nested: 0,
        dialect,
        out: Vec::new(),
        diags,
        comments,
        strings: 0,
    };
    lx.run();
    let end = Span::new(file, src.len() as u32, src.len() as u32);
    lx.out.push(Token {
        tok: Tok::Eof,
        span: end,
    });
    lx.out
}

/// Lexes the code inside an interpolation. `base` is the offset of `src` in the
/// file and `nested` is how many strings we're inside of.
fn lex_fragment(
    src: &str,
    base: u32,
    file: FileId,
    nested: u32,
    dialect: Dialect,
    diags: &mut Diags,
) -> Vec<Token> {
    let mut lx = Lexer {
        src,
        base,
        file,
        pos: 0,
        nested,
        dialect,
        out: Vec::new(),
        diags,
        comments: None,
        strings: 0,
    };
    lx.run();
    let end = Span::new(file, base + src.len() as u32, base + src.len() as u32);
    lx.out.push(Token {
        tok: Tok::Eof,
        span: end,
    });
    lx.out
}

/// A file's contribution to the per-phase work budgets (see `limits`): the size of
/// its tokens, ignoring comments and whitespace since those cost nothing. Beyond
/// [`limits::LONG_NAME`] bytes, a token counts only one more per that many bytes: a
/// long string is data, not code that has to be checked.
pub fn code_bytes(toks: &[Token]) -> u64 {
    let long = limits::LONG_NAME as u64;
    let one = |t: &Token| {
        let n = u64::from(t.span.hi.saturating_sub(t.span.lo));
        n.min(long) + n.saturating_sub(long) / long
    };
    let code = toks
        .iter()
        .filter(|t| !matches!(t.tok, Tok::Newline | Tok::Eof));
    code.map(one).sum()
}

/// Whether `<of>.<name>` occurs anywhere in the code, including inside interpolations.
/// Uses an explicit stack because string nesting isn't bounded at this point.
pub fn has_path(toks: &[Token], of: &str, name: &str) -> bool {
    let is = |t: &Token, name: &str| matches!(&t.tok, Tok::Ident(n) if n == name);
    let mut stack = vec![toks];
    while let Some(list) = stack.pop() {
        let mut three = list.windows(3);
        if three.any(|t| is(&t[0], of) && t[1].tok == Tok::Dot && is(&t[2], name)) {
            return true;
        }
        for t in list {
            if let Tok::Str(pieces) = &t.tok {
                for p in pieces {
                    if let StrPiece::Interp { tokens, .. } = p {
                        stack.push(tokens);
                    }
                }
            }
        }
    }
    false
}

/// Whether an interpolation starts with a closure (`fc(`, `own fc(`) or contains
/// a function type (`x as fc()`). In both cases the `: T` that follows gets
/// mistaken for a format spec.
fn has_fc(code: &str) -> bool {
    if starts_closure(code) {
        return true;
    }
    let mut prev: Option<char> = None;
    for (i, c) in code.char_indices() {
        if c == 'f' && !prev.is_some_and(is_ident_continue) && code[i..].starts_with("fc") {
            let rest = code[i + 2..].trim_start();
            if !code[i + 2..].starts_with(is_ident_continue) && rest.starts_with('(') {
                return true;
            }
        }
        prev = Some(c);
    }
    false
}

/// Whether an interpolation starts with a closure: `fc(` or `own fc(`.
fn starts_closure(code: &str) -> bool {
    let code = code.trim_start();
    let code = match code.strip_prefix("own") {
        Some(rest) if rest.starts_with(char::is_whitespace) => rest.trim_start(),
        _ => code,
    };
    match code.strip_prefix("fc") {
        Some(rest) => !rest.starts_with(is_ident_continue),
        None => false,
    }
}

pub fn is_ident_start(c: char) -> bool {
    c == '_' || c.is_alphabetic()
}

pub fn is_ident_continue(c: char) -> bool {
    c == '_' || c.is_alphanumeric()
}

struct Lexer<'a, 'd> {
    src: &'a str,
    base: u32,
    file: FileId,
    pos: usize,
    /// How many strings we're nested inside of, via `{ }`.
    nested: u32,
    /// The file's dialect. Interpolations inherit it.
    dialect: Dialect,
    out: Vec<Token>,
    diags: &'d mut Diags,
    comments: Option<&'d mut Vec<Comment>>,
    /// While skipping over a string: the number of nested strings currently open
    /// inside its interpolations.
    strings: usize,
}

/// Maximum depth of strings within interpolations (E0210). A string is rescanned
/// once for every string around it.
const MAX_STRINGS: usize = 64;

/// A character of a string body and its absolute source offset.
#[derive(Clone, Copy)]
struct SChar {
    c: char,
    pos: u32,
}

impl<'a, 'd> Lexer<'a, 'd> {
    fn span(&self, lo: usize, hi: usize) -> Span {
        Span::new(self.file, self.base + lo as u32, self.base + hi as u32)
    }

    fn peek(&self) -> Option<char> {
        self.src[self.pos..].chars().next()
    }

    fn peek_at(&self, n: usize) -> Option<char> {
        self.src[self.pos..].chars().nth(n)
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn rest(&self) -> &'a str {
        &self.src[self.pos..]
    }

    fn push(&mut self, tok: Tok, lo: usize) {
        let span = self.span(lo, self.pos);
        self.out.push(Token { tok, span });
    }

    fn push_newline(&mut self, lo: usize, hi: usize) {
        if matches!(
            self.out.last(),
            Some(Token {
                tok: Tok::Newline,
                ..
            })
        ) {
            return;
        }
        let span = self.span(lo, hi);
        self.out.push(Token {
            tok: Tok::Newline,
            span,
        });
    }

    fn prev_is_dot(&self) -> bool {
        matches!(
            self.out.last(),
            Some(Token {
                tok: Tok::Dot | Tok::QDot,
                ..
            })
        )
    }

    fn run(&mut self) {
        while let Some(c) = self.peek() {
            let lo = self.pos;
            match c {
                '\n' => {
                    self.bump();
                    self.push_newline(lo, self.pos);
                }
                ' ' | '\t' | '\r' | '\u{feff}' => {
                    self.bump();
                }
                '/' if self.rest().starts_with("//") => {
                    while let Some(c) = self.peek() {
                        if c == '\n' {
                            break;
                        }
                        self.bump();
                    }
                    let text = &self.src[lo..self.pos];
                    let kind = match text.starts_with("///") && !text.starts_with("////") {
                        true => CommentKind::Doc,
                        false => CommentKind::Line,
                    };
                    self.comment(kind, lo, lo + text.trim_end_matches('\r').len());
                }
                '/' if self.rest().starts_with("/*") => {
                    self.pos += 2;
                    let mut saw_newline = false;
                    loop {
                        if self.rest().starts_with("*/") {
                            self.pos += 2;
                            break;
                        }
                        match self.bump() {
                            Some('\n') => saw_newline = true,
                            Some(_) => {}
                            None => {
                                self.diags.error(
                                    "E0107",
                                    self.span(lo, lo + 2),
                                    "this comment is never closed",
                                );
                                break;
                            }
                        }
                    }
                    self.comment(CommentKind::Block, lo, self.pos);
                    if saw_newline {
                        self.push_newline(lo, self.pos);
                    }
                }
                '0'..='9' => self.number(),
                '"' => self.string(lo, false),
                '\'' => self.char_lit(),
                'r' if self.rest().starts_with("r\"") => {
                    self.bump();
                    self.string(lo, true);
                }
                'c' if self.rest().starts_with("c\"") => {
                    self.bump();
                    self.c_string(lo);
                }
                c if is_ident_start(c) => {
                    while let Some(c) = self.peek() {
                        if !is_ident_continue(c) {
                            break;
                        }
                        self.bump();
                    }
                    let text = &self.src[lo..self.pos];
                    let tok = match Kw::from_word_in(text, self.dialect) {
                        Some(k) => Tok::Kw(k),
                        None => Tok::Ident(text.to_string()),
                    };
                    self.push(tok, lo);
                }
                _ => self.punct(),
            }
        }
    }

    fn comment(&mut self, kind: CommentKind, lo: usize, hi: usize) {
        let span = self.span(lo, hi);
        let Some(all) = &mut self.comments else {
            return;
        };
        // Only look at the whitespace: a line can hold a huge number of comments.
        let blank = |c: &char| matches!(c, ' ' | '\t' | '\r' | '\u{feff}');
        let before = self.src[..lo].chars().rev().find(|c| !blank(c));
        let after = self.src[hi..].chars().find(|c| !blank(c));
        let end = |c: Option<char>| c.is_none_or(|c| c == '\n');
        let place = match (end(before), end(after)) {
            (true, true) => Place::Alone,
            (false, true) => Place::End,
            _ => Place::Inside,
        };
        all.push(Comment { span, kind, place });
    }

    fn punct(&mut self) {
        let lo = self.pos;
        let r = self.rest();
        let table: &[(&str, Tok)] = &[
            ("...", Tok::Ellipsis),
            ("..=", Tok::DotDotEq),
            ("<<=", Tok::ShlEq),
            (">>=", Tok::ShrEq),
            ("..", Tok::DotDot),
            ("?.", Tok::QDot),
            ("->", Tok::Arrow),
            ("=>", Tok::FatArrow),
            ("==", Tok::EqEq),
            ("!=", Tok::Ne),
            ("<=", Tok::Le),
            (">=", Tok::Ge),
            ("<<", Tok::Shl),
            (">>", Tok::Shr),
            ("&&", Tok::AndAnd),
            ("||", Tok::OrOr),
            ("+=", Tok::PlusEq),
            ("-=", Tok::MinusEq),
            ("*=", Tok::StarEq),
            ("/=", Tok::SlashEq),
            ("%=", Tok::PercentEq),
            ("&=", Tok::AmpEq),
            ("|=", Tok::PipeEq),
            ("^=", Tok::CaretEq),
            ("(", Tok::LParen),
            (")", Tok::RParen),
            ("[", Tok::LBracket),
            ("]", Tok::RBracket),
            ("{", Tok::LBrace),
            ("}", Tok::RBrace),
            (",", Tok::Comma),
            (".", Tok::Dot),
            ("?", Tok::Question),
            (":", Tok::Colon),
            (";", Tok::Semi),
            ("@", Tok::At),
            ("=", Tok::Assign),
            ("<", Tok::Lt),
            (">", Tok::Gt),
            ("+", Tok::Plus),
            ("-", Tok::Minus),
            ("*", Tok::Star),
            ("/", Tok::Slash),
            ("%", Tok::Percent),
            ("&", Tok::Amp),
            ("|", Tok::Pipe),
            ("^", Tok::Caret),
            ("~", Tok::Tilde),
        ];
        // `!in` is one token if `!` touches `in` and `in` doesn't start a longer name.
        if let Some(rest) = r.strip_prefix("!in") {
            let after = rest.chars().next();
            if !after.is_some_and(is_ident_continue) {
                self.pos += 3;
                self.push(Tok::NotIn, lo);
                return;
            }
        }
        if r.starts_with('!') && !r.starts_with("!=") {
            self.pos += 1;
            self.push(Tok::Bang, lo);
            return;
        }
        for (text, tok) in table {
            if r.starts_with(text) {
                self.pos += text.len();
                self.push(tok.clone(), lo);
                return;
            }
        }
        if r.starts_with("!=") {
            self.pos += 2;
            self.push(Tok::Ne, lo);
            return;
        }
        let c = self.bump().unwrap_or('?');
        self.diags.error(
            "E0101",
            self.span(lo, self.pos),
            format!("unexpected character `{}`", c.escape_debug()),
        );
    }

    // ---- numbers

    fn number(&mut self) {
        let lo = self.pos;
        // After a `.` this is a tuple index: digits only.
        if self.prev_is_dot() {
            while let Some(c) = self.peek() {
                if !c.is_ascii_digit() {
                    break;
                }
                self.bump();
            }
            let text = &self.src[lo..self.pos];
            let v = text.parse::<u128>().unwrap_or(0);
            self.push(Tok::Int(v), lo);
            return;
        }
        let r = self.rest();
        let radix = if r.starts_with("0x") {
            16
        } else if r.starts_with("0b") {
            2
        } else if r.starts_with("0o") {
            8
        } else {
            10
        };
        if radix != 10 {
            self.pos += 2;
            let start = self.pos;
            let mut ok = true;
            let mut digits = String::new();
            while let Some(c) = self.peek() {
                if c == '_' {
                    self.bump();
                    continue;
                }
                if !c.is_ascii_alphanumeric() {
                    break;
                }
                if c.to_digit(radix).is_none() {
                    ok = false;
                }
                digits.push(c);
                self.bump();
            }
            if digits.is_empty() || !ok || self.src[start..self.pos].ends_with('_') {
                self.diags.error(
                    "E0104",
                    self.span(lo, self.pos),
                    format!("invalid base-{radix} literal"),
                );
                self.push(Tok::Int(0), lo);
                return;
            }
            match u128::from_str_radix(&digits, radix) {
                Ok(v) => self.push(Tok::Int(v), lo),
                Err(_) => {
                    self.diags.error(
                        "E0113",
                        self.span(lo, self.pos),
                        "number literal is too large",
                    );
                    self.push(Tok::Int(0), lo);
                }
            }
            return;
        }
        let mut int_digits = String::new();
        let mut bad_underscore = false;
        self.decimal_digits(&mut int_digits, &mut bad_underscore);
        let mut frac_digits = String::new();
        let mut is_float = false;
        if self.peek() == Some('.') && self.peek_at(1).is_some_and(|c| c.is_ascii_digit()) {
            self.bump();
            is_float = true;
            self.decimal_digits(&mut frac_digits, &mut bad_underscore);
        }
        let mut exp: i64 = 0;
        let mut has_exp = false;
        if matches!(self.peek(), Some('e' | 'E')) {
            let n1 = self.peek_at(1);
            let n2 = self.peek_at(2);
            let starts_exp = n1.is_some_and(|c| c.is_ascii_digit())
                || (matches!(n1, Some('+' | '-')) && n2.is_some_and(|c| c.is_ascii_digit()));
            if starts_exp {
                self.bump();
                let mut neg = false;
                if let Some(s @ ('+' | '-')) = self.peek() {
                    neg = s == '-';
                    self.bump();
                }
                let mut ed = String::new();
                self.decimal_digits(&mut ed, &mut bad_underscore);
                exp = ed.parse::<i64>().unwrap_or(i64::MAX / 4).min(100_000);
                if neg {
                    exp = -exp;
                }
                has_exp = true;
                is_float = true;
            }
        }
        let num_end = self.pos;
        // Unit suffix.
        let mut suffix = String::new();
        if self.peek().is_some_and(is_ident_start) {
            while let Some(c) = self.peek() {
                if !is_ident_continue(c) {
                    break;
                }
                suffix.push(c);
                self.bump();
            }
        }
        if bad_underscore {
            self.diags.error(
                "E0104",
                self.span(lo, num_end),
                "`_` must stand between digits",
            );
        }
        if !suffix.is_empty() {
            self.unit_literal(lo, num_end, &int_digits, &frac_digits, exp, &suffix);
            return;
        }
        if is_float {
            let mut text = int_digits.clone();
            if !frac_digits.is_empty() {
                text.push('.');
                text.push_str(&frac_digits);
            }
            if has_exp {
                text.push('e');
                text.push_str(&exp.to_string());
            }
            let v = text.parse::<f64>().unwrap_or(f64::INFINITY);
            if v.is_infinite() {
                self.diags.error(
                    "E0113",
                    self.span(lo, self.pos),
                    "number literal is too large",
                );
            }
            self.push(Tok::Float(v), lo);
        } else {
            match int_digits.parse::<u128>() {
                Ok(v) => self.push(Tok::Int(v), lo),
                Err(_) => {
                    self.diags.error(
                        "E0113",
                        self.span(lo, self.pos),
                        "number literal is too large",
                    );
                    self.push(Tok::Int(0), lo);
                }
            }
        }
    }

    fn decimal_digits(&mut self, out: &mut String, bad: &mut bool) {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c.is_ascii_digit() {
                out.push(c);
                self.bump();
            } else if c == '_' {
                if self.pos == start || !self.peek_at(1).is_some_and(|d| d.is_ascii_digit()) {
                    *bad = true;
                }
                self.bump();
            } else {
                break;
            }
        }
    }

    fn unit_literal(
        &mut self,
        lo: usize,
        num_end: usize,
        int_digits: &str,
        frac_digits: &str,
        exp: i64,
        suffix: &str,
    ) {
        let (mult, is_duration): (u128, bool) = match suffix {
            "ns" => (1, true),
            "us" => (1_000, true),
            "ms" => (1_000_000, true),
            "s" => (1_000_000_000, true),
            "m" => (60 * 1_000_000_000, true),
            "h" => (3_600 * 1_000_000_000, true),
            "d" => (86_400 * 1_000_000_000, true),
            "b" => (1, false),
            "kb" => (1 << 10, false),
            "mb" => (1 << 20, false),
            "gb" => (1 << 30, false),
            "tb" => (1 << 40, false),
            _ => {
                self.diags.error(
                    "E0105",
                    self.span(num_end, self.pos),
                    format!("unknown unit suffix `{suffix}`"),
                );
                self.push(Tok::Int(0), lo);
                return;
            }
        };
        let make = |v: i64| {
            if is_duration {
                Tok::Duration(v)
            } else {
                Tok::Size(v)
            }
        };
        // value = mantissa * 10^(exp - frac_len) * mult, which must come out as a whole number.
        let mantissa_text = format!("{int_digits}{frac_digits}");
        let scale = exp - frac_digits.len() as i64;
        let too_large = |lx: &mut Self| {
            lx.diags.error(
                "E0113",
                lx.span(lo, lx.pos),
                "unit literal does not fit in 64 bits",
            );
        };
        let Ok(mantissa) = mantissa_text.parse::<u128>() else {
            too_large(self);
            self.push(make(0), lo);
            return;
        };
        let Some(mut num) = mantissa.checked_mul(mult) else {
            too_large(self);
            self.push(make(0), lo);
            return;
        };
        if scale >= 0 {
            for _ in 0..scale {
                match num.checked_mul(10) {
                    Some(n) => num = n,
                    None => {
                        too_large(self);
                        self.push(make(0), lo);
                        return;
                    }
                }
            }
        } else {
            for _ in 0..(-scale) {
                if num % 10 != 0 {
                    let unit = if is_duration { "nanoseconds" } else { "bytes" };
                    self.diags.error(
                        "E0106",
                        self.span(lo, self.pos),
                        format!("this value is not a whole number of {unit}"),
                    );
                    self.push(make(0), lo);
                    return;
                }
                num /= 10;
            }
        }
        if num > i64::MAX as u128 {
            too_large(self);
            self.push(make(0), lo);
            return;
        }
        self.push(make(num as i64), lo);
    }

    // ---- chars and strings

    /// Decodes one escape sequence; the `\` has already been consumed.
    fn escape(&mut self, chars: &[SChar], i: &mut usize, esc_pos: u32) -> Option<char> {
        let &SChar { c, .. } = chars.get(*i)?;
        *i += 1;
        let r = match c {
            'n' => '\n',
            'r' => '\r',
            't' => '\t',
            '\\' => '\\',
            '"' => '"',
            '\'' => '\'',
            '0' => '\0',
            '{' => '{',
            'u' => {
                if chars.get(*i).map(|s| s.c) != Some('{') {
                    self.bad_escape(esc_pos, chars, *i);
                    return Some('\u{fffd}');
                }
                *i += 1;
                let mut hex = String::new();
                while let Some(s) = chars.get(*i) {
                    if s.c == '}' {
                        break;
                    }
                    hex.push(s.c);
                    *i += 1;
                }
                if chars.get(*i).map(|s| s.c) != Some('}') {
                    self.bad_escape(esc_pos, chars, *i);
                    return Some('\u{fffd}');
                }
                *i += 1;
                match u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32) {
                    Some(ch) if !hex.is_empty() && hex.len() <= 6 => ch,
                    _ => {
                        self.bad_escape(esc_pos, chars, *i);
                        '\u{fffd}'
                    }
                }
            }
            _ => {
                self.bad_escape(esc_pos, chars, *i);
                '\u{fffd}'
            }
        };
        Some(r)
    }

    fn bad_escape(&mut self, esc_pos: u32, chars: &[SChar], i: usize) {
        let hi = chars.get(i).map(|s| s.pos).unwrap_or_else(|| {
            chars
                .last()
                .map(|s| s.pos + s.c.len_utf8() as u32)
                .unwrap_or(esc_pos + 1)
        });
        self.diags.error(
            "E0103",
            Span::new(self.file, esc_pos, hi.max(esc_pos + 1)),
            "invalid escape sequence",
        );
    }

    fn char_lit(&mut self) {
        let lo = self.pos;
        self.bump(); // '
        let mut chars = Vec::new();
        // Collect up to the closing quote or the end of the line.
        loop {
            match self.peek() {
                None | Some('\n') => break,
                Some('\'') if !chars.is_empty() && !Self::ends_with_backslash(&chars) => break,
                Some(c) => {
                    chars.push(SChar {
                        c,
                        pos: self.base + self.pos as u32,
                    });
                    self.bump();
                }
            }
        }
        if self.peek() != Some('\'') {
            self.diags.error(
                "E0108",
                self.span(lo, self.pos),
                "character literal is never closed",
            );
            self.push(Tok::Char('\u{fffd}'), lo);
            return;
        }
        self.bump();
        let mut i = 0;
        let mut value = None;
        let mut count = 0;
        while i < chars.len() {
            let sc = chars[i];
            i += 1;
            count += 1;
            let ch = if sc.c == '\\' {
                self.escape(&chars, &mut i, sc.pos)
            } else {
                Some(sc.c)
            };
            if value.is_none() {
                value = ch;
            }
        }
        if count != 1 {
            self.diags.error(
                "E0108",
                self.span(lo, self.pos),
                "a character literal holds exactly one character",
            );
        }
        self.push(Tok::Char(value.unwrap_or('\u{fffd}')), lo);
    }

    fn ends_with_backslash(chars: &[SChar]) -> bool {
        // True if the text ends in an odd number of backslashes.
        let n = chars.iter().rev().take_while(|s| s.c == '\\').count();
        n % 2 == 1
    }

    fn c_string(&mut self, lo: usize) {
        // C string literal, `c"..."`.
        self.bump(); // "
        let mut text = String::new();
        loop {
            match self.bump() {
                None | Some('\n') => {
                    self.diags.error(
                        "E0102",
                        self.span(lo, self.pos),
                        "string literal is never closed",
                    );
                    break;
                }
                Some('\\') => {
                    if let Some(c) = self.bump() {
                        text.push(c);
                    }
                }
                Some('"') => break,
                Some(c) => text.push(c),
            }
        }
        self.push(Tok::CStr(text), lo);
    }

    /// `lo` points at the `"`, or at the `r` of a raw string (already consumed).
    fn string(&mut self, lo: usize, raw: bool) {
        if self.nested >= limits::TEXT_IN_TEXT {
            let span = self.span(lo, self.pos + 1);
            self.diags
                .error("E0210", span, "nesting of texts is too deep here");
            // Everything that follows is inside this string.
            self.pos = self.src.len();
            self.push(Tok::Str(Vec::new()), lo);
            return;
        }
        if self.rest().starts_with("\"\"\"") {
            self.multiline_string(lo, raw);
            return;
        }
        self.bump(); // "
        let mut chars = Vec::new();
        let mut closed = false;
        // Find the closing quote, skipping over interpolations.
        let mut depth = 0usize;
        while let Some(c) = self.peek() {
            if c == '\n' && depth == 0 {
                break;
            }
            if depth == 0 && c == '"' {
                self.bump();
                closed = true;
                break;
            }
            let p = self.base + self.pos as u32;
            self.bump();
            chars.push(SChar { c, pos: p });
            if !raw {
                if c == '\\' {
                    if let Some(n) = self.peek() {
                        if n != '\n' {
                            chars.push(SChar {
                                c: n,
                                pos: self.base + self.pos as u32,
                            });
                            self.bump();
                        }
                    }
                } else if c == '{' {
                    // Skip the entire interpolation, nested strings included.
                    depth = 1;
                    self.skip_interp(&mut chars, &mut depth);
                    depth = 0;
                }
            }
        }
        if self.strings > MAX_STRINGS {
            self.strings = 0;
            let span = self.span(lo, lo + 1);
            self.diags
                .error("E0210", span, "too many strings inside of one another");
            self.push(Tok::Str(Vec::new()), lo);
            return;
        }
        if !closed {
            self.diags.error(
                "E0102",
                self.span(lo, (lo + 1).max(self.pos.min(self.src.len()))),
                "string literal is never closed",
            );
        }
        let pieces = self.string_body(&chars, raw);
        self.push(Tok::Str(pieces), lo);
    }

    /// Consumes an interpolation, from just after its `{` through the matching `}`, and
    /// appends the characters to `chars`.
    fn skip_interp(&mut self, chars: &mut Vec<SChar>, depth: &mut usize) {
        while let Some(c) = self.peek() {
            if c == '\n' {
                return;
            }
            let p = self.base + self.pos as u32;
            self.bump();
            chars.push(SChar { c, pos: p });
            match c {
                '{' | '(' | '[' => *depth += 1,
                '}' | ')' | ']' => {
                    *depth -= 1;
                    if *depth == 0 {
                        return;
                    }
                }
                '"' => {
                    self.strings += 1;
                    if self.strings > MAX_STRINGS {
                        // Skip to the end of the line: that's where all our callers stop.
                        let line = self.rest().find('\n');
                        self.pos = line.map_or(self.src.len(), |n| self.pos + n);
                        return;
                    }
                    self.skip_nested_string(chars);
                    if self.strings <= MAX_STRINGS {
                        self.strings -= 1;
                    }
                }
                '\'' => {
                    // Char literal: copy up to the closing quote.
                    let mut n = 0;
                    while let Some(c2) = self.peek() {
                        if c2 == '\n' || n > 12 {
                            break;
                        }
                        let p2 = self.base + self.pos as u32;
                        self.bump();
                        chars.push(SChar { c: c2, pos: p2 });
                        n += 1;
                        if c2 == '\\' {
                            if let Some(c3) = self.peek() {
                                let p3 = self.base + self.pos as u32;
                                self.bump();
                                chars.push(SChar { c: c3, pos: p3 });
                            }
                        } else if c2 == '\'' {
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn skip_nested_string(&mut self, chars: &mut Vec<SChar>) {
        while let Some(c) = self.peek() {
            if c == '\n' {
                return;
            }
            let p = self.base + self.pos as u32;
            self.bump();
            chars.push(SChar { c, pos: p });
            match c {
                '\\' => {
                    if let Some(n) = self.peek() {
                        let p2 = self.base + self.pos as u32;
                        self.bump();
                        chars.push(SChar { c: n, pos: p2 });
                    }
                }
                '"' => return,
                '{' => {
                    let mut d = 1;
                    self.skip_interp(chars, &mut d);
                }
                _ => {}
            }
        }
    }

    fn multiline_string(&mut self, lo: usize, raw: bool) {
        self.pos += 3;
        // The opening quotes must be followed by a newline.
        let mut rest_of_line = String::new();
        while let Some(c) = self.peek() {
            if c == '\n' {
                break;
            }
            rest_of_line.push(c);
            self.bump();
        }
        if !rest_of_line.trim().is_empty() {
            self.diags.error(
                "E0109",
                self.span(lo, self.pos),
                "a newline must follow the opening `\"\"\"`",
            );
        }
        if self.peek() != Some('\n') {
            self.diags.error(
                "E0102",
                self.span(lo, self.pos),
                "string literal is never closed",
            );
            self.push(Tok::Str(Vec::new()), lo);
            return;
        }
        self.bump();
        // Collect lines until one that starts, after optional whitespace, with `"""`.
        let mut lines: Vec<(usize, &'a str)> = Vec::new();
        let mut margin: Option<&'a str> = None;
        let mut after_close = 0usize;
        while self.pos < self.src.len() {
            let line_start = self.pos;
            let line_end = self.src[line_start..]
                .find('\n')
                .map(|i| line_start + i)
                .unwrap_or(self.src.len());
            let line = &self.src[line_start..line_end];
            let trimmed = line.trim_start_matches([' ', '\t']);
            if let Some(after) = trimmed.strip_prefix("\"\"\"") {
                margin = Some(&line[..line.len() - trimmed.len()]);
                self.pos = line_start + (line.len() - trimmed.len()) + 3;
                after_close = after.len();
                break;
            }
            if trimmed.contains("\"\"\"") {
                self.diags.error(
                    "E0109",
                    self.span(line_start, line_end),
                    "the closing `\"\"\"` must stand on its own line",
                );
            }
            lines.push((line_start, line));
            self.pos = (line_end + 1).min(self.src.len());
            if line_end == self.src.len() {
                break;
            }
        }
        let _ = after_close;
        let Some(margin) = margin else {
            self.diags.error(
                "E0102",
                self.span(lo, lo + 3),
                "multi-line string is never closed",
            );
            self.push(Tok::Str(Vec::new()), lo);
            return;
        };
        let mut chars = Vec::new();
        for (idx, (start, line)) in lines.iter().enumerate() {
            let line = line.trim_end_matches('\r');
            let body_off;
            if let Some(stripped) = line.strip_prefix(margin) {
                body_off = line.len() - stripped.len();
            } else if line.trim().is_empty() {
                body_off = line.len();
            } else {
                self.diags.error(
                    "E0110",
                    self.span(*start, *start + line.len()),
                    "this line is indented less than the closing `\"\"\"`",
                );
                body_off = line.len() - line.trim_start().len();
            }
            if idx > 0 {
                chars.push(SChar {
                    c: '\n',
                    pos: self.base + *start as u32 - 1,
                });
            }
            for (bi, c) in line[body_off..].char_indices() {
                chars.push(SChar {
                    c,
                    pos: self.base + (*start + body_off + bi) as u32,
                });
            }
        }
        let pieces = self.string_body(&chars, raw);
        self.push(Tok::Str(pieces), lo);
    }

    /// Splits the text between the quotes into literal and interpolated pieces.
    fn string_body(&mut self, chars: &[SChar], raw: bool) -> Vec<StrPiece> {
        let mut pieces = Vec::new();
        let mut text = String::new();
        let mut i = 0;
        while i < chars.len() {
            let sc = chars[i];
            i += 1;
            if raw {
                text.push(sc.c);
                continue;
            }
            match sc.c {
                '\\' => {
                    if let Some(c) = self.escape(chars, &mut i, sc.pos) {
                        text.push(c);
                    } else {
                        self.bad_escape(sc.pos, chars, i);
                    }
                }
                '{' => {
                    if !text.is_empty() {
                        pieces.push(StrPiece::Text(std::mem::take(&mut text)));
                    }
                    pieces.push(self.interpolation(chars, &mut i, sc.pos));
                }
                c => text.push(c),
            }
        }
        if !text.is_empty() || pieces.is_empty() {
            pieces.push(StrPiece::Text(text));
        }
        pieces
    }

    /// Parses `{expr[:fmt]}`, with `i` just past the `{`.
    fn interpolation(&mut self, chars: &[SChar], i: &mut usize, open_pos: u32) -> StrPiece {
        let start = *i;
        let mut depth = 0i32;
        let mut j = start;
        let mut colon = None;
        let mut close = None;
        while j < chars.len() {
            let c = chars[j].c;
            match c {
                '(' | '[' | '{' => depth += 1,
                ')' | ']' => depth -= 1,
                '}' => {
                    if depth == 0 {
                        close = Some(j);
                        break;
                    }
                    depth -= 1;
                }
                ':' if depth == 0 && colon.is_none() => {
                    colon = Some(j);
                }
                '"' => {
                    // Skip a nested string, including its own interpolations.
                    j += 1;
                    let mut d = 0;
                    while j < chars.len() {
                        let c2 = chars[j].c;
                        if c2 == '\\' {
                            j += 2;
                            continue;
                        }
                        if c2 == '{' {
                            d += 1;
                        } else if c2 == '}' && d > 0 {
                            d -= 1;
                        } else if c2 == '"' && d == 0 {
                            break;
                        }
                        j += 1;
                    }
                }
                '\'' => {
                    j += 1;
                    while j < chars.len() && chars[j].c != '\'' {
                        if chars[j].c == '\\' {
                            j += 1;
                        }
                        j += 1;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let end_pos = |k: usize| -> u32 {
            chars
                .get(k)
                .map(|s| s.pos)
                .unwrap_or_else(|| chars.last().map(|s| s.pos + 1).unwrap_or(open_pos + 1))
        };
        let Some(close) = close else {
            self.diags.error(
                "E0112",
                Span::new(self.file, open_pos, open_pos + 1),
                "this interpolation is never closed with `}`",
            );
            *i = chars.len();
            return StrPiece::Text(String::new());
        };
        let expr_end = colon.unwrap_or(close);
        let expr_src: String = chars[start..expr_end].iter().map(|s| s.c).collect();
        let expr_base = end_pos(start);
        let span = Span::new(self.file, open_pos, end_pos(close) + 1);
        if expr_src.trim().is_empty() {
            self.diags.error("E0112", span, "empty interpolation");
        }
        let tokens = lex_fragment(
            &expr_src,
            expr_base,
            self.file,
            self.nested + 1,
            self.dialect,
            self.diags,
        );
        let format = colon.map(|c| {
            let spec: String = chars[c + 1..close].iter().map(|s| s.c).collect();
            let sspan = Span::new(self.file, end_pos(c), end_pos(close));
            let closure = self.dialect == Dialect::Current && has_fc(&expr_src);
            self.format_spec(&spec, sspan, closure)
        });
        *i = close + 1;
        StrPiece::Interp {
            tokens,
            format,
            span,
        }
    }

    /// Parses the format after the first `:` of an interpolation. With `closure`, that
    /// `:` was really the `: T` of a closure or function type.
    fn format_spec(&mut self, spec: &str, span: Span, closure: bool) -> FormatSpec {
        let (fs, k, bad) = scan_format_spec(spec, span);
        let label = match bad {
            Some(bad) => bad.to_string(),
            None if k != spec.chars().count() => format!("invalid format specification `{spec}`"),
            None => return fs,
        };
        let mut d = Diagnostic::error("E0111", span, label);
        if closure {
            d = d.with_help(
                "the first `:` of an interpolation starts its format, also the `: T` of a \
                 closure or a function type; put it in parentheses: `{(fc(x): int { x })(1)}`",
            );
        }
        self.diags.push(d);
        fs
    }
}

/// Parses a format spec, without its `:`. Also returns how many characters were
/// understood and an error if the digits after `.` are missing.
fn scan_format_spec(spec: &str, span: Span) -> (FormatSpec, usize, Option<&'static str>) {
    let cs: Vec<char> = spec.chars().collect();
    let mut fs = FormatSpec {
        fill: ' ',
        align: None,
        plus: false,
        zero: false,
        width: None,
        precision: None,
        kind: None,
        span,
    };
    let align_of = |c: char| match c {
        '<' => Some(Align::Left),
        '>' => Some(Align::Right),
        '^' => Some(Align::Center),
        _ => None,
    };
    let mut k = 0;
    let mut bad = None;
    if cs.len() >= 2 && align_of(cs[1]).is_some() {
        fs.fill = cs[0];
        fs.align = align_of(cs[1]);
        k = 2;
    } else if !cs.is_empty() && align_of(cs[0]).is_some() {
        fs.align = align_of(cs[0]);
        k = 1;
    }
    if cs.get(k) == Some(&'+') {
        fs.plus = true;
        k += 1;
    }
    if cs.get(k) == Some(&'0') {
        fs.zero = true;
        k += 1;
    }
    let mut w = String::new();
    while let Some(c) = cs.get(k).filter(|c| c.is_ascii_digit()) {
        w.push(*c);
        k += 1;
    }
    let count = |s: &str| s.parse().ok().filter(|n| *n <= 10_000);
    fs.width = count(&w);
    if fs.width.is_none() && !w.is_empty() {
        bad = Some("a format has a width of at most 10000");
    }
    if cs.get(k) == Some(&'.') {
        k += 1;
        let mut p = String::new();
        while let Some(c) = cs.get(k).filter(|c| c.is_ascii_digit()) {
            p.push(*c);
            k += 1;
        }
        fs.precision = count(&p);
        if p.is_empty() {
            bad = Some("expected digits after `.` in format");
        } else if fs.precision.is_none() {
            bad = Some("a format has at most 10000 digits after the point");
        }
    }
    if let Some(c) = cs.get(k) {
        fs.kind = match c {
            'x' => Some(FmtKind::LowerHex),
            'X' => Some(FmtKind::UpperHex),
            'b' => Some(FmtKind::Binary),
            'o' => Some(FmtKind::Octal),
            'e' => Some(FmtKind::Exp),
            _ => None,
        };
        if fs.kind.is_some() {
            k += 1;
        }
    }
    (fs, k, bad)
}

/// Parses a complete format spec such as `:>8.2`. `None` if it isn't one.
pub fn parse_format_spec(text: &str) -> Option<FormatSpec> {
    let spec = text.strip_prefix(':')?;
    let (fs, k, bad) = scan_format_spec(spec, Span::default());
    (k == spec.chars().count() && bad.is_none()).then_some(fs)
}
