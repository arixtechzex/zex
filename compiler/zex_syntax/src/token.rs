//! Tokens (spec §1, Appendix A.1).

use crate::span::Span;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Kw {
    As,
    Break,
    Const,
    Continue,
    Defer,
    Else,
    Fail,
    False,
    /// `fc`: function
    Fc,
    /// `fix`: a binding that can't be reassigned
    Fix,
    /// `fn`: reserved, to suggest `fc` (E0216)
    Fn,
    If,
    Import,
    In,
    Interface,
    /// `let`: reserved, to suggest `fix` (E0217)
    Let,
    Loop,
    Match,
    Mut,
    None,
    Own,
    Pub,
    Return,
    SelfValue,
    True,
    Try,
    Type,
    Var,
    Where,
    // Keywords for ownership, tasks, scopes and C.
    Extern,
    Shared,
    Spawn,
    Static,
    Unsafe,
    Weak,
    With,
    Yield,
}

/// Which syntax a file is read as.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Dialect {
    /// `fc`, `fix`, `->` in `match`, `: T` after a signature.
    #[default]
    Current,
    /// The original syntax (`fn`, `let`, `=>`, `-> T`). We only read it in order to
    /// convert it; `fc` and `fix` are ordinary names there.
    Legacy,
}

impl Kw {
    /// Looks up a keyword of the current syntax.
    pub fn from_word(s: &str) -> Option<Kw> {
        Kw::from_word_in(s, Dialect::Current)
    }

    /// Looks up a keyword of the given dialect.
    pub fn from_word_in(s: &str, dialect: Dialect) -> Option<Kw> {
        if dialect == Dialect::Legacy && (s == "fc" || s == "fix") {
            return None;
        }
        Kw::word(s)
    }

