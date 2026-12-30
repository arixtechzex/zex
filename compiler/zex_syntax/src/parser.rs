//! Parser (spec Appendix A).
//!
//! Newlines: the lexer emits every `Newline`, and the parser keeps a stack of modes to
//! decide which ones count. They're ignored inside `(` and `[`, and significant inside
//! `{`, where they end statements. Rule 2 of spec §1.2 is implemented in [`Parser::bump`],
//! which skips newlines after a token that needs a continuation. Rule 3 is a lookahead in
//! [`Parser::idx`]: a significant newline before `.`, `?.` or `else` is skipped.
//!
//! There are two syntaxes, see [`Dialect`]. In the current one `fn`, `let`, `=>`
//! and the `->` of a signature are errors that suggest the replacement. The legacy
//! one is only parsed in order to convert it.

use crate::annots::{self, On, Who};
use crate::ast::*;
use crate::build::{eval_cond, BuildCfg};
use crate::diag::{Diagnostic, Diags};
use crate::extras::{ExternBlock, Extras, Paren};
use crate::lexer;
use crate::limits;
use crate::span::{FileId, Span};
pub use crate::token::Dialect;
use crate::token::{Kw, StrPiece, Tok, Token};

/// The standard type a short form stands for.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ShortKind {
    /// `[T]`, i.e. `List<T>`
    List,
    /// `{K: V}`, i.e. `Map<K, V>`
    Map,
}

/// A long form, `List<T>` or `Map<K, V>`, found in a type position.
#[derive(Clone, Copy, Debug)]
pub struct LongForm {
    pub kind: ShortKind,
    /// From the start of `List` or `Map` through the `<`
    pub open: Span,
    /// The `,` between K and V (`Map` only)
    pub comma: Option<Span>,
    /// The closing `>`: always a single byte, even if the lexer produced `>>` or `>>=`
    pub close: Span,
}

/// Lexes and parses one file.
pub fn parse_module(src: &str, file: FileId, next_id: &mut u32, diags: &mut Diags) -> Module {
    parse_module_with(src, file, next_id, diags, BuildCfg::default())
}

/// Parses a module for a build: declarations whose `@if` is false are dropped, and
/// a `const if` keeps only the branch it takes (spec §25.3).
pub fn parse_module_with(
    src: &str,
    file: FileId,
    next_id: &mut u32,
    diags: &mut Diags,
    cfg: BuildCfg,
) -> Module {
    parse_all(src, file, next_id, diags, cfg, Dialect::Current, None).0
}

/// Same, but can also record the details the tree drops.
pub fn parse_module_extras(
    src: &str,
    file: FileId,
    next_id: &mut u32,
    diags: &mut Diags,
    cfg: BuildCfg,
    extras: Option<&mut Extras>,
) -> Module {
    parse_all(src, file, next_id, diags, cfg, Dialect::Current, extras).0
}

/// Lexes and parses a file in the given dialect. Also returns every long form in a type position,
/// from all declarations and branches, including those that an `@if` or `const if` excludes.
pub fn parse_source(
    src: &str,
    file: FileId,
    next_id: &mut u32,
    diags: &mut Diags,
    cfg: BuildCfg,
    dialect: Dialect,
) -> (Module, Vec<LongForm>) {
    parse_all(src, file, next_id, diags, cfg, dialect, None)
}

fn parse_all(
    src: &str,
    file: FileId,
    next_id: &mut u32,
    diags: &mut Diags,
    cfg: BuildCfg,
    dialect: Dialect,
    mut extras: Option<&mut Extras>,
) -> (Module, Vec<LongForm>) {
    let before = diags.list().len();
    let comments = extras.as_deref_mut().map(|x| &mut x.comments);
    let mut toks = lexer::lex_all(src, file, diags, dialect, comments);
    let code = lexer::code_bytes(&toks);
    let signals = uses_signals(&toks);
    let (threads, scopes) = names_of_threads(&toks);
    let lex_failed = diags.list()[before..].iter().any(|d| d.is_error());
    if dialect == Dialect::Current {
        old_words(&mut toks, diags);
    }
    let lexed = diags.list().len();
    let mut p = Parser::new(toks, src, file, next_id, diags, true);
    p.cfg = cfg;
    p.dialect = dialect;
    (p.threads, p.scopes) = (threads, scopes);
    p.keep_all = extras.as_ref().is_some_and(|x| x.keep_all);
    p.extras = extras;
    let mut m = p.module();
    m.own_threads = std::mem::take(&mut p.own_threads);
    m.code = code;
    m.signals = signals;
    m.tasks = p.tasks || p.tasky & !declared(&m) != 0;
    let long = std::mem::take(&mut p.long);
    if lex_failed {
        // Syntax errors following a lexical error are almost always caused by it.
        diags.truncate(lexed);
    }
    (m, long)
}

