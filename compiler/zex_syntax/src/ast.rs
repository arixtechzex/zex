//! Abstract syntax tree. Covers the full grammar (spec Appendix A), including forms
//! that are only reported as unsupported (E09xx).

use crate::span::{FileId, Span};
use crate::token::FormatSpec;

/// Unique AST node id, across all modules of a compilation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct NodeId(pub u32);

#[derive(Clone, Debug)]
pub struct Ident {
    pub name: String,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Module {
    pub file: FileId,
    pub items: Vec<Item>,
    /// Total size of its tokens in bytes, which feeds the per-phase work budgets
    /// (`lexer::code_bytes`).
    pub code: u64,
    /// Uses `spawn`, or refers to the library's `Task` or channels. Such a module needs
    /// the task library even if nothing imports it (spec §28).
    pub tasks: bool,
    /// Mentions `signals` from `std.proc`, which runs a task.
    pub signals: bool,
    /// Thread closures of a `thread.scope` that were written `own fc`. In the tree
    /// they're all `own`, like the closure of a `spawn`.
    pub own_threads: Vec<NodeId>,
}

#[derive(Clone, Debug)]
pub struct Annotation {
    pub id: NodeId,
    pub path: Vec<Ident>,
    pub args: Option<Vec<Arg>>,
    pub span: Span,
}

impl Annotation {
    /// Whether this is a plain `@name`, with no module path.
    pub fn is(&self, name: &str) -> bool {
        self.path.len() == 1 && self.path[0].name == name
    }