    fn word(s: &str) -> Option<Kw> {
        Some(match s {
            "as" => Kw::As,
            "break" => Kw::Break,
            "const" => Kw::Const,
            "continue" => Kw::Continue,
            "defer" => Kw::Defer,
            "else" => Kw::Else,
            "fail" => Kw::Fail,
            "false" => Kw::False,
            "fc" => Kw::Fc,
            "fix" => Kw::Fix,
            "fn" => Kw::Fn,
            "if" => Kw::If,
            "import" => Kw::Import,
            "in" => Kw::In,
            "interface" => Kw::Interface,
            "let" => Kw::Let,
            "loop" => Kw::Loop,
            "match" => Kw::Match,
            "mut" => Kw::Mut,
            "none" => Kw::None,
            "own" => Kw::Own,
            "pub" => Kw::Pub,
            "return" => Kw::Return,
            "self" => Kw::SelfValue,
            "true" => Kw::True,
            "try" => Kw::Try,
            "type" => Kw::Type,
            "var" => Kw::Var,
            "where" => Kw::Where,
            "extern" => Kw::Extern,
            "shared" => Kw::Shared,
            "spawn" => Kw::Spawn,
            "static" => Kw::Static,
            "unsafe" => Kw::Unsafe,
            "weak" => Kw::Weak,
            "with" => Kw::With,
            "yield" => Kw::Yield,
            _ => return None,
        })
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Kw::As => "as",
            Kw::Break => "break",
            Kw::Const => "const",
            Kw::Continue => "continue",
            Kw::Defer => "defer",
            Kw::Else => "else",
            Kw::Fail => "fail",
            Kw::False => "false",
            Kw::Fc => "fc",
            Kw::Fix => "fix",
            Kw::Fn => "fn",
            Kw::If => "if",
            Kw::Import => "import",
            Kw::In => "in",
            Kw::Interface => "interface",
            Kw::Let => "let",
            Kw::Loop => "loop",
            Kw::Match => "match",
            Kw::Mut => "mut",
            Kw::None => "none",
            Kw::Own => "own",
            Kw::Pub => "pub",
            Kw::Return => "return",
            Kw::SelfValue => "self",
            Kw::True => "true",
            Kw::Try => "try",
            Kw::Type => "type",
            Kw::Var => "var",
            Kw::Where => "where",
            Kw::Extern => "extern",
            Kw::Shared => "shared",
            Kw::Spawn => "spawn",
            Kw::Static => "static",
            Kw::Unsafe => "unsafe",
            Kw::Weak => "weak",
            Kw::With => "with",
            Kw::Yield => "yield",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Align {
    Left,
    Right,
    Center,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FmtKind {
    LowerHex,
    UpperHex,
    Binary,
    Octal,
    Exp,
}

/// The parsed form of `{expr:spec}` (spec §1.4).
#[derive(Clone, Debug, PartialEq)]
pub struct FormatSpec {
    pub fill: char,
    pub align: Option<Align>,
    pub plus: bool,
    pub zero: bool,
    pub width: Option<usize>,
    pub precision: Option<usize>,
    pub kind: Option<FmtKind>,
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StrPiece {
    Text(String),
    Interp {
        tokens: Vec<Token>,
        format: Option<FormatSpec>,
        span: Span,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Tok {
    Ident(String),
    Int(u128),
    Float(f64),
    /// In nanoseconds
    Duration(i64),
    /// In bytes
    Size(i64),
    Char(char),
    Str(Vec<StrPiece>),
    CStr(String),
    Kw(Kw),
    LParen,
    RParen,
    LBracket,
    RBracket,
    LBrace,
    RBrace,
    Comma,
    Dot,
    QDot,
    Question,
    Colon,
    Semi,
    Arrow,
    FatArrow,
    At,
    Assign,
    EqEq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Amp,
    Pipe,
    Caret,
    Tilde,
    Bang,
    NotIn,
    Shl,
    Shr,
    AndAnd,
    OrOr,
    DotDot,
    DotDotEq,
    Ellipsis,
    PlusEq,
    MinusEq,
    StarEq,
    SlashEq,
    PercentEq,
    AmpEq,
    PipeEq,
    CaretEq,
    ShlEq,
    ShrEq,
    Newline,
    Eof,
}

impl Tok {
    pub fn describe(&self) -> String {
        match self {
            Tok::Ident(s) => format!("`{s}`"),
            Tok::Int(_) | Tok::Float(_) | Tok::Duration(_) | Tok::Size(_) => "number".into(),
            Tok::Char(_) => "character literal".into(),
            Tok::Str(_) | Tok::CStr(_) => "string literal".into(),
            Tok::Kw(k) => format!("`{}`", k.as_str()),
            Tok::Newline => "newline".into(),
            Tok::Eof => "end of file".into(),
            other => format!("`{}`", other.punct()),
        }
    }
    pub fn punct(&self) -> &'static str {
        match self {
            Tok::LParen => "(",
            Tok::RParen => ")",
            Tok::LBracket => "[",
            Tok::RBracket => "]",
            Tok::LBrace => "{",
            Tok::RBrace => "}",
            Tok::Comma => ",",
            Tok::Dot => ".",
            Tok::QDot => "?.",
            Tok::Question => "?",
            Tok::Colon => ":",
            Tok::Semi => ";",
            Tok::Arrow => "->",
            Tok::FatArrow => "=>",
            Tok::At => "@",
            Tok::Assign => "=",
            Tok::EqEq => "==",
            Tok::Ne => "!=",
            Tok::Lt => "<",
            Tok::Le => "<=",
            Tok::Gt => ">",
            Tok::Ge => ">=",
            Tok::Plus => "+",
            Tok::Minus => "-",
            Tok::Star => "*",
            Tok::Slash => "/",
            Tok::Percent => "%",
            Tok::Amp => "&",
            Tok::Pipe => "|",
            Tok::Caret => "^",
            Tok::Tilde => "~",
            Tok::Bang => "!",
            Tok::NotIn => "!in",
            Tok::Shl => "<<",
            Tok::Shr => ">>",
            Tok::AndAnd => "&&",
            Tok::OrOr => "||",
            Tok::DotDot => "..",
            Tok::DotDotEq => "..=",
            Tok::Ellipsis => "...",
            Tok::PlusEq => "+=",
            Tok::MinusEq => "-=",
            Tok::StarEq => "*=",
            Tok::SlashEq => "/=",
            Tok::PercentEq => "%=",
            Tok::AmpEq => "&=",
            Tok::PipeEq => "|=",
            Tok::CaretEq => "^=",
            Tok::ShlEq => "<<=",
            Tok::ShrEq => ">>=",
            _ => "?",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Token {
    pub tok: Tok,
    pub span: Span,
}
