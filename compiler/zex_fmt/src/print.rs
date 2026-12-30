//! The rules of `zex fmt` (spec §39.3), as a walk over the tree that consumes the
//! tokens of the file in order. The tree says what each token is for. The words
//! themselves come from the source, and so do parentheses and the spelling of
//! literals. If tree and tokens don't match, the walk stops. It never writes
//! anything that wasn't there.

use std::collections::HashMap;

use zex_syntax::ast::*;
use zex_syntax::extras::{Comment, ExternBlock, Extras, Place};
use zex_syntax::token::{Tok, Token};
use zex_syntax::Span;

use crate::layout::{Group, Kind, Op};

/// A file, as parsed and as tokens.
pub struct File<'a> {
    pub src: &'a str,
    pub toks: &'a [Token],
    pub module: &'a Module,
    pub extras: &'a Extras,
}

/// Returns the input for the layout, or where the tree and the tokens disagree.
pub fn print(f: &File) -> Result<(Vec<Op>, Vec<Group>), String> {
    let mut p = Printer {
        src: f.src,
        toks: f.toks,
        comments: &f.extras.comments,
        parens: HashMap::new(),
        lines: std::iter::once(0)
            .chain(f.src.match_indices('\n').map(|(i, _)| i as u32 + 1))
            .collect(),
        tok: 0,
        part: 0,
        comment: 0,
        last_end: 0,
        ops: Vec::with_capacity(f.toks.len() * 2),
        groups: Vec::new(),
        open: Vec::new(),
        hugs: Vec::new(),
        flat: false,
        deeper: false,
        wrong: None,
    };
    for x in &f.extras.parens {
        *p.parens.entry(x.expr).or_insert(0) += 1;
    }
    p.module(f.module, &f.extras.externs);
    p.last_comments();
    if p.lo() < f.src.len() as u32 {
        p.differ("the end of the file");
    }
    match p.wrong {
        Some(w) => Err(w),
        None => Ok((p.ops, p.groups)),
    }
}

/// Prints one part of a list.
type Part<'a, 'f, T> = &'f dyn Fn(&mut Printer<'a>, &'a T);

struct Printer<'a> {
    src: &'a str,
    /// Newline tokens are skipped.
    toks: &'a [Token],
    comments: &'a [Comment],
    /// Number of parentheses around an expression.
    parens: HashMap<NodeId, u32>,
    /// Start of each source line.
    lines: Vec<u32>,
    /// The next token.
    tok: usize,
    /// Bytes of it that are already printed: the first `>` of a `>>`.
    part: u32,
    /// The next comment.
    comment: usize,
    /// End of the last token.
    last_end: u32,
    ops: Vec<Op>,
    groups: Vec<Group>,
    open: Vec<usize>,
    /// Lists whose last part we're printing, until the end of its first line. The flag
    /// says whether any bracket ends that line, or just a `{`.
    hugs: Vec<(usize, bool)>,
    /// No line breaks here, except for a comment.
    flat: bool,
    /// The next operators come before a `{` whose contents are indented by one step, so
    /// indent the operators by two.
    deeper: bool,
    wrong: Option<String>,
}

/// Operators on the same level form one chain.
fn level(op: BinOp) -> u8 {
    match op {
        BinOp::Or => 0,
        BinOp::And => 1,
        BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le => 2,
        BinOp::Gt | BinOp::Ge | BinOp::In | BinOp::NotIn => 2,
        BinOp::BitOr => 3,
        BinOp::BitXor => 4,
        BinOp::BitAnd => 5,
        BinOp::Shl | BinOp::Shr => 6,
        BinOp::Add | BinOp::Sub => 7,
        BinOp::Mul | BinOp::Div | BinOp::Rem => 8,
    }
}

/// Whether a list of these is laid out as a table, with as many per line as fit.
fn is_short(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_) | ExprKind::Float(_) => true,
        ExprKind::Unary {
            op: UnOp::Neg,
            expr,
        } => matches!(expr.kind, ExprKind::Int(_) | ExprKind::Float(_)),
        ExprKind::Str(_) | ExprKind::Char(_) => e.span.hi - e.span.lo <= SHORT,
        _ => false,
    }
}

/// Longest string, in bytes, in a list laid out as a table.
const SHORT: u32 = 10;

impl<'a> Printer<'a> {
    // ---- tokens

    fn skip_newlines(&mut self) {
        while matches!(self.toks.get(self.tok), Some(t) if t.tok == Tok::Newline) {
            self.tok += 1;
        }
    }

    /// Where the next token starts.
    fn lo(&self) -> u32 {
        match self.toks.get(self.tok) {
            Some(t) if t.tok != Tok::Eof => t.span.lo + self.part,
            _ => self.src.len() as u32,
        }
    }

