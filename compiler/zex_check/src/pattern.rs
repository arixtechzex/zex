//! Patterns: `match` (spec §5.4) and destructuring `fix` (spec §3).
//!
//! Each pattern is checked against the type of the value it matches and reduced to
//! a simpler form for the exhaustiveness and reachability checks.

use std::cell::Cell;
use std::collections::HashMap;

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::Span;

use crate::checker::*;
use crate::program::*;
use crate::types::*;

/// Work limit for analyzing the arms of one `match`, since the work can double
/// with every column if the arms are written for that. All searches for
/// unreachable arms share one such budget, and the final search for missing cases
/// gets another one of the same size.
const WORK: u32 = limits::MATCH;

/// Pays for one step. Returns `false` if the budget is used up.
fn pay(left: &Cell<u32>, rows: usize, columns: usize) -> bool {
    // This is also charged to the phase, whose budget is larger. So a `match` that's
    // too complex hits its own limit first and gets its own error.
    let steps = 1 + rows.saturating_mul(columns + 1) / 8;
    work(steps, &limits::CODE);
    let cost = u32::try_from(steps).unwrap_or(limits::MATCH);
    left.set(left.get().saturating_sub(cost));
    left.get() > 0
}

/// How a value is constructed, for exhaustiveness.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    True,
    False,
    None,
    /// A present value of `T?`.
    Some,
    Variant(usize),
    /// The only constructor of a record or tuple.
    Single,
}

/// A pattern reduced to what matters for coverage.
#[derive(Clone, Debug)]
enum CPat {
    Wild,
    Ctor(Key, Vec<CPat>),
    /// Integers or characters from the first to the last, inclusive.
    Span(i128, i128),
    /// Any other literal or range. Never covers a whole type.
    Lit(String),
}

/// The rows of a table, grouped by what's in their first column.
#[derive(Default)]
struct Heads {
    ctors: HashMap<Key, Vec<usize>>,
    lits: HashMap<String, Vec<usize>>,
    wild: Vec<usize>,
    /// Rows with a span of numbers, along with the span.
    spans: Vec<(usize, i128, i128)>,
}

impl Heads {
    fn of(rows: &[Vec<CPat>]) -> Heads {
        let mut h = Heads::default();
        for (i, r) in rows.iter().enumerate() {
            h.add(i, &r[0]);
        }
        h
    }

    fn add(&mut self, i: usize, p: &CPat) {
        match p {
            CPat::Wild => self.wild.push(i),
            CPat::Ctor(k, _) => self.ctors.entry(k.clone()).or_default().push(i),
            CPat::Lit(k) => self.lits.entry(k.clone()).or_default().push(i),
            CPat::Span(a, b) => self.spans.push((i, *a, *b)),
        }
    }

    /// Rows that can match a value whose first column is constructed with `k`, in order.
    fn with(&self, k: &Key) -> Vec<usize> {
        self.both(self.ctors.get(k))
    }

    fn both(&self, own: Option<&Vec<usize>>) -> Vec<usize> {
        let mut v = own.cloned().unwrap_or_default();
        v.extend_from_slice(&self.wild);
        v.sort_unstable();
        v
    }

    /// Rows that matter for the pattern `p`.
    fn near(&self, p: &CPat, all: usize) -> Vec<usize> {
        match p {
            // A row that matches everything also matches this.
            _ if !self.wild.is_empty() => self.wild[..1].to_vec(),
            CPat::Wild => (0..all).collect(),
            CPat::Ctor(k, _) => self.with(k),
            CPat::Lit(k) => {
                let mut v = self.both(self.lits.get(k));
                v.extend(self.spans.iter().map(|s| s.0));
                v.sort_unstable();
                v
            }
            // Only overlapping spans matter, since a column of numbers has nothing but spans
            // and `_`. This is a quick pass over the spans, which is a lot cheaper than
            // analyzing every row against every other.
            CPat::Span(a, b) => {
                limits::scan(self.spans.len());
                (self.spans.iter())
                    .filter(|s| s.1 <= *b && *a <= s.2)
                    .map(|s| s.0)
                    .collect()
            }
        }
    }
}

/// A name bound by a pattern.
#[derive(Clone, Debug)]
pub struct Bind {
    pub name: String,
    pub ty: TyId,
    pub span: Span,
    pub id: NodeId,
    /// The view field that borrows, for reading, what the name refers to.
    pub read_by: Option<ReadBy>,
}

/// Field `field` of the view type `view` borrows for reading (spec §19). Its
/// contents can't be modified, not even through a name bound by a pattern.
#[derive(Clone, Debug)]
pub struct ReadBy {
    pub view: TyId,
    pub field: String,
}

/// A constructor of a type that has finitely many, with field types and name.
struct CtorInfo {
    key: Key,
    subs: Vec<TyId>,
    name: String,
    has_fields: bool,
}

/// The number a literal in a pattern stands for. Works for characters too.
fn number(x: &Expr) -> Option<i128> {
    match &x.kind {
        ExprKind::Int(v) => i128::try_from(*v).ok(),
        ExprKind::Char(c) => Some(i128::from(*c as u32)),
        ExprKind::Unary {
            op: UnOp::Neg,
            expr,
        } => match &expr.kind {
            ExprKind::Int(v) => i128::try_from(*v).ok().map(|v| -v),
            _ => None,
        },
        _ => None,
    }
}

impl<'a> Checker<'a> {
    // ------------------------------------------------------------ match

