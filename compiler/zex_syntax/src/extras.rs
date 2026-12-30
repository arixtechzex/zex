//! Source details that the AST drops but the formatter and the
//! language server need. Collecting them never affects the
//! tokens or the tree.

use crate::ast::NodeId;
use crate::span::Span;

#[derive(Debug, Default)]
pub struct Extras {
    /// Keep code that a build would leave out: declarations stay
    /// regardless of their `@if`, and a `const if` becomes a `ConstIf`
    /// with all its branches. The resulting tree is good for printing, not
    /// for type checking.
    pub keep_all: bool,
    /// Every comment, in order, except those inside string literals.
    pub comments: Vec<Comment>,
    /// Every pair of parentheses around a single expression, innermost first for
    /// `((x))`. Those inside string literals are left out.
    pub parens: Vec<Paren>,
    /// Every `extern "C" { ... }` block. Its declarations also appear as items of the module.
    pub externs: Vec<ExternBlock>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Comment {
    /// Excludes the line terminator.
    pub span: Span,
    pub kind: CommentKind,
    pub place: Place,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommentKind {
    /// `// ...`
    Line,
    /// `/// ...`, but not `//// ...`
    Doc,
    /// `/* ... */`
    Block,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// Alone on its lines
    Alone,
    /// Preceded by code on its first line, but nothing follows it on its last
    End,
    /// Followed by code on its last line
    Inside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Paren {
    /// The expression inside. In the tree, its span is that of its
    /// outermost parentheses.
    pub expr: NodeId,
    /// From `(` to `)`
    pub span: Span,
    /// The contents, minus surrounding whitespace and comments
    pub inner: Span,
}

#[derive(Clone, Debug)]
pub struct ExternBlock {
    /// From the first annotation, or `extern` if there are none, to `}`
    pub span: Span,
    /// `{`
    pub open: Span,
    /// The items it produced. An empty block produces a single synthetic
    /// `ItemKind::Link`, which has no source text of its own.
    pub items: Vec<NodeId>,
    /// Number of annotations before `extern`. Every item gets a copy of them, placed
    /// after its own annotations.
    pub annotations: usize,
}