/// For the current syntax: reports each `fn` (E0216) and `let` (E0217) once and then
/// treats it as `fc` / `fix`, so one legacy keyword gives one error. Interpolated code
/// is nested inside string tokens; we walk it with an explicit stack, not recursion.
fn old_words(toks: &mut [Token], diags: &mut Diags) {
    let mut stack: Vec<&mut [Token]> = vec![toks];
    while let Some(list) = stack.pop() {
        for t in list.iter_mut() {
            match &mut t.tok {
                Tok::Kw(k @ Kw::Fn) => {
                    *k = Kw::Fc;
                    diags.push(
                        Diagnostic::error("E0216", t.span, "`fn` is now written `fc`")
                            .with_help("write `fc`"),
                    );
                }
                Tok::Kw(k @ Kw::Let) => {
                    *k = Kw::Fix;
                    diags.push(
                        Diagnostic::error("E0217", t.span, "`let` is now written `fix`")
                            .with_help("write `fix`; `var` stays as it is"),
                    );
                }
                Tok::Str(pieces) => {
                    for p in pieces.iter_mut() {
                        if let StrPiece::Interp { tokens, .. } = p {
                            stack.push(tokens.as_mut_slice());
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

/// Whether a `:` or `!` right after the type `t` would be parsed as part of a
/// function type at its end: `fc(int)`, `*fc(int)`, `shared fc(int)`, `int !
/// fc(int)`, `fc(): fc(int)`. A `T!` is safe because it ends in its own `!`; a
/// legacy `fn(int)!` is converted to `(fc(int))!`, which parses back correctly.
/// Loops along the right edge of the type instead of recursing.
fn ends_in_fn_type(t: &TypeExpr) -> bool {
    let mut t = t;
    loop {
        t = match &t.kind {
            TypeExprKind::Fn { ret: None, .. } => return true,
            TypeExprKind::Fn { ret: Some(r), .. } => match &**r {
                RetType::Type(r) => r,
                // `fc(int) !` ends in `!`, so `{fc(int) !: str}` parses back.
                RetType::Bang(_) => return false,
            },
            TypeExprKind::Pointer(x) | TypeExprKind::Shared(x) | TypeExprKind::Weak(x) => x,
            TypeExprKind::Result { err: Some(e), .. } => e,
            // `T!` ends in `!`. A legacy `fn(A)!` is converted to `(fc(A))!`, a `Result` in
            // both syntaxes, so that parses back too.
            TypeExprKind::Result { err: None, .. } => return false,
            TypeExprKind::Path { .. }
            | TypeExprKind::Tuple(_)
            | TypeExprKind::Optional(_)
            | TypeExprKind::Array { .. }
            | TypeExprKind::Error => return false,
        };
    }
}

/// `fc`, or the legacy `fn`. They never mix: in `Current` every `fn` has been
/// turned into `fc` already, and in `Legacy` `fc` is an ordinary name.
fn is_fc(t: &Tok) -> bool {
    matches!(t, Tok::Kw(Kw::Fn | Kw::Fc))
}

/// Optimizer hints allowed on functions (spec Appendix D).
const HINTS: &[&str] = &["inline", "noinline", "cold"];

type PResult<T> = Result<T, ()>;

static EOF: Tok = Tok::Eof;

/// What `spawn` desugars to; see `spawn_expr`.
pub const SPAWN: &str = "$spawn";

/// The variable holding the tasks of a `group`, and the function that creates
/// it; see `group_expr`.
pub const GROUP: &str = "$group";
/// Same for the threads of a `thread.scope`; see `scoped`.
pub const SCOPE: &str = "$scope";
pub const NEW_GROUP: &str = "$new_group";

/// Helper called by a desugared `select`, where it isn't a method; see `select_expr`.
pub const ARM: &str = "$arm";
pub const SELECT: &str = "$select";
pub const SENT: &str = "$sent";

/// Types available without an import (spec §29).
pub const CHANNELS: [&str; 3] = ["Channel", "Sender", "Receiver"];

/// Under which names the module can reach `std.thread` and its `scope` function, going by its
/// imports: `import std.thread`, `... as t`, `import std.{thread}`, `import std.thread.{scope}`.
fn names_of_threads(toks: &[Token]) -> (Vec<String>, Vec<String>) {
    let (mut threads, mut scopes) = (Vec::new(), Vec::new());
    for (i, t) in toks.iter().enumerate() {
        if t.tok != Tok::Kw(Kw::Import) {
            continue;
        }
        let at = |k: usize| toks.get(i + k).map(|t| &t.tok);
        let is = |k: usize, name: &str| matches!(at(k), Some(Tok::Ident(n)) if n == name);
        if !(is(1, "std") && at(2) == Some(&Tok::Dot)) {
            continue;
        }
        let has = |from: usize, name: &str| {
            let names = toks[i + from..].iter().take_while(|t| t.tok != Tok::RBrace);
            names
                .into_iter()
                .any(|t| matches!(&t.tok, Tok::Ident(n) if n == name))
        };
        if at(3) == Some(&Tok::LBrace) && has(4, "thread") {
            threads.push("thread".to_string());
        } else if is(3, "thread") && at(4) == Some(&Tok::Dot) {
            if at(5) == Some(&Tok::LBrace) && has(6, "scope") {
                scopes.push("scope".to_string());
            }
        } else if is(3, "thread") {
            threads.push(match (at(4), at(5)) {
                (Some(Tok::Kw(Kw::As)), Some(Tok::Ident(n))) => n.clone(),
                _ => "thread".to_string(),
            });
        }
    }
    (threads, scopes)
}

/// Whether the module uses `signals` from `std.proc`, by `import std.proc.{signals}` or
/// through its name for `std.proc`. A field or variable called `signals` doesn't count.
fn uses_signals(toks: &[Token]) -> bool {
    let mut procs = Vec::new();
    for (i, t) in toks.iter().enumerate() {
        let at = |k: usize| toks.get(i + k).map(|t| &t.tok);
        let is = |k: usize, name: &str| matches!(at(k), Some(Tok::Ident(n)) if n == name);
        if t.tok != Tok::Kw(Kw::Import) || !is(1, "std") || at(2) != Some(&Tok::Dot) {
            continue;
        }
        let rest = toks[(i + 3).min(toks.len())..].iter();
        let mut names = rest.take_while(|t| t.tok != Tok::RBrace);
        let mut has = |name: &str| names.any(|t| matches!(&t.tok, Tok::Ident(n) if n == name));
        match (at(3), at(4), at(5)) {
            (Some(Tok::LBrace), ..) if has("proc") => procs.push("proc"),
            _ if !is(3, "proc") => {}
            (_, Some(Tok::Dot), Some(Tok::LBrace)) if has("signals") => return true,
            (_, Some(Tok::Dot), _) if is(5, "signals") => return true,
            (_, Some(Tok::Kw(Kw::As)), Some(Tok::Ident(n))) => procs.push(n),
            _ => procs.push("proc"),
        }
    }
    procs.iter().any(|p| lexer::has_path(toks, p, "signals"))
}

/// The task and channel types available without an import, one bit each.
fn tasky(name: &str) -> u8 {
    if name == "Task" {
        return 1;
    }
    let i = CHANNELS.iter().position(|c| *c == name);
    i.map_or(0, |i| 2 << i)
}

/// Which of the [`tasky`] names the module redefines. Its own declarations and
/// imports take precedence (`Collector::scopes` in zex_check); the names it doesn't
/// redefine still refer to the library.
fn declared(m: &Module) -> u8 {
    let of = |n: &Ident| tasky(&n.name);
    let bits = m.items.iter().map(|i| match &i.kind {
        ItemKind::Type(t) => of(&t.name),
        ItemKind::Interface(t) => of(&t.name),
        ItemKind::Fn(f) => of(&f.name),
        ItemKind::Const(c) => of(&c.name),
        ItemKind::Static(c) => of(&c.name),
        ItemKind::Import(imp) => match &imp.kind {
            ImportKind::Names(ns) => ns.iter().fold(0, |b, n| b | of(n)),
            ImportKind::Alias(n) => of(n),
            ImportKind::Plain => imp.path.last().map_or(0, of),
        },
        _ => 0,
    });
    bits.fold(0, |a, b| a | b)
}

/// The calls a `select` can wait on.
const WAITS: &str = "`ch.recv()`, `ch.send(...)` or `t.wait()`";

/// What a `select` arm waits for, once we know it's one of `WAITS`.
enum SelOp {
    Recv,
    /// `own` on a variable: it keeps its value until this arm is chosen.
    SendOwn,
    Send,
    Wait,
}

struct SelArm {
    name: Option<Ident>,
    op: SelOp,
    /// The complete call
    call: Expr,
    body: Expr,
    span: Span,
}

/// The arms of a `select` in source order, for `Extras::keep_all`.
fn as_written(arms: Vec<SelArm>, other: Option<(Option<Expr>, Expr)>) -> Vec<SelectArm> {
    let mut all: Vec<SelectArm> = arms
        .into_iter()
        .map(|a| SelectArm {
            kind: SelectArmKind::Recv {
                name: a.name,
                expr: a.call,
            },
            body: a.body,
            span: a.span,
        })
        .collect();
    if let Some((time, body)) = other {
        // Excludes the word `after` or `else`.
        let span = time.as_ref().map_or(body.span, |d| d.span.to(body.span));
        all.push(SelectArm {
            kind: time.map_or(SelectArmKind::Else, SelectArmKind::After),
            body,
            span,
        });
    }
    all.sort_by_key(|a| a.span.lo);
    all
}

/// Whether the expression consists only of literals. Such an argument of `spawn`
/// stays in place, so that its type is inferred from the parameter.
fn is_constant(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Duration(_)
        | ExprKind::Size(_)
        | ExprKind::Char(_)
        | ExprKind::Bool(_)
        | ExprKind::None => true,
        ExprKind::Str(parts) => parts.iter().all(|p| matches!(p, StrPart::Text(_))),
        ExprKind::Unary { expr, .. } => is_constant(expr),
        ExprKind::List(xs) => xs.iter().all(|x| is_constant(&x.expr)),
        ExprKind::Tuple(xs) => xs.iter().all(|x| is_constant(&x.expr)),
        _ => false,
    }
}

/// Whether the expression is a variable or a field of one.
fn is_variable(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Name(_) | ExprKind::SelfValue => true,
        ExprKind::Field { base, .. } => is_variable(base),
        _ => false,
    }
}

struct Undo {
    idx: usize,
    orig: Token,
}

struct Checkpoint {
    pos: usize,
    undo_len: usize,
    diags_len: usize,
    modes: Vec<bool>,
    no_struct: bool,
    last_end: u32,
    last_err_idx: Option<usize>,
    eof_reported: bool,
    depth: u32,
    long_len: usize,
    parens: usize,
}

struct Parser<'a> {
    toks: Vec<Token>,
    pos: usize,
    src: &'a str,
    file: FileId,
    next_id: &'a mut u32,
    diags: &'a mut Diags,
    /// Stack of newline modes; `true` means newlines are significant.
    modes: Vec<bool>,
    /// In the condition of `if`, `loop` or `match`, where `{` ends the expression.
    no_struct: bool,
    /// Raw index of the one token where a jump (`return`, `fail`, `break`, `continue`) is allowed.
    jump_ok: usize,
    depth: u32,
    /// Current nesting of `else if` (see `limits::CHAIN`).
    elses: u32,
    undo: Vec<Undo>,
    /// Number of tokens read more than once (see `limits::READ_AGAIN`).
    again: u64,
    /// Height of the tallest expression parsed so far within the current one
    /// (see `limits::CHAIN`).
    tall: u32,
    last_end: u32,
    last_err_idx: Option<usize>,
    eof_reported: bool,
    /// Build settings for evaluating `@if` and `const if`.
    cfg: BuildCfg,
    /// We're directly in the body of a `group`, as opposed to in a function
    /// written inside it.
    in_group: bool,
    /// Same for the closure of a `thread.scope`.
    in_scope: bool,
    /// The next closure belongs to a `thread.scope`.
    scope_next: bool,
    /// The module's names for `std.thread` and `thread.scope`.
    threads: Vec<String>,
    scopes: Vec<String>,
    /// Closures of `thread.scope` threads that were written `own fc`.
    own_threads: Vec<NodeId>,
    /// We've seen a `spawn`, `group`, `select` or `thread.scope`.
    tasks: bool,
    /// The [`tasky`] names used so far, not counting type parameters with the same name.
    tasky: u8,
    /// The [`tasky`] names that are type parameters in this scope.
    params: u8,
    /// The dialect of the file.
    dialect: Dialect,
    /// Long forms (`List<T>`, `Map<K, V>`) found in type positions so far.
    long: Vec<LongForm>,
    /// The type being parsed follows the `:` of a signature and starts with `{`.
    sig_map: bool,
    /// Set while parsing the guard of a match arm: the depth of `modes` where it started.
    guard_top: Option<usize>,
    /// Set while parsing the type of a cast at the top level of a guard: the depth of
    /// `modes` there. At that depth, a `->` after a function type belongs to the arm.
    guard_cast: Option<usize>,
    /// `Extras::keep_all`
    keep_all: bool,
    extras: Option<&'a mut Extras>,
}

#[derive(Clone, Copy)]
enum OpKind {
    Bin(BinOp),
    Range(bool),
    Else,
}

fn binop_info(t: &Tok) -> Option<(OpKind, u8)> {
    use BinOp::*;
    Some(match t {
        Tok::OrOr => (OpKind::Bin(Or), 1),
        Tok::AndAnd => (OpKind::Bin(And), 2),
        Tok::EqEq => (OpKind::Bin(Eq), 3),
        Tok::Ne => (OpKind::Bin(Ne), 3),
        Tok::Lt => (OpKind::Bin(Lt), 3),
        Tok::Le => (OpKind::Bin(Le), 3),
        Tok::Gt => (OpKind::Bin(Gt), 3),
        Tok::Ge => (OpKind::Bin(Ge), 3),
        Tok::Kw(Kw::In) => (OpKind::Bin(In), 3),
        Tok::NotIn => (OpKind::Bin(NotIn), 3),
        Tok::Kw(Kw::Else) => (OpKind::Else, 4),
        Tok::DotDot => (OpKind::Range(false), 5),
        Tok::DotDotEq => (OpKind::Range(true), 5),
        Tok::Pipe => (OpKind::Bin(BitOr), 6),
        Tok::Caret => (OpKind::Bin(BitXor), 7),
        Tok::Amp => (OpKind::Bin(BitAnd), 8),
        Tok::Shl => (OpKind::Bin(Shl), 9),
        Tok::Shr => (OpKind::Bin(Shr), 9),
        Tok::Plus => (OpKind::Bin(Add), 10),
        Tok::Minus => (OpKind::Bin(Sub), 10),
        Tok::Star => (OpKind::Bin(Mul), 11),
        Tok::Slash => (OpKind::Bin(Div), 11),
        Tok::Percent => (OpKind::Bin(Rem), 11),
        _ => return None,
    })
}

fn assign_op(t: &Tok) -> Option<AssignOp> {
    Some(match t {
        Tok::Assign => AssignOp::Assign,
        Tok::PlusEq => AssignOp::Add,
        Tok::MinusEq => AssignOp::Sub,
        Tok::StarEq => AssignOp::Mul,
        Tok::SlashEq => AssignOp::Div,
        Tok::PercentEq => AssignOp::Rem,
        Tok::AmpEq => AssignOp::BitAnd,
        Tok::PipeEq => AssignOp::BitOr,
        Tok::CaretEq => AssignOp::BitXor,
        Tok::ShlEq => AssignOp::Shl,
        Tok::ShrEq => AssignOp::Shr,
        _ => return None,
    })
}

/// Tokens after which a newline doesn't end the statement (spec §1.2, rule 2). `>`
/// and `>>` are left to the binary operator loop.
fn continues(t: &Tok) -> bool {
    matches!(
        t,
        Tok::Comma
            | Tok::Assign
            | Tok::Arrow
            | Tok::FatArrow
            | Tok::Dot
            | Tok::QDot
            | Tok::LParen
            | Tok::LBracket
            | Tok::LBrace
            | Tok::Colon
            | Tok::OrOr
            | Tok::AndAnd
            | Tok::EqEq
            | Tok::Ne
            | Tok::Lt
            | Tok::Le
            | Tok::Ge
            | Tok::NotIn
            | Tok::DotDot
            | Tok::DotDotEq
            | Tok::Pipe
            | Tok::Caret
            | Tok::Amp
            | Tok::Shl
            | Tok::Plus
            | Tok::Minus
            | Tok::Star
            | Tok::Slash
            | Tok::Percent
            | Tok::Kw(Kw::Else)
            | Tok::Kw(Kw::In)
            | Tok::PlusEq
            | Tok::MinusEq
            | Tok::StarEq
            | Tok::SlashEq
            | Tok::PercentEq
            | Tok::AmpEq
            | Tok::PipeEq
            | Tok::CaretEq
            | Tok::ShlEq
            | Tok::ShrEq
    )
}

/// Tokens that can start a type on the same line, for what follows the `!` in `T ! E`.
fn starts_type(t: &Tok) -> bool {
    matches!(
        t,
        Tok::Ident(_)
            | Tok::LParen
            | Tok::LBracket
            | Tok::Star
            | Tok::Kw(Kw::Fn)
            | Tok::Kw(Kw::Fc)
            | Tok::Kw(Kw::Shared)
            | Tok::Kw(Kw::Weak)
            | Tok::Kw(Kw::Extern)
    )
}

impl<'a> Parser<'a> {
    fn new(
        toks: Vec<Token>,
        src: &'a str,
        file: FileId,
        next_id: &'a mut u32,
        diags: &'a mut Diags,
        significant: bool,
    ) -> Parser<'a> {
        Parser {
            toks,
            pos: 0,
            src,
            file,
            next_id,
            diags,
            modes: vec![significant],
            no_struct: false,
            jump_ok: usize::MAX,
            depth: 0,
            elses: 0,
            undo: Vec::new(),
            again: 0,
            tall: 0,
            last_end: 0,
            last_err_idx: None,
            eof_reported: false,
            cfg: BuildCfg::default(),
            in_group: false,
            in_scope: false,
            scope_next: false,
            threads: Vec::new(),
            scopes: Vec::new(),
            own_threads: Vec::new(),
            tasks: false,
            tasky: 0,
            params: 0,
            dialect: Dialect::Current,
            long: Vec::new(),
            sig_map: false,
            guard_top: None,
            guard_cast: None,
            keep_all: false,
            extras: None,
        }
    }

    // ---- tokens

    fn id(&mut self) -> NodeId {
        let i = *self.next_id;
        *self.next_id += 1;
        NodeId(i)
    }

    fn significant(&self) -> bool {
        *self.modes.last().unwrap_or(&true)
    }

    /// Index of the current token, past any newlines that don't count.
    fn idx(&self) -> usize {
        self.skip_from(self.pos)
    }

    /// Index of the first token at or after raw index `i`, skipping newlines that don't
    /// count (spec §1.2, rules 1 and 3).
    fn skip_from(&self, mut i: usize) -> usize {
        let last = self.toks.len() - 1;
        while i < last && self.toks[i].tok == Tok::Newline {
            if !self.significant() {
                i += 1;
                continue;
            }
            match &self.toks[i + 1].tok {
                // In a `select`, `else ->` is an arm of its own.
                Tok::Kw(Kw::Else) if matches!(self.toks.get(i + 2), Some(t) if t.tok == Tok::Arrow) => {
                    break
                }
                Tok::Dot | Tok::QDot | Tok::Kw(Kw::Else) => i += 1,
                _ => break,
            }
        }
        i
    }

    fn peek(&self) -> &Tok {
        &self.toks[self.idx()].tok
    }

    fn peek_span(&self) -> Span {
        self.toks[self.idx()].span
    }

    /// The token after the current one, as [`Parser::peek`] would return it
    /// after a [`Parser::bump`]. Newlines that don't count are skipped
    /// (spec §1.2), so inside `(...)` an `own` and `fn` on separate lines
    /// are seen as `own fn`.
    ///
    /// Newlines after the current token are judged by the current mode, which is also
    /// the next token's mode only if the current token isn't a closing bracket. So
    /// never call this at `)`, `]` or `}`: after a `)` in a block it would skip the
    /// newline that ends the statement.
    fn peek2(&self) -> &Tok {
        let i = self.idx();
        let t = &self.toks[i].tok;
        debug_assert!(
            !matches!(t, Tok::RParen | Tok::RBracket | Tok::RBrace),
            "peek2 at a closing bracket"
        );
        if *t == Tok::Eof {
            return &EOF;
        }
        let mut j = i + 1;
        if continues(t) {
            while j < self.toks.len() - 1 && self.toks[j].tok == Tok::Newline {
                j += 1;
            }
        }
        self.toks
            .get(self.skip_from(j))
            .map(|t| &t.tok)
            .unwrap_or(&EOF)
    }

    /// Token at the raw position; doesn't skip newlines.
    fn raw(&self) -> &Tok {
        &self.toks[self.pos].tok
    }

    fn at(&self, t: &Tok) -> bool {
        self.peek() == t
    }

    fn at_kw(&self, k: Kw) -> bool {
        matches!(self.peek(), Tok::Kw(x) if *x == k)
    }

    fn bump(&mut self) -> Token {
        let i = self.idx();
        let t = self.toks[i].clone();
        if t.tok != Tok::Eof {
            self.pos = i + 1;
            self.last_end = t.span.hi;
        } else {
            self.pos = i;
        }
        if continues(&t.tok) {
            self.skip_newlines();
        }
        t
    }

    fn skip_newlines(&mut self) {
        while self.toks[self.pos].tok == Tok::Newline {
            self.pos += 1;
        }
    }

    fn eat(&mut self, t: &Tok) -> bool {
        if self.at(t) {
            self.bump();
            true
        } else {
            false
        }
    }

    fn eat_kw(&mut self, k: Kw) -> bool {
        if self.at_kw(k) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Expects `fc`, or `fn` in the legacy syntax.
    fn expect_fc(&mut self) -> PResult<Token> {
        if is_fc(self.peek()) {
            Ok(self.bump())
        } else {
            let want = match self.dialect {
                Dialect::Current => "`fc`",
                Dialect::Legacy => "`fn`",
            };
            self.unexpected(want);
            Err(())
        }
    }

    /// Span from `lo` to the end of the last token consumed.
    fn sp(&self, lo: Span) -> Span {
        Span::new(self.file, lo.lo, self.last_end.max(lo.lo))
    }

    // ---- errors

    /// Reports E0201 at the current token, but only once per position.
    fn unexpected(&mut self, expected: &str) {
        let i = self.idx();
        if self.last_err_idx == Some(i) {
            return;
        }
        let t = &self.toks[i];
        if t.tok == Tok::Eof {
            if self.eof_reported {
                return;
            }
            self.eof_reported = true;
            self.last_err_idx = Some(i);
            if let Some((open, text)) = self.unclosed_opener(i) {
                self.error("E0202", open, format!("this `{text}` is never closed"));
                return;
            }
        }
        self.last_err_idx = Some(i);
        let label = format!("expected {expected}, found {}", t.tok.describe());
        self.diags.error("E0201", t.span, label);
    }

    /// The innermost opening delimiter before `end` that is never closed.
    fn unclosed_opener(&self, end: usize) -> Option<(Span, &'static str)> {
        let mut stack: Vec<(Span, &'static str)> = Vec::new();
        for t in &self.toks[..end] {
            match t.tok {
                Tok::LParen => stack.push((t.span, "(")),
                Tok::LBracket => stack.push((t.span, "[")),
                Tok::LBrace => stack.push((t.span, "{")),
                Tok::RParen | Tok::RBracket | Tok::RBrace => {
                    stack.pop();
                }
                _ => {}
            }
        }
        stack.pop()
    }

    fn error(&mut self, code: &'static str, span: Span, label: impl Into<String>) {
        self.diags.error(code, span, label);
    }

    fn expect(&mut self, t: Tok) -> PResult<Token> {
        if self.at(&t) {
            Ok(self.bump())
        } else {
            self.unexpected(&format!("`{}`", t.punct()));
            Err(())
        }
    }

    /// Expects a closing delimiter. At end of file, reports E0202 at the opening one.
    fn expect_close(&mut self, t: Tok, open: Span) -> PResult<Token> {
        // Newlines before a closing delimiter are never significant.
        self.skip_newlines();
        if self.at(&t) {
            return Ok(self.bump());
        }
        if self.at(&Tok::Eof) {
            if !self.eof_reported {
                self.eof_reported = true;
                self.last_err_idx = Some(self.idx());
                let open_text = match t {
                    Tok::RParen => "(",
                    Tok::RBracket => "[",
                    _ => "{",
                };
                self.error("E0202", open, format!("this `{open_text}` is never closed"));
            }
        } else {
            self.unexpected(&format!("`{}`", t.punct()));
        }
        Err(())
    }

    fn ident(&mut self) -> PResult<Ident> {
        if let Tok::Ident(name) = self.peek() {
            let name = name.clone();
            let t = self.bump();
            Ok(Ident { name, span: t.span })
        } else {
            self.unexpected("identifier");
            Err(())
        }
    }

    fn enter(&mut self) -> PResult<()> {
        if self.depth >= limits::NESTING {
            return self.too_deep("nesting is too deep here");
        }
        self.depth += 1;
        Ok(())
    }

    fn too_deep(&mut self, what: &str) -> PResult<()> {
        let i = self.idx();
        if self.last_err_idx != Some(usize::MAX) {
            self.last_err_idx = Some(usize::MAX);
            let span = self.toks[i].span;
            self.error("E0210", span, what);
        }
        Err(())
    }

    fn leave(&mut self) {
        self.depth -= 1;
    }

    fn checkpoint(&self) -> Checkpoint {
        Checkpoint {
            pos: self.pos,
            undo_len: self.undo.len(),
            diags_len: self.diags.list().len(),
            modes: self.modes.clone(),
            no_struct: self.no_struct,
            last_end: self.last_end,
            last_err_idx: self.last_err_idx,
            eof_reported: self.eof_reported,
            depth: self.depth,
            long_len: self.long.len(),
            parens: self.extras.as_ref().map_or(0, |x| x.parens.len()),
        }
    }

    fn restore(&mut self, cp: Checkpoint) {
        while self.undo.len() > cp.undo_len {
            let u = self.undo.pop().expect("undo entry");
            self.toks[u.idx] = u.orig;
        }
        // Track re-reading: each nested retry doubles it.
        self.again += (self.pos - cp.pos) as u64;
        self.pos = cp.pos;
        self.diags.truncate(cp.diags_len);
        self.modes = cp.modes;
        self.no_struct = cp.no_struct;
        self.last_end = cp.last_end;
        self.last_err_idx = cp.last_err_idx;
        self.eof_reported = cp.eof_reported;
        self.depth = cp.depth;
        self.long.truncate(cp.long_len);
        if let Some(x) = &mut self.extras {
            x.parens.truncate(cp.parens);
        }
    }

    /// Expects the `>` that closes a generic list, splitting `>>`, `>=` and `>>=` if needed.
    fn expect_gt(&mut self) -> PResult<()> {
        let i = self.idx();
        let t = self.toks[i].clone();
        let (lo, hi) = (t.span.lo, t.span.hi);
        let rest = match t.tok {
            Tok::Gt => {
                self.pos = i + 1;
                self.last_end = hi;
                return Ok(());
            }
            Tok::Shr => Tok::Gt,
            Tok::Ge => Tok::Assign,
            Tok::ShrEq => Tok::Ge,
            _ => {
                self.unexpected("`>`");
                return Err(());
            }
        };
        // Consume the first `>` and leave the rest.
        self.toks[i] = Token {
            tok: rest,
            span: Span::new(self.file, lo + 1, hi),
        };
        self.undo.push(Undo { idx: i, orig: t });
        self.pos = i;
        self.last_end = lo + 1;
        Ok(())
    }

    /// Error recovery: skips to the end of the current statement or declaration. `base`
    /// is the height of the mode stack in the enclosing block.
    fn recover(&mut self, base: usize) {
        let mut depth = self.modes.len().saturating_sub(base) as i64;
        self.modes.truncate(base);
        self.no_struct = false;
        loop {
            match self.toks[self.pos].tok {
                Tok::Eof => return,
                Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
                Tok::RParen | Tok::RBracket => {
                    if depth > 0 {
                        depth -= 1;
                    }
                }
                Tok::RBrace => {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                }
                Tok::Newline | Tok::Semi if depth == 0 => return,
                _ => {}
            }
            self.pos += 1;
        }
    }

    /// Skips newlines and `;` between statements.
    fn skip_separators(&mut self) {
        loop {
            if *self.raw() == Tok::Newline {
                self.pos += 1;
            } else if self.at(&Tok::Semi) {
                self.bump();
            } else {
                break;
            }
        }
    }

    /// After a statement, requires a newline, `;`, `}` or end of file.
    fn stmt_end(&mut self, base: usize) {
        match self.peek() {
            Tok::Newline | Tok::Semi | Tok::RBrace | Tok::Eof => {}
            _ => {
                let i = self.idx();
                if self.last_err_idx != Some(i) {
                    self.last_err_idx = Some(i);
                    let t = &self.toks[i];
                    let label = format!("expected end of statement, found {}", t.tok.describe());
                    let span = t.span;
                    self.error("E0209", span, label);
                }
                self.recover(base);
            }
        }
    }

    // ---- module

    fn module(&mut self) -> Module {
        let mut items = Vec::new();
        let base = self.modes.len();
        loop {
            self.skip_separators();
            match self.peek() {
                Tok::Eof => break,
                Tok::RBrace | Tok::RParen | Tok::RBracket => {
                    self.unexpected("a declaration");
                    self.bump();
                    continue;
                }
                _ => {}
            }
            self.params = 0;
            match self.item() {
                Ok(its) => {
                    for it in its {
                        let what = match it.kind {
                            ItemKind::Fn(_)
                            | ItemKind::Type(_)
                            | ItemKind::Import(_)
                            | ItemKind::Static(_) => None,
                            ItemKind::Const(_) => Some("a `const`"),
                            ItemKind::Interface(_) => Some("an interface"),
                            ItemKind::Test(_) => Some("a test"),
                            _ => Some("this declaration"),
                        };
                        if self.if_holds(&it.annotations, what) {
                            items.push(it);
                        }
                    }
                    self.stmt_end(base);
                }
                Err(()) => self.recover(base),
            }
            // Recovery stops at a stray `}`, which the next iteration consumes.
        }
        Module {
            file: self.file,
            items,
            code: 0,
            tasks: false,
            signals: false,
            own_threads: Vec::new(),
        }
    }

    fn annotations(&mut self) -> PResult<Vec<Annotation>> {
        let mut out = Vec::new();
        while self.at(&Tok::At) {
            let lo = self.bump().span;
            let first = if self.at_kw(Kw::If) {
                let t = self.bump();
                Ident {
                    name: "if".into(),
                    span: t.span,
                }
            } else {
                self.ident()?
            };
            let mut path = vec![first];
            while self.at(&Tok::Dot) && matches!(self.peek2(), Tok::Ident(_)) {
                self.bump();
                path.push(self.ident()?);
            }
            let args = if self.at(&Tok::LParen) {
                Some(self.call_args()?)
            } else {
                None
            };
            let id = self.id();
            out.push(Annotation {
                id,
                path,
                args,
                span: self.sp(lo),
            });
            self.skip_newlines();
        }
        Ok(out)
    }

    /// Validates annotations against the table in `annots`: E0744
    /// for one reserved to `lib/` or one that makes no sense here,
    /// W0001 for one with no effect. `what` describes the place
    /// `on` in messages.
    fn warn_annotations(&mut self, anns: &[Annotation], what: &str, on: On) {
        for (i, a) in anns.iter().enumerate() {
            let name: Vec<&str> = a.path.iter().map(|p| p.name.as_str()).collect();
            let name = name.join(".");
            if name == "if" {
                continue;
            }
            let Some(row) = annots::row(&name).filter(|_| a.path.len() == 1) else {
                self.diags.warning(
                    "W0001",
                    a.span,
                    format!("annotation `@{name}` is not known, and has no effect"),
                );
                continue;
            };
            if row.who == Who::Lib && !self.cfg.lib {
                self.diags.push(
                    Diagnostic::error(
                        "E0744",
                        a.span,
                        format!("only the library in `lib/` may write `@{name}`"),
                    )
                    .with_help(
                        "the compiler would take it on trust, without a check: leave it out",
                    ),
                );
                continue;
            }
            if !row.now {
                self.diags.warning(
                    "W0001",
                    a.span,
                    format!("annotation `@{name}` has no effect in this version"),
                );
                continue;
            }
            if !row.on.contains(&on) {
                self.error(
                    "E0744",
                    a.span,
                    format!("`@{name}` cannot stand before {what}"),
                );
                continue;
            }
            if HINTS.contains(&name.as_str()) && a.args.is_some() {
                self.error("E0744", a.span, format!("`@{name}` takes no arguments"));
            }
            if name == "inline" && anns.iter().any(|b| b.is("noinline") || b.is("cold")) {
                self.error(
                    "E0744",
                    a.span,
                    "`@inline` is the opposite of `@noinline` and `@cold`",
                );
            }
            if anns[..i]
                .iter()
                .any(|b| b.path.len() == 1 && b.path[0].name == name)
            {
                self.error("E0744", a.span, format!("`@{name}` is written twice"));
            }
        }
    }

    /// Evaluates the `@if` conditions among `anns` (spec §25.3). `what` is set for
    /// declarations that can't have an `@if`: that's E0437, and the declaration is kept.
    fn if_holds(&mut self, anns: &[Annotation], what: Option<&str>) -> bool {
        if self.keep_all {
            return true;
        }
        let mut keep = true;
        for a in anns {
            if !(a.path.len() == 1 && a.path[0].name == "if") {
                continue;
            }
            if let Some(w) = what {
                self.error("E0437", a.span, format!("`@if` cannot stand before {w}"));
                continue;
            }
            let cond = match a.args.as_deref() {
                Some([arg]) if arg.name.is_none() && arg.value.mode == UseMode::Plain => {
                    &arg.value.expr
                }
                _ => {
                    self.diags.push(
                        Diagnostic::error("E0437", a.span, "`@if` takes one condition")
                            .with_help("write `@if(build.os == \"linux\")`"),
                    );
                    continue;
                }
            };
            match eval_cond(cond, &self.cfg) {
                Ok(b) => keep &= b,
                Err((span, msg, help)) => {
                    self.diags
                        .push(Diagnostic::error("E0437", span, msg).with_help(help));
                }
            }
        }
        keep
    }

    fn item(&mut self) -> PResult<Vec<Item>> {
        let lo = self.peek_span();
        let annotations = self.annotations()?;
        let pub_span = self.peek_span();
        let is_pub = self.eat_kw(Kw::Pub);
        let t = self.peek().clone();
        // Only look at the second token after a keyword or name; `peek2` must not be
        // called at a closing bracket.
        let t2 = match t {
            Tok::Kw(_) | Tok::Ident(_) => self.peek2().clone(),
            _ => Tok::Eof,
        };
        let lang = self.cfg.lib && annotations.iter().any(|a| a.is("lang"));
        let kind = match t {
            Tok::Kw(Kw::Import) => ItemKind::Import(self.import()?),
            Tok::Kw(Kw::Const) => match t2 {
                Tok::Kw(Kw::Fn | Kw::Fc) => {
                    self.error(
                        "E0904",
                        self.peek_span(),
                        "`const fc` is not supported in this version",
                    );
                    return Err(());
                }
                Tok::Ident(ref s) if s == "assert" => {
                    self.error(
                        "E0904",
                        self.peek_span(),
                        "`const assert` is not supported in this version",
                    );
                    return Err(());
                }
                _ => ItemKind::Const(self.const_decl()?),
            },
            Tok::Kw(Kw::Fn | Kw::Fc) => {
                ItemKind::Fn(self.fn_decl(Vec::new(), is_pub, FnQual::Plain, !lang)?)
            }
            Tok::Kw(Kw::Type) => ItemKind::Type(self.type_decl()?),
            Tok::Kw(Kw::Interface) => ItemKind::Interface(self.interface_decl()?),
            Tok::Kw(Kw::Unsafe) if t2 == Tok::Kw(Kw::Interface) => {
                self.unsafe_kw(false);
                let mut i = self.interface_decl()?;
                i.is_unsafe = true;
                ItemKind::Interface(i)
            }
            Tok::Ident(ref s) if s == "test" && matches!(t2, Tok::Str(_)) => {
                if is_pub {
                    self.error("E0201", pub_span, "`pub` is not allowed before `test`");
                }
                ItemKind::Test(self.test_decl()?)
            }
            Tok::Ident(ref s) if s == "view" && t2 == Tok::Kw(Kw::Type) => {
                self.bump();
                let mut t = self.type_decl()?;
                t.is_view = true;
                ItemKind::Type(t)
            }
            Tok::Ident(ref s) if s == "annotation" && matches!(t2, Tok::Ident(_)) => {
                self.error(
                    "E0902",
                    self.peek_span(),
                    "annotation declarations are not supported in this version",
                );
                return Err(());
            }
            Tok::Kw(Kw::Unsafe) if is_fc(&t2) => {
                self.unsafe_kw(false);
                ItemKind::Fn(self.fn_decl(Vec::new(), is_pub, FnQual::Unsafe, !lang)?)
            }
            Tok::Kw(Kw::Extern) => return self.extern_decl(lo, annotations, is_pub),
            Tok::Kw(Kw::Static) => ItemKind::Static(self.static_decl()?),
            _ => {
                let i = self.idx();
                if self.last_err_idx != Some(i) {
                    self.last_err_idx = Some(i);
                    let t = &self.toks[i];
                    let label = format!("expected a declaration, found {}", t.tok.describe());
                    let span = t.span;
                    self.diags.push(
                        crate::diag::Diagnostic::error("E0206", span, label).with_help(
                            "statements belong inside a function; the program starts at `fc main()`",
                        ),
                    );
                }
                return Err(());
            }
        };
        let (what, on) = match &kind {
            ItemKind::Test(_) => ("a test", On::Test),
            ItemKind::Type(_) => ("a type", On::Type),
            ItemKind::Static(_) => ("a `static`", On::Static),
            ItemKind::Fn(_) => ("a Zex function", On::Fn),
            ItemKind::Const(_) => ("a `const`", On::Const),
            ItemKind::Interface(_) => ("an interface", On::Interface),
            ItemKind::Import(_) => ("an import", On::Import),
            _ => ("this declaration", On::Other),
        };
        self.warn_annotations(&annotations, what, on);
        let kind = match kind {
            ItemKind::Fn(mut f) => {
                f.annotations = annotations.clone();
                ItemKind::Fn(f)
            }
            k => k,
        };
        let id = self.id();
        Ok(vec![Item {
            id,
            annotations,
            is_pub,
            kind,
            span: self.sp(lo),
        }])
    }

    /// Rejects raw memory and C interop when building for the interpreter, which supports neither.
    fn native_only(&mut self, at: Span, what: &str) {
        if self.cfg.interp && !self.cfg.lib {
            self.error(
                "E0909",
                at,
                format!(
                    "the interpreter has no raw memory and no C: {what} needs a native program"
                ),
            );
        }
    }

    /// Handles the `unsafe` keyword before a block, function or interface.
    fn unsafe_kw(&mut self, block: bool) {
        let lo = self.bump().span;
        self.native_only(lo, "`unsafe`");
        if self.cfg.deny_unsafe {
            self.error(
                "E0746",
                lo,
                "this package sets `unsafe = \"deny\"` in zex.toml",
            );
        } else if block && self.cfg.strict && !self.safety_comment(lo) {
            self.diags.warning(
                "W0004",
                lo,
                "this `unsafe` block has no `// SAFETY:` comment",
            );
        }
    }

    /// Whether there's a comment with one of the `MARKS` on the same line as `at`, or in
    /// the comment lines directly above it (spec §22.1).
    fn safety_comment(&self, at: Span) -> bool {
        const MARKS: [&str; 2] = ["// SAFETY:", "// AN TOÀN VÌ:"];
        let start = self.src[..at.lo as usize].rfind('\n').map_or(0, |i| i + 1);
        let line = self.src[start..].lines().next().unwrap_or("");
        if MARKS.iter().any(|m| line.contains(m)) {
            return true;
        }
        for l in self.src[..start].lines().rev() {
            let l = l.trim_start();
            if !l.starts_with("//") {
                return false;
            }
            if MARKS.iter().any(|m| l.starts_with(m)) {
                return true;
            }
        }
        false
    }

    /// `extern "C" { ... }`, `extern "C" fc f(...)` and `extern "C" fc f(...) { ... }`
    /// (spec §23). Each declaration becomes an item of the module.
    fn extern_decl(
        &mut self,
        lo: Span,
        annotations: Vec<Annotation>,
        is_pub: bool,
    ) -> PResult<Vec<Item>> {
        let at = self.bump().span;
        self.native_only(at, "`extern`");
        let abi = self.peek_span();
        match self.peek().clone() {
            Tok::Str(ps) => {
                self.bump();
                let is_c = matches!(ps.as_slice(), [StrPiece::Text(t)] if t == "C");
                if !is_c {
                    self.error("E0743", abi, "the only calling convention is `\"C\"`");
                }
            }
            _ => {
                self.error("E0743", abi, "expected `extern \"C\"`");
                return Err(());
            }
        }
        let mut items = Vec::new();
        if self.at(&Tok::LBrace) {
            self.warn_annotations(&annotations, "an `extern` block", On::ExternBlock);
            if is_pub {
                self.error(
                    "E0201",
                    lo,
                    "`pub` is written before the declarations inside an `extern` block",
                );
            }
            let open = self.bump().span;
            self.modes.push(true);
            let base = self.modes.len();
            loop {
                self.skip_separators();
                if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                    break;
                }
                match self.extern_item(&annotations) {
                    Ok(it) => {
                        items.push(it);
                        self.stmt_end(base);
                    }
                    Err(()) => self.recover(base),
                }
            }
            self.modes.truncate(base - 1);
            self.expect_close(Tok::RBrace, open)?;
            let outer = annotations.len();
            if items.is_empty() {
                // An empty block still links its library.
                let id = self.id();
                items.push(Item {
                    id,
                    annotations,
                    is_pub: false,
                    kind: ItemKind::Link,
                    span: self.sp(lo),
                });
            }
            let span = self.sp(lo);
            if let Some(x) = &mut self.extras {
                x.externs.push(ExternBlock {
                    span,
                    open,
                    items: items.iter().map(|i| i.id).collect(),
                    annotations: outer,
                });
            }
        } else {
            items.push(self.extern_fn(lo, annotations, is_pub, true)?);
        }
        Ok(items)
    }

    /// A declaration in an `extern` block. `outer` holds the annotations of the block.
    fn extern_item(&mut self, outer: &[Annotation]) -> PResult<Item> {
        let lo = self.peek_span();
        let mut annotations = self.annotations()?;
        let is_pub = self.eat_kw(Kw::Pub);
        let mut it = if self.eat_kw(Kw::Type) {
            self.warn_annotations(&annotations, "a C type", On::CType);
            let name = self.ident()?;
            let id = self.id();
            Item {
                id,
                annotations: std::mem::take(&mut annotations),
                is_pub,
                kind: ItemKind::Type(TypeDecl {
                    name,
                    generics: Vec::new(),
                    is_view: false,
                    impls: Vec::new(),
                    body: TypeBody::Opaque,
                }),
                span: self.sp(lo),
            }
        } else {
            self.extern_fn(lo, annotations, is_pub, false)?
        };
        it.annotations.extend(outer.iter().cloned());
        Ok(it)
    }

    /// `fc f(...): T` with the C calling convention. Can have a body only outside a block.
    fn extern_fn(
        &mut self,
        lo: Span,
        annotations: Vec<Annotation>,
        is_pub: bool,
        body: bool,
    ) -> PResult<Item> {
        let anns = annotations.clone();
        let mut f = self.fn_decl(anns, is_pub, FnQual::Plain, false)?;
        f.is_extern = true;
        if f.body.is_some() && !body {
            self.error(
                "E0743",
                f.name.span,
                "a function in an `extern` block has no body; write `extern \"C\" fc` outside a block",
            );
        }
        let on = if f.body.is_some() {
            On::ExternBody
        } else {
            On::ExternFn
        };
        self.warn_annotations(&annotations, "this `extern` function", on);
        let id = self.id();
        Ok(Item {
            id,
            annotations,
            is_pub,
            kind: ItemKind::Fn(f),
            span: self.sp(lo),
        })
    }

    fn import(&mut self) -> PResult<Import> {
        self.bump();
        let mut path = vec![self.ident()?];
        let mut kind = ImportKind::Plain;
        while self.at(&Tok::Dot) {
            self.bump();
            if self.at(&Tok::LBrace) {
                let open = self.bump().span;
                self.modes.push(true);
                let mut names = Vec::new();
                loop {
                    if self.at(&Tok::RBrace) {
                        break;
                    }
                    names.push(self.ident()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.modes.pop();
                self.expect_close(Tok::RBrace, open)?;
                kind = ImportKind::Names(names);
                break;
            }
            path.push(self.ident()?);
        }
        if matches!(kind, ImportKind::Plain) && self.eat_kw(Kw::As) {
            kind = ImportKind::Alias(self.ident()?);
        }
        Ok(Import { path, kind })
    }

    fn const_decl(&mut self) -> PResult<ConstDecl> {
        self.bump();
        let name = self.ident()?;
        let ty = if self.eat(&Tok::Colon) {
            Some(self.ty()?)
        } else {
            None
        };
        self.expect(Tok::Assign)?;
        let value = self.expr()?;
        let id = self.id();
        Ok(ConstDecl {
            id,
            name,
            ty,
            value,
        })
    }

    /// `static [var] NAME: T = value` (spec §25.2)
    fn static_decl(&mut self) -> PResult<StaticDecl> {
        self.bump();
        let is_var = self.eat_kw(Kw::Var);
        let name = self.ident()?;
        self.expect(Tok::Colon)?;
        let ty = self.ty()?;
        self.expect(Tok::Assign)?;
        let value = self.expr()?;
        let id = self.id();
        Ok(StaticDecl {
            id,
            is_var,
            name,
            ty,
            value,
        })
    }

    fn test_decl(&mut self) -> PResult<TestDecl> {
        self.bump();
        let t = self.bump();
        let name_span = t.span;
        let mut name = String::new();
        if let Tok::Str(pieces) = t.tok {
            for p in pieces {
                match p {
                    StrPiece::Text(s) => name.push_str(&s),
                    StrPiece::Interp { span, .. } => {
                        self.error("E0213", span, "a test name cannot contain interpolation");
                    }
                }
            }
        }
        let body = self.block()?;
        Ok(TestDecl {
            name,
            name_span,
            body,
        })
    }

    fn generic_params(&mut self) -> PResult<Vec<GenericParam>> {
        let mut out = Vec::new();
        if !self.at(&Tok::Lt) {
            return Ok(out);
        }
        self.bump();
        loop {
            let lo = self.peek_span();
            let is_const = self.at_kw(Kw::Const);
            if is_const {
                self.bump();
            }
            let name = self.ident()?;
            self.params |= tasky(&name.name);
            let mut bounds = Vec::new();
            let mut const_ty = None;
            if self.eat(&Tok::Colon) {
                if is_const {
                    const_ty = Some(self.ty()?);
                } else {
                    bounds.push(self.ty()?);
                    while self.eat(&Tok::Plus) {
                        bounds.push(self.ty()?);
                    }
                }
            }
            let id = self.id();
            out.push(GenericParam {
                id,
                name,
                bounds,
                is_const,
                const_ty,
                span: self.sp(lo),
            });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.expect_gt()?;
        Ok(out)
    }

    /// `fc NAME [generics] ( params ) [: ret | ! E | !] [block]`.
    fn fn_decl(
        &mut self,
        annotations: Vec<Annotation>,
        is_pub: bool,
        qual: FnQual,
        body_required: bool,
    ) -> PResult<FnDecl> {
        let params = self.params;
        let f = self.fn_decl_in(annotations, is_pub, qual, body_required);
        self.params = params;
        f
    }

    fn fn_decl_in(
        &mut self,
        annotations: Vec<Annotation>,
        is_pub: bool,
        qual: FnQual,
        body_required: bool,
    ) -> PResult<FnDecl> {
        let lo = self.expect_fc()?.span;
        // `List<T>.in(a)` (spec §21.2) and `thread.spawn(f)` (spec §32.2).
        let name = if let (true, Tok::Kw(k @ (Kw::In | Kw::Spawn))) = (self.cfg.lib, self.peek()) {
            let name = k.as_str().to_string();
            let span = self.bump().span;
            Ident { name, span }
        } else {
            self.ident()?
        };
        let generics = self.generic_params()?;
        let open = self.expect(Tok::LParen)?.span;
        self.modes.push(false);
        let saved_ns = std::mem::replace(&mut self.no_struct, false);
        let mut params = Vec::new();
        let mut variadic = false;
        loop {
            if self.at(&Tok::RParen) {
                break;
            }
            if self.eat(&Tok::Ellipsis) {
                variadic = true;
                break;
            }
            params.push(self.param()?);
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.modes.pop();
        self.no_struct = saved_ns;
        self.expect_close(Tok::RParen, open)?;
        let ret = self.sig_ret()?;
        let body = if self.at(&Tok::LBrace) {
            Some(self.block()?)
        } else if body_required && !self.at(&Tok::Newline) {
            self.unexpected("`{`");
            return Err(());
        } else {
            None
        };
        let id = self.id();
        Ok(FnDecl {
            id,
            qual,
            is_pub,
            annotations,
            name,
            generics,
            params,
            ret,
            body,
            variadic,
            is_extern: false,
            span: self.sp(lo),
        })
    }

    /// The return part of a signature, after the `)` of a function, closure or function
    /// type: `: T` (where `T` may be `T!` or `T ! E`), `! E`, `!` or nothing. Legacy
    /// code has `-> T`, `-> ! E` and `-> !`. In the current syntax such a `->` is
    /// reported as E0219 and then parsed the legacy way.
    fn sig_ret(&mut self) -> PResult<Option<RetType>> {
        match self.dialect {
            Dialect::Legacy => {
                if self.eat(&Tok::Arrow) {
                    Ok(Some(self.ret_type()?))
                } else {
                    Ok(None)
                }
            }
            Dialect::Current => match self.peek() {
                Tok::Colon => {
                    self.bump();
                    // A `{` here starts either a map type or, if the type was forgotten, the body.
                    // `sig_map` lets the map type parser tell which.
                    self.sig_map = self.at(&Tok::LBrace);
                    let t = self.ty();
                    self.sig_map = false;
                    Ok(Some(RetType::Type(t?)))
                }
                Tok::Bang => Ok(Some(self.ret_type()?)),
                Tok::Arrow => {
                    let arrow = self.bump().span;
                    let help = if self.guard_cast == Some(self.modes.len()) {
                        // `_ if f as fc() -> 1`: the `->` of the arm follows the
                        // cast. We don't guess, it's an error, and the cast has to be
                        // put in parentheses.
                        "in a guard, write the cast to a function type in parentheses: \
                         `_ if (f as fc()) -> 1`"
                    } else if self.at(&Tok::Bang) {
                        "write `! E` (or `!`) right after `)`, without `->`: `fc f() ! E`"
                    } else {
                        "write `: T` right after `)`: `fc f(): int`"
                    };
                    self.diags.push(
                        Diagnostic::error(
                            "E0219",
                            arrow,
                            "`->` no longer stands before what a function gives back",
                        )
                        .with_help(help),
                    );
                    Ok(Some(self.ret_type()?))
                }
                _ => Ok(None),
            },
        }
    }

    /// What follows a `!` (or a legacy `->`): nothing for a plain `!`, an error type, or a type.
    fn ret_type(&mut self) -> PResult<RetType> {
        if self.at(&Tok::Bang) {
            let bang = self.bump().span;
            // `! E`, with the error type on the same line, means `: void ! E`. A `{` after `!`
            // always opens the body.
            if !starts_type(self.raw()) {
                return Ok(RetType::Bang(bang));
            }
            let err = self.err_type()?;
            let ok = TypeExpr {
                id: self.id(),
                kind: TypeExprKind::Path {
                    segs: vec![Ident {
                        name: "void".to_string(),
                        span: bang,
                    }],
                    args: Vec::new(),
                },
                span: bang,
            };
            let span = self.sp(bang);
            Ok(RetType::Type(TypeExpr {
                id: self.id(),
                kind: TypeExprKind::Result {
                    ok: Box::new(ok),
                    err: Some(Box::new(err)),
                },
                span,
            }))
        } else {
            Ok(RetType::Type(self.ty()?))
        }
    }

    fn param(&mut self) -> PResult<Param> {
        let lo = self.peek_span();
        let annotations = self.annotations()?;
        for a in &annotations {
            if a.path.len() == 1 && a.path[0].name == "if" {
                self.error("E0437", a.span, "`@if` cannot stand before a parameter");
            }
        }
        self.warn_annotations(&annotations, "a parameter", On::Param);
        let mode_span = self.peek_span();
        let mode = match self.peek() {
            Tok::Kw(Kw::Mut) => {
                self.bump();
                Some(Mode::Mut)
            }
            Tok::Kw(Kw::Own) => {
                self.bump();
                Some(Mode::Own)
            }
            Tok::Kw(Kw::Const) => {
                self.error(
                    "E0904",
                    mode_span,
                    "`const` parameters are not supported in this version",
                );
                self.bump();
                Some(Mode::Const)
            }
            _ => None,
        };
        let id = self.id();
        if self.at_kw(Kw::SelfValue) {
            let t = self.bump();
            if mode == Some(Mode::Const) {
                self.error("E0201", mode_span, "`self` cannot be `const`");
            }
            return Ok(Param {
                id,
                annotations,
                mode: mode.unwrap_or(Mode::Read),
                mode_span: mode.map(|_| mode_span),
                is_self: true,
                name: Ident {
                    name: "self".into(),
                    span: t.span,
                },
                ty: None,
                where_clause: None,
                default: None,
                span: self.sp(lo),
            });
        }
        let name = self.ident()?;
        self.expect(Tok::Colon)?;
        let ty = self.ty()?;
        let where_clause = if self.eat_kw(Kw::Where) {
            Some(self.expr()?)
        } else {
            None
        };
        let default = if self.eat(&Tok::Assign) {
            Some(self.expr()?)
        } else {
            None
        };
        Ok(Param {
            id,
            annotations,
            mode: mode.unwrap_or(Mode::Read),
            mode_span: mode.map(|_| mode_span),
            is_self: false,
            name,
            ty: Some(ty),
            where_clause,
            default,
            span: self.sp(lo),
        })
    }

    fn type_decl(&mut self) -> PResult<TypeDecl> {
        self.bump();
        let name = self.ident()?;
        let generics = self.generic_params()?;
        if self.eat(&Tok::Assign) {
            let ty = self.ty()?;
            let where_clause = if self.eat_kw(Kw::Where) {
                Some(self.expr()?)
            } else {
                None
            };
            return Ok(TypeDecl {
                name,
                generics,
                is_view: false,
                impls: Vec::new(),
                body: TypeBody::Alias { ty, where_clause },
            });
        }
        let mut impls = Vec::new();
        if self.eat(&Tok::Colon) {
            loop {
                let is_unsafe = self.at_kw(Kw::Unsafe);
                if is_unsafe {
                    self.unsafe_kw(false);
                }
                let ty = self.ty()?;
                impls.push(ImplRef { is_unsafe, ty });
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        let members = self.members()?;
        Ok(TypeDecl {
            name,
            generics,
            is_view: false,
            impls,
            body: TypeBody::Members(members),
        })
    }

    fn members(&mut self) -> PResult<Vec<Member>> {
        let open = self.expect(Tok::LBrace)?.span;
        self.modes.push(true);
        let base = self.modes.len();
        let mut members: Vec<Member> = Vec::new();
        let mut first_field: Option<Span> = None;
        let mut first_variant: Option<Span> = None;
        loop {
            self.skip_separators();
            if self.at(&Tok::RBrace) {
                break;
            }
            if self.at(&Tok::Eof) {
                break;
            }
            match self.member() {
                Ok(m) => {
                    match &m {
                        Member::Field(f) => {
                            if let Some(v) = first_variant {
                                self.mixed(f.span, v);
                            }
                            first_field.get_or_insert(f.span);
                        }
                        Member::Variant(v) => {
                            if let Some(f) = first_field {
                                self.mixed(v.span, f);
                            }
                            first_variant.get_or_insert(v.span);
                        }
                        Member::Method(_) => {}
                    }
                    let is_variant = matches!(m, Member::Variant(_));
                    let (anns, what) = match &m {
                        Member::Field(f) => (&f.annotations, None),
                        Member::Method(f) => (&f.annotations, None),
                        Member::Variant(v) => (&v.annotations, Some("a variant")),
                    };
                    let anns = anns.clone();
                    if self.if_holds(&anns, what) {
                        members.push(m);
                    }
                    if !(is_variant && self.at(&Tok::Pipe)) {
                        self.stmt_end(base);
                    }
                }
                Err(()) => self.recover(base),
            }
        }
        self.modes.truncate(base - 1);
        self.expect_close(Tok::RBrace, open)?;
        Ok(members)
    }

    fn mixed(&mut self, at: Span, _other: Span) {
        if self.diags.list().iter().any(|d| d.code == "E0205") {
            return;
        }
        self.error(
            "E0205",
            at,
            "a type holds either fields or variants, not both",
        );
    }

    fn member(&mut self) -> PResult<Member> {
        let lo = self.peek_span();
        let annotations = self.annotations()?;
        let method = match self.peek() {
            Tok::Kw(Kw::Fn | Kw::Fc) => true,
            Tok::Kw(Kw::Pub | Kw::Unsafe) => {
                let next = self.peek2();
                is_fc(next) || *next == Tok::Kw(Kw::Unsafe)
            }
            _ => false,
        };
        let on = if method {
            On::Method
        } else if self.at(&Tok::Pipe) {
            On::Variant
        } else {
            On::Field
        };
        self.warn_annotations(&annotations, "a member of a type", on);
        if self.at(&Tok::Pipe) {
            self.bump();
            let name = self.ident()?;
            let fields = if self.at(&Tok::LParen) {
                let open = self.bump().span;
                self.modes.push(false);
                let mut fields = Vec::new();
                loop {
                    if self.at(&Tok::RParen) {
                        break;
                    }
                    let flo = self.peek_span();
                    let fann = self.annotations()?;
                    self.warn_annotations(&fann, "a field", On::Field);
                    self.if_holds(&fann, Some("a field of a variant"));
                    let is_pub = self.eat_kw(Kw::Pub);
                    fields.push(self.field(fann, is_pub, flo)?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.modes.pop();
                self.expect_close(Tok::RParen, open)?;
                Some(fields)
            } else {
                None
            };
            let value = if self.eat(&Tok::Assign) {
                Some(self.expr()?)
            } else {
                None
            };
            let id = self.id();
            return Ok(Member::Variant(Variant {
                id,
                annotations,
                name,
                fields,
                value,
                span: self.sp(lo),
            }));
        }
        let is_pub = self.eat_kw(Kw::Pub);
        let lang = self.cfg.lib && annotations.iter().any(|a| a.is("lang"));
        match self.peek().clone() {
            Tok::Kw(Kw::Fn | Kw::Fc) => Ok(Member::Method(self.fn_decl(
                annotations,
                is_pub,
                FnQual::Plain,
                !lang,
            )?)),
            Tok::Kw(Kw::Const) if is_fc(self.peek2()) => {
                self.error(
                    "E0904",
                    self.peek_span(),
                    "`const fc` is not supported in this version",
                );
                Err(())
            }
            Tok::Kw(Kw::Unsafe) if is_fc(self.peek2()) => {
                self.unsafe_kw(false);
                Ok(Member::Method(self.fn_decl(
                    annotations,
                    is_pub,
                    FnQual::Unsafe,
                    !lang,
                )?))
            }
            Tok::Ident(_) => Ok(Member::Field(self.field(annotations, is_pub, lo)?)),
            Tok::Kw(k @ (Kw::Mut | Kw::Own)) if matches!(self.peek2(), Tok::Ident(_)) => {
                self.bump();
                let mut f = self.field(annotations, is_pub, lo)?;
                f.mode = if k == Kw::Mut { Mode::Mut } else { Mode::Own };
                Ok(Member::Field(f))
            }
            _ => {
                self.unexpected("a field, a variant `| Name` or `fc`");
                Err(())
            }
        }
    }

    fn field(&mut self, annotations: Vec<Annotation>, is_pub: bool, lo: Span) -> PResult<Field> {
        let name = self.ident()?;
        self.expect(Tok::Colon)?;
        let ty = self.ty()?;
        let where_clause = if self.eat_kw(Kw::Where) {
            Some(self.expr()?)
        } else {
            None
        };
        let default = if self.eat(&Tok::Assign) {
            Some(self.expr()?)
        } else {
            None
        };
        let id = self.id();
        Ok(Field {
            id,
            annotations,
            is_pub,
            mode: Mode::Read,
            name,
            ty,
            where_clause,
            default,
            span: self.sp(lo),
        })
    }

    fn interface_decl(&mut self) -> PResult<InterfaceDecl> {
        self.bump();
        let name = self.ident()?;
        let generics = self.generic_params()?;
        let mut supers = Vec::new();
        if self.eat(&Tok::Colon) {
            loop {
                supers.push(self.ty()?);
                if !self.eat(&Tok::Comma) {
                    break;
                }
            }
        }
        let open = self.expect(Tok::LBrace)?.span;
        self.modes.push(true);
        let base = self.modes.len();
        let mut methods = Vec::new();
        loop {
            self.skip_separators();
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            let r = (|| -> PResult<FnDecl> {
                let anns = self.annotations()?;
                self.warn_annotations(&anns, "a method of an interface", On::IfaceMethod);
                let qual = if self.at_kw(Kw::Unsafe) && is_fc(self.peek2()) {
                    self.unsafe_kw(false);
                    FnQual::Unsafe
                } else {
                    FnQual::Plain
                };
                if !is_fc(self.peek()) {
                    self.unexpected("`fc`");
                    return Err(());
                }
                self.fn_decl(anns, false, qual, false)
            })();
            match r {
                Ok(f) => {
                    let anns = f.annotations.clone();
                    if self.if_holds(&anns, None) {
                        methods.push(f);
                    }
                    self.stmt_end(base);
                }
                Err(()) => self.recover(base),
            }
        }
        self.modes.truncate(base - 1);
        self.expect_close(Tok::RBrace, open)?;
        Ok(InterfaceDecl {
            is_unsafe: false,
            name,
            generics,
            supers,
            methods,
        })
    }

    // ---- types

    fn ty(&mut self) -> PResult<TypeExpr> {
        self.enter()?;
        let r = self.ty_inner();
        self.leave();
        r
    }

    fn ty_inner(&mut self) -> PResult<TypeExpr> {
        let lo = self.peek_span();
        let ok = self.opt_type()?;
        if !self.at(&Tok::Bang) {
            return Ok(ok);
        }
        self.bump();
        let err = if starts_type(self.raw()) {
            Some(Box::new(self.err_type()?))
        } else {
            None
        };
        let id = self.id();
        Ok(TypeExpr {
            id,
            kind: TypeExprKind::Result {
                ok: Box::new(ok),
                err,
            },
            span: self.sp(lo),
        })
    }

    /// The type after `*`, `shared` or `weak`, one nesting level down (see `limits::NESTING`).
    fn inner_base(&mut self) -> PResult<TypeExpr> {
        self.enter()?;
        let r = self.base_type();
        self.leave();
        r
    }

    /// The error type after the `!` in `T ! E` or in a signature. Counts as a nesting
    /// level, since `fc() ! fc() ! ...` could go on forever. A `Map<K, V>` directly
    /// here isn't recorded for shortening: after `!`, a `{` opens a body.
    fn err_type(&mut self) -> PResult<TypeExpr> {
        self.enter()?;
        let before = self.long.len();
        let r = self.opt_type();
        self.leave();
        if let Ok(t) = &r {
            let lo = t.span.lo;
            let mut i = before;
            while i < self.long.len() {
                let l = self.long[i];
                if l.kind == ShortKind::Map && l.open.lo == lo {
                    self.long.remove(i);
                } else {
                    i += 1;
                }
            }
        }
        r
    }

    fn opt_type(&mut self) -> PResult<TypeExpr> {
        let lo = self.peek_span();
        if let Tok::Ident(n) = self.peek() {
            self.tasky |= tasky(n) & !self.params;
        }
        let base = self.base_type()?;
        if !self.at(&Tok::Question) {
            return Ok(base);
        }
        self.bump();
        while self.at(&Tok::Question) {
            let s = self.bump().span;
            self.error("E0211", s, "an optional type cannot be optional again");
        }
        let id = self.id();
        Ok(TypeExpr {
            id,
            kind: TypeExprKind::Optional(Box::new(base)),
            span: self.sp(lo),
        })
    }

    fn base_type(&mut self) -> PResult<TypeExpr> {
        let lo = self.peek_span();
        let kind = match self.peek().clone() {
            Tok::Ident(_) => {
                let mut segs = vec![self.ident()?];
                while self.at(&Tok::Dot) && matches!(self.peek2(), Tok::Ident(_)) {
                    self.bump();
                    segs.push(self.ident()?);
                }
                let args = if self.at(&Tok::Lt) {
                    let lt = self.bump().span;
                    let (args, commas) = self.type_args_commas()?;
                    let gt = self.peek_span();
                    self.expect_gt()?;
                    if let [seg] = segs.as_slice() {
                        self.note_long(seg.span, &seg.name, lt, &args, &commas, gt);
                    }
                    args
                } else {
                    Vec::new()
                };
                TypeExprKind::Path { segs, args }
            }
            Tok::LParen => {
                let open = self.bump().span;
                self.modes.push(false);
                let mut elems = Vec::new();
                let mut comma = false;
                loop {
                    if self.at(&Tok::RParen) {
                        break;
                    }
                    elems.push(self.ty()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                    comma = true;
                }
                self.modes.pop();
                self.expect_close(Tok::RParen, open)?;
                // `(T)` is just grouping: it's `T` itself, with its own node, id and span. That
                // makes `(fc(int))!` the same as a legacy `fn(int)!`.
                if self.dialect == Dialect::Current && elems.len() == 1 && !comma {
                    if let Some(t) = elems.pop() {
                        return Ok(t);
                    }
                }
                if elems.len() < 2 {
                    self.error(
                        "E0201",
                        self.sp(lo),
                        "a tuple type needs at least two element types",
                    );
                }
                TypeExprKind::Tuple(elems)
            }
            Tok::LBracket => {
                let open = self.bump().span;
                self.modes.push(false);
                let elem = self.ty()?;
                if self.dialect == Dialect::Current && !self.at(&Tok::Semi) {
                    // `[T]` is `List<T>`, `[T; N]` an array.
                    self.modes.pop();
                    self.expect_close(Tok::RBracket, open)?;
                    let name = Ident {
                        name: "List".to_string(),
                        span: self.sp(lo),
                    };
                    let args = vec![TypeArg::Type(Mode::Read, elem)];
                    TypeExprKind::Path {
                        segs: vec![name],
                        args,
                    }
                } else {
                    self.expect(Tok::Semi)?;
                    let len = self.expr()?;
                    self.modes.pop();
                    self.expect_close(Tok::RBracket, open)?;
                    TypeExprKind::Array {
                        elem: Box::new(elem),
                        len: Box::new(len),
                    }
                }
            }
            Tok::LBrace if self.dialect == Dialect::Current => {
                // `{K: V}` is `Map<K, V>`, but only in a type position.
                let sig = std::mem::take(&mut self.sig_map);
                let open = self.bump().span;
                self.modes.push(false);
                if sig && !(starts_type(self.peek()) || self.at(&Tok::LBrace)) {
                    self.no_type_after_colon(open);
                    return Err(());
                }
                let key = self.ty()?;
                if !self.at(&Tok::Colon) {
                    let fn_key = matches!(&key.kind, TypeExprKind::Fn { ret: Some(_), .. });
                    if sig && !fn_key {
                        self.no_type_after_colon(open);
                    } else {
                        self.map_key_end(&key);
                    }
                    return Err(());
                }
                self.bump();
                let value = self.ty()?;
                self.modes.pop();
                self.expect_close(Tok::RBrace, open)?;
                let name = Ident {
                    name: "Map".to_string(),
                    span: self.sp(lo),
                };
                let args = vec![
                    TypeArg::Type(Mode::Read, key),
                    TypeArg::Type(Mode::Read, value),
                ];
                TypeExprKind::Path {
                    segs: vec![name],
                    args,
                }
            }
            Tok::Star => {
                self.bump();
                TypeExprKind::Pointer(Box::new(self.inner_base()?))
            }
            Tok::Kw(Kw::Shared) => {
                self.bump();
                TypeExprKind::Shared(Box::new(self.inner_base()?))
            }
            Tok::Kw(Kw::Weak) => {
                self.bump();
                TypeExprKind::Weak(Box::new(self.inner_base()?))
            }
            Tok::Kw(Kw::Extern | Kw::Fn | Kw::Fc) => {
                let is_extern = self.eat_kw(Kw::Extern);
                self.expect_fc()?;
                let open = self.expect(Tok::LParen)?.span;
                self.modes.push(false);
                let mut params = Vec::new();
                loop {
                    if self.at(&Tok::RParen) {
                        break;
                    }
                    let mode = if self.eat_kw(Kw::Mut) {
                        Mode::Mut
                    } else if self.eat_kw(Kw::Own) {
                        Mode::Own
                    } else {
                        Mode::Read
                    };
                    params.push((mode, self.ty()?));
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.modes.pop();
                self.expect_close(Tok::RParen, open)?;
                let ret = self.sig_ret()?.map(Box::new);
                TypeExprKind::Fn {
                    is_extern,
                    params,
                    ret,
                }
            }
            _ => {
                self.unexpected("a type");
                return Err(());
            }
        };
        let id = self.id();
        Ok(TypeExpr {
            id,
            kind,
            span: self.sp(lo),
        })
    }

    /// Handles a `{` after the `:` of a signature that turns out not to be a map type:
    /// there's no type in it, or no `:` after the key. It must be the body, so the
    /// return type is missing. Other malformed map types keep their own error.
    fn no_type_after_colon(&mut self, open: Span) {
        self.last_err_idx = Some(self.idx());
        self.diags.push(
            Diagnostic::error(
                "E0201",
                open,
                "expected a type after the `:` of a signature, found `{`",
            )
            .with_help(
                "write the type it gives back (`: int`, `: {str: int}`); for no value, leave \
                 out the `:`",
            ),
        );
    }

    /// Reports a `{K: V}` with no `:` after its key. A function type takes the `: T`
    /// that follows as its return type, so for those we suggest the long form.
    fn map_key_end(&mut self, key: &TypeExpr) {
        let fn_key = matches!(&key.kind, TypeExprKind::Fn { ret: Some(_), .. });
        if !fn_key {
            self.unexpected("`:`");
            return;
        }
        let i = self.idx();
        if self.last_err_idx == Some(i) {
            return;
        }
        self.last_err_idx = Some(i);
        let t = &self.toks[i];
        let label = format!(
            "expected `:` after the key type, found {}",
            t.tok.describe()
        );
        let span = t.span;
        self.diags
            .push(Diagnostic::error("E0201", span, label).with_help(
                "a function type takes the `: T` after it as what it gives back; write a map \
             with a function key in the long form: `Map<fc(int), str>`",
            ));
    }

    /// Records a `List<T>` or `Map<K, V>` (single segment, in a type position) so it can be
    /// rewritten as `[T]` or `{K: V}`. `lt` is the `<` and `gt` the token containing the `>`.
    fn note_long(
        &mut self,
        name_span: Span,
        name: &str,
        lt: Span,
        args: &[TypeArg],
        commas: &[Span],
        gt: Span,
    ) {
        let kind = match (name, args.len()) {
            ("List", 1) => ShortKind::List,
            ("Map", 2) => ShortKind::Map,
            _ => return,
        };
        if !args
            .iter()
            .all(|a| matches!(a, TypeArg::Type(Mode::Read, _)))
        {
            return;
        }
        // `{fc(int): str}` would parse `: str` as the return type of the key. A map whose
        // key ends in a function type keeps the long form.
        if let (ShortKind::Map, Some(TypeArg::Type(_, k))) = (kind, args.first()) {
            if ends_in_fn_type(k) {
                return;
            }
        }
        self.long.push(LongForm {
            kind,
            open: Span::new(self.file, name_span.lo, lt.hi),
            comma: match kind {
                ShortKind::List => None,
                ShortKind::Map => commas.first().copied(),
            },
            close: Span::new(self.file, gt.lo, gt.lo.saturating_add(1)),
        });
    }

    /// The arguments inside `<...>`, without the brackets.
    fn type_args(&mut self) -> PResult<Vec<TypeArg>> {
        Ok(self.type_args_commas()?.0)
    }

    /// The arguments inside `<...>`, plus the spans of the commas. `<` doesn't push a
    /// newline mode, so a `->` in here would look like it's at the depth of a cast in a
    /// guard. It isn't the arm's `->`, and E0219 should give its usual help.
    fn type_args_commas(&mut self) -> PResult<(Vec<TypeArg>, Vec<Span>)> {
        let outer = self.guard_cast.take();
        let r = self.type_args_list();
        self.guard_cast = outer;
        r
    }

    fn type_args_list(&mut self) -> PResult<(Vec<TypeArg>, Vec<Span>)> {
        let mut out = Vec::new();
        let mut commas = Vec::new();
        loop {
            let mode = if self.at_kw(Kw::Mut) {
                self.bump();
                Mode::Mut
            } else if self.at_kw(Kw::Own) {
                self.bump();
                Mode::Own
            } else {
                Mode::Read
            };
            // `N + 1` (spec §24.2). No operator that binds tighter than `+` starts with `>`.
            let sum = matches!(self.peek(), Tok::Ident(_))
                && matches!(self.peek2(), Tok::Plus | Tok::Minus | Tok::Star);
            // Values here have no passing mode. And since a type argument is a type
            // position, `{K: V}` is a type.
            let map = self.dialect == Dialect::Current && self.at(&Tok::LBrace);
            if mode != Mode::Read || ((starts_type(self.peek()) || map) && !sum) {
                out.push(TypeArg::Type(mode, self.ty()?));
            } else {
                let e = self.expr_bp(10)?;
                out.push(TypeArg::Expr(e));
            }
            if self.at(&Tok::Comma) {
                commas.push(self.bump().span);
            } else {
                break;
            }
        }
        Ok((out, commas))
    }

    // ---- blocks and statements

    fn block(&mut self) -> PResult<Block> {
        self.enter()?;
        let r = self.block_inner();
        self.leave();
        r
    }

    fn block_inner(&mut self) -> PResult<Block> {
        let open = self.expect(Tok::LBrace)?.span;
        self.modes.push(true);
        let saved_ns = std::mem::replace(&mut self.no_struct, false);
        let base = self.modes.len();
        let mut stmts = Vec::new();
        loop {
            self.skip_separators();
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            let lo = self.peek_span();
            match self.stmt() {
                Ok(s) => {
                    stmts.push(s);
                    self.stmt_end(base);
                }
                Err(()) => {
                    self.recover(base);
                    let id = self.id();
                    stmts.push(Stmt {
                        id,
                        kind: StmtKind::Error,
                        span: self.sp(lo),
                    });
                }
            }
        }
        self.modes.truncate(base - 1);
        self.no_struct = saved_ns;
        self.expect_close(Tok::RBrace, open)?;
        let id = self.id();
        Ok(Block {
            id,
            stmts,
            span: self.sp(open),
        })
    }

    fn block_expr(&mut self) -> PResult<Expr> {
        let b = self.block()?;
        let id = self.id();
        let span = b.span;
        Ok(Expr {
            id,
            kind: ExprKind::Block(b),
            span,
        })
    }

    fn stmt(&mut self) -> PResult<Stmt> {
        self.jump_ok = self.idx();
        let lo = self.peek_span();
        let t = self.peek().clone();
        // Only look at the second token after a keyword or name; `peek2` must not be
        // called at a closing bracket.
        let t2 = match t {
            Tok::Kw(_) | Tok::Ident(_) => self.peek2().clone(),
            _ => Tok::Eof,
        };
        let kind = match t {
            Tok::Kw(Kw::Let | Kw::Fix | Kw::Var) => self.let_stmt()?,
            Tok::Kw(Kw::Const) => match t2 {
                Tok::Kw(Kw::Fn | Kw::Fc) => {
                    self.error("E0904", lo, "`const fc` is not supported in this version");
                    return Err(());
                }
                Tok::Kw(Kw::Loop) => {
                    self.error("E0904", lo, "`const loop` is not supported in this version");
                    return Err(());
                }
                Tok::Ident(ref s) if s == "assert" => {
                    self.error(
                        "E0904",
                        lo,
                        "`const assert` is not supported in this version",
                    );
                    return Err(());
                }
                Tok::Kw(Kw::If) => StmtKind::Expr(self.expr()?),
                _ => StmtKind::Const(self.const_decl()?),
            },
            Tok::Kw(Kw::Defer) => {
                self.bump();
                let e = if self.at(&Tok::LBrace) {
                    self.block_expr()?
                } else {
                    self.expr()?
                };
                StmtKind::Defer(e)
            }
            Tok::Kw(Kw::Loop) => self.loop_stmt(None)?,
            Tok::Ident(_) if t2 == Tok::Colon && self.label_follows() => {
                let label = self.ident()?;
                self.bump();
                self.loop_stmt(Some(label))?
            }
            Tok::LBrace => StmtKind::Expr(self.block_expr()?),
            Tok::Kw(Kw::Yield) => {
                self.bump();
                let bare = matches!(
                    self.peek(),
                    Tok::Newline | Tok::RBrace | Tok::Semi | Tok::Eof
                );
                StmtKind::Yield(if bare { None } else { Some(self.value()?) })
            }
            _ => {
                let e = self.expr()?;
                if let Some(op) = assign_op(self.peek()) {
                    self.bump();
                    if !matches!(
                        e.kind,
                        ExprKind::Name(_)
                            | ExprKind::SelfValue
                            | ExprKind::Field { .. }
                            | ExprKind::Index { .. }
                            | ExprKind::DotIndex { .. }
                            | ExprKind::Error
                    ) {
                        self.error(
                            "E0207",
                            e.span,
                            "only a variable, a field or an element can be assigned",
                        );
                    }
                    let value = self.value()?;
                    if value.mode == UseMode::Mut {
                        self.error(
                            "E0212",
                            value.mode_span.unwrap_or(lo),
                            "`mut` is not allowed in an assignment",
                        );
                    }
                    StmtKind::Assign {
                        op,
                        place: e,
                        value,
                    }
                } else {
                    StmtKind::Expr(e)
                }
            }
        };
        let id = self.id();
        Ok(Stmt {
            id,
            kind,
            span: self.sp(lo),
        })
    }

    /// At `IDENT :`, whether the next significant token is `loop`.
    fn label_follows(&self) -> bool {
        let mut i = self.idx() + 2;
        while i < self.toks.len() && self.toks[i].tok == Tok::Newline {
            i += 1;
        }
        matches!(
            self.toks.get(i),
            Some(Token {
                tok: Tok::Kw(Kw::Loop),
                ..
            })
        )
    }

    fn let_stmt(&mut self) -> PResult<StmtKind> {
        let is_var = self.bump().tok == Tok::Kw(Kw::Var);
        let pat = self.pattern()?;
        let ty = if self.eat(&Tok::Colon) {
            Some(self.ty()?)
        } else {
            None
        };
        self.expect(Tok::Assign)?;
        let value = self.value()?;
        if value.mode == UseMode::Mut && is_var {
            let s = value.mode_span.unwrap_or(pat.span);
            self.diags.push(
                Diagnostic::error("E0212", s, "`mut` is not allowed after `var`").with_help(
                    format!(
                        "write `fix {} = mut ...`; a borrow cannot be assigned again",
                        match &pat.kind {
                            PatKind::Name(n) => n.name.as_str(),
                            _ => "b",
                        }
                    ),
                ),
            );
        }
        Ok(StmtKind::Let {
            is_var,
            pat,
            ty,
            value,
        })
    }

    fn loop_stmt(&mut self, label: Option<Ident>) -> PResult<StmtKind> {
        self.bump();
        let kind = if self.at(&Tok::LBrace) {
            LoopKind::Infinite
        } else {
            let cp = self.checkpoint();
            match self.try_binding() {
                Some((binding, tuple)) if self.at_kw(Kw::In) => {
                    self.bump();
                    let mode_span = self.peek_span();
                    let mode = if self.eat_kw(Kw::Mut) {
                        UseMode::Mut
                    } else if self.at_kw(Kw::Own) && !is_fc(self.peek2()) {
                        self.bump();
                        UseMode::Own
                    } else {
                        UseMode::Plain
                    };
                    let _ = mode_span;
                    let iter = self.cond_expr()?;
                    LoopKind::For {
                        binding,
                        tuple,
                        mode,
                        iter,
                    }
                }
                _ => {
                    self.restore(cp);
                    LoopKind::While(self.cond_expr()?)
                }
            }
        };
        let body = self.block()?;
        Ok(StmtKind::Loop { label, kind, body })
    }

    /// Tries `IDENT` or `( IDENT { , IDENT } )`. Reports no errors.
    fn try_binding(&mut self) -> Option<(Vec<BindName>, bool)> {
        match self.peek().clone() {
            Tok::Ident(name) => {
                let t = self.bump();
                let id = self.id();
                Some((
                    vec![BindName {
                        id,
                        name: Ident { name, span: t.span },
                    }],
                    false,
                ))
            }
            Tok::LParen => {
                self.bump();
                self.modes.push(false);
                let mut names = Vec::new();
                loop {
                    let Tok::Ident(name) = self.peek().clone() else {
                        return None;
                    };
                    let t = self.bump();
                    let id = self.id();
                    names.push(BindName {
                        id,
                        name: Ident { name, span: t.span },
                    });
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.skip_newlines();
                self.modes.pop();
                if !self.eat(&Tok::RParen) {
                    return None;
                }
                Some((names, true))
            }
            _ => None,
        }
    }

    // ---- expressions

    fn expr(&mut self) -> PResult<Expr> {
        self.expr_bp(1)
    }

    /// Parses the condition of `if`, `loop` or `match`, where a `{` ends the expression.
    fn cond_expr(&mut self) -> PResult<Expr> {
        let saved = std::mem::replace(&mut self.no_struct, true);
        // A condition doesn't push a newline mode, so without this a cast in it would seem
        // to be at the top level of the surrounding guard.
        let guard = self.guard_top.take();
        let r = self.expr();
        self.guard_top = guard;
        self.no_struct = saved;
        r
    }

    fn value(&mut self) -> PResult<Value> {
        let lo = self.peek_span();
        let mode = if self.at_kw(Kw::Mut) {
            self.bump();
            UseMode::Mut
        } else if self.at_kw(Kw::Own) && !is_fc(self.peek2()) {
            self.bump();
            UseMode::Own
        } else {
            UseMode::Plain
        };
        let mode_span = (mode != UseMode::Plain).then_some(lo);
        let expr = self.expr()?;
        Ok(Value {
            mode,
            mode_span,
            expr,
        })
    }

    /// A value that can't be marked `mut`: in a list, tuple, map or index.
    fn plain_value(&mut self) -> PResult<Value> {
        let v = self.value()?;
        if v.mode == UseMode::Mut {
            self.error(
                "E0212",
                v.mode_span.unwrap_or(v.expr.span),
                "`mut` is only allowed in a call argument, after `fix` and after `in`",
            );
        }
        Ok(v)
    }

    fn mk(&mut self, kind: ExprKind, lo: Span) -> Expr {
        let id = self.id();
        Expr {
            id,
            kind,
            span: self.sp(lo),
        }
    }

    fn expr_bp(&mut self, min: u8) -> PResult<Expr> {
        self.enter()?;
        let tall = std::mem::take(&mut self.tall);
        let r = self.expr_bp_inner(min);
        self.tall = tall.max(self.tall + 1);
        self.leave();
        r
    }

    /// The current expression gets wrapped in one more level, like `a + b` when it
    /// becomes part of `a + b + c`.
    fn grows(&mut self, at: Span) -> PResult<()> {
        self.tall += 1;
        if self.tall <= limits::CHAIN {
            return Ok(());
        }
        self.too_long(at)
    }

    /// Parses one more `else if`, which adds a level both to the tree and to our recursion.
    fn else_if(&mut self, read: impl FnOnce(&mut Self) -> PResult<Expr>) -> PResult<Expr> {
        let at = self.peek_span();
        if self.elses >= limits::CHAIN {
            return self.too_long(at);
        }
        self.elses += 1;
        let e = read(self);
        self.elses -= 1;
        let e = e?;
        self.grows(at)?;
        Ok(e)
    }

    fn too_long<T>(&mut self, at: Span) -> PResult<T> {
        if self.last_err_idx != Some(usize::MAX) {
            self.last_err_idx = Some(usize::MAX);
            let msg = format!(
                "this expression goes on for more than {} operators, calls or fields",
                limits::CHAIN
            );
            let help = "give a part of it a name with `fix`, or use a list and a loop";
            self.diags
                .push(Diagnostic::error("E0210", at, msg).with_help(help));
        }
        Err(())
    }

    fn expr_bp_inner(&mut self, min: u8) -> PResult<Expr> {
        let lo = self.peek_span();
        let mut last_nonassoc: Option<u8> = None;
        // A range without a start: `..b`, `..=b`, `..` (spec §4). The checker only
        // allows it as an index.
        let mut lhs = if min <= 5 && matches!(self.peek(), Tok::DotDot | Tok::DotDotEq) {
            let inclusive = self.bump().tok == Tok::DotDotEq;
            let hi = if !inclusive && self.at(&Tok::RBracket) {
                None
            } else {
                Some(Box::new(self.expr_bp(6)?))
            };
            last_nonassoc = Some(5);
            self.mk(
                ExprKind::Range {
                    lo: None,
                    hi,
                    inclusive,
                },
                lo,
            )
        } else {
            self.unary()?
        };
        while let Some((kind, lvl)) = binop_info(self.peek()) {
            if lvl < min {
                break;
            }
            let op_tok = self.bump();
            self.grows(op_tok.span)?;
            if Some(lvl) == last_nonassoc {
                self.error(
                    "E0203",
                    op_tok.span,
                    "comparison and range operators cannot be chained",
                );
            }
            if matches!(op_tok.tok, Tok::Gt | Tok::Shr) {
                self.skip_newlines();
            }
            lhs = match kind {
                OpKind::Bin(op) => {
                    let rhs = self.expr_bp(lvl + 1)?;
                    self.mk(
                        ExprKind::Binary {
                            op,
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                        lo,
                    )
                }
                OpKind::Range(inclusive) => {
                    // `a..` without an end, only before `]` (spec §4).
                    let hi = if !inclusive && self.at(&Tok::RBracket) {
                        None
                    } else {
                        Some(Box::new(self.expr_bp(lvl + 1)?))
                    };
                    self.mk(
                        ExprKind::Range {
                            lo: Some(Box::new(lhs)),
                            hi,
                            inclusive,
                        },
                        lo,
                    )
                }
                OpKind::Else => {
                    self.jump_ok = self.idx();
                    let rhs = if self.at(&Tok::LBrace) {
                        self.block_expr()?
                    } else {
                        self.expr_bp(lvl + 1)?
                    };
                    self.mk(
                        ExprKind::Else {
                            lhs: Box::new(lhs),
                            rhs: Box::new(rhs),
                        },
                        lo,
                    )
                }
            };
            last_nonassoc = if lvl == 3 || lvl == 5 {
                Some(lvl)
            } else {
                None
            };
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> PResult<Expr> {
        self.enter()?;
        let r = self.unary_inner();
        self.leave();
        r
    }

    fn unary_inner(&mut self) -> PResult<Expr> {
        let lo = self.peek_span();
        let op = match self.peek() {
            Tok::Minus => Some(UnOp::Neg),
            Tok::Bang => Some(UnOp::Not),
            Tok::Tilde => Some(UnOp::BitNot),
            Tok::Kw(Kw::Try) => {
                self.bump();
                let e = self.unary()?;
                return Ok(self.mk(ExprKind::Try(Box::new(e)), lo));
            }
            Tok::Kw(Kw::Shared) => {
                self.bump();
                // `shared own n` (spec §20.2). If it's `own fc`, that's the start of a closure.
                let own = if self.at_kw(Kw::Own) && !is_fc(self.peek2()) {
                    let sp = self.peek_span();
                    self.bump();
                    Some(sp)
                } else {
                    None
                };
                let e = self.unary()?;
                return Ok(self.mk(
                    ExprKind::Shared {
                        own,
                        expr: Box::new(e),
                    },
                    lo,
                ));
            }
            _ => None,
        };
        match op {
            Some(op) => {
                self.bump();
                let e = self.unary()?;
                Ok(self.mk(
                    ExprKind::Unary {
                        op,
                        expr: Box::new(e),
                    },
                    lo,
                ))
            }
            None => self.postfix(),
        }
    }

    fn postfix(&mut self) -> PResult<Expr> {
        let lo = self.peek_span();
        let mut e = self.primary()?;
        loop {
            if matches!(
                self.peek(),
                Tok::LParen | Tok::LBracket | Tok::Dot | Tok::QDot | Tok::Lt | Tok::Kw(Kw::As)
            ) {
                self.grows(self.peek_span())?;
            }
            match self.peek() {
                Tok::LParen => {
                    self.scope_next = self.of_threads(&e, "scope");
                    let args = self.call_args();
                    self.scope_next = false;
                    let mut args = args?;
                    if self.in_scope && !self.keep_all && self.of_threads(&e, "spawn") {
                        self.thread_of_scope(&e, &mut args);
                    }
                    e = self.mk(
                        ExprKind::Call {
                            callee: Box::new(e),
                            args,
                        },
                        lo,
                    );
                }
                Tok::LBracket => {
                    let open = self.bump().span;
                    self.modes.push(false);
                    let saved = std::mem::replace(&mut self.no_struct, false);
                    let index = self.plain_value()?;
                    self.modes.pop();
                    self.no_struct = saved;
                    self.expect_close(Tok::RBracket, open)?;
                    e = self.mk(
                        ExprKind::Index {
                            base: Box::new(e),
                            index: Box::new(index),
                        },
                        lo,
                    );
                }
                Tok::Dot => {
                    self.bump();
                    match self.peek().clone() {
                        Tok::Ident(name) => {
                            let t = self.bump();
                            e = self.mk(
                                ExprKind::Field {
                                    base: Box::new(e),
                                    name: Ident { name, span: t.span },
                                },
                                lo,
                            );
                        }
                        // After a `.`, keywords are valid member names (`test.fail`).
                        Tok::Kw(k) => {
                            let t = self.bump();
                            e = self.mk(
                                ExprKind::Field {
                                    base: Box::new(e),
                                    name: Ident {
                                        name: k.as_str().to_string(),
                                        span: t.span,
                                    },
                                },
                                lo,
                            );
                        }
                        Tok::Int(_) => {
                            let t = self.bump();
                            let text = self.src[t.span.lo as usize..t.span.hi as usize].to_string();
                            if !text.chars().all(|c| c.is_ascii_digit()) {
                                self.error("E0201", t.span, "a tuple field is a plain number");
                            }
                            e = self.mk(
                                ExprKind::Field {
                                    base: Box::new(e),
                                    name: Ident {
                                        name: text,
                                        span: t.span,
                                    },
                                },
                                lo,
                            );
                        }
                        Tok::LBracket => {
                            let open = self.bump().span;
                            self.modes.push(false);
                            let mut args = vec![self.expr()?];
                            if self.eat(&Tok::Comma) {
                                args.push(self.expr()?);
                            }
                            self.modes.pop();
                            self.expect_close(Tok::RBracket, open)?;
                            self.error(
                                "E0908",
                                self.sp(open),
                                "`x.[a, b]` is not supported in this version",
                            );
                            e = self.mk(
                                ExprKind::DotIndex {
                                    base: Box::new(e),
                                    args,
                                },
                                lo,
                            );
                        }
                        _ => {
                            self.unexpected("a field or method name");
                            return Err(());
                        }
                    }
                }
                Tok::QDot => {
                    self.bump();
                    let name = self.ident()?;
                    e = self.mk(
                        ExprKind::SafeField {
                            base: Box::new(e),
                            name,
                        },
                        lo,
                    );
                }
                Tok::Kw(Kw::As) => {
                    self.bump();
                    let depth = self.modes.len();
                    let at_top = (self.guard_top == Some(depth)).then_some(depth);
                    let outer = std::mem::replace(&mut self.guard_cast, at_top);
                    let ty = self.ty();
                    self.guard_cast = outer;
                    let ty = ty?;
                    e = self.mk(
                        ExprKind::As {
                            expr: Box::new(e),
                            ty,
                        },
                        lo,
                    );
                }
                Tok::Lt
                    if matches!(
                        e.kind,
                        ExprKind::Name(_) | ExprKind::Field { .. } | ExprKind::SafeField { .. }
                    ) =>
                {
                    match self.try_generic_args() {
                        Some(args) => {
                            e = self.mk(
                                ExprKind::Generic {
                                    base: Box::new(e),
                                    args,
                                },
                                lo,
                            );
                        }
                        None => break,
                    }
                }
                _ => break,
            }
        }
        Ok(e)
    }

    /// Tries `name<...>` followed by `(` or `.` (spec §4, "Generic calls").
    fn try_generic_args(&mut self) -> Option<Vec<TypeArg>> {
        if self.again > limits::READ_AGAIN {
            // Give up on the rest of the file.
            if self.last_err_idx != Some(usize::MAX) {
                let what = "it is too much work to tell the `<` of a type argument from a \
                     comparison here";
                let help = "name the parts of the comparisons that are in each other with `fix`";
                self.diags
                    .push(Diagnostic::error("E0439", self.peek_span(), what).with_help(help));
            }
            self.last_err_idx = Some(usize::MAX);
            self.eof_reported = true;
            self.pos = self.toks.len() - 1;
            return None;
        }
        let cp = self.checkpoint();
        self.bump();
        let r = self.type_args().and_then(|a| self.expect_gt().map(|_| a));
        match r {
            Ok(args) if matches!(self.peek(), Tok::LParen | Tok::Dot) => Some(args),
            _ => {
                self.restore(cp);
                None
            }
        }
    }

    fn call_args(&mut self) -> PResult<Vec<Arg>> {
        let open = self.expect(Tok::LParen)?.span;
        self.modes.push(false);
        let saved = std::mem::replace(&mut self.no_struct, false);
        let mut args = Vec::new();
        let mut seen_named = false;
        loop {
            if self.at(&Tok::RParen) {
                break;
            }
            let lo = self.peek_span();
            let name = if matches!(self.peek(), Tok::Ident(_)) && *self.peek2() == Tok::Colon {
                let n = self.ident()?;
                self.bump();
                Some(n)
            } else {
                None
            };
            let value = self.value()?;
            let span = self.sp(lo);
            if name.is_some() {
                seen_named = true;
            } else if seen_named {
                self.error(
                    "E0204",
                    span,
                    "positional arguments must come before named arguments",
                );
            }
            args.push(Arg { name, value, span });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.modes.pop();
        self.no_struct = saved;
        self.expect_close(Tok::RParen, open)?;
        Ok(args)
    }

    fn primary(&mut self) -> PResult<Expr> {
        let lo = self.peek_span();
        let t = self.peek().clone();
        let kind = match t {
            Tok::Int(v) => {
                self.bump();
                ExprKind::Int(v)
            }
            Tok::Float(v) => {
                self.bump();
                ExprKind::Float(v)
            }
            Tok::Duration(v) => {
                self.bump();
                ExprKind::Duration(v)
            }
            Tok::Size(v) => {
                self.bump();
                ExprKind::Size(v)
            }
            Tok::Char(c) => {
                self.bump();
                ExprKind::Char(c)
            }
            Tok::Str(pieces) => {
                self.bump();
                ExprKind::Str(self.str_parts(pieces))
            }
            Tok::CStr(s) => {
                self.bump();
                ExprKind::CStr(s)
            }
            Tok::Kw(Kw::True) => {
                self.bump();
                ExprKind::Bool(true)
            }
            Tok::Kw(Kw::False) => {
                self.bump();
                ExprKind::Bool(false)
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                ExprKind::None
            }
            Tok::Kw(Kw::SelfValue) => {
                self.bump();
                ExprKind::SelfValue
            }
            Tok::Ident(ref s)
                if s == "group" && *self.peek2() == Tok::LBrace && !self.no_struct =>
            {
                return self.group_expr();
            }
            Tok::Ident(ref s)
                if s == "select" && *self.peek2() == Tok::LBrace && !self.no_struct =>
            {
                return self.select_expr();
            }
            Tok::Ident(name) => {
                let t = self.bump();
                self.tasky |= tasky(&name) & !self.params;
                ExprKind::Name(Ident { name, span: t.span })
            }
            Tok::LParen => return self.paren(),
            Tok::LBracket => return self.list(),
            Tok::LBrace => {
                if self.no_struct {
                    self.unexpected("an expression");
                    return Err(());
                }
                return self.map_lit();
            }
            Tok::Kw(Kw::If) => return self.if_expr(),
            Tok::Kw(Kw::Unsafe) => {
                self.unsafe_kw(true);
                ExprKind::Unsafe(self.block()?)
            }
            Tok::Kw(Kw::With) => return self.with_expr(),
            Tok::Kw(Kw::Match) => return self.match_expr(),
            Tok::Kw(Kw::Fn | Kw::Fc) => return self.closure(),
            Tok::Kw(Kw::Own) if is_fc(self.peek2()) => return self.closure(),
            Tok::Kw(Kw::Return | Kw::Fail | Kw::Break | Kw::Continue) => return self.jump(),
            Tok::Kw(Kw::Const) if *self.peek2() == Tok::Kw(Kw::If) => {
                self.bump();
                return self.const_if_expr(lo);
            }
            Tok::Kw(Kw::Mut) | Tok::Kw(Kw::Own) => {
                self.error(
                    "E0212",
                    lo,
                    "`mut`/`own` marks an argument or a `fix` value, not an operand",
                );
                return Err(());
            }
            Tok::Kw(Kw::Spawn) => return self.spawn_expr(),
            _ => {
                self.unexpected("an expression");
                return Err(());
            }
        };
        Ok(self.mk(kind, lo))
    }

    fn str_parts(&mut self, pieces: Vec<StrPiece>) -> Vec<StrPart> {
        let mut out = Vec::new();
        for p in pieces {
            match p {
                StrPiece::Text(s) => out.push(StrPart::Text(s)),
                StrPiece::Interp {
                    tokens,
                    format,
                    span,
                } => {
                    let mut sub = Parser::new(
                        tokens,
                        self.src,
                        self.file,
                        &mut *self.next_id,
                        &mut *self.diags,
                        false,
                    );
                    sub.depth = self.depth;
                    sub.again = self.again;
                    sub.elses = self.elses;
                    sub.cfg = self.cfg;
                    sub.dialect = self.dialect;
                    sub.keep_all = self.keep_all;
                    let e = match sub.expr() {
                        Ok(e) => {
                            if !sub.at(&Tok::Eof) {
                                sub.unexpected("`}` closing the interpolation");
                            }
                            e
                        }
                        Err(()) => {
                            let id = sub.id();
                            Expr {
                                id,
                                kind: ExprKind::Error,
                                span,
                            }
                        }
                    };
                    let (again, tall) = (sub.again, sub.tall);
                    let long = std::mem::take(&mut sub.long);
                    self.long.extend(long);
                    self.again = again;
                    self.tall = self.tall.max(tall);
                    out.push(StrPart::Interp {
                        expr: Box::new(e),
                        format,
                        span,
                    });
                }
            }
        }
        out
    }

    fn paren(&mut self) -> PResult<Expr> {
        let open = self.bump().span;
        self.modes.push(false);
        let saved = std::mem::replace(&mut self.no_struct, false);
        if self.at(&Tok::RParen) {
            self.unexpected("an expression");
            return Err(());
        }
        let first = self.value()?;
        let result = if self.at(&Tok::Comma) {
            let mut vals = vec![first];
            while self.eat(&Tok::Comma) {
                if self.at(&Tok::RParen) {
                    self.unexpected("an expression");
                    return Err(());
                }
                vals.push(self.value()?);
            }
            for v in &vals {
                if v.mode == UseMode::Mut {
                    self.error(
                        "E0212",
                        v.mode_span.unwrap_or(v.expr.span),
                        "`mut` is only allowed in a call argument, after `fix` and after `in`",
                    );
                }
            }
            None.or(Some(vals))
        } else {
            if first.mode != UseMode::Plain {
                self.error(
                    "E0212",
                    first.mode_span.unwrap_or(first.expr.span),
                    "`mut`/`own` is not allowed inside parentheses",
                );
            }
            self.modes.pop();
            self.no_struct = saved;
            self.expect_close(Tok::RParen, open)?;
            let mut e = first.expr;
            let (inner, span) = (e.span, self.sp(open));
            e.span = span;
            let expr = e.id;
            if let Some(x) = &mut self.extras {
                x.parens.push(Paren { expr, span, inner });
            }
            return Ok(e);
        };
        self.modes.pop();
        self.no_struct = saved;
        self.expect_close(Tok::RParen, open)?;
        let vals = result.unwrap_or_default();
        Ok(self.mk(ExprKind::Tuple(vals), open))
    }

    fn list(&mut self) -> PResult<Expr> {
        let open = self.bump().span;
        self.modes.push(false);
        let saved = std::mem::replace(&mut self.no_struct, false);
        let mut vals = Vec::new();
        if !self.at(&Tok::RBracket) {
            let first = self.plain_value()?;
            if self.at(&Tok::Semi) {
                self.bump();
                let count = self.expr()?;
                self.modes.pop();
                self.no_struct = saved;
                self.expect_close(Tok::RBracket, open)?;
                return Ok(self.mk(
                    ExprKind::RepeatList {
                        elem: Box::new(first.expr),
                        count: Box::new(count),
                    },
                    open,
                ));
            }
            vals.push(first);
            while self.eat(&Tok::Comma) {
                if self.at(&Tok::RBracket) {
                    break;
                }
                vals.push(self.plain_value()?);
            }
        }
        self.modes.pop();
        self.no_struct = saved;
        self.expect_close(Tok::RBracket, open)?;
        Ok(self.mk(ExprKind::List(vals), open))
    }

    fn map_lit(&mut self) -> PResult<Expr> {
        let open = self.bump().span;
        // Rule 1 of spec §1.2 only covers `(...)` and `[...]`. In `{...}`, rules 2 and 3 apply.
        self.modes.push(true);
        let saved = std::mem::replace(&mut self.no_struct, false);
        let mut entries = Vec::new();
        loop {
            if self.at(&Tok::RBrace) {
                break;
            }
            let k = self.expr()?;
            self.expect(Tok::Colon)?;
            let v = self.plain_value()?;
            entries.push((k, v));
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.modes.pop();
        self.no_struct = saved;
        self.expect_close(Tok::RBrace, open)?;
        Ok(self.mk(ExprKind::Map(entries), open))
    }

    /// `with [IDENT =] expr block` (spec §18.1)
    fn with_expr(&mut self) -> PResult<Expr> {
        let lo = self.bump().span;
        let name = if matches!(self.peek(), Tok::Ident(_)) && *self.peek2() == Tok::Assign {
            let n = self.ident()?;
            self.bump();
            Some(n)
        } else {
            None
        };
        let expr = self.cond_expr()?;
        let body = self.block()?;
        Ok(self.mk(
            ExprKind::With {
                name,
                expr: Box::new(expr),
                body,
            },
            lo,
        ))
    }

    fn if_expr(&mut self) -> PResult<Expr> {
        let lo = self.bump().span;
        let cond = self.cond_expr()?;
        let then = self.block()?;
        let els = if self.at_kw(Kw::Else) {
            self.bump();
            if self.at_kw(Kw::If) {
                Some(Box::new(self.else_if(Self::if_expr)?))
            } else if self.at(&Tok::LBrace) {
                Some(Box::new(self.block_expr()?))
            } else {
                self.unexpected("`if` or `{` after `else`");
                return Err(());
            }
        } else {
            None
        };
        Ok(self.mk(
            ExprKind::If {
                cond: Box::new(cond),
                then,
                els,
            },
            lo,
        ))
    }

    /// `const if COND { ... } else ...` (spec §25.3); `lo` is the span of `const`.
    fn const_if_expr(&mut self, lo: Span) -> PResult<Expr> {
        self.bump();
        let cond = self.cond_expr()?;
        let then = self.block()?;
        let els = if self.at_kw(Kw::Else) {
            self.bump();
            if self.at_kw(Kw::If) {
                let l2 = self.peek_span();
                Some(Box::new(self.else_if(|p| p.const_if_expr(l2))?))
            } else if self.at(&Tok::LBrace) {
                Some(Box::new(self.block_expr()?))
            } else {
                self.unexpected("`if` or `{` after `else`");
                return Err(());
            }
        } else {
            None
        };
        if self.keep_all {
            let cond = Box::new(cond);
            return Ok(self.mk(ExprKind::ConstIf { cond, then, els }, lo));
        }
        // The branch is picked right here. The other one is parsed but never checked.
        match eval_cond(&cond, &self.cfg) {
            Ok(true) => Ok(self.mk(ExprKind::Block(then), lo)),
            Ok(false) => match els {
                Some(e) => Ok(*e),
                None => {
                    let id = self.id();
                    let empty = Block {
                        id,
                        stmts: Vec::new(),
                        span: then.span,
                    };
                    Ok(self.mk(ExprKind::Block(empty), lo))
                }
            },
            Err((span, msg, help)) => {
                self.diags
                    .push(Diagnostic::error("E0437", span, msg).with_help(help));
                Ok(self.mk(
                    ExprKind::ConstIf {
                        cond: Box::new(cond),
                        then,
                        els,
                    },
                    lo,
                ))
            }
        }
    }

    fn match_expr(&mut self) -> PResult<Expr> {
        let lo = self.bump().span;
        let mode = if self.eat_kw(Kw::Mut) {
            UseMode::Mut
        } else if self.eat_kw(Kw::Own) {
            UseMode::Own
        } else {
            UseMode::Plain
        };
        let scrutinee = self.cond_expr()?;
        let open = self.expect(Tok::LBrace)?.span;
        self.modes.push(true);
        let saved = std::mem::replace(&mut self.no_struct, false);
        let base = self.modes.len();
        let mut arms = Vec::new();
        loop {
            loop {
                if *self.raw() == Tok::Newline {
                    self.pos += 1;
                } else if self.at(&Tok::Comma) || self.at(&Tok::Semi) {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            match self.arm() {
                Ok(a) => {
                    arms.push(a);
                    if !self.at(&Tok::Comma) {
                        self.stmt_end(base);
                    }
                }
                Err(()) => self.recover(base),
            }
        }
        self.modes.truncate(base - 1);
        self.no_struct = saved;
        self.expect_close(Tok::RBrace, open)?;
        Ok(self.mk(
            ExprKind::Match {
                mode,
                scrutinee: Box::new(scrutinee),
                arms,
            },
            lo,
        ))
    }

    fn arm(&mut self) -> PResult<Arm> {
        let lo = self.peek_span();
        let mut pats = vec![self.pattern()?];
        while self.eat(&Tok::Pipe) {
            pats.push(self.pattern()?);
        }
        let guard = if self.eat_kw(Kw::If) {
            let outer = self.guard_top.replace(self.modes.len());
            let g = self.expr();
            self.guard_top = outer;
            Some(g?)
        } else {
            None
        };
        match (self.dialect, self.peek()) {
            (Dialect::Current, Tok::Arrow) | (Dialect::Legacy, Tok::FatArrow) => {
                self.bump();
            }
            (Dialect::Current, Tok::FatArrow) => {
                let t = self.bump();
                self.diags.push(
                    Diagnostic::error("E0218", t.span, "`=>` is now written `->` in a match arm")
                        .with_help("write `->`: `0 -> \"zero\"`"),
                );
            }
            (Dialect::Current, _) => {
                self.unexpected("`->`");
                return Err(());
            }
            (Dialect::Legacy, _) => {
                self.unexpected("`=>`");
                return Err(());
            }
        }
        self.jump_ok = self.idx();
        let body = self.arm_body()?;
        let id = self.id();
        Ok(Arm {
            id,
            pats,
            guard,
            body,
            span: self.sp(lo),
        })
    }

    /// `spawn { ... }` and `spawn f(a, b)` (spec §28) desugar to a library call that
    /// takes an owned closure, so later checks need no special case:
    ///
    /// - `$spawn(own fn() { ... })`
    /// - `{ let $a = a; let $b = b; $spawn(own fn() { f(<$a>, <$b>) }) }`
    ///
    /// Arguments are evaluated here and then owned by the task. `<$a>` moves the value
    /// out of `$a`, however the parameter is passed. User code can't spell these names.
    ///
    /// Inside a `group` the call also gets the group, and an argument that's just a
    /// variable is left alone, so the task borrows it.
    ///
    /// With `keep_all`, this and `group`, `select` and `thread.scope`
    /// are kept as written.
    fn spawn_expr(&mut self) -> PResult<Expr> {
        let kw = self.bump().span;
        self.tasks = true;
        if self.at(&Tok::LBrace) {
            let out = std::mem::replace(&mut self.in_group, false);
            let out_scope = std::mem::replace(&mut self.in_scope, false);
            let body = self.block();
            self.in_group = out;
            self.in_scope = out_scope;
            let body = body?;
            if self.keep_all {
                let at = body.span;
                let body = Box::new(self.mk_at(ExprKind::Block(body), at));
                return Ok(self.mk_at(ExprKind::Spawn(body), kw.to(at)));
            }
            return Ok(self.spawned(body, kw));
        }
        let mut call = self.postfix()?;
        let lo = call.span;
        if self.keep_all && matches!(call.kind, ExprKind::Call { .. }) {
            return Ok(self.mk_at(ExprKind::Spawn(Box::new(call)), kw.to(lo)));
        }
        let ExprKind::Call { args, .. } = &mut call.kind else {
            self.diags.push(
                Diagnostic::error("E0201", lo, "`spawn` takes a call or a block")
                    .with_help("write `spawn f(...)` or `spawn { ... }`"),
            );
            return Err(());
        };
        let mut stmts = Vec::new();
        for (i, a) in args.iter_mut().enumerate() {
            let at = a.value.expr.span;
            let stays = a.value.mode == UseMode::Mut || is_variable(&a.value.expr);
            if self.in_group && stays {
                continue;
            }
            if a.value.mode == UseMode::Mut {
                let msg = "a task cannot borrow a variable to change it outside `group`";
                let help = "give the task a value of its own, or use a channel or a `Mutex`";
                self.diags
                    .push(Diagnostic::error("E0851", a.span, msg).with_help(help));
                return Err(());
            }
            if is_constant(&a.value.expr) {
                continue;
            }
            let name = Ident {
                name: format!("$arg{i}"),
                span: at,
            };
            let inner = Ident {
                name: "$value".into(),
                span: at,
            };
            let taken = self.mk_at(ExprKind::Name(name.clone()), at);
            let given = self.mk_at(ExprKind::Name(inner.clone()), at);
            let arm = Arm {
                id: self.id(),
                pats: vec![Pattern {
                    id: self.id(),
                    kind: PatKind::Name(inner),
                    span: at,
                }],
                guard: None,
                body: given,
                span: at,
            };
            let moved = self.mk_at(
                ExprKind::Match {
                    mode: UseMode::Own,
                    scrutinee: Box::new(taken),
                    arms: vec![arm],
                },
                at,
            );
            let plain = Value {
                mode: UseMode::Plain,
                mode_span: None,
                expr: moved,
            };
            let value = std::mem::replace(&mut a.value, plain);
            let pat = Pattern {
                id: self.id(),
                kind: PatKind::Name(name),
                span: at,
            };
            stmts.push(Stmt {
                id: self.id(),
                kind: StmtKind::Let {
                    is_var: false,
                    pat,
                    ty: None,
                    value,
                },
                span: at,
            });
        }
        let body = self.block_of(call, lo);
        let spawn = self.spawned(body, kw);
        if stmts.is_empty() {
            return Ok(spawn);
        }
        let span = spawn.span;
        stmts.push(Stmt {
            id: self.id(),
            kind: StmtKind::Expr(spawn),
            span,
        });
        let id = self.id();
        Ok(self.mk_at(ExprKind::Block(Block { id, stmts, span }), span))
    }

    fn mk_at(&mut self, kind: ExprKind, span: Span) -> Expr {
        let id = self.id();
        Expr { id, kind, span }
    }

    fn block_of(&mut self, e: Expr, span: Span) -> Block {
        Block {
            id: self.id(),
            stmts: vec![Stmt {
                id: self.id(),
                kind: StmtKind::Expr(e),
                span,
            }],
            span,
        }
    }

    fn spawned(&mut self, body: Block, kw: Span) -> Expr {
        let span = kw.to(body.span);
        let f = self.mk_at(
            ExprKind::Closure {
                is_own: true,
                params: Vec::new(),
                ret: None,
                body,
            },
            span,
        );
        let mut args = vec![(UseMode::Plain, f)];
        if self.in_group {
            args.push((UseMode::Mut, self.hidden(GROUP, kw)));
        }
        self.hidden_call(SPAWN, args, kw, span)
    }

    /// A name that user code can't spell.
    fn hidden(&mut self, name: &str, span: Span) -> Expr {
        let name = name.to_string();
        self.mk_at(ExprKind::Name(Ident { name, span }), span)
    }

    fn hidden_call(
        &mut self,
        callee: &str,
        args: Vec<(UseMode, Expr)>,
        at: Span,
        span: Span,
    ) -> Expr {
        let callee = Box::new(self.hidden(callee, at));
        let args = args.into_iter().map(|(mode, expr)| Arg {
            name: None,
            value: Value {
                mode,
                mode_span: None,
                expr,
            },
            span,
        });
        let args = args.collect();
        self.mk_at(ExprKind::Call { callee, args }, span)
    }

    /// `group { ... }` (spec §30.1) desugars to a block that starts with `var $group =
    /// $new_group()`, which holds the group's tasks, and whose value is the original
    /// block. That variable is dropped last, and by then no task is left.
    fn group_expr(&mut self) -> PResult<Expr> {
        let kw = self.bump().span;
        self.tasks = true;
        let out = std::mem::replace(&mut self.in_group, true);
        let body = self.block();
        self.in_group = out;
        let body = body?;
        let span = kw.to(body.span);
        if self.keep_all {
            return Ok(self.mk_at(ExprKind::Group(body), span));
        }
        Ok(self.grouped(body, GROUP, kw, span))
    }

    /// Whether `callee` refers to `what` in `std.thread`, judging by the imports alone.
    /// The checker finds out if the name means something else here.
    fn of_threads(&self, callee: &Expr, what: &str) -> bool {
        match &callee.kind {
            ExprKind::Name(n) => what == "scope" && self.scopes.contains(&n.name),
            ExprKind::Field { base, name } => {
                name.name == what
                    && matches!(&base.kind, ExprKind::Name(n) if self.threads.contains(&n.name))
            }
            _ => false,
        }
    }

    /// `thread.spawn(f)` in the closure of a `thread.scope` (spec §32.2): also pass it
    /// the scope's threads. Like a task in a `group`, the thread borrows variables from
    /// outside; with `own fc` it takes what it uses along.
    fn thread_of_scope(&mut self, callee: &Expr, args: &mut Vec<Arg>) {
        let [Arg { value, .. }] = &mut args[..] else {
            return;
        };
        if let ExprKind::Closure { is_own, .. } = &mut value.expr.kind {
            if std::mem::replace(is_own, true) {
                self.own_threads.push(value.expr.id);
            }
        }
        let span = callee.span;
        let expr = self.hidden(SCOPE, span);
        args.push(Arg {
            name: None,
            value: Value {
                mode: UseMode::Mut,
                mode_span: None,
                expr,
            },
            span,
        });
    }

    /// Makes a `thread.spawn(...)` at the end of a scope's closure an ordinary
    /// statement rather than the closure's value. The handle would refer to a thread
    /// that has already ended, and an error from that thread would get lost with it.
    fn drops_thread(&mut self, body: &mut Block) {
        let Some(Stmt {
            kind: StmtKind::Expr(x),
            span,
            ..
        }) = body.stmts.last()
        else {
            return;
        };
        let spawns = matches!(&x.kind, ExprKind::Call { callee, args }
            if self.of_threads(callee, "spawn") && args.len() == 2);
        if !spawns {
            return;
        }
        let span = *span;
        let nothing = Block {
            id: self.id(),
            stmts: Vec::new(),
            span,
        };
        let nothing = self.mk_at(ExprKind::Block(nothing), span);
        let id = self.id();
        body.stmts.push(Stmt {
            id,
            kind: StmtKind::Expr(nothing),
            span,
        });
    }

    /// Wraps `body` in its `group`, with the tasks or threads in the variable `var`.
    fn grouped(&mut self, body: Block, var: &str, kw: Span, span: Span) -> Expr {
        let value = Value {
            mode: UseMode::Plain,
            mode_span: None,
            expr: self.hidden_call(NEW_GROUP, Vec::new(), kw, kw),
        };
        let name = Ident {
            name: var.into(),
            span: kw,
        };
        let pat = Pattern {
            id: self.id(),
            kind: PatKind::Name(name),
            span: kw,
        };
        let begin = Stmt {
            id: self.id(),
            kind: StmtKind::Let {
                is_var: true,
                pat,
                ty: None,
                value,
            },
            span: kw,
        };
        let body = self.mk_at(ExprKind::Block(body), span);
        let mut all = self.block_of(body, span);
        all.stmts.insert(0, begin);
        self.mk_at(ExprKind::Group(all), span)
    }

    /// The body of a `select` arm, after its `->`.
    fn arm_body(&mut self) -> PResult<Expr> {
        if self.at(&Tok::LBrace) {
            self.block_expr()
        } else {
            self.expr()
        }
    }

    /// `select { ... }` (spec §29.1) desugars to a block that registers what each arm
    /// waits for, followed by a `match` on the arm that completed; `lib/std/rt/arm.zex`
    /// has an example. All expressions in the arms are evaluated, in order, before any
    /// variable is handed over.
    fn select_expr(&mut self) -> PResult<Expr> {
        let kw = self.bump().span;
        self.tasks = true;
        let open = self.expect(Tok::LBrace)?.span;
        self.modes.push(true);
        let saved = std::mem::replace(&mut self.no_struct, false);
        let base = self.modes.len();
        let mut arms: Vec<SelArm> = Vec::new();
        // `after d -> body`, or `else -> body`, which has no duration.
        let mut other: Option<(Option<Expr>, Expr)> = None;
        let mut bad = false;
        loop {
            loop {
                if *self.raw() == Tok::Newline {
                    self.pos += 1;
                } else if self.at(&Tok::Comma) || self.at(&Tok::Semi) {
                    self.bump();
                } else {
                    break;
                }
            }
            if self.at(&Tok::RBrace) || self.at(&Tok::Eof) {
                break;
            }
            let lo = self.peek_span();
            let had = other.is_some();
            match self.select_arm(&mut other) {
                Ok(arm) => {
                    if arm.is_none() && had {
                        let msg = "a `select` has one `after` or one `else`, not both";
                        self.diags.push(
                            Diagnostic::error("E0855", lo, msg)
                                .with_help("`else` does not wait at all; `after` waits so long"),
                        );
                        bad = true;
                    }
                    arms.extend(arm);
                    if !self.at(&Tok::Comma) {
                        self.stmt_end(base);
                    }
                }
                Err(()) => {
                    bad = true;
                    self.recover(base);
                }
            }
        }
        self.modes.truncate(base - 1);
        self.no_struct = saved;
        let close = self.expect_close(Tok::RBrace, open)?;
        let span = kw.to(close.span);
        if arms.is_empty() && !bad {
            self.diags.push(
                Diagnostic::error("E0855", kw, "this `select` waits for nothing")
                    .with_help(format!("an arm begins with {WAITS}")),
            );
            bad = true;
        }
        if bad {
            return Err(());
        }
        if self.keep_all {
            let arms = as_written(arms, other);
            return Ok(self.mk_at(ExprKind::Select(arms), span));
        }
        Ok(self.selected(arms, other, kw, span))
    }

    /// Parses one arm. Returns `None` if it was an `after` or `else`, which goes into `other`.
    fn select_arm(&mut self, other: &mut Option<(Option<Expr>, Expr)>) -> PResult<Option<SelArm>> {
        let lo = self.peek_span();
        if self.eat_kw(Kw::Else) {
            self.select_arrow()?;
            let body = self.arm_body()?;
            *other = Some((None, body));
            return Ok(None);
        }
        let after = matches!(self.peek(), Tok::Ident(n) if n == "after")
            && !matches!(self.peek2(), Tok::Assign | Tok::Dot);
        if after {
            self.bump();
            let d = self.expr()?;
            self.select_arrow()?;
            let body = self.arm_body()?;
            *other = Some((Some(d), body));
            return Ok(None);
        }
        let name = match self.peek() {
            Tok::Ident(_) if *self.peek2() == Tok::Assign => {
                let n = self.ident()?;
                self.bump();
                Some(n)
            }
            _ => None,
        };
        let call = self.expr()?;
        let op = self.select_op(&call)?;
        if name.is_none() && matches!(op, SelOp::Wait) {
            self.diags.push(
                Diagnostic::error("E0855", call.span, "the result of the task is lost")
                    .with_help("name it: `r = t.wait() -> ...`"),
            );
            return Err(());
        }
        self.select_arrow()?;
        let body = self.arm_body()?;
        Ok(Some(SelArm {
            name,
            op,
            call,
            body,
            span: self.sp(lo),
        }))
    }

    fn select_arrow(&mut self) -> PResult<()> {
        self.expect(Tok::Arrow)?;
        self.jump_ok = self.idx();
        Ok(())
    }

    fn select_op(&mut self, call: &Expr) -> PResult<SelOp> {
        if let ExprKind::Call { callee, args } = &call.kind {
            if let ExprKind::Field { base, name } = &callee.kind {
                match (name.name.as_str(), &args[..]) {
                    ("recv", []) => return Ok(SelOp::Recv),
                    ("send", [a]) => {
                        let held = a.value.mode == UseMode::Own && is_variable(&a.value.expr);
                        return Ok(if held { SelOp::SendOwn } else { SelOp::Send });
                    }
                    ("wait", []) if is_variable(base) => return Ok(SelOp::Wait),
                    ("wait", []) => {
                        let msg = "a `select` waits for a task that has a name";
                        self.diags.push(
                            Diagnostic::error("E0855", base.span, msg)
                                .with_help("write `fix t = ...` before the `select`"),
                        );
                        return Err(());
                    }
                    _ => {}
                }
            }
        }
        self.diags.push(
            Diagnostic::error("E0855", call.span, "a `select` cannot wait for this")
                .with_help(format!("an arm begins with {WAITS}")),
        );
        Err(())
    }

    fn selected(
        &mut self,
        arms: Vec<SelArm>,
        other: Option<(Option<Expr>, Expr)>,
        kw: Span,
        span: Span,
    ) -> Expr {
        let n = arms.len();
        let list = "$arms";
        let elem = Box::new(self.hidden_call(ARM, Vec::new(), kw, kw));
        let count = Box::new(self.mk_at(ExprKind::Int(n as u128), kw));
        let all = self.mk_at(ExprKind::RepeatList { elem, count }, kw);
        let mut stmts = vec![self.hidden_let(list, true, all, kw)];
        let mut last = Vec::new();
        let mut chosen = Vec::new();
        for (i, arm) in arms.into_iter().enumerate() {
            let at = arm.call.span;
            let slot = format!("$slot{i}");
            let done = match arm.op {
                SelOp::Wait => {
                    let ExprKind::Call { callee, .. } = &arm.call.kind else {
                        unreachable!("an arm is a call")
                    };
                    let ExprKind::Field { base, .. } = &callee.kind else {
                        unreachable!("an arm is a call of a method")
                    };
                    let task = self.same_place(base);
                    let place = self.element(list, i, at);
                    last.push(self.method(task, "$wait_arm", vec![(UseMode::Mut, place)], at));
                    arm.call
                }
                op => {
                    let ExprKind::Call { callee, mut args } = arm.call.kind else {
                        unreachable!("an arm is a call")
                    };
                    let ExprKind::Field { base, .. } = callee.kind else {
                        unreachable!("an arm is a call of a method")
                    };
                    let mut own = None;
                    let (how, given) = match op {
                        SelOp::Recv => ("$recv_arm", Vec::new()),
                        SelOp::SendOwn => {
                            own = args.pop();
                            ("$own_arm", Vec::new())
                        }
                        _ => ("$send_arm", args),
                    };
                    let mut made = self.method(*base, how, Vec::new(), at);
                    if let ExprKind::Call { args, .. } = &mut made.kind {
                        *args = given;
                    }
                    stmts.push(self.hidden_let(&slot, true, made, at));
                    if let Some(a) = &own {
                        let from = self.same_place(&a.value.expr);
                        let me = self.hidden(&slot, at);
                        last.push(self.method(me, "$lend", vec![(UseMode::Mut, from)], at));
                    }
                    let (me, place) = (self.hidden(&slot, at), self.element(list, i, at));
                    last.push(self.method(me, "$ready", vec![(UseMode::Mut, place)], at));
                    let (me, place) = (self.hidden(&slot, at), self.element(list, i, at));
                    match (op, own) {
                        (SelOp::Recv, _) if arm.name.is_some() => {
                            self.method(me, "$take", Vec::new(), at)
                        }
                        (SelOp::Recv, _) => self.method(me, "$skip", Vec::new(), at),
                        (_, own) => {
                            let mut went = match own {
                                None => self.method(me, "$sent", Vec::new(), at),
                                Some(_) => self.method(me, "$sent_own", Vec::new(), at),
                            };
                            if let ExprKind::Call { args, .. } = &mut went.kind {
                                args.push(Arg {
                                    name: None,
                                    value: Value {
                                        mode: UseMode::Plain,
                                        mode_span: None,
                                        expr: place,
                                    },
                                    span: at,
                                });
                                args.extend(own.map(|a| Arg { name: None, ..a }));
                            }
                            match arm.name {
                                Some(_) => went,
                                None => {
                                    self.hidden_call(SENT, vec![(UseMode::Plain, went)], at, at)
                                }
                            }
                        }
                    }
                }
            };
            let first = match arm.name {
                Some(name) => {
                    let pat = Pattern {
                        id: self.id(),
                        span: name.span,
                        kind: PatKind::Name(name),
                    };
                    self.let_of(pat, false, done, at)
                }
                None => Stmt {
                    id: self.id(),
                    kind: StmtKind::Expr(done),
                    span: at,
                },
            };
            let mut block = self.block_of(arm.body, arm.span);
            block.stmts.insert(0, first);
            let body = self.mk_at(ExprKind::Block(block), arm.span);
            chosen.push((body, arm.span));
        }
        let waits = !matches!(other, Some((None, _)));
        let mut limit = ExprKind::None;
        let mut limit_at = kw;
        if let Some((time, body)) = other {
            let at = body.span;
            if let Some(d) = time {
                limit_at = d.span;
                stmts.push(self.hidden_let("$after", false, d, limit_at));
                limit = self.hidden("$after", limit_at).kind;
            }
            chosen.push((body, at));
        }
        for e in last {
            stmts.push(Stmt {
                id: self.id(),
                span: e.span,
                kind: StmtKind::Expr(e),
            });
        }
        let first = self.element(list, 0, kw);
        let args = vec![
            (UseMode::Mut, first),
            (UseMode::Plain, self.mk_at(ExprKind::Int(n as u128), kw)),
            (UseMode::Plain, self.mk_at(limit, limit_at)),
            (UseMode::Plain, self.mk_at(ExprKind::Bool(waits), kw)),
        ];
        let which = self.hidden_call(SELECT, args, kw, kw);
        let end = chosen.len() - 1;
        let mut arms = Vec::new();
        for (i, (body, at)) in chosen.into_iter().enumerate() {
            let kind = if i == end {
                PatKind::Wild
            } else {
                PatKind::Lit(Box::new(self.mk_at(ExprKind::Int(i as u128), kw)))
            };
            let pat = Pattern {
                id: self.id(),
                kind,
                span: at,
            };
            arms.push(Arm {
                id: self.id(),
                pats: vec![pat],
                guard: None,
                body,
                span: at,
            });
        }
        let m = self.mk_at(
            ExprKind::Match {
                mode: UseMode::Plain,
                scrutinee: Box::new(which),
                arms,
            },
            span,
        );
        stmts.push(Stmt {
            id: self.id(),
            kind: StmtKind::Expr(m),
            span,
        });
        let id = self.id();
        self.mk_at(ExprKind::Block(Block { id, stmts, span }), span)
    }

    /// Builds a second read of a variable or of one of its fields.
    fn same_place(&mut self, e: &Expr) -> Expr {
        let kind = match &e.kind {
            ExprKind::Field { base, name } => ExprKind::Field {
                base: Box::new(self.same_place(base)),
                name: name.clone(),
            },
            k => k.clone(),
        };
        self.mk_at(kind, e.span)
    }

    /// `list[i]`, for a hidden list.
    fn element(&mut self, list: &str, i: usize, at: Span) -> Expr {
        let base = Box::new(self.hidden(list, at));
        let expr = self.mk_at(ExprKind::Int(i as u128), at);
        let index = Box::new(Value {
            mode: UseMode::Plain,
            mode_span: None,
            expr,
        });
        self.mk_at(ExprKind::Index { base, index }, at)
    }

    /// `base.name(args)`, with a `name` that user code can't spell.
    fn method(&mut self, base: Expr, name: &str, args: Vec<(UseMode, Expr)>, at: Span) -> Expr {
        let mut call = self.hidden_call(name, args, at, at);
        if let ExprKind::Call { callee, .. } = &mut call.kind {
            callee.kind = ExprKind::Field {
                base: Box::new(base),
                name: Ident {
                    name: name.into(),
                    span: at,
                },
            };
        }
        call
    }

    fn hidden_let(&mut self, name: &str, is_var: bool, expr: Expr, at: Span) -> Stmt {
        let pat = Pattern {
            id: self.id(),
            kind: PatKind::Name(Ident {
                name: name.into(),
                span: at,
            }),
            span: at,
        };
        self.let_of(pat, is_var, expr, at)
    }

    fn let_of(&mut self, pat: Pattern, is_var: bool, expr: Expr, span: Span) -> Stmt {
        Stmt {
            id: self.id(),
            kind: StmtKind::Let {
                is_var,
                pat,
                ty: None,
                value: Value {
                    mode: UseMode::Plain,
                    mode_span: None,
                    expr,
                },
            },
            span,
        }
    }

    fn closure(&mut self) -> PResult<Expr> {
        let scope = std::mem::take(&mut self.scope_next);
        let lo = self.peek_span();
        let is_own = self.eat_kw(Kw::Own);
        self.expect_fc()?;
        let open = self.expect(Tok::LParen)?.span;
        self.modes.push(false);
        let mut params = Vec::new();
        loop {
            if self.at(&Tok::RParen) {
                break;
            }
            let mode = if self.eat_kw(Kw::Mut) {
                Mode::Mut
            } else if self.eat_kw(Kw::Own) {
                Mode::Own
            } else {
                Mode::Read
            };
            let name = self.ident()?;
            let ty = if self.eat(&Tok::Colon) {
                Some(self.ty()?)
            } else {
                None
            };
            let id = self.id();
            params.push(ClosureParam { id, mode, name, ty });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.modes.pop();
        self.expect_close(Tok::RParen, open)?;
        let ret = self.sig_ret()?;
        let out = std::mem::replace(&mut self.in_group, false);
        let out_scope = std::mem::replace(&mut self.in_scope, scope);
        let body = self.block();
        self.in_group = out;
        self.in_scope = out_scope;
        let mut body = body?;
        if scope && !self.keep_all {
            self.tasks = true;
            let span = body.span;
            if ret.is_none() {
                self.drops_thread(&mut body);
            }
            let all = self.grouped(body, SCOPE, span, span);
            body = self.block_of(all, span);
        }
        Ok(self.mk(
            ExprKind::Closure {
                is_own,
                params,
                ret,
                body,
            },
            lo,
        ))
    }

    fn jump(&mut self) -> PResult<Expr> {
        let allowed = self.idx() == self.jump_ok;
        let t = self.bump();
        let lo = t.span;
        let kind = match t.tok {
            Tok::Kw(Kw::Return) => {
                let ends = matches!(
                    self.peek(),
                    Tok::Newline
                        | Tok::RBrace
                        | Tok::Semi
                        | Tok::RParen
                        | Tok::RBracket
                        | Tok::Comma
                        | Tok::Eof
                );
                if ends {
                    ExprKind::Return(None)
                } else {
                    ExprKind::Return(Some(Box::new(self.expr()?)))
                }
            }
            Tok::Kw(Kw::Fail) => ExprKind::Fail(Box::new(self.expr()?)),
            Tok::Kw(Kw::Break) | Tok::Kw(Kw::Continue) => {
                let label = if let Tok::Ident(name) = self.raw().clone() {
                    let t = self.bump();
                    Some(Ident { name, span: t.span })
                } else {
                    None
                };
                if t.tok == Tok::Kw(Kw::Break) {
                    ExprKind::Break(label)
                } else {
                    ExprKind::Continue(label)
                }
            }
            _ => unreachable!("jump keyword"),
        };
        if !allowed {
            let word = match &t.tok {
                Tok::Kw(k) => k.as_str(),
                _ => "jump",
            };
            self.error(
                "E0201",
                lo,
                format!("`{word}` can only start a statement, follow `else` or form a match arm"),
            );
        }
        Ok(self.mk(kind, lo))
    }

    // ---- patterns

    fn pattern(&mut self) -> PResult<Pattern> {
        self.enter()?;
        let r = self.pattern_inner();
        self.leave();
        r
    }

    fn mkpat(&mut self, kind: PatKind, lo: Span) -> Pattern {
        let id = self.id();
        Pattern {
            id,
            kind,
            span: self.sp(lo),
        }
    }

    fn lit_pattern_expr(&mut self) -> PResult<Expr> {
        let lo = self.peek_span();
        let kind = match self.peek().clone() {
            Tok::Int(v) => ExprKind::Int(v),
            Tok::Float(v) => ExprKind::Float(v),
            Tok::Duration(v) => ExprKind::Duration(v),
            Tok::Size(v) => ExprKind::Size(v),
            Tok::Char(c) => ExprKind::Char(c),
            Tok::Kw(Kw::True) => ExprKind::Bool(true),
            Tok::Kw(Kw::False) => ExprKind::Bool(false),
            Tok::Str(pieces) => {
                let mut s = String::new();
                for p in pieces {
                    match p {
                        StrPiece::Text(t) => s.push_str(&t),
                        StrPiece::Interp { span, .. } => {
                            self.error(
                                "E0208",
                                span,
                                "a string pattern cannot contain interpolation",
                            );
                        }
                    }
                }
                ExprKind::Str(vec![StrPart::Text(s)])
            }
            Tok::Minus => {
                self.error(
                    "E0208",
                    lo,
                    "literal patterns cannot be negative; use a guard `x if x < 0`",
                );
                return Err(());
            }
            _ => {
                self.unexpected("a literal");
                return Err(());
            }
        };
        self.bump();
        Ok(self.mk(kind, lo))
    }

    fn pattern_inner(&mut self) -> PResult<Pattern> {
        let lo = self.peek_span();
        match self.peek().clone() {
            Tok::Ident(ref s) if s == "_" => {
                self.bump();
                Ok(self.mkpat(PatKind::Wild, lo))
            }
            Tok::Int(_)
            | Tok::Float(_)
            | Tok::Duration(_)
            | Tok::Size(_)
            | Tok::Char(_)
            | Tok::Str(_)
            | Tok::Minus
            | Tok::Kw(Kw::True)
            | Tok::Kw(Kw::False) => {
                let e = self.lit_pattern_expr()?;
                if matches!(self.peek(), Tok::DotDot | Tok::DotDotEq) {
                    let inclusive = self.bump().tok == Tok::DotDotEq;
                    let hi = self.lit_pattern_expr()?;
                    return Ok(self.mkpat(
                        PatKind::Range {
                            lo: Box::new(e),
                            hi: Box::new(hi),
                            inclusive,
                        },
                        lo,
                    ));
                }
                Ok(self.mkpat(PatKind::Lit(Box::new(e)), lo))
            }
            Tok::Kw(Kw::None) => {
                self.bump();
                Ok(self.mkpat(PatKind::None, lo))
            }
            Tok::Ident(_) => {
                let mut path = vec![self.ident()?];
                while self.at(&Tok::Dot) && matches!(self.peek2(), Tok::Ident(_)) {
                    self.bump();
                    path.push(self.ident()?);
                }
                if self.at(&Tok::LParen) {
                    return self.ctor_pattern(path, lo);
                }
                if path.len() > 1 {
                    let names: Vec<&str> = path.iter().map(|p| p.name.as_str()).collect();
                    let last = path.last().map(|p| p.name.clone()).unwrap_or_default();
                    let span = self.sp(lo);
                    self.diags.push(
                        crate::diag::Diagnostic::error(
                            "E0208",
                            span,
                            format!("`{}` is not a pattern", names.join(".")),
                        )
                        .with_help(format!("write the variant bare: `{last}`")),
                    );
                    return Ok(self.mkpat(PatKind::Error, lo));
                }
                let name = path.pop().expect("one segment");
                Ok(self.mkpat(PatKind::Name(name), lo))
            }
            Tok::LParen => {
                let open = self.bump().span;
                self.modes.push(false);
                let mut elems = Vec::new();
                loop {
                    if self.at(&Tok::RParen) {
                        break;
                    }
                    elems.push(self.pattern()?);
                    if !self.eat(&Tok::Comma) {
                        break;
                    }
                }
                self.modes.pop();
                self.expect_close(Tok::RParen, open)?;
                if elems.len() < 2 {
                    self.error(
                        "E0208",
                        self.sp(open),
                        "a tuple pattern needs at least two elements",
                    );
                    return Ok(self.mkpat(PatKind::Error, lo));
                }
                Ok(self.mkpat(PatKind::Tuple(elems), lo))
            }
            _ => {
                let i = self.idx();
                if self.last_err_idx != Some(i) {
                    self.last_err_idx = Some(i);
                    let t = &self.toks[i];
                    let label = format!("expected a pattern, found {}", t.tok.describe());
                    let span = t.span;
                    self.error("E0208", span, label);
                }
                Err(())
            }
        }
    }

    fn ctor_pattern(&mut self, path: Vec<Ident>, lo: Span) -> PResult<Pattern> {
        let open = self.bump().span;
        self.modes.push(false);
        let mut subs = Vec::new();
        let mut rest = false;
        loop {
            if self.at(&Tok::RParen) {
                break;
            }
            if self.at(&Tok::DotDot) {
                self.bump();
                rest = true;
                if !self.at(&Tok::RParen) {
                    self.error("E0208", self.peek_span(), "`..` must come last");
                    return Err(());
                }
                break;
            }
            let name = if matches!(self.peek(), Tok::Ident(_)) && *self.peek2() == Tok::Colon {
                let n = self.ident()?;
                self.bump();
                Some(n)
            } else {
                None
            };
            let pat = self.pattern()?;
            subs.push(SubPat { name, pat });
            if !self.eat(&Tok::Comma) {
                break;
            }
        }
        self.modes.pop();
        self.expect_close(Tok::RParen, open)?;
        Ok(self.mkpat(PatKind::Ctor { path, subs, rest }, lo))
    }
}