    pub fn check_match(
        &mut self,
        e: &'a Expr,
        mode: UseMode,
        scrutinee: &'a Expr,
        arms: &'a [Arm],
        want: Want,
    ) -> TyId {
        let mut st = self.check_expr(scrutinee, Want::Hint(None));
        match mode {
            UseMode::Mut if !self.is_mut_place(scrutinee) => {
                let s = self.sm.snippet(scrutinee.span).to_string();
                let what = format!("`match mut {s}` is not possible");
                let other = format!("write `match {s}` to only read it; ");
                if !self.fixed_err_or("E0504", scrutinee, &what, &other) {
                    self.err_help(
                        "E0504",
                        scrutinee.span,
                        format!("`match mut {s}` needs a variable declared with `var`"),
                        "declare it with `var`",
                    );
                }
            }
            UseMode::Mut => self.mut_borrow_check(scrutinee, false),
            UseMode::Own => self.check_own_operand(scrutinee),
            _ => {}
        }
        if matches!(self.ty(st), Ty::Res(..)) {
            self.err_help(
                "E0410",
                scrutinee.span,
                format!(
                    "this value of type {} may be an error, and `match` does not handle errors",
                    self.tn(st)
                ),
                "handle the error with `try` or `else` first",
            );
            st = ERROR;
        }
        if self.is_never(st) {
            st = ERROR;
        }
        let mut rows: Vec<CPat> = Vec::new();
        // Patterns with errors. We don't report what they would match as missing.
        let mut wrong: Vec<CPat> = Vec::new();
        let mut heads = Heads::default();
        let left = Cell::new(WORK);
        let mut result: Option<TyId> = None;
        let mut all_never = true;
        for arm in arms {
            self.push_scope();
            // Check every alternative, but only declare the bindings of the first.
            let mut first: Option<Vec<Bind>> = None;
            let mut alt_pats: Vec<(CPat, Span, bool)> = Vec::new();
            for p in &arm.pats {
                let mut binds = Vec::new();
                self.cx.own_pat = mode == UseMode::Own;
                self.cx.mut_pat = mode == UseMode::Mut;
                self.cx.pat_wrong = false;
                let cp = self.check_pat(p, st, true, &mut binds);
                self.cx.own_pat = false;
                self.cx.mut_pat = false;
                alt_pats.push((cp, p.span, self.cx.pat_wrong));
                match &mut first {
                    None => first = Some(binds),
                    Some(f) => self.same_binds(f, &binds, p.span),
                }
            }
            let lent = self.is_borrow_closure(scrutinee);
            for b in first.unwrap_or_default() {
                self.declare_bind(b, mode == UseMode::Mut, lent);
            }
            // Reachability first, then coverage.
            if !self.is_err(st) {
                for (cp, sp, is_wrong) in &alt_pats {
                    // Already reported, so don't call other arms unreachable because of it.
                    if *is_wrong {
                        if arm.guard.is_none() {
                            wrong.push(cp.clone());
                        }
                        continue;
                    }
                    let near = heads.near(cp, rows.len());
                    work(2 * near.len(), &limits::CODE);
                    let near: Vec<CPat> = near.iter().map(|i| rows[*i].clone()).collect();
                    if !self.useful(&near, std::slice::from_ref(cp), &[st], &left) {
                        self.warn(
                            "W0003",
                            *sp,
                            "this pattern can never match: earlier arms cover it",
                        );
                    }
                    if arm.guard.is_none() {
                        heads.add(rows.len(), cp);
                        rows.push(cp.clone());
                    }
                }
            }
            let mark = self.cx.narrowed.len();
            if let Some(g) = &arm.guard {
                self.check_expr(g, Want::As(BOOL, false));
                let (tf, _) = self.facts_of(g);
                self.cx.narrowed.extend(tf);
            }
            let bt = match want {
                Want::Discard => self.check_expr(&arm.body, Want::Discard),
                Want::As(t, lift) => self.check_expr(&arm.body, Want::As(t, lift)),
                Want::Hint(h) => {
                    let h = match result {
                        Some(r) if !self.is_never(r) && r != VOID && !self.is_err(r) => Some(r),
                        _ => h,
                    };
                    self.check_expr(&arm.body, Want::Hint(h))
                }
            };
            self.cx.narrowed.truncate(mark);
            if !self.is_never(bt) {
                all_never = false;
            }
            if let Want::Hint(_) = want {
                result = Some(match result {
                    None => bt,
                    Some(r) => self.join(r, bt, arm.body.span),
                });
            }
            self.pop_scope();
        }
        left.set(WORK);
        rows.append(&mut wrong);
        if !self.is_err(st) && self.useful(&rows, &[CPat::Wild], &[st], &left) {
            let missing = self
                .witness(&rows, &[st])
                .and_then(|w| w.into_iter().next())
                .unwrap_or_else(|| "_".to_string());
            let sp = Span::new(e.span.file, e.span.lo, scrutinee.span.hi);
            self.err_help(
                "E0601",
                sp,
                format!("this `match` does not cover every case: `{missing}` is not handled"),
                if missing == "_" {
                    "add an arm for the remaining values, for example `_ -> ...`".to_string()
                } else {
                    format!("add an arm for `{missing}`, or a `_` arm")
                },
            );
        }
        match want {
            Want::Discard => {
                if all_never && !arms.is_empty() {
                    NEVER
                } else {
                    VOID
                }
            }
            Want::As(t, _) => {
                if all_never && !arms.is_empty() {
                    NEVER
                } else {
                    t
                }
            }
            Want::Hint(_) => result.unwrap_or(NEVER),
        }
    }