    /// The argument of an annotation that takes a single string, e.g. `@link("m")`.
    pub fn text(&self) -> Option<String> {
        match self.args.as_deref() {
            Some([a]) if a.name.is_none() => match &a.value.expr.kind {
                ExprKind::Str(ps) => match ps.as_slice() {
                    [StrPart::Text(t)] => Some(t.clone()),
                    _ => None,
                },
                _ => None,
            },
            _ => None,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Item {
    pub id: NodeId,
    pub annotations: Vec<Annotation>,
    pub is_pub: bool,
    pub kind: ItemKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum ItemKind {
    Import(Import),
    Const(ConstDecl),
    Fn(FnDecl),
    Type(TypeDecl),
    Interface(InterfaceDecl),
    Test(TestDecl),
    /// `static [var] NAME: T = expr`
    Static(StaticDecl),
    /// An `extern "C"` block with nothing in it. All that matters
    /// is its `@link`.
    Link,
    /// `annotation NAME(...)`
    AnnotationDecl(AnnotationDecl),
    /// `const assert(...)`
    ConstAssert(ConstAssert),
}

#[derive(Clone, Debug)]
pub struct Import {
    pub path: Vec<Ident>,
    pub kind: ImportKind,
}

#[derive(Clone, Debug)]
pub enum ImportKind {
    Plain,
    Alias(Ident),
    Names(Vec<Ident>),
}

#[derive(Clone, Debug)]
pub struct ConstDecl {
    pub id: NodeId,
    pub name: Ident,
    pub ty: Option<TypeExpr>,
    pub value: Expr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FnQual {
    Plain,
    Const,
    Unsafe,
}

#[derive(Clone, Debug)]
pub struct FnDecl {
    pub id: NodeId,
    pub qual: FnQual,
    pub is_pub: bool,
    pub annotations: Vec<Annotation>,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub params: Vec<Param>,
    pub ret: Option<RetType>,
    /// `None` for extern functions and for interface methods without a default body.
    pub body: Option<Block>,
    /// `...` in an extern C signature
    pub variadic: bool,
    /// Declared `extern "C"` (spec §23).
    pub is_extern: bool,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum RetType {
    Type(TypeExpr),
    /// `!` after a signature (`-> !` in the legacy syntax)
    Bang(Span),
}

#[derive(Clone, Debug)]
pub struct GenericParam {
    pub id: NodeId,
    pub name: Ident,
    pub bounds: Vec<TypeExpr>,
    /// A `const N: T` value parameter.
    pub is_const: bool,
    pub const_ty: Option<TypeExpr>,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    Read,
    Mut,
    Own,
    /// A `const` parameter.
    Const,
}

#[derive(Clone, Debug)]
pub struct Param {
    pub id: NodeId,
    pub annotations: Vec<Annotation>,
    pub mode: Mode,
    pub mode_span: Option<Span>,
    pub is_self: bool,
    pub name: Ident,
    /// `None` only for `self`
    pub ty: Option<TypeExpr>,
    pub where_clause: Option<Expr>,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct TypeDecl {
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    /// `view type` (spec §19)
    pub is_view: bool,
    pub impls: Vec<ImplRef>,
    pub body: TypeBody,
}

#[derive(Clone, Debug)]
pub struct ImplRef {
    pub is_unsafe: bool,
    pub ty: TypeExpr,
}

#[derive(Clone, Debug)]
pub enum TypeBody {
    Members(Vec<Member>),
    /// `type Name` in an `extern` block (spec §23). Only usable behind a pointer.
    Opaque,
    Alias {
        ty: TypeExpr,
        where_clause: Option<Expr>,
    },
}

#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)]
pub enum Member {
    Field(Field),
    Variant(Variant),
    Method(FnDecl),
}

#[derive(Clone, Debug)]
pub struct Field {
    pub id: NodeId,
    pub annotations: Vec<Annotation>,
    pub is_pub: bool,
    /// `mut` or `own` on a view field
    pub mode: Mode,
    pub name: Ident,
    pub ty: TypeExpr,
    pub where_clause: Option<Expr>,
    pub default: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub id: NodeId,
    pub annotations: Vec<Annotation>,
    pub name: Ident,
    pub fields: Option<Vec<Field>>,
    pub value: Option<Expr>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct InterfaceDecl {
    /// `unsafe interface` (spec §22.1): implementing it is a promise the
    /// compiler can't check.
    pub is_unsafe: bool,
    pub name: Ident,
    pub generics: Vec<GenericParam>,
    pub supers: Vec<TypeExpr>,
    pub methods: Vec<FnDecl>,
}

#[derive(Clone, Debug)]
pub struct TestDecl {
    pub name: String,
    pub name_span: Span,
    pub body: Block,
}

#[derive(Clone, Debug)]
pub struct StaticDecl {
    pub id: NodeId,
    pub is_var: bool,
    pub name: Ident,
    pub ty: TypeExpr,
    pub value: Expr,
}

#[derive(Clone, Debug)]
pub struct AnnotationDecl {
    pub name: Ident,
    pub params: Vec<Param>,
    pub targets: Vec<Ident>,
}

#[derive(Clone, Debug)]
pub struct ConstAssert {
    pub cond: Expr,
    pub message: Option<Expr>,
}

// ---- types

#[derive(Clone, Debug)]
pub struct TypeExpr {
    pub id: NodeId,
    pub kind: TypeExprKind,
    pub span: Span,
}

impl TypeExpr {
    /// Whether this was written in the short form, `[T]` for `List<T>` or `{K: V}` for
    /// `Map<K, V>`. A module can't define its own types with those names (E0303).
    ///
    /// The parser produces the same `Path` for both forms. The only difference, and
    /// what we test here, is the span of the single segment: in the short form it
    /// covers the whole type, in the long form just the name.
    pub fn is_short_form(&self) -> bool {
        match &self.kind {
            TypeExprKind::Path { segs, args } => match segs.as_slice() {
                [seg] => {
                    let arity = match seg.name.as_str() {
                        "List" => 1,
                        "Map" => 2,
                        _ => return false,
                    };
                    args.len() == arity && seg.span == self.span
                }
                _ => false,
            },
            _ => false,
        }
    }
}

#[derive(Clone, Debug)]
pub enum TypeExprKind {
    Path {
        segs: Vec<Ident>,
        args: Vec<TypeArg>,
    },
    Tuple(Vec<TypeExpr>),
    Fn {
        is_extern: bool,
        params: Vec<(Mode, TypeExpr)>,
        ret: Option<Box<RetType>>,
    },
    Optional(Box<TypeExpr>),
    /// `T!` (`err` is `None`) or `T ! E`
    Result {
        ok: Box<TypeExpr>,
        err: Option<Box<TypeExpr>>,
    },
    /// `[T; N]`
    Array {
        elem: Box<TypeExpr>,
        len: Box<Expr>,
    },
    /// `*T`
    Pointer(Box<TypeExpr>),
    /// `shared T`
    Shared(Box<TypeExpr>),
    /// `weak T`
    Weak(Box<TypeExpr>),
    Error,
}

#[derive(Clone, Debug)]
pub enum TypeArg {
    Type(Mode, TypeExpr),
    /// A generic value argument
    Expr(Expr),
}

// ---- statements

#[derive(Clone, Debug)]
pub struct Block {
    pub id: NodeId,
    pub stmts: Vec<Stmt>,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct Stmt {
    pub id: NodeId,
    pub kind: StmtKind,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssignOp {
    Assign,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
}

/// The `mut` or `own` in `mut x` / `own x` at a use site.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum UseMode {
    Plain,
    Mut,
    Own,
}

#[derive(Clone, Debug)]
pub struct Value {
    pub mode: UseMode,
    pub mode_span: Option<Span>,
    pub expr: Expr,
}

#[derive(Clone, Debug)]
pub enum StmtKind {
    Let {
        is_var: bool,
        pat: Pattern,
        ty: Option<TypeExpr>,
        value: Value,
    },
    Const(ConstDecl),
    ConstAssert(ConstAssert),
    Assign {
        op: AssignOp,
        place: Expr,
        value: Value,
    },
    Loop {
        label: Option<Ident>,
        kind: LoopKind,
        body: Block,
    },
    /// `const loop`
    ConstLoop {
        binding: Vec<BindName>,
        iter: Expr,
        body: Block,
    },
    Defer(Expr),
    /// `yield v`, or a bare `yield` when lending nothing
    /// (`Lend<void>`, spec §18.1)
    Yield(Option<Value>),
    Expr(Expr),
    /// Placeholder for a statement that failed to parse
    Error,
}

#[derive(Clone, Debug)]
pub struct BindName {
    pub id: NodeId,
    pub name: Ident,
}

#[derive(Clone, Debug)]
pub enum LoopKind {
    Infinite,
    While(Expr),
    For {
        /// One name, or several when destructuring `(a, b)`
        binding: Vec<BindName>,
        tuple: bool,
        mode: UseMode,
        iter: Expr,
    },
}

// ---- expressions

#[derive(Clone, Debug)]
pub struct Expr {
    pub id: NodeId,
    pub kind: ExprKind,
    pub span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
    BitNot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BinOp {
    Or,
    And,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    In,
    NotIn,
    BitOr,
    BitXor,
    BitAnd,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

impl BinOp {
    pub fn as_str(self) -> &'static str {
        match self {
            BinOp::Or => "||",
            BinOp::And => "&&",
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
            BinOp::In => "in",
            BinOp::NotIn => "!in",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::BitAnd => "&",
            BinOp::Shl => "<<",
            BinOp::Shr => ">>",
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => "%",
        }
    }
}

#[derive(Clone, Debug)]
pub enum StrPart {
    Text(String),
    Interp {
        expr: Box<Expr>,
        format: Option<FormatSpec>,
        span: Span,
    },
}

#[derive(Clone, Debug)]
pub struct Arg {
    pub name: Option<Ident>,
    pub value: Value,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct ClosureParam {
    pub id: NodeId,
    pub mode: Mode,
    pub name: Ident,
    pub ty: Option<TypeExpr>,
}

#[derive(Clone, Debug)]
pub struct Arm {
    pub id: NodeId,
    pub pats: Vec<Pattern>,
    pub guard: Option<Expr>,
    pub body: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct SelectArm {
    pub kind: SelectArmKind,
    pub body: Expr,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub enum SelectArmKind {
    Recv { name: Option<Ident>, expr: Expr },
    After(Expr),
    Else,
}

#[derive(Clone, Debug)]
pub enum ExprKind {
    Int(u128),
    Float(f64),
    Duration(i64),
    Size(i64),
    Char(char),
    Bool(bool),
    None,
    Str(Vec<StrPart>),
    /// `c"..."`
    CStr(String),
    Name(Ident),
    SelfValue,
    Tuple(Vec<Value>),
    List(Vec<Value>),
    /// `[x; n]`
    RepeatList {
        elem: Box<Expr>,
        count: Box<Expr>,
    },
    Map(Vec<(Expr, Value)>),
    Unary {
        op: UnOp,
        expr: Box<Expr>,
    },
    Binary {
        op: BinOp,
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    /// `a..b` or `a..=b`. As an index either end may be missing: `xs[..b]`, `xs[a..]`,
    /// `xs[..]`, `xs[..=b]` (spec §4).
    Range {
        lo: Option<Box<Expr>>,
        hi: Option<Box<Expr>>,
        inclusive: bool,
    },
    /// `a else b`, where `b` can be a block or a jump
    Else {
        lhs: Box<Expr>,
        rhs: Box<Expr>,
    },
    Try(Box<Expr>),
    /// `name<T, ...>` followed by `(` or `.`
    Generic {
        base: Box<Expr>,
        args: Vec<TypeArg>,
    },
    Call {
        callee: Box<Expr>,
        args: Vec<Arg>,
    },
    Index {
        base: Box<Expr>,
        index: Box<Value>,
    },
    Field {
        base: Box<Expr>,
        name: Ident,
    },
    SafeField {
        base: Box<Expr>,
        name: Ident,
    },
    /// `x.[a, b]`
    DotIndex {
        base: Box<Expr>,
        args: Vec<Expr>,
    },
    As {
        expr: Box<Expr>,
        ty: TypeExpr,
    },
    If {
        cond: Box<Expr>,
        then: Block,
        /// A `Block`, or another `If` for `else if`
        els: Option<Box<Expr>>,
    },
    Match {
        mode: UseMode,
        scrutinee: Box<Expr>,
        arms: Vec<Arm>,
    },
    Block(Block),
    Closure {
        is_own: bool,
        params: Vec<ClosureParam>,
        ret: Option<RetType>,
        body: Block,
    },
    Return(Option<Box<Expr>>),
    Fail(Box<Expr>),
    Break(Option<Ident>),
    Continue(Option<Ident>),
    // Scopes, concurrency, `unsafe`, `shared`.
    With {
        name: Option<Ident>,
        expr: Box<Expr>,
        body: Block,
    },
    ConstIf {
        cond: Box<Expr>,
        then: Block,
        els: Option<Box<Expr>>,
    },
    Spawn(Box<Expr>),
    Select(Vec<SelectArm>),
    Group(Block),
    Unsafe(Block),
    /// `shared x` or `shared own x` (spec §20.2); `own` is the span of that keyword
    Shared {
        own: Option<Span>,
        expr: Box<Expr>,
    },
    Error,
}

// ---- patterns

#[derive(Clone, Debug)]
pub struct Pattern {
    pub id: NodeId,
    pub kind: PatKind,
    pub span: Span,
}

#[derive(Clone, Debug)]
pub struct SubPat {
    pub name: Option<Ident>,
    pub pat: Pattern,
}

#[derive(Clone, Debug)]
pub enum PatKind {
    Wild,
    /// A literal: number, string, char, bool, duration or size
    Lit(Box<Expr>),
    Range {
        lo: Box<Expr>,
        hi: Box<Expr>,
        inclusive: bool,
    },
    None,
    /// A binding or a unit variant; the checker decides which
    Name(Ident),
    Ctor {
        path: Vec<Ident>,
        subs: Vec<SubPat>,
        rest: bool,
    },
    Tuple(Vec<Pattern>),
    Error,
}

/// The part of a call before the `(`, see `Expr::called`.
#[derive(Clone, Copy, Debug)]
pub enum Called<'e> {
    /// `a.name` or `a?.name`: a method on the value `a`, a function in the module or
    /// type `a`, or a field holding a function.
    Member { base: &'e Expr, name: &'e Ident },
    /// Anything else, with type arguments stripped.
    Plain(&'e Expr),
}

impl Expr {
    /// Views this expression as the callee of a call. Type arguments don't affect what
    /// the receiver is, so anything that needs the receiver should go through here and
    /// treat `a.m(x)` and `a.m<T>(x)` alike.
    pub fn called(&self) -> Called<'_> {
        match &self.kind {
            ExprKind::Field { base, name } | ExprKind::SafeField { base, name } => {
                Called::Member { base, name }
            }
            ExprKind::Generic { base, .. } => base.called(),
            ExprKind::Int(..)
            | ExprKind::Float(..)
            | ExprKind::Duration(..)
            | ExprKind::Size(..)
            | ExprKind::Char(..)
            | ExprKind::Bool(..)
            | ExprKind::None
            | ExprKind::Str(..)
            | ExprKind::CStr(..)
            | ExprKind::Name(..)
            | ExprKind::SelfValue
            | ExprKind::Tuple(..)
            | ExprKind::List(..)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(..)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Else { .. }
            | ExprKind::Try(..)
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::As { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Block(..)
            | ExprKind::Closure { .. }
            | ExprKind::Return(..)
            | ExprKind::Fail(..)
            | ExprKind::Break(..)
            | ExprKind::Continue(..)
            | ExprKind::With { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Group(..)
            | ExprKind::Unsafe(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => Called::Plain(self),
        }
    }

    /// The receiver in `a.m(x)`, `a?.m(x)` and `a.m<T>(x)`.
    pub fn called_base(&self) -> Option<&Expr> {
        match self.called() {
            Called::Member { base, .. } => Some(base),
            Called::Plain(_) => None,
        }
    }
}

impl Expr {
    /// Sub-expressions that are always evaluated along with this one, in evaluation
    /// order. Excludes blocks, closure bodies, the branches of `if` and `match`, and
    /// the right-hand side of `&&`, `||` and `else`.
    pub fn eager_children(&self) -> Vec<&Expr> {
        let mut out: Vec<&Expr> = Vec::new();
        match &self.kind {
            ExprKind::Str(parts) => {
                for p in parts {
                    if let StrPart::Interp { expr, .. } = p {
                        out.push(expr);
                    }
                }
            }
            ExprKind::Tuple(vs) | ExprKind::List(vs) => out.extend(vs.iter().map(|v| &v.expr)),
            ExprKind::RepeatList { elem, count } => {
                out.push(elem);
                out.push(count);
            }
            ExprKind::Map(kvs) => {
                for (k, v) in kvs {
                    out.push(k);
                    out.push(&v.expr);
                }
            }
            ExprKind::Unary { expr, .. }
            | ExprKind::Try(expr)
            | ExprKind::As { expr, .. }
            | ExprKind::Fail(expr)
            | ExprKind::Spawn(expr)
            | ExprKind::Shared { expr, .. } => out.push(expr),
            ExprKind::Binary { op, lhs, rhs } => {
                out.push(lhs);
                if !matches!(op, BinOp::And | BinOp::Or) {
                    out.push(rhs);
                }
            }
            ExprKind::Range { lo, hi, .. } => {
                out.extend(lo.as_deref());
                out.extend(hi.as_deref());
            }
            ExprKind::Else { lhs, .. } => out.push(lhs),
            ExprKind::Generic { base, .. }
            | ExprKind::Field { base, .. }
            | ExprKind::SafeField { base, .. } => out.push(base),
            ExprKind::Call { callee, args } => {
                out.push(callee);
                out.extend(args.iter().map(|a| &a.value.expr));
            }
            ExprKind::Index { base, index } => {
                out.push(base);
                out.push(&index.expr);
            }
            ExprKind::DotIndex { base, args } => {
                out.push(base);
                out.extend(args.iter());
            }
            ExprKind::If { cond, .. } | ExprKind::ConstIf { cond, .. } => out.push(cond),
            ExprKind::Match { scrutinee, .. } => out.push(scrutinee),
            ExprKind::Return(Some(x)) => out.push(x),
            ExprKind::With { expr, .. } => out.push(expr),
            _ => {}
        }
        out
    }
}