    /// Text of the next token; empty at the end.
    fn peek(&self) -> &'a str {
        match self.toks.get(self.tok) {
            Some(t) if t.tok != Tok::Eof => self.text(t.span.lo + self.part, t.span.hi),
            _ => "",
        }
    }

    fn text(&self, lo: u32, hi: u32) -> &'a str {
        self.src.get(lo as usize..hi as usize).unwrap_or("")
    }

    fn differ(&mut self, want: &str) {
        if self.wrong.is_none() {
            let line = self.line(self.lo()) + 1;
            let got = self.peek();
            self.wrong = Some(format!("line {line}: `{got}` is where {want} should be"));
        }
    }

    /// Moves past `n` bytes of the next token, or all of it.
    fn advance(&mut self, n: usize) {
        let lo = self.lo();
        if n < self.peek().len() {
            self.part += n as u32;
        } else {
            self.tok += 1;
            self.part = 0;
            self.skip_newlines();
        }
        self.last_end = lo + n as u32;
    }

    /// Prints the next token, which must be `s`. Only `>` can be part of a longer one.
    fn t(&mut self, s: &'static str) {
        self.flush();
        self.bare(s);
    }

    /// Same, but comments before the token are printed after it.
    fn bare(&mut self, s: &'static str) {
        if self.wrong.is_some() {
            return;
        }
        let next = self.peek();
        if next == s || s == ">" && next.starts_with('>') {
            self.ops.push(Op::Lit(s));
            self.advance(s.len());
        } else {
            self.differ(&format!("`{s}`"));
        }
    }

    /// Prints the next token unchanged: a name or a literal.
    fn word(&mut self) {
        self.flush();
        if self.wrong.is_some() {
            return;
        }
        let (lo, s) = (self.lo(), self.peek());
        if s.is_empty() {
            return self.differ("a word");
        }
        let hi = lo + s.len() as u32;
        if s.contains('\n') {
            self.first_line_ends(true);
            self.ops.push(Op::Lines(lo, hi));
        } else {
            self.ops.push(Op::Text(lo, hi));
        }
        self.advance(s.len());
    }

    fn name(&mut self, n: &Ident) {
        self.flush();
        if self.lo() != n.span.lo {
            self.differ(&format!("`{}`", n.name));
        }
        self.word();
    }

    fn sp(&mut self) {
        self.ops.push(Op::Space);
    }

    /// Skips one of these tokens if it means nothing in the new layout.
    fn skip(&mut self, what: &[&str]) {
        while what.contains(&self.peek()) && self.wrong.is_none() {
            self.advance(1);
        }
    }

    /// A token followed by a space.
    fn ts(&mut self, s: &'static str) {
        self.t(s);
        self.sp();
    }

    // ---- lines

    /// Line number of a position, from zero.
    fn line(&self, pos: u32) -> usize {
        self.lines.partition_point(|&l| l <= pos).max(1) - 1
    }

    /// Whether there's an empty line above this position.
    fn blank_before(&self, pos: u32) -> bool {
        let before = self.text(0, pos).bytes().rev();
        let space = before.take_while(|b| b.is_ascii_whitespace());
        space.filter(|&b| b == b'\n').nth(1).is_some()
    }

    /// The next comment, if it comes before the next token.
    fn pending(&self) -> Option<Comment> {
        let c = self.comments.get(self.comment)?;
        (c.span.lo < self.lo()).then_some(*c)
    }

    /// Prints the comments before the next token.
    fn flush(&mut self) {
        self.trailing();
        let mut own_line = false;
        // The last one was `/* ... */` with this one following it.
        let mut goes_on = false;
        let mut first = matches!(
            self.ops.last(),
            None | Some(Op::Line(_) | Op::Fill(_) | Op::Else(..) | Op::Hard(_) | Op::Indent)
        );
        while let Some(c) = self.pending() {
            if !first && self.blank_before(c.span.lo) {
                self.ops.push(Op::Blank);
            }
            first = false;
            own_line = c.place != Place::Inside;
            if own_line {
                self.comment(c, !goes_on || c.place == Place::Alone);
            } else {
                self.comment += 1;
                self.inside(c);
            }
            goes_on = !own_line;
        }
        if own_line && !self.at_closer() && self.blank_before(self.lo()) {
            self.ops.push(Op::Blank);
        }
    }

    fn at_closer(&self) -> bool {
        matches!(self.peek(), "" | ")" | "]" | "}")
    }

    /// A comment at the end of a line, before anything after it has been printed.
    fn trailing(&mut self) {
        if matches!(self.ops.last(), None | Some(Op::Hard(_))) {
            return;
        }
        if let Some(c) = self.pending() {
            let after =
                c.span.lo < self.last_end || self.line(self.last_end) == self.line(c.span.lo);
            if c.place == Place::End && after && !matches!(self.ops.last(), Some(Op::Comment(..))) {
                self.comment(c, false);
            }
        }
    }

    fn comment(&mut self, c: Comment, alone: bool) {
        self.comment += 1;
        self.ops.push(Op::Comment(c.span.lo, c.span.hi, alone));
        for &g in self.open.iter().rev() {
            let g = &mut self.groups[g];
            if std::mem::replace(&mut g.broken, true) || g.kind == Kind::Block {
                break;
            }
        }
    }

    /// `/* ... */` with something after it on the same line.
    fn inside(&mut self, c: Comment) {
        let s = self.text(c.span.lo, c.span.hi);
        if !matches!(self.ops.last(), Some(Op::Lit("(" | "["))) {
            self.sp();
        }
        self.ops.push(match s.contains('\n') {
            true => Op::Lines(c.span.lo, c.span.hi),
            false => Op::Text(c.span.lo, c.span.hi),
        });
        if !matches!(self.peek(), ")" | "]" | "," | ";" | "." | "?.") {
            self.sp();
        }
    }

    /// A possible line break.
    fn maybe(&mut self, space: bool) {
        self.trailing();
        match self.flat {
            false => self.ops.push(Op::Line(space)),
            true if space => self.sp(),
            true => {}
        }
        if space && self.comment_below() {
            self.ops.push(Op::Blank);
        }
    }

    fn fill(&mut self) {
        self.trailing();
        if self.pending().is_some_and(|c| c.place != Place::Inside) {
            self.hard();
        } else {
            self.ops.push(Op::Fill(0));
        }
    }

    /// Whether a comment comes next that has an empty line above it.
    fn comment_below(&self) -> bool {
        let c = self.pending().filter(|c| c.place != Place::Inside);
        c.is_some_and(|c| self.blank_before(c.span.lo))
    }

    /// The comments after the last part of something, each on its own line.
    fn last_comments(&mut self) {
        self.trailing();
        if self.pending().is_some_and(|c| c.place != Place::Inside) {
            self.hard();
        }
        self.flush();
    }

    /// The end of a statement, member or arm. Keeps at most one empty line.
    fn hard(&mut self) {
        self.trailing();
        let next = self.pending().map_or(self.lo(), |c| c.span.lo);
        let blank = self.blank_before(next);
        self.ops.push(Op::Hard(blank));
    }

    // ---- groups

    fn group(&mut self, kind: Kind, broken: bool) -> usize {
        self.flush();
        let g = self.groups.len();
        self.groups.push(Group {
            kind,
            broken,
            hug: None,
            one_word: false,
            open: self.ops.len() as u32,
            close: 0,
        });
        self.ops.push(Op::Open(g as u32));
        self.open.push(g);
        g
    }

    fn end(&mut self, g: usize) {
        self.groups[g].close = self.ops.len() as u32;
        self.ops.push(Op::Close(g as u32));
        self.open.pop();
    }

    /// What was just printed, or comes next, ends the first line of a list's last part.
    /// `brace` means it's the `{` of a block, or a long string.
    fn first_line_ends(&mut self, brace: bool) {
        let at = self.ops.len() as u32;
        let groups = &mut self.groups;
        self.hugs.retain(|&(g, any)| {
            if let (true, Some((_, end))) = (any || brace, &mut groups[g].hug) {
                *end = at;
            }
            !any && !brace
        });
    }

    /// Whether the source has this on one line without a comment.
    fn on_one_line(&self, s: Span) -> bool {
        let comment = self.comments.get(self.comment);
        self.line(s.lo) == self.line(s.hi) && !comment.is_some_and(|c| c.span.lo < s.hi)
    }

    /// `{`, the parts, and `}`. `gap` has the tokens that can separate two parts in the
    /// source, if it's more than line breaks.
    fn braces<T>(&mut self, parts: &'a [T], gap: &[&str], each: Part<'a, '_, T>) {
        self.t("{");
        self.deeper = false;
        self.first_line_ends(true);
        self.skip(gap);
        if parts.is_empty() && self.pending().is_none() {
            return self.t("}");
        }
        self.trailing();
        self.ops.push(Op::Indent);
        self.ops.push(Op::Line(true));
        for (i, x) in parts.iter().enumerate() {
            if i > 0 {
                self.hard();
            }
            self.flush();
            each(self, x);
            if gap.contains(&self.peek()) {
                self.flush();
                self.skip(gap);
            }
        }
        match parts.is_empty() {
            true => self.flush(),
            false => self.last_comments(),
        }
        self.ops.push(Op::Dedent);
        self.ops.push(Op::Line(true));
        self.t("}");
    }

    /// Braces as a separate group.
    fn body<T>(&mut self, parts: &'a [T], s: Span, gap: &[&str], each: Part<'a, '_, T>) {
        self.flush();
        let flat = parts.len() <= 1 && self.on_one_line(s);
        let g = self.group(Kind::Block, !flat);
        self.braces(parts, gap, each);
        self.end(g);
    }

    /// From the next token, a `{`, to the end of `whole`.
    fn rest_of(&self, whole: Span) -> Span {
        Span::new(whole.file, self.lo(), whole.hi)
    }

    fn block(&mut self, b: &'a Block) {
        self.body(&b.stmts, b.span, &[";"], &|p, s| p.stmt(s));
    }

    /// A list in brackets. `comma` allows a trailing comma. `hug` lets the last part
    /// take several lines while the others don't. With `Some(true)` the first of those
    /// lines can end in any bracket.
    fn list<T>(
        &mut self,
        (open, close): (&'static str, &'static str),
        parts: &'a [T],
        comma: bool,
        hug: Option<bool>,
        each: Part<'a, '_, T>,
    ) {
        let g = self.group(Kind::List, false);
        self.t(open);
        self.deeper = false;
        self.first_line_ends(false);
        if !parts.is_empty() || self.pending().is_some() {
            self.trailing();
            self.ops.push(Op::Indent);
            self.maybe(false);
            for (i, x) in parts.iter().enumerate() {
                let last = i + 1 == parts.len();
                if let (true, Some(any)) = (last, hug) {
                    self.flush();
                    let at = self.ops.len() as u32;
                    self.groups[g].hug = Some((at, at));
                    self.hugs.push((g, any));
                }
                each(self, x);
                if !last {
                    self.bare(",");
                    self.maybe(true);
                }
            }
            self.hugs.retain(|h| h.0 != g);
            self.close_list(comma && !parts.is_empty());
        }
        self.t(close);
        self.end(g);
    }

    /// Between the last part of a list and the closing bracket.
    fn close_list(&mut self, comma: bool) {
        self.skip(&[","]);
        if comma && !self.flat {
            self.ops.push(Op::Comma);
        }
        self.last_comments();
        self.ops.push(Op::Dedent);
        self.maybe(false);
    }

    /// `<...>`: no line break before the `>`, since it would end the statement.
    fn angles<T>(&mut self, parts: &'a [T], each: Part<'a, '_, T>) {
        let g = self.group(Kind::List, false);
        self.t("<");
        self.ops.push(Op::Indent);
        self.maybe(false);
        for (i, x) in parts.iter().enumerate() {
            if i > 0 {
                self.bare(",");
                self.maybe(true);
            }
            each(self, x);
        }
        self.ops.push(Op::Dedent);
        self.t(">");
        self.end(g);
    }

    // ---- declarations

    fn module(&mut self, m: &'a Module, externs: &'a [ExternBlock]) {
        self.skip_newlines();
        self.skip(&[";"]);
        let blocks: HashMap<NodeId, &ExternBlock> = externs
            .iter()
            .filter_map(|b| Some((*b.items.first()?, b)))
            .collect();
        let mut i = 0;
        while let Some(it) = m.items.get(i) {
            if self.wrong.is_some() {
                return;
            }
            if i > 0 {
                self.hard();
            }
            let rest = &m.items[i..];
            let n = rest
                .iter()
                .take_while(|i| matches!(i.kind, ItemKind::Import(_)))
                .count();
            if n > 0 {
                self.imports(&rest[..n]);
                i += n;
            } else if let Some(b) = blocks.get(&it.id) {
                let n = b.items.len().min(rest.len());
                self.extern_block(b, &rest[..n]);
                i += n;
            } else {
                self.flush();
                self.item(it, 0);
                i += 1;
            }
            if self.peek() == ";" {
                self.flush();
                self.skip(&[";"]);
            }
        }
    }

    /// A run of imports, sorted. Comments directly above an import and at the end of
    /// its line move along with it.
    fn imports(&mut self, all: &'a [Item]) {
        struct Row<'a> {
            key: (u8, Vec<&'a str>, bool),
            item: &'a Item,
            tok: usize,
            /// Its comments.
            from: usize,
            to: usize,
        }
        // Comments separated from the first import by an empty line belong to the file. If
        // there's no such line, so do those at the very start of the file.
        let first = self.lo();
        let here = self.comments[self.comment..].iter();
        let above = here.take_while(|c| c.span.lo < first).count();
        let (mut from, mut blank) = (self.comment + above, self.blank_before(first));
        while from > self.comment && !blank {
            from -= 1;
            blank = self.blank_before(self.comments[from].span.lo);
        }
        if self.ops.is_empty() && from == self.comment {
            from = self.comment + above;
        }
        if from > self.comment {
            let next = self.comments[from..]
                .first()
                .map_or(first, |c| c.span.lo.min(first));
            while self.comment < from {
                let c = self.comments[self.comment];
                if matches!(self.ops.last(), Some(Op::Comment(..))) && self.blank_before(c.span.lo)
                {
                    self.ops.push(Op::Blank);
                }
                self.comment(c, true);
            }
            self.ops.push(Op::Hard(self.blank_before(next)));
        }
        let mut rows = Vec::new();
        for it in all {
            let ItemKind::Import(im) = &it.kind else {
                return self.differ("an import");
            };
            let path: Vec<&str> = im.path.iter().map(|s| s.name.as_str()).collect();
            let group = match path.first() {
                Some(&"core") => 0,
                Some(&"alloc") => 1,
                Some(&"std") => 2,
                Some(&"app") => 4,
                _ => 3,
            };
            let tok = self.toks.partition_point(|t| t.span.lo < it.span.lo);
            let next = self.toks[tok..].iter();
            let next = next.skip_while(|t| {
                t.span.lo < it.span.hi || t.tok == Tok::Newline || t.tok == Tok::Semi
            });
            let next = next.map(|t| t.span.lo).next().unwrap_or(u32::MAX);
            let end = self.line(it.span.hi);
            let after = self.comments[from..].iter().take_while(|c| {
                c.span.lo < it.span.hi || c.span.lo < next && self.line(c.span.lo) == end
            });
            let to = from + after.count();
            let key = (group, path, !matches!(im.kind, ImportKind::Plain));
            rows.push(Row {
                key,
                item: it,
                tok,
                from,
                to,
            });
            from = to;
        }
        let end = from;
        let last = all.last().map_or(0, |i| i.span.hi);
        rows.sort_by(|a, b| a.key.cmp(&b.key));
        for (i, x) in rows.iter().enumerate() {
            if i > 0 {
                self.ops.push(Op::Hard(rows[i - 1].key.0 != x.key.0));
            }
            (self.tok, self.part, self.comment) = (x.tok, 0, x.from);
            self.flush();
            self.item(x.item, 0);
            self.trailing();
            if self.comment != x.to {
                // More than one comment after it.
                while self.comment < x.to {
                    self.comment(self.comments[self.comment], true);
                }
            }
        }
        self.tok = self.toks.partition_point(|t| t.span.lo < last);
        self.last_end = last;
        self.comment = end;
        self.skip_newlines();
        self.skip(&[";"]);
    }

    /// In the items of a block, the block's annotations come after their own.
    fn extern_block(&mut self, b: &'a ExternBlock, items: &'a [Item]) {
        self.flush();
        if let Some(it) = items.first() {
            let own = it.annotations.len().saturating_sub(b.annotations);
            self.annotations(&it.annotations[own..], true);
        }
        self.ts("extern");
        self.word();
        self.sp();
        let empty = matches!(
            items,
            [Item {
                kind: ItemKind::Link,
                ..
            }]
        );
        let items = if empty { &[] } else { items };
        let of_block = b.annotations;
        let span = self.rest_of(b.span);
        self.body(items, span, &[";"], &|p, it| p.item(it, of_block));
    }

    /// `outer`: how many of its annotations belong to its `extern` block.
    fn item(&mut self, it: &'a Item, outer: usize) {
        let own = it.annotations.len().saturating_sub(outer);
        self.annotations(&it.annotations[..own], true);
        if it.is_pub {
            self.ts("pub");
        }
        match &it.kind {
            ItemKind::Import(i) => self.import(i),
            ItemKind::Const(c) => self.const_decl(c),
            ItemKind::Fn(f) => self.fn_decl(f),
            ItemKind::Type(t) => self.type_decl(t, it.span),
            ItemKind::Interface(i) => self.interface(i, it.span),
            ItemKind::Test(t) => {
                self.ts("test");
                self.word();
                self.sp();
                self.block(&t.body);
            }
            ItemKind::Static(s) => {
                self.ts("static");
                if s.is_var {
                    self.ts("var");
                }
                self.name(&s.name);
                self.ts(":");
                self.ty(&s.ty);
                self.sp();
                self.ts("=");
                self.expr(&s.value);
            }
            ItemKind::Link => self.differ("a declaration"),
            ItemKind::AnnotationDecl(a) => {
                self.ts("annotation");
                self.name(&a.name);
                self.list(("(", ")"), &a.params, true, None, &|p, x| p.param(x));
                for (i, t) in a.targets.iter().enumerate() {
                    if i == 0 {
                        self.sp();
                        self.t("on");
                    } else {
                        self.t(",");
                    }
                    self.sp();
                    self.name(t);
                }
            }
            ItemKind::ConstAssert(c) => self.const_assert(c),
        }
    }

    /// Each on its own line or in front of the next, the way they were written.
    fn annotations(&mut self, all: &'a [Annotation], lines: bool) {
        for a in all {
            self.t("@");
            self.path(&a.path);
            if let Some(args) = &a.args {
                self.args(args);
            }
            self.trailing();
            if lines && self.line(self.last_end) != self.line(self.lo()) {
                self.ops.push(Op::Hard(false));
            } else {
                self.sp();
            }
        }
    }

    fn path(&mut self, segs: &'a [Ident]) {
        for (i, s) in segs.iter().enumerate() {
            if i > 0 {
                self.t(".");
            }
            self.name(s);
        }
    }

    fn import(&mut self, i: &'a Import) {
        self.ts("import");
        self.path(&i.path);
        match &i.kind {
            ImportKind::Plain => {}
            ImportKind::Alias(n) => {
                self.sp();
                self.ts("as");
                self.name(n);
            }
            ImportKind::Names(ns) => {
                self.t(".");
                self.list(("{", "}"), ns, true, None, &|p, n| p.name(n));
            }
        }
    }

    fn const_decl(&mut self, c: &'a ConstDecl) {
        self.ts("const");
        self.name(&c.name);
        self.opt_ty(c.ty.as_ref());
        self.sp();
        self.ts("=");
        self.expr(&c.value);
    }

    fn const_assert(&mut self, c: &'a ConstAssert) {
        self.ts("const");
        self.t("assert");
        self.t("(");
        self.expr(&c.cond);
        if let Some(m) = &c.message {
            self.ts(",");
            self.expr(m);
        }
        self.t(")");
    }

    fn opt_ty(&mut self, t: Option<&'a TypeExpr>) {
        if let Some(t) = t {
            self.ts(":");
            self.ty(t);
        }
    }

    fn fn_decl(&mut self, f: &'a FnDecl) {
        if f.is_extern && self.peek() == "extern" {
            self.ts("extern");
            self.word();
            self.sp();
        }
        match f.qual {
            FnQual::Plain => {}
            FnQual::Const => self.ts("const"),
            FnQual::Unsafe => self.ts("unsafe"),
        }
        self.ts("fc");
        self.name(&f.name);
        self.generics(&f.generics);
        if f.variadic {
            self.variadic(&f.params);
        } else {
            self.list(("(", ")"), &f.params, true, None, &|p, x| p.param(x));
        }
        self.ret(f.ret.as_ref());
        if let Some(b) = &f.body {
            self.sp();
            self.block(b);
        }
    }

    /// `(a: T, ...)`: no comma after the dots.
    fn variadic(&mut self, params: &'a [Param]) {
        let g = self.group(Kind::List, false);
        self.t("(");
        self.trailing();
        self.ops.push(Op::Indent);
        self.maybe(false);
        for x in params {
            self.param(x);
            self.bare(",");
            self.maybe(true);
        }
        self.t("...");
        self.close_list(false);
        self.t(")");
        self.end(g);
    }

    fn ret(&mut self, r: Option<&'a RetType>) {
        if let Some(r) = r {
            // `: T`, or `! E` or `!` right after a space.
            if self.peek() == ":" {
                self.t(":");
            }
            self.sp();
            // If a signature is too long, it's the parameters that get broken.
            let flat = std::mem::replace(&mut self.flat, true);
            match r {
                RetType::Type(t) => self.ty(t),
                RetType::Bang(_) => self.t("!"),
            }
            self.flat = flat;
        }
    }

    fn generics(&mut self, gs: &'a [GenericParam]) {
        if gs.is_empty() {
            return;
        }
        self.angles(gs, &|p, g| {
            if g.is_const {
                p.ts("const");
            }
            p.name(&g.name);
            p.opt_ty(g.const_ty.as_ref());
            for (i, b) in g.bounds.iter().enumerate() {
                if i == 0 {
                    p.t(":");
                } else {
                    p.sp();
                    p.t("+");
                }
                p.sp();
                p.ty(b);
            }
        });
    }

    fn mode(&mut self, m: Mode) {
        match m {
            Mode::Read => {}
            Mode::Mut => self.ts("mut"),
            Mode::Own => self.ts("own"),
            Mode::Const => self.ts("const"),
        }
    }

    fn use_mode(&mut self, m: UseMode) {
        match m {
            UseMode::Plain => {}
            UseMode::Mut => self.ts("mut"),
            UseMode::Own => self.ts("own"),
        }
    }

    fn param(&mut self, x: &'a Param) {
        self.annotations(&x.annotations, false);
        self.mode(x.mode);
        self.name(&x.name);
        self.opt_ty(x.ty.as_ref());
        self.limits(x.where_clause.as_ref(), x.default.as_ref());
    }

    fn limits(&mut self, cond: Option<&'a Expr>, default: Option<&'a Expr>) {
        if let Some(w) = cond {
            self.sp();
            self.ts("where");
            self.expr(w);
        }
        if let Some(d) = default {
            self.sp();
            self.ts("=");
            self.expr(d);
        }
    }

    /// `: A, B`, with as many per line as fit.
    fn supers<T>(&mut self, all: &'a [T], each: Part<'a, '_, T>) {
        if all.is_empty() {
            return;
        }
        let g = self.group(Kind::Soft, false);
        // Two steps, because what follows the `{` is indented by one.
        self.indent(2);
        self.ts(":");
        for (i, x) in all.iter().enumerate() {
            if i > 0 {
                self.bare(",");
                self.fill();
            }
            each(self, x);
        }
        self.dedent(2);
        self.end(g);
    }

    fn indent(&mut self, steps: usize) {
        self.ops.extend((0..steps).map(|_| Op::Indent));
    }

    fn dedent(&mut self, steps: usize) {
        self.ops.extend((0..steps).map(|_| Op::Dedent));
    }

    fn type_decl(&mut self, t: &'a TypeDecl, whole: Span) {
        if t.is_view {
            self.ts("view");
        }
        self.ts("type");
        self.name(&t.name);
        self.generics(&t.generics);
        self.supers(&t.impls, &|p, i| {
            if i.is_unsafe {
                p.ts("unsafe");
            }
            p.ty(&i.ty);
        });
        match &t.body {
            TypeBody::Members(ms) => {
                self.sp();
                let s = self.rest_of(whole);
                self.body(ms, s, &[";"], &|p, m| p.member(m));
            }
            TypeBody::Opaque => {}
            TypeBody::Alias { ty, where_clause } => {
                self.sp();
                self.ts("=");
                self.ty(ty);
                self.limits(where_clause.as_ref(), None);
            }
        }
    }

    fn member(&mut self, m: &'a Member) {
        match m {
            Member::Field(f) => self.field(f),
            Member::Variant(v) => {
                self.annotations(&v.annotations, true);
                self.ts("|");
                self.name(&v.name);
                if let Some(fs) = &v.fields {
                    self.list(("(", ")"), fs, true, None, &|p, f| p.field(f));
                }
                self.limits(None, v.value.as_ref());
            }
            Member::Method(f) => self.method(f),
        }
    }

    fn method(&mut self, f: &'a FnDecl) {
        self.annotations(&f.annotations, true);
        if f.is_pub {
            self.ts("pub");
        }
        self.fn_decl(f);
    }

    fn field(&mut self, f: &'a Field) {
        self.annotations(&f.annotations, true);
        if f.is_pub {
            self.ts("pub");
        }
        self.mode(f.mode);
        self.name(&f.name);
        self.opt_ty(Some(&f.ty));
        self.limits(f.where_clause.as_ref(), f.default.as_ref());
    }

    fn interface(&mut self, i: &'a InterfaceDecl, whole: Span) {
        if i.is_unsafe {
            self.ts("unsafe");
        }
        self.ts("interface");
        self.name(&i.name);
        self.generics(&i.generics);
        self.supers(&i.supers, &|p, t| p.ty(t));
        self.sp();
        let s = self.rest_of(whole);
        self.body(&i.methods, s, &[";"], &|p, f| p.method(f));
    }

    // ---- types

    fn ty(&mut self, t: &'a TypeExpr) {
        // The tree has `(T)` as plain `T`, with the span of what's inside.
        let mut groups = 0;
        while self.peek() == "(" && self.lo() < t.span.lo && self.wrong.is_none() {
            self.t("(");
            groups += 1;
        }
        self.ty_inside(t);
        for _ in 0..groups {
            self.t(")");
        }
    }

    fn ty_inside(&mut self, t: &'a TypeExpr) {
        match &t.kind {
            TypeExprKind::Path { args, .. } if t.is_short_form() => {
                let map = args.len() == 2;
                self.t(if map { "{" } else { "[" });
                for (i, a) in args.iter().enumerate() {
                    if i > 0 {
                        self.ts(":");
                    }
                    self.type_arg(a);
                }
                self.t(if map { "}" } else { "]" });
            }
            TypeExprKind::Path { segs, args } => {
                self.path(segs);
                if !args.is_empty() {
                    self.angles(args, &|p, a| p.type_arg(a));
                }
            }
            TypeExprKind::Tuple(ts) => self.list(("(", ")"), ts, true, None, &|p, t| p.ty(t)),
            TypeExprKind::Fn {
                is_extern,
                params,
                ret,
            } => {
                if *is_extern {
                    self.ts("extern");
                }
                self.t("fc");
                self.list(("(", ")"), params, true, None, &|p, (m, t)| {
                    p.mode(*m);
                    p.ty(t);
                });
                self.ret(ret.as_deref());
            }
            TypeExprKind::Optional(t) => {
                self.ty(t);
                self.t("?");
            }
            TypeExprKind::Result { ok, err } => {
                // For `fc f() ! E` the parser records a `void` that isn't in the source.
                if self.peek() != "!" {
                    self.ty(ok);
                    if err.is_some() {
                        self.sp();
                    }
                }
                self.t("!");
                if let Some(e) = err {
                    self.sp();
                    self.ty(e);
                }
            }
            TypeExprKind::Array { elem, len } => {
                self.t("[");
                self.ty(elem);
                self.ts(";");
                self.expr(len);
                self.t("]");
            }
            TypeExprKind::Pointer(t) => {
                self.t("*");
                self.ty(t);
            }
            TypeExprKind::Shared(t) => {
                self.ts("shared");
                self.ty(t);
            }
            TypeExprKind::Weak(t) => {
                self.ts("weak");
                self.ty(t);
            }
            TypeExprKind::Error => self.differ("a type"),
        }
    }

    fn type_arg(&mut self, a: &'a TypeArg) {
        match a {
            TypeArg::Type(m, t) => {
                self.mode(*m);
                self.ty(t);
            }
            TypeArg::Expr(e) => {
                // The parser accepts it here too but doesn't put it in the tree.
                match self.peek() {
                    "mut" => self.mode(Mode::Mut),
                    "own" => self.mode(Mode::Own),
                    _ => {}
                }
                self.expr(e);
            }
        }
    }

    // ---- statements

    fn stmt(&mut self, s: &'a Stmt) {
        if self.wrong.is_some() {
            return;
        }
        match &s.kind {
            StmtKind::Let {
                is_var,
                pat,
                ty,
                value,
            } => {
                self.ts(if *is_var { "var" } else { "fix" });
                self.pattern(pat);
                self.opt_ty(ty.as_ref());
                self.sp();
                self.ts("=");
                self.value(value);
            }
            StmtKind::Const(c) => self.const_decl(c),
            StmtKind::ConstAssert(c) => self.const_assert(c),
            StmtKind::Assign { op, place, value } => {
                self.expr(place);
                self.sp();
                self.ts(match op {
                    AssignOp::Assign => "=",
                    AssignOp::Add => "+=",
                    AssignOp::Sub => "-=",
                    AssignOp::Mul => "*=",
                    AssignOp::Div => "/=",
                    AssignOp::Rem => "%=",
                    AssignOp::BitAnd => "&=",
                    AssignOp::BitOr => "|=",
                    AssignOp::BitXor => "^=",
                    AssignOp::Shl => "<<=",
                    AssignOp::Shr => ">>=",
                });
                self.value(value);
            }
            StmtKind::Loop { label, kind, body } => {
                if let Some(l) = label {
                    self.name(l);
                    self.ts(":");
                }
                self.ts("loop");
                match kind {
                    LoopKind::Infinite => {}
                    LoopKind::While(c) => {
                        self.cond(c);
                        self.sp();
                    }
                    LoopKind::For {
                        binding,
                        tuple,
                        mode,
                        iter,
                    } => {
                        self.binding(binding, *tuple);
                        self.sp();
                        self.ts("in");
                        self.use_mode(*mode);
                        self.cond(iter);
                        self.sp();
                    }
                }
                self.block(body);
            }
            StmtKind::ConstLoop {
                binding,
                iter,
                body,
            } => {
                self.ts("const");
                self.ts("loop");
                self.binding(binding, self.peek() == "(");
                self.sp();
                self.ts("in");
                self.cond(iter);
                self.sp();
                self.block(body);
            }
            StmtKind::Defer(e) => {
                self.ts("defer");
                self.expr(e);
            }
            StmtKind::Yield(v) => {
                self.t("yield");
                if let Some(v) = v {
                    self.sp();
                    self.value(v);
                }
            }
            StmtKind::Expr(e) => self.expr(e),
            StmtKind::Error => self.differ("a statement"),
        }
    }

    fn binding(&mut self, names: &'a [BindName], tuple: bool) {
        if tuple {
            self.t("(");
        }
        for (i, n) in names.iter().enumerate() {
            if i > 0 {
                self.ts(",");
            }
            self.name(&n.name);
        }
        if tuple {
            self.t(")");
        }
    }

    fn value(&mut self, v: &'a Value) {
        self.use_mode(v.mode);
        self.expr(&v.expr);
    }

    // ---- expressions

    /// An expression in front of a `{`.
    fn cond(&mut self, e: &'a Expr) {
        self.deeper = true;
        self.expr(e);
        self.deeper = false;
    }

    fn expr(&mut self, e: &'a Expr) {
        if self.wrong.is_some() {
            return;
        }
        let parens = self.parens.get(&e.id).copied().unwrap_or(0);
        for _ in 0..parens {
            self.t("(");
        }
        self.inner(e);
        for _ in 0..parens {
            self.t(")");
        }
    }

    /// Without the parentheses around it.
    fn inner(&mut self, e: &'a Expr) {
        match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::Str(_)
            | ExprKind::CStr(_)
            | ExprKind::SelfValue => self.word(),
            ExprKind::Name(n) => self.name(n),
            ExprKind::Tuple(vs) => self.list(("(", ")"), vs, false, None, &|p, v| p.value(v)),
            ExprKind::List(vs) if vs.len() > 1 && vs.iter().all(|v| is_short(&v.expr)) => {
                self.table(vs)
            }
            ExprKind::List(vs) => {
                // `a..` has to be directly before the bracket.
                let last = vs.last().map(|v| &v.expr.kind);
                let comma = !matches!(last, Some(ExprKind::Range { hi: None, .. }));
                self.list(("[", "]"), vs, comma, None, &|p, v| p.value(v));
            }
            ExprKind::RepeatList { elem, count } => {
                self.t("[");
                self.expr(elem);
                self.ts(";");
                self.expr(count);
                self.t("]");
            }
            ExprKind::Map(kvs) => self.list(("{", "}"), kvs, true, None, &|p, (k, v)| {
                p.expr(k);
                p.ts(":");
                p.value(v);
            }),
            ExprKind::Unary { op, expr } => {
                self.t(match op {
                    UnOp::Neg => "-",
                    UnOp::Not => "!",
                    UnOp::BitNot => "~",
                });
                self.expr(expr);
            }
            ExprKind::Binary { op, .. } => self.binary(e, level(*op)),
            ExprKind::Range { lo, hi, inclusive } => {
                if let Some(x) = lo {
                    self.expr(x);
                }
                self.t(if *inclusive { "..=" } else { ".." });
                if let Some(x) = hi {
                    self.expr(x);
                }
            }
            ExprKind::Else { .. } => self.or_else(e),
            ExprKind::Try(x) => {
                self.ts("try");
                self.expr(x);
            }
            ExprKind::Generic { .. }
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::Field { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::As { .. } => self.postfix(e),
            ExprKind::If { .. } | ExprKind::ConstIf { .. } => self.if_expr(e),
            ExprKind::Match {
                mode,
                scrutinee,
                arms,
            } => {
                self.ts("match");
                self.use_mode(*mode);
                self.cond(scrutinee);
                self.sp();
                let s = self.rest_of(e.span);
                self.body(arms, s, &[",", ";"], &|p, a| p.arm(a));
            }
            ExprKind::Block(b) => self.block(b),
            ExprKind::Closure {
                is_own,
                params,
                ret,
                body,
            } => {
                if *is_own {
                    self.ts("own");
                }
                self.t("fc");
                self.list(("(", ")"), params, true, None, &|p, c| {
                    p.mode(c.mode);
                    p.name(&c.name);
                    p.opt_ty(c.ty.as_ref());
                });
                self.ret(ret.as_ref());
                self.sp();
                self.block(body);
            }
            ExprKind::Return(x) => {
                self.t("return");
                if let Some(x) = x {
                    self.sp();
                    self.expr(x);
                }
            }
            ExprKind::Fail(x) => {
                self.ts("fail");
                self.expr(x);
            }
            ExprKind::Break(l) => self.jump("break", l.as_ref()),
            ExprKind::Continue(l) => self.jump("continue", l.as_ref()),
            ExprKind::With { name, expr, body } => {
                self.ts("with");
                if let Some(n) = name {
                    self.name(n);
                    self.sp();
                    self.ts("=");
                }
                self.cond(expr);
                self.sp();
                self.block(body);
            }
            ExprKind::Spawn(x) => {
                self.ts("spawn");
                self.expr(x);
            }
            ExprKind::Select(arms) => {
                self.ts("select");
                let s = self.rest_of(e.span);
                self.body(arms, s, &[",", ";"], &|p, a| p.select_arm(a));
            }
            ExprKind::Group(b) => {
                self.ts("group");
                self.block(b);
            }
            ExprKind::Unsafe(b) => {
                self.ts("unsafe");
                self.block(b);
            }
            ExprKind::Shared { own, expr } => {
                self.ts("shared");
                if own.is_some() {
                    self.ts("own");
                }
                self.expr(expr);
            }
            ExprKind::Error => self.differ("an expression"),
        }
    }

    fn jump(&mut self, word: &'static str, label: Option<&'a Ident>) {
        self.t(word);
        if let Some(l) = label {
            self.sp();
            self.name(l);
        }
    }

    /// Numbers and short strings, with as many per line as fit.
    fn table(&mut self, vs: &'a [Value]) {
        let g = self.group(Kind::List, false);
        self.t("[");
        self.trailing();
        self.ops.push(Op::Indent);
        self.maybe(false);
        for (i, v) in vs.iter().enumerate() {
            if i > 0 {
                self.bare(",");
                self.fill();
            }
            self.value(v);
        }
        self.close_list(true);
        self.t("]");
        self.end(g);
    }

    /// Operators of one level. Lines break after an operator, never before it, where
    /// the statement would end (spec §1.2).
    fn binary(&mut self, e: &'a Expr, lvl: u8) {
        let (mut first, mut rest) = (e, Vec::new());
        while let ExprKind::Binary { op, lhs, rhs } = &first.kind {
            if level(*op) != lvl || !rest.is_empty() && self.parens.contains_key(&first.id) {
                break;
            }
            rest.push((*op, &**rhs));
            first = lhs;
        }
        let steps = 1 + usize::from(std::mem::take(&mut self.deeper));
        let g = self.group(Kind::Soft, false);
        self.expr(first);
        self.indent(steps);
        for (op, x) in rest.into_iter().rev() {
            self.sp();
            self.bare(op.as_str());
            self.fill();
            self.expr(x);
        }
        self.dedent(steps);
        self.end(g);
    }

    /// `a else b`. A block stays on the same line. Anything else gets its own line if
    /// there's no room, except after a line of closing brackets.
    fn or_else(&mut self, e: &'a Expr) {
        let (mut first, mut rest) = (e, Vec::new());
        while let ExprKind::Else { lhs, rhs } = &first.kind {
            if !rest.is_empty() && self.parens.contains_key(&first.id) {
                break;
            }
            rest.push(&**rhs);
            first = lhs;
        }
        let steps = 1 + usize::from(std::mem::take(&mut self.deeper));
        let g = self.group(Kind::Soft, false);
        self.expr(first);
        for x in rest.into_iter().rev() {
            if self.flat || matches!(x.kind, ExprKind::Block(_)) {
                self.sp();
                self.ts("else");
                self.expr(x);
                continue;
            }
            self.trailing();
            self.ops.push(Op::Else(0, steps as u32));
            if self.comment_below() {
                self.ops.push(Op::Blank);
            }
            self.ts("else");
            self.expr(x);
            self.ops.push(Op::EndElse);
        }
        self.end(g);
    }

    /// `a.b(c)[d].e`. With two or more method calls, lines break before them.
    fn postfix(&mut self, e: &'a Expr) {
        let (mut base, mut links) = (e, Vec::new());
        loop {
            let next = match &base.kind {
                ExprKind::Generic { base, .. }
                | ExprKind::Index { base, .. }
                | ExprKind::Field { base, .. }
                | ExprKind::SafeField { base, .. }
                | ExprKind::DotIndex { base, .. } => base,
                ExprKind::Call { callee, .. } => callee,
                ExprKind::As { expr, .. } => expr,
                _ => break,
            };
            if !links.is_empty() && self.parens.contains_key(&base.id) {
                break;
            }
            links.push(base);
            base = next;
        }
        links.reverse();
        let calls = |i: usize| {
            let dot = matches!(
                links[i].kind,
                ExprKind::Field { .. } | ExprKind::SafeField { .. }
            );
            let mut next = links[i + 1..].iter();
            let after = next.find(|x| !matches!(x.kind, ExprKind::Generic { .. }));
            dot && after.is_some_and(|x| matches!(x.kind, ExprKind::Call { .. }))
        };
        let chain = (0..links.len()).filter(|&i| calls(i)).nth(1).is_some();
        if !chain {
            self.expr(base);
            links.into_iter().for_each(|x| self.link(x));
            return;
        }
        let steps = 1 + usize::from(std::mem::take(&mut self.deeper));
        let g = self.group(Kind::Soft, false);
        self.expr(base);
        self.indent(steps);
        for (i, x) in links.iter().enumerate() {
            if calls(i) {
                let apart = self.dot_apart();
                self.maybe(apart);
            }
            self.link(x);
        }
        self.dedent(steps);
        self.end(g);
    }

    fn dot(&mut self) {
        if self.dot_apart() && !matches!(self.ops.last(), Some(Op::Line(_))) {
            self.sp();
        }
        self.t(".");
    }

    /// Whether the next `.` needs a space in front of it. Without
    /// one, `x as T? .f` would have the token `?.`, and `0 .1` would
    /// be a single number.
    fn dot_apart(&self) -> bool {
        let mut before = self.toks[..self.tok].iter().rev();
        let mut before = || before.find(|t| t.tok != Tok::Newline).map(|t| &t.tok);
        match before() {
            Some(Tok::Question) => true,
            Some(Tok::Int { .. }) => {
                let next = self.toks[self.tok..].iter();
                let next = next.filter(|t| t.tok != Tok::Newline).nth(1);
                matches!(next, Some(t) if matches!(t.tok, Tok::Int { .. }))
                    && !matches!(before(), Some(Tok::Dot | Tok::QDot))
            }
            _ => false,
        }
    }

    /// What one link of a chain adds to its base.
    fn link(&mut self, x: &'a Expr) {
        match &x.kind {
            ExprKind::Generic { args, .. } => self.angles(args, &|p, a| p.type_arg(a)),
            ExprKind::Call { args, .. } => self.args(args),
            ExprKind::Index { index, .. } => {
                self.t("[");
                self.value(index);
                self.t("]");
            }
            ExprKind::Field { name, .. } => {
                self.dot();
                self.name(name);
            }
            ExprKind::SafeField { name, .. } => {
                self.t("?.");
                self.name(name);
            }
            ExprKind::DotIndex { args, .. } => {
                self.dot();
                self.list(("[", "]"), args, false, None, &|p, a| p.expr(a));
            }
            ExprKind::As { ty, .. } => {
                self.sp();
                self.ts("as");
                self.ty(ty);
            }
            _ => self.differ("a step of a chain"),
        }
    }

    fn args(&mut self, args: &'a [Arg]) {
        let hug = args
            .last()
            .and_then(|a| self.may_hug(&a.value.expr, args.len() == 1));
        let g = self.groups.len();
        self.list(("(", ")"), args, true, hug, &|p, a| {
            if let Some(n) = &a.name {
                p.name(n);
                p.ts(":");
            }
            p.value(&a.value);
        });
        if let ([a], Some(g)) = (args, self.groups.get_mut(g)) {
            g.one_word = matches!(a.value.expr.kind, ExprKind::Str(_) | ExprKind::CStr(_));
        }
    }

    /// Whether a last argument can start on the line of the call and end on another.
    /// This allows `xs.each(fc(x) {` and, if it's the only argument, also `f(match x {`
    /// or, with `Some(true)`, `f(Point(`.
    fn may_hug(&self, e: &Expr, alone: bool) -> Option<bool> {
        if self.parens.contains_key(&e.id) {
            return None;
        }
        match &e.kind {
            ExprKind::Closure { .. } => Some(false),
            ExprKind::Str(_) if self.line(e.span.lo) != self.line(e.span.hi) => Some(false),
            ExprKind::Match { .. }
            | ExprKind::If { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Unsafe(_)
            | ExprKind::With { .. }
            | ExprKind::Select(_)
            | ExprKind::Group(_)
                if alone =>
            {
                Some(false)
            }
            ExprKind::List(v) if alone && !v.is_empty() => Some(true),
            ExprKind::Map(v) if alone && !v.is_empty() => Some(true),
            ExprKind::Tuple(_) if alone => Some(true),
            ExprKind::Call { callee, args } if alone && !args.is_empty() => {
                let mut f = &**callee;
                while let ExprKind::Field { base, .. } | ExprKind::Generic { base, .. } = &f.kind {
                    f = base;
                }
                matches!(f.kind, ExprKind::Name(_) | ExprKind::SelfValue).then_some(true)
            }
            _ => None,
        }
    }

    /// `if ... else if ... else`: either all of its blocks are on one line or none is.
    fn if_expr(&mut self, e: &'a Expr) {
        self.flush();
        let (mut conds, mut last) = (Vec::new(), None);
        let mut next = Some(e);
        let mut flat = true;
        while let Some(x) = next {
            let (b, els) = match &x.kind {
                ExprKind::If { cond, then, els } | ExprKind::ConstIf { cond, then, els } => {
                    conds.push((&**cond, then));
                    (then, els.as_deref())
                }
                ExprKind::Block(b) => {
                    last = Some(b);
                    (b, None)
                }
                _ => return self.differ("a block"),
            };
            flat &= b.stmts.len() <= 1 && self.on_one_line(b.span);
            next = els;
        }
        let g = self.group(Kind::Block, !flat);
        for (i, (cond, then)) in conds.into_iter().enumerate() {
            if i > 0 {
                self.else_();
            } else if matches!(e.kind, ExprKind::ConstIf { .. }) {
                self.ts("const");
            }
            self.ts("if");
            self.cond(cond);
            self.sp();
            self.braces(&then.stmts, &[";"], &|p, s| p.stmt(s));
        }
        if let Some(b) = last {
            self.else_();
            self.braces(&b.stmts, &[";"], &|p, s| p.stmt(s));
        }
        self.end(g);
    }

    /// The `else` of an `if`, possibly with a comment before it.
    fn else_(&mut self) {
        self.trailing();
        if self.pending().is_some_and(|c| c.place == Place::Alone) {
            self.ops.push(Op::Hard(false));
            self.flush();
        }
        if matches!(self.ops.last(), Some(Op::Comment(..) | Op::Blank)) {
            self.ops.push(Op::Hard(false));
        } else {
            self.sp();
        }
        self.ts("else");
    }

    fn arm(&mut self, a: &'a Arm) {
        let g = self.group(Kind::Soft, false);
        for (i, x) in a.pats.iter().enumerate() {
            if i > 0 {
                self.sp();
                self.bare("|");
                self.fill();
            }
            self.pattern(x);
            if i == 0 {
                self.indent(2);
            }
        }
        self.dedent(2);
        self.end(g);
        if let Some(c) = &a.guard {
            self.sp();
            self.ts("if");
            self.expr(c);
        }
        self.sp();
        self.ts("->");
        self.expr(&a.body);
    }

    fn select_arm(&mut self, a: &'a SelectArm) {
        match &a.kind {
            SelectArmKind::Recv { name, expr } => {
                if let Some(n) = name {
                    self.name(n);
                    self.sp();
                    self.ts("=");
                }
                self.expr(expr);
            }
            SelectArmKind::After(x) => {
                self.ts("after");
                self.expr(x);
            }
            SelectArmKind::Else => self.t("else"),
        }
        self.sp();
        self.ts("->");
        self.expr(&a.body);
    }

    // ---- patterns

    fn pattern(&mut self, x: &'a Pattern) {
        match &x.kind {
            PatKind::Wild | PatKind::None | PatKind::Lit(_) => self.word(),
            PatKind::Range { inclusive, .. } => {
                self.word();
                self.t(if *inclusive { "..=" } else { ".." });
                self.word();
            }
            PatKind::Name(n) => self.name(n),
            PatKind::Ctor { path, subs, rest } => {
                self.path(path);
                if *rest {
                    return self.ctor_rest(subs);
                }
                self.list(("(", ")"), subs, true, None, &|p, s| p.sub(s));
            }
            PatKind::Tuple(ps) => self.list(("(", ")"), ps, true, None, &|p, x| p.pattern(x)),
            PatKind::Error => self.differ("a pattern"),
        }
    }

    fn sub(&mut self, s: &'a SubPat) {
        if let Some(n) = &s.name {
            self.name(n);
            self.ts(":");
        }
        self.pattern(&s.pat);
    }

    /// `(a, ..)`: no comma after the dots.
    fn ctor_rest(&mut self, subs: &'a [SubPat]) {
        let g = self.group(Kind::List, false);
        self.t("(");
        self.trailing();
        self.ops.push(Op::Indent);
        self.maybe(false);
        for s in subs {
            self.sub(s);
            self.bare(",");
            self.maybe(true);
        }
        self.t("..");
        self.close_list(false);
        self.t(")");
        self.end(g);
    }
}