    /// E0605: alternatives joined with `|` bind different names or types.
    fn same_binds(&mut self, first: &mut [Bind], other: &[Bind], span: Span) {
        let mut ok = first.len() == other.len();
        if ok {
            for b in other {
                match first.iter_mut().find(|f| f.name == b.name) {
                    Some(f) => {
                        if f.ty != b.ty && !self.is_err(f.ty) && !self.is_err(b.ty) {
                            ok = false;
                        } else {
                            // The body refers to the first alternative's binding.
                            self.res.insert(b.id, Res::Local(f.id));
                            // Mutable only if it is in every alternative.
                            f.read_by = f.read_by.take().or_else(|| b.read_by.clone());
                        }
                    }
                    None => ok = false,
                }
            }
        }
        if !ok {
            let names = |bs: &[Bind]| {
                if bs.is_empty() {
                    "no names".to_string()
                } else {
                    bs.iter()
                        .map(|b| format!("`{}`", b.name))
                        .collect::<Vec<_>>()
                        .join(", ")
                }
            };
            self.err(
                "E0605",
                span,
                format!(
                    "alternatives must bind the same names with the same types: the first binds {}, this one binds {}",
                    names(first),
                    names(other)
                ),
            );
        }
    }

    // ------------------------------------------------------------ let patterns

    /// Binds the pattern of a `fix` or `var`, which must always match (E0604).
    pub fn bind_let_pattern(&mut self, p: &'a Pattern, t: TyId, mutable: bool) {
        let mut binds = Vec::new();
        let cp = self.check_pat(p, t, false, &mut binds);
        if !self.is_err(t) && self.useful(&[cp], &[CPat::Wild], &[t], &Cell::new(WORK)) {
            self.err_help(
                "E0604",
                p.span,
                "this pattern does not match every value, so it cannot be used with `fix`",
                "use `match` to handle the other cases",
            );
        }
        for b in binds {
            self.declare_bind(b, mutable, false);
        }
    }

    /// Declares a name bound by a pattern. It's mutable if the value being
    /// destructured is (`mutable`) and no view on the way to it borrows that part for
    /// reading, i.e. the most restrictive one wins. `lent` means the value may be a
    /// closure that borrows.
    fn declare_bind(&mut self, b: Bind, mutable: bool, lent: bool) {
        let can = mutable && b.read_by.is_none();
        self.declare(b.id, &b.name, b.span, b.ty, can, true);
        if let Some(l) = self.locals.get_mut(&b.id) {
            l.read_by = b.read_by;
            l.borrow_closure = lent;
        }
    }

    // ------------------------------------------------------------ checking one pattern

    /// Stand-in for a pattern with an error. It says nothing about the other arms of
    /// the `match`, which is why `check_match` looks at `pat_wrong`.
    fn wrong_pat(&mut self) -> CPat {
        self.cx.pat_wrong = true;
        CPat::Wild
    }

    /// Checks pattern `p` against type `t`. With `in_match`, a binding or any
    /// other pattern except `none` that's used on a `T?` matches the `T` inside.
    /// Patterns can be nested up to `limits::TYPE_DEPTH` levels deep, just like
    /// the types they match.
    fn check_pat(
        &mut self,
        p: &'a Pattern,
        t: TyId,
        in_match: bool,
        binds: &mut Vec<Bind>,
    ) -> CPat {
        if self.sizes.pat_depth >= limits::TYPE_DEPTH {
            // Report it once per pattern.
            if !std::mem::replace(&mut self.sizes.pat_deep_said, true) {
                let msg = format!(
                    "this pattern is nested more than {} levels deep",
                    limits::TYPE_DEPTH
                );
                self.err("E0439", p.span, msg);
            }
            return self.wrong_pat();
        }
        self.sizes.pat_depth += 1;
        let c = self.check_pat_in(p, t, in_match, binds);
        self.sizes.pat_depth -= 1;
        if self.sizes.pat_depth == 0 {
            self.sizes.pat_deep_said = false;
        }
        c
    }

    fn check_pat_in(
        &mut self,
        p: &'a Pattern,
        t: TyId,
        in_match: bool,
        binds: &mut Vec<Bind>,
    ) -> CPat {
        let (base, opt) = match self.ty(t) {
            Ty::Opt(x) if in_match => (x, true),
            _ => (t, false),
        };
        if opt && !matches!(p.kind, PatKind::None | PatKind::Wild | PatKind::Error) {
            self.pat_some.insert(p.id);
        }
        self.pat_ty.insert(p.id, base);
        let wrap = |c: CPat| {
            if opt {
                CPat::Ctor(Key::Some, vec![c])
            } else {
                c
            }
        };
        match &p.kind {
            PatKind::Wild => CPat::Wild,
            PatKind::Error => self.wrong_pat(),
            PatKind::None => {
                if matches!(self.ty(t), Ty::Opt(_)) {
                    CPat::Ctor(Key::None, vec![])
                } else {
                    if !self.is_err(t) {
                        self.err(
                            "E0606",
                            p.span,
                            format!(
                                "`none` only matches an optional value; this value has type {}",
                                self.tn(t)
                            ),
                        );
                    }
                    self.wrong_pat()
                }
            }
            PatKind::Name(id) => {
                if let Some(d) = self.is_choice(base) {
                    if let Some(v) = self.find_variant(d, &id.name) {
                        if v.fields.is_some() {
                            self.err_help(
                                "E0607",
                                p.span,
                                format!("variant `{}` has fields", v.name),
                                format!("write `{}(..)` to match it", v.name),
                            );
                        }
                        self.pat_variant.insert(p.id, v.def);
                        let idx = self.variant_index(d, &id.name);
                        let subs = vec![CPat::Wild; self.variant_arity(d, idx)];
                        return wrap(CPat::Ctor(Key::Variant(idx), subs));
                    }
                }
                if binds.iter().any(|b| b.name == id.name) && id.name != "_" {
                    self.err(
                        "E0303",
                        id.span,
                        format!("`{}` is bound twice in this pattern", id.name),
                    );
                }
                binds.push(Bind {
                    name: id.name.clone(),
                    ty: base,
                    span: id.span,
                    id: p.id,
                    read_by: self.cx.pat_read.clone(),
                });
                self.res.insert(p.id, Res::Local(p.id));
                if opt {
                    CPat::Ctor(Key::Some, vec![CPat::Wild])
                } else {
                    CPat::Wild
                }
            }
            PatKind::Lit(x) => {
                let cmp = self.decay(base);
                let lt = self.check_expr(x, Want::Hint(Some(cmp)));
                if !self.is_err(lt) && !self.is_err(cmp) && !self.can_coerce(lt, cmp, false) {
                    self.err(
                        "E0606",
                        p.span,
                        format!(
                            "a pattern of type {} cannot match a value of type {}",
                            self.tn(lt),
                            self.tn(t)
                        ),
                    );
                    return self.wrong_pat();
                }
                let c = match &x.kind {
                    ExprKind::Bool(true) => CPat::Ctor(Key::True, vec![]),
                    ExprKind::Bool(false) => CPat::Ctor(Key::False, vec![]),
                    _ => match number(x) {
                        Some(n) => CPat::Span(n, n),
                        None => CPat::Lit(self.lit_key(x)),
                    },
                };
                wrap(c)
            }
            PatKind::Range { lo, hi, inclusive } => {
                let cmp = self.decay(base);
                let a = self.check_expr(lo, Want::Hint(Some(cmp)));
                let b = self.check_expr(hi, Want::Hint(Some(cmp)));
                if self.is_err(cmp) || self.is_err(a) || self.is_err(b) {
                    return self.wrong_pat();
                }
                let ordered = self.types.is_int(cmp).is_some() || cmp == CHAR;
                if !ordered {
                    self.err(
                        "E0606",
                        p.span,
                        format!(
                            "a range pattern only matches integers and characters, not {}",
                            self.tn(t)
                        ),
                    );
                    return self.wrong_pat();
                }
                if !self.can_coerce(a, cmp, false) || !self.can_coerce(b, cmp, false) {
                    self.err(
                        "E0606",
                        p.span,
                        format!(
                            "a range pattern of type {} cannot match a value of type {}",
                            self.tn(a),
                            self.tn(t)
                        ),
                    );
                    return self.wrong_pat();
                }
                if let (Some(a), Some(b)) = (number(lo), number(hi)) {
                    return wrap(CPat::Span(a, if *inclusive { b } else { b - 1 }));
                }
                let key = format!(
                    "{}{}{}",
                    self.lit_key(lo),
                    if *inclusive { "..=" } else { ".." },
                    self.lit_key(hi)
                );
                wrap(CPat::Lit(key))
            }
            PatKind::Tuple(ps) => {
                let ts = match self.ty(base) {
                    Ty::Tuple(ts) if ts.len() == ps.len() => Some(ts),
                    _ => None,
                };
                let Some(ts) = ts else {
                    if !self.is_err(base) {
                        self.err(
                            "E0606",
                            p.span,
                            format!(
                                "a tuple pattern with {} elements cannot match a value of type {}",
                                ps.len(),
                                self.tn(t)
                            ),
                        );
                    }
                    for sp in ps {
                        self.check_pat(sp, ERROR, in_match, binds);
                    }
                    return self.wrong_pat();
                };
                let subs = ps
                    .iter()
                    .zip(ts)
                    .map(|(sp, st)| self.check_pat(sp, st, in_match, binds))
                    .collect();
                wrap(CPat::Ctor(Key::Single, subs))
            }
            PatKind::Ctor { path, subs, rest } => {
                if self.cx.own_pat && (!subs.is_empty() || *rest) && self.is_drop_ty(base) {
                    self.err_help(
                        "E0731",
                        p.span,
                        format!(
                            "{} has `Drop`, so it cannot be taken apart: its `drop` needs the whole value",
                            self.tn(base)
                        ),
                        "bind the whole value to a name, or add a method that takes `own self` and returns the parts",
                    );
                }
                let c = self.check_ctor_pat(p, path, subs, *rest, base, t, in_match, binds);
                match c {
                    CPat::Wild => CPat::Wild,
                    c => wrap(c),
                }
            }
        }
    }

    /// Checks the pattern of a field that `by` borrows for reading. Everything inside a
    /// read-only part is read-only too, whatever its own fields say.
    fn check_field_pat(
        &mut self,
        p: &'a Pattern,
        t: TyId,
        by: Option<ReadBy>,
        in_match: bool,
        binds: &mut Vec<Bind>,
    ) -> CPat {
        let outer = self.cx.pat_read.clone();
        self.cx.pat_read = outer.clone().or(by);
        let c = self.check_pat(p, t, in_match, binds);
        self.cx.pat_read = outer;
        c
    }

    fn lit_key(&self, x: &Expr) -> String {
        match &x.kind {
            ExprKind::Int(v) => format!("i{v}"),
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } => match &expr.kind {
                ExprKind::Int(v) => format!("i-{v}"),
                _ => self.sm.snippet(x.span).to_string(),
            },
            ExprKind::Char(c) => format!("c{}", *c as u32),
            _ => self.sm.snippet(x.span).to_string(),
        }
    }

    fn variant_index(&self, d: DefId, name: &str) -> usize {
        match self.type_info.get(&d).map(|ti| &ti.shape) {
            Some(Shape::Choice(vs)) => vs.iter().position(|v| v.name == name).unwrap_or(0),
            _ => 0,
        }
    }

    fn variant_arity(&self, d: DefId, idx: usize) -> usize {
        match self.type_info.get(&d).map(|ti| &ti.shape) {
            Some(Shape::Choice(vs)) => vs
                .get(idx)
                .and_then(|v| v.fields.as_ref())
                .map(|f| f.len())
                .unwrap_or(0),
            _ => 0,
        }
    }

    /// Resolves the path of a constructor pattern to a variant (with its owner) or a record type.
    fn resolve_pat_path(
        &mut self,
        path: &'a [Ident],
        base: TyId,
    ) -> Option<(DefId, Option<VariantInfo>)> {
        let last = path.last()?;
        if path.len() == 1 {
            if let Some(d) = self.is_choice(base) {
                if let Some(v) = self.find_variant(d, &last.name) {
                    return Some((d, Some(v)));
                }
            }
            return match self.lookup_global(&last.name) {
                Some(Res::Def(d)) if matches!(self.def(d).kind, DefKind::Type { .. }) => {
                    Some((d, None))
                }
                Some(Res::Builtin("<error>")) => None,
                _ => {
                    self.err(
                        "E0301",
                        last.span,
                        format!("no variant or record type named `{}`", last.name),
                    );
                    None
                }
            };
        }
        // Walk through the modules to a type.
        let first = &path[0];
        let mut cur: Res = match self.lookup_global(&first.name) {
            Some(r @ (Res::Def(_) | Res::Module(_))) => r,
            Some(Res::Builtin("<error>")) => return None,
            _ => {
                self.err(
                    "E0301",
                    first.span,
                    format!("unknown name `{}`", first.name),
                );
                return None;
            }
        };
        for (i, seg) in path.iter().enumerate().skip(1) {
            let is_last = i + 1 == path.len();
            match cur {
                Res::Module(m) => match self.module_member(&m, &seg.name, 0) {
                    Some((r, true)) => cur = r,
                    Some((_, false)) => {
                        self.err("E0306", seg.span, format!("`{}` is private", seg.name));
                        return None;
                    }
                    None => {
                        let mn = self.mod_name(&m);
                        self.err(
                            "E0307",
                            seg.span,
                            format!("module `{mn}` has no item `{}`", seg.name),
                        );
                        return None;
                    }
                },
                Res::Def(d) if matches!(self.def(d).kind, DefKind::Type { .. }) && is_last => {
                    return match self.find_variant(d, &seg.name) {
                        Some(v) => Some((d, Some(v))),
                        None => {
                            let tn = self.def(d).name.clone();
                            self.err(
                                "E0402",
                                seg.span,
                                format!("type `{tn}` has no variant `{}`", seg.name),
                            );
                            None
                        }
                    };
                }
                _ => {
                    self.err(
                        "E0301",
                        seg.span,
                        format!("`{}` is not a type or module", path[i - 1].name),
                    );
                    return None;
                }
            }
        }
        match cur {
            Res::Def(d) if matches!(self.def(d).kind, DefKind::Type { .. }) => Some((d, None)),
            _ => {
                self.err(
                    "E0301",
                    last.span,
                    format!("`{}` is not a variant or record type", last.name),
                );
                None
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check_ctor_pat(
        &mut self,
        p: &'a Pattern,
        path: &'a [Ident],
        subs: &'a [SubPat],
        rest: bool,
        base: TyId,
        t: TyId,
        in_match: bool,
        binds: &mut Vec<Bind>,
    ) -> CPat {
        let bail = |s: &mut Self, binds: &mut Vec<Bind>| {
            for sp in subs {
                s.check_pat(&sp.pat, ERROR, in_match, binds);
            }
            s.wrong_pat()
        };
        let Some((d, variant)) = self.resolve_pat_path(path, base) else {
            return bail(self, binds);
        };
        let targs = match self.ty(base) {
            Ty::Adt(bd, a) if bd == d => Some(a),
            _ => None,
        };
        let name = path.last().map(|i| i.name.clone()).unwrap_or_default();
        let Some(targs) = targs else {
            if !self.is_err(base) {
                let owner = self.def(d).name.clone();
                let what = if variant.is_some() {
                    format!("`{name}` is a variant of `{owner}`")
                } else {
                    format!("`{name}` is a type")
                };
                self.err(
                    "E0606",
                    p.span,
                    format!("{what}, but the value has type {}", self.tn(t)),
                );
            }
            return bail(self, binds);
        };
        let sub = self.adt_subst(d, &targs);
        let (fields, key) = match &variant {
            Some(v) => {
                self.pat_variant.insert(p.id, v.def);
                let idx = self.variant_index(d, &v.name);
                match &v.fields {
                    Some(fs) => (fs.clone(), Key::Variant(idx)),
                    None => {
                        if !subs.is_empty() || !rest {
                            self.err_help(
                                "E0607",
                                p.span,
                                format!("variant `{name}` has no fields"),
                                format!("write `{name}` without parentheses"),
                            );
                        }
                        let _ = bail(self, binds);
                        return CPat::Ctor(Key::Variant(idx), vec![]);
                    }
                }
            }
            None => match self.type_info.get(&d).map(|ti| ti.shape.clone()) {
                Some(Shape::Record(fs)) => (fs, Key::Single),
                _ => {
                    self.err(
                        "E0606",
                        p.span,
                        format!("`{name}` is not a record type or a variant"),
                    );
                    return bail(self, binds);
                }
            },
        };
        let foreign = self.def(d).module != self.cur_mod;
        let ftys: Vec<TyId> = fields
            .iter()
            .map(|f| self.types.subst(f.ty, &sub, None))
            .collect();
        let mut out = vec![CPat::Wild; fields.len()];
        let named = subs.iter().filter(|s| s.name.is_some()).count();
        if named != 0 && named != subs.len() {
            self.err_help(
                "E0607",
                p.span,
                "sub-patterns must be all positional or all named",
                "write every sub-pattern as `field: pattern`, or none of them",
            );
            return bail(self, binds);
        }
        let mut seen = vec![false; fields.len()];
        // Only record fields of a view can borrow. A variant owns its fields.
        let view = variant.is_none() && self.type_info.get(&d).is_some_and(|i| i.is_view);
        let reads = |s: &Self, f: &FieldInfo| {
            (view && f.mode == Mode::Read && !s.is_copy(f.ty)).then(|| ReadBy {
                view: base,
                field: f.name.clone(),
            })
        };
        if named == 0 {
            if subs.len() > fields.len() {
                self.err(
                    "E0607",
                    p.span,
                    format!(
                        "`{name}` has {} field(s), but the pattern lists {}",
                        fields.len(),
                        subs.len()
                    ),
                );
                return bail(self, binds);
            }
            for (i, sp) in subs.iter().enumerate() {
                seen[i] = true;
                let by = reads(self, &fields[i]);
                out[i] = self.check_field_pat(&sp.pat, ftys[i], by, in_match, binds);
                self.pat_held_check(d, &fields[i], &sp.pat);
            }
        } else {
            for sp in subs {
                let fname = sp.name.as_ref().unwrap();
                match fields.iter().position(|f| f.name == fname.name) {
                    Some(i) => {
                        if seen[i] {
                            self.err(
                                "E0607",
                                fname.span,
                                format!("field `{}` is listed twice", fname.name),
                            );
                        }
                        seen[i] = true;
                        let by = reads(self, &fields[i]);
                        out[i] = self.check_field_pat(&sp.pat, ftys[i], by, in_match, binds);
                        self.pat_held_check(d, &fields[i], &sp.pat);
                    }
                    None => {
                        self.err(
                            "E0402",
                            fname.span,
                            format!("`{name}` has no field `{}`", fname.name),
                        );
                        self.check_pat(&sp.pat, ERROR, in_match, binds);
                        self.wrong_pat();
                    }
                }
            }
        }
        if foreign {
            for (i, f) in fields.iter().enumerate() {
                if seen[i] && !f.is_pub && variant.is_none() {
                    self.err(
                        "E0306",
                        p.span,
                        format!("field `{}` of `{name}` is private", f.name),
                    );
                }
            }
        }
        if !rest {
            let missing: Vec<String> = fields
                .iter()
                .zip(&seen)
                .filter(|(_, s)| !**s)
                .map(|(f, _)| format!("`{}`", f.name))
                .collect();
            if !missing.is_empty() {
                self.err_help(
                    "E0607",
                    p.span,
                    format!(
                        "the pattern does not list field(s) {} of `{name}`",
                        missing.join(", ")
                    ),
                    "list every field, or end the pattern with `..`",
                );
                self.wrong_pat();
            }
        }
        CPat::Ctor(key, out)
    }

    // ------------------------------------------------------------ coverage

    /// The constructors of `t`, if there are finitely many.
    fn ctors_of(&self, t: TyId) -> Option<Vec<CtorInfo>> {
        match self.ty(t) {
            Ty::Bool => Some(vec![
                CtorInfo {
                    key: Key::True,
                    subs: vec![],
                    name: "true".into(),
                    has_fields: false,
                },
                CtorInfo {
                    key: Key::False,
                    subs: vec![],
                    name: "false".into(),
                    has_fields: false,
                },
            ]),
            Ty::Opt(x) => Some(vec![
                CtorInfo {
                    key: Key::None,
                    subs: vec![],
                    name: "none".into(),
                    has_fields: false,
                },
                CtorInfo {
                    key: Key::Some,
                    subs: vec![x],
                    name: String::new(),
                    has_fields: true,
                },
            ]),
            Ty::Tuple(ts) => Some(vec![CtorInfo {
                key: Key::Single,
                subs: ts,
                name: String::new(),
                has_fields: true,
            }]),
            Ty::Adt(d, args) => {
                let sub = self.adt_subst(d, &args);
                match &self.type_info.get(&d)?.shape {
                    Shape::Record(fs) => Some(vec![CtorInfo {
                        key: Key::Single,
                        subs: fs.iter().map(|f| self.subst_ro(f.ty, &sub)).collect(),
                        name: self.def(d).name.clone(),
                        has_fields: true,
                    }]),
                    Shape::Choice(vs) => Some(
                        vs.iter()
                            .enumerate()
                            .map(|(i, v)| CtorInfo {
                                key: Key::Variant(i),
                                subs: v
                                    .fields
                                    .as_ref()
                                    .map(|fs| {
                                        fs.iter().map(|f| self.subst_ro(f.ty, &sub)).collect()
                                    })
                                    .unwrap_or_default(),
                                name: v.name.clone(),
                                has_fields: v.fields.is_some(),
                            })
                            .collect(),
                    ),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn specialize(rows: &[Vec<CPat>], heads: &Heads, key: &Key, arity: usize) -> Vec<Vec<CPat>> {
        let mut out = Vec::new();
        for i in heads.with(key) {
            let r = &rows[i];
            work(1 + (arity + r.len()) / 8, &limits::CODE);
            match &r[0] {
                CPat::Wild => {
                    let mut n = vec![CPat::Wild; arity];
                    n.extend_from_slice(&r[1..]);
                    out.push(n);
                }
                CPat::Ctor(k, subs) if k == key => {
                    let mut n = subs.clone();
                    n.resize(arity, CPat::Wild);
                    n.extend_from_slice(&r[1..]);
                    out.push(n);
                }
                _ => {}
            }
        }
        out
    }

    fn default_rows(rows: &[Vec<CPat>]) -> Vec<Vec<CPat>> {
        rows.iter()
            .filter(|r| matches!(r[0], CPat::Wild))
            .map(|r| r[1..].to_vec())
            .collect()
    }

    /// Whether the row `q` matches some value that no row of `m` matches. `left` is the
    /// work budget for finding out.
    fn useful(&self, m: &[CPat], q: &[CPat], tys: &[TyId], left: &Cell<u32>) -> bool {
        if left.get() == 0 {
            return true;
        }
        let rows: Vec<Vec<CPat>> = m.iter().map(|p| vec![p.clone()]).collect();
        self.useful_rows(&rows, q, tys, left)
    }

    /// All numbers a value of type `t` can be.
    fn numbers_of(&self, t: TyId) -> &'static [(i128, i128)] {
        const CHARS: &[(i128, i128)] = &[(0, 0xD7FF), (0xE000, 0x10FFFF)];
        match self.ty(self.full_decay(t)) {
            Ty::Int(IntK::I8) => &[(i8::MIN as i128, i8::MAX as i128)],
            Ty::Int(IntK::I16) => &[(i16::MIN as i128, i16::MAX as i128)],
            Ty::Int(IntK::I32) => &[(i32::MIN as i128, i32::MAX as i128)],
            Ty::Int(IntK::Int | IntK::I64 | IntK::Isize) => &[(i64::MIN as i128, i64::MAX as i128)],
            Ty::Int(IntK::U8) => &[(0, u8::MAX as i128)],
            Ty::Int(IntK::U16) => &[(0, u16::MAX as i128)],
            Ty::Int(IntK::U32) => &[(0, u32::MAX as i128)],
            Ty::Int(IntK::U64 | IntK::Usize) => &[(0, u64::MAX as i128)],
            Ty::Char => CHARS,
            _ => &[],
        }
    }

    /// The numbers in `of` where the set of matching rows changes, and whether there
    /// are numbers in `of` that no span covers.
    fn cuts(rows: &[Vec<CPat>], of: &[(i128, i128)]) -> (Vec<i128>, bool) {
        let mut spans: Vec<(i128, i128)> = rows
            .iter()
            .filter_map(|r| match r[0] {
                CPat::Span(a, b) if a <= b => Some((a, b)),
                _ => None,
            })
            .collect();
        spans.sort_unstable();
        let (mut at, mut gap) = (Vec::new(), false);
        for &(lo, hi) in of {
            at.push(lo);
            // The first number that may not be covered yet.
            let mut next = lo;
            for &(a, b) in &spans {
                at.extend([a, b + 1].into_iter().filter(|x| (lo..=hi).contains(x)));
                if a <= next {
                    next = next.max(b + 1);
                }
            }
            gap |= next <= hi;
        }
        at.sort_unstable();
        at.dedup();
        (at, gap)
    }

    /// Rows that match the number `n` in the first column, with that column removed.
    fn rows_at(rows: &[Vec<CPat>], n: i128) -> Vec<Vec<CPat>> {
        let has = |r: &&Vec<CPat>| match r[0] {
            CPat::Wild => true,
            CPat::Span(a, b) => (a..=b).contains(&n),
            CPat::Ctor(..) | CPat::Lit(_) => false,
        };
        rows.iter().filter(has).map(|r| r[1..].to_vec()).collect()
    }

    fn useful_rows(&self, rows: &[Vec<CPat>], q: &[CPat], tys: &[TyId], left: &Cell<u32>) -> bool {
        if q.is_empty() {
            return rows.is_empty();
        }
        // We don't know. Don't say it's covered, or else the program could fall through a
        // `match` that has no arm for the value.
        if !pay(left, rows.len(), tys.len()) {
            return true;
        }
        let t = tys[0];
        let rest_tys = &tys[1..];
        match &q[0] {
            CPat::Ctor(k, subs) => {
                let sub_tys = self.sub_tys(t, k, subs.len());
                let s = Self::specialize(rows, &Heads::of(rows), k, sub_tys.len());
                let mut nq = subs.clone();
                nq.resize(sub_tys.len(), CPat::Wild);
                nq.extend_from_slice(&q[1..]);
                let mut nt = sub_tys;
                nt.extend_from_slice(rest_tys);
                self.useful_rows(&s, &nq, &nt, left)
            }
            CPat::Lit(key) => {
                let s: Vec<Vec<CPat>> = rows
                    .iter()
                    .filter(|r| match &r[0] {
                        CPat::Wild => true,
                        CPat::Lit(k) => k == key,
                        _ => false,
                    })
                    .map(|r| r[1..].to_vec())
                    .collect();
                self.useful_rows(&s, &q[1..], rest_tys, left)
            }
            CPat::Span(a, b) if a > b => false,
            CPat::Span(a, b) => {
                let (at, gap) = Self::cuts(rows, &[(*a, *b)]);
                if gap {
                    // In the gap only `_` rows match, and those match all other numbers too.
                    let d = Self::default_rows(rows);
                    return self.useful_rows(&d, &q[1..], rest_tys, left);
                }
                at.into_iter().any(|n| {
                    !pay(left, rows.len(), 1)
                        || self.useful_rows(&Self::rows_at(rows, n), &q[1..], rest_tys, left)
                })
            }
            CPat::Wild => {
                let numbers = self.numbers_of(t);
                if !numbers.is_empty() && rows.iter().any(|r| matches!(r[0], CPat::Span(..))) {
                    let (at, gap) = Self::cuts(rows, numbers);
                    if !gap {
                        return at.into_iter().any(|n| {
                            !pay(left, rows.len(), 1)
                                || self.useful_rows(
                                    &Self::rows_at(rows, n),
                                    &q[1..],
                                    rest_tys,
                                    left,
                                )
                        });
                    }
                }
                if let Some(cs) = self.ctors_of(t) {
                    let heads = Heads::of(rows);
                    if cs.iter().all(|c| heads.ctors.contains_key(&c.key)) {
                        return cs.iter().any(|c| {
                            let s = Self::specialize(rows, &heads, &c.key, c.subs.len());
                            let mut nq = vec![CPat::Wild; c.subs.len()];
                            nq.extend_from_slice(&q[1..]);
                            let mut nt = c.subs.clone();
                            nt.extend_from_slice(rest_tys);
                            self.useful_rows(&s, &nq, &nt, left)
                        });
                    }
                }
                let d = Self::default_rows(rows);
                self.useful_rows(&d, &q[1..], rest_tys, left)
            }
        }
    }

    fn sub_tys(&self, t: TyId, k: &Key, n: usize) -> Vec<TyId> {
        if let (Ty::Adt(d, args), Key::Variant(i)) = (self.ty(t), k) {
            if let Some(Shape::Choice(vs)) = self.type_info.get(&d).map(|x| &x.shape) {
                let sub = self.adt_subst(d, &args);
                let fs = vs.get(*i).map(|v| v.fields.iter().flatten());
                let fs = fs.into_iter().flatten();
                return fs.map(|f| self.subst_ro(f.ty, &sub)).collect();
            }
        }
        if let Some(cs) = self.ctors_of(t) {
            if let Some(c) = cs.into_iter().find(|c| c.key == *k) {
                return c.subs;
            }
        }
        vec![ERROR; n]
    }

    /// An example value (as source text) that no row matches, one entry per column.
    fn witness(&self, m: &[CPat], tys: &[TyId]) -> Option<Vec<String>> {
        let rows: Vec<Vec<CPat>> = m.iter().map(|p| vec![p.clone()]).collect();
        self.witness_rows(&rows, tys, &Cell::new(limits::MATCH))
    }

    fn witness_rows(
        &self,
        rows: &[Vec<CPat>],
        tys: &[TyId],
        left: &Cell<u32>,
    ) -> Option<Vec<String>> {
        if tys.is_empty() {
            return if rows.is_empty() { Some(vec![]) } else { None };
        }
        if !pay(left, rows.len(), tys.len()) {
            return Some(vec!["_".into(); tys.len()]);
        }
        let t = tys[0];
        let rest_tys = &tys[1..];
        let cs = self.ctors_of(t);
        let heads = Heads::of(rows);
        if let Some(cs) = &cs {
            if cs.iter().all(|c| heads.ctors.contains_key(&c.key)) {
                for c in cs {
                    let s = Self::specialize(rows, &heads, &c.key, c.subs.len());
                    let mut nt = c.subs.clone();
                    nt.extend_from_slice(rest_tys);
                    if let Some(mut w) = self.witness_rows(&s, &nt, left) {
                        let args: Vec<String> = w.drain(..c.subs.len()).collect();
                        let mut out = vec![Self::show_ctor(c, &args)];
                        out.extend(w);
                        return Some(out);
                    }
                }
                return None;
            }
        }
        let numbers = self.numbers_of(t);
        if !numbers.is_empty() && rows.iter().any(|r| matches!(r[0], CPat::Span(..))) {
            let (at, gap) = Self::cuts(rows, numbers);
            if !gap {
                return at.into_iter().find_map(|n| {
                    if !pay(left, rows.len(), 1) {
                        return Some(vec!["_".into(); tys.len()]);
                    }
                    let mut w = self.witness_rows(&Self::rows_at(rows, n), rest_tys, left)?;
                    let c = u32::try_from(n).ok().and_then(char::from_u32);
                    let is_char = self.full_decay(t) == CHAR;
                    let head = c.filter(|_| is_char).map(|c| format!("{c:?}"));
                    w.insert(0, head.unwrap_or_else(|| n.to_string()));
                    Some(w)
                });
            }
        }
        let d = Self::default_rows(rows);
        let mut w = self.witness_rows(&d, rest_tys, left)?;
        let head = match &cs {
            Some(cs) => cs
                .iter()
                .find(|c| !heads.ctors.contains_key(&c.key))
                .map(|c| Self::show_ctor(c, &vec!["_".to_string(); c.subs.len()]))
                .unwrap_or_else(|| "_".into()),
            None => "_".into(),
        };
        w.insert(0, head);
        Some(w)
    }

    fn show_ctor(c: &CtorInfo, args: &[String]) -> String {
        match c.key {
            Key::True | Key::False | Key::None => c.name.clone(),
            Key::Some => args.first().cloned().unwrap_or_else(|| "_".into()),
            _ if !c.has_fields => c.name.clone(),
            _ => {
                let inner = if args.iter().all(|a| a == "_") && !c.name.is_empty() {
                    "..".to_string()
                } else {
                    args.join(", ")
                };
                format!("{}({inner})", c.name)
            }
        }
    }
}
