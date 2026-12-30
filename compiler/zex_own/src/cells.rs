//! Rejects lending a value that contains a `Cell` when the loan would really be
//! a copy (spec §20.4).
//!
//! In a few places the compiler builds a new value from a borrowed one by copying its
//! bytes: lending a `T` as a `T?` or `T!`, the field that `?.` returns, the pairs
//! produced by `enumerate` and by maps. That's fine as long as nobody can tell the copy
//! from the original. With a `Cell` you can: a write to one isn't visible in the other,
//! and whatever the old contents owned gets freed twice. Each of these is error E0735.
//!
//! A generic function doesn't know whether its type parameters contain a `Cell`. So
//! for each function we work out which parameters it copies this way, or passes to
//! a function that does, and iterate to a fixed point. The error is then reported
//! at the call that supplies a type with a `Cell`.
//!
//! `zex_zir` rejects such copies as well (verify.rs), so anything missed here ends
//! in an internal error rather than in wrong code.

use super::*;
use std::collections::btree_map::{BTreeMap, Entry};
// Methods that run without a call in the source; the list is shared with the size
// check in `zex_check`. `message` runs wherever an error is displayed: `"{r}"` on
// a `T ! E`, or an error returned from `main` (spec §10).
use zex_check::sizes::IMPLICIT;

/// A type supplied to a function by its caller.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Var {
    Param(NodeId),
    /// `Self` in an interface method
    Me,
}

/// A requirement for a function to be valid.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Need {
    /// Values of the type contain no `Cell`.
    Plain(Var),
    /// Whatever the method with this name requires, for this type.
    Method(Var, String),
}

/// Requirements of functions and of the implicit methods of types, each with the
/// position of the copy.
type Needs = BTreeMap<DefId, BTreeMap<Need, Span>>;

/// The parts of a value of some type that matter here.
#[derive(Clone, Debug, Default)]
struct Parts {
    cell: bool,
    vars: Vec<Var>,
}

impl Parts {
    fn add(&mut self, o: Parts) {
        self.cell |= o.cell;
        for v in o.vars {
            if !self.vars.contains(&v) {
                self.vars.push(v);
            }
        }
    }
}

type Subs = Vec<(NodeId, TyId)>;

/// Something in a body that may have requirements.
enum Use {
    Call(DefId, Subs, Option<TyId>),
    /// A method on a value of the type, looked up by name.
    On(TyId, String, Subs),
    /// The methods the compiler calls implicitly.
    Type(TyId),
}

struct Site {
    at: Span,
    name: String,
    of: Use,
}

#[derive(Default)]
struct Body<'a> {
    of: Option<DefId>,
    with_sites: bool,
    sites: Vec<Site>,
    /// Types it copies, and where.
    copies: Vec<(TyId, Span)>,
    types: HashSet<TyId>,
    /// `let s = <Seq>` runs where `s` is used, not here.
    seqs: HashMap<NodeId, &'a Expr>,
}

/// The context an expression is used in.
#[derive(Clone, Copy, PartialEq, Eq)]
enum How {
    Value,
    /// The sequence of a loop or `let`, or one that another method continues.
    /// Nobody sees the pairs yet.
    Chain,
    /// The operand of a `try`.
    Tried,
}

impl<'a> Cx<'a> {
    /// Whether a value of the type directly contains a `Cell`.
    pub(crate) fn holds_cell(&self, t: TyId) -> bool {
        self.cells_in(t, &mut Vec::new()).cell
    }

    fn cells_in(&self, t: TyId, seen: &mut Vec<DefId>) -> Parts {
        work(1, &limits::OWN);
        let mut out = Parts::default();
        // Look at the base of a refined type.
        let t = self.p.types.base(t);
        match self.p.types.get(t) {
            Ty::Cell(_) => out.cell = true,
            Ty::Param(g) => out.vars.push(Var::Param(*g)),
            Ty::SelfTy => out.vars.push(Var::Me),
            Ty::Tuple(ts) => ts.iter().for_each(|t| out.add(self.cells_in(*t, seen))),
            Ty::Opt(a) | Ty::Array(a, _) | Ty::Range(a) | Ty::Lend(a, _) => {
                return self.cells_in(*a, seen)
            }
            Ty::Res(a, b) => {
                out.add(self.cells_in(*a, seen));
                out.add(self.cells_in(*b, seen));
            }
            Ty::Adt(d, args) => {
                let Some(ti) = self.p.type_info.get(d) else {
                    return out;
                };
                if seen.contains(d) {
                    return out;
                }
                seen.push(*d);
                let mut own = Parts::default();
                for f in fields_of(&ti.shape) {
                    own.add(self.cells_in(f, seen));
                }
                seen.pop();
                out.cell = own.cell;
                for v in own.vars {
                    let at = ti.generics.iter().position(|g| v == Var::Param(*g));
                    if let Some(a) = at.and_then(|i| args.get(i)) {
                        out.add(self.cells_in(*a, seen));
                    }
                }
            }
            // Behind a pointer, or holds nothing: not part of the value itself.
            Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Raw(_)
            | Ty::Seq(..)
            | Ty::Fn(..)
            | Ty::CFn(..)
            | Ty::Iface(..)
            | Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
            | Ty::F32
            | Ty::F64
            | Ty::Int(_)
            | Ty::Val(_)
            | Ty::Poly(_) => {}
        }
        out
    }

    // ---- called during the walk

    /// A borrowed value turned into a `T?` or `T!` is a byte copy that only exists for
    /// as long as the borrow does.
    pub(crate) fn wrapped_cell(&mut self, e: &'a Expr) {
        let Some(&to) = self.p.expr_ty.get(&e.id) else {
            return;
        };
        let from = self.p.raw_tys.get(&e.id).copied().unwrap_or(to);
        self.wrapped(e, from, to);
    }

    fn wrapped(&mut self, e: &'a Expr, from: TyId, to: TyId) {
        let safe = matches!(e.kind, ExprKind::SafeField { .. });
        let wraps = |t: TyId| matches!(self.p.types.get(t), Ty::Opt(_) | Ty::Res(..));
        if !safe && (from == to || wraps(from) || !wraps(to)) {
            return;
        }
        let of = if safe { to } else { from };
        if !self.holds_cell(of) {
            self.copied.insert(e.id, of);
            return;
        }
        // If `let` can't hold it, that has been reported already.
        if self.unheld.contains(&e.id) || !self.told.insert(e.id) {
            return;
        }
        let text = self.text(e.span);
        if safe {
            let d = Diagnostic::error(
                "E0735",
                e.span,
                format!("`{text}` cannot give the `Cell` in this field"),
            )
            .with_note(
                "`?.` gives a field as a new `T?`, made by copying it, and changes of the `Cell` in the copy would be lost",
            )
            .with_help("check the value first: `if x != none { x.field }`");
            self.emit(d);
            return;
        }
        let (a, b) = (self.p.ty_name(from), self.p.ty_name(to));
        let d = Diagnostic::error(
            "E0735",
            e.span,
            format!("cannot lend `{text}` as `{b}`: it holds a `Cell`"),
        )
        .with_note(format!(
            "a `{a}` becomes a `{b}` by copying it, and changes of the `Cell` in the copy would be lost"
        ))
        .with_help(format!(
            "store it as a `{b}` from the start, move it with `own`, or let the function take a `{a}`"
        ));
        self.emit(d);
    }

    /// Same for expressions that aren't places but still yield a borrowed value: a
    /// lending call, part of what it lends, or `x else y`.
    pub(crate) fn wrapped_lent(&mut self, e: &'a Expr) {
        if self.syn_place(e).is_some() || !self.lent(e) {
            return;
        }
        if self.p.raw_tys.contains_key(&e.id) {
            return self.wrapped_cell(e);
        }
        // `x else y` is a `T`, lent if `x` or `y` is, and can turn into a `T?` again. The
        // checker records the new type on the whole `x else y`.
        if let (ExprKind::Else { lhs, .. }, Some(&to)) = (&e.kind, self.p.expr_ty.get(&e.id)) {
            let of = self.ty_of(lhs).map(|t| self.p.types.get(t));
            if let Some(Ty::Opt(a) | Ty::Res(a, _)) = of {
                self.wrapped(e, *a, to);
            }
        }
    }

    fn lent(&self, e: &Expr) -> bool {
        work(1, &limits::OWN);
        match &e.kind {
            ExprKind::Else { lhs, rhs } => self.lent(lhs) || self.lent(rhs),
            _ => self.syn_place(e).is_some() || self.lend_root(e).is_some(),
        }
    }

    // ---- the whole program

    /// Runs after the walk, over all bodies.
    pub(crate) fn cells(&mut self) {
        let p = self.p;
        self.fx = Fx::default();
        // Most programs have no function that copies a parameter, so there's no need to
        // look at who calls what.
        let bodies = self.bodies(false);
        if self.copying(&bodies).is_empty() {
            return;
        }
        let bodies = self.bodies(true);
        let needs = self.needs(&bodies);
        for b in &bodies {
            for s in &b.sites {
                let mut out = Found::default();
                self.use_needs(&needs, &s.of, &mut out);
                let Some((t, at)) = out.cell else { continue };
                let t = p.ty_name(t);
                let d = Diagnostic::error(
                    "E0735",
                    s.at,
                    format!("{} lends a `{t}` in a copy, and it holds a `Cell`", s.name),
                )
                .with_note(format!(
                    "the copy is made at {}; changes of the `Cell` in it would be lost",
                    p.location(at)
                ))
                .with_help(format!("use a `shared {t}`, which is lent as it is"));
                self.emit(d);
            }
        }
    }

    /// What each body does. What it uses is only collected with `sites`.
    fn bodies(&mut self, sites: bool) -> Vec<Body<'a>> {
        let p = self.p;
        let new = |of| Body {
            of,
            with_sites: sites,
            ..Body::default()
        };
        let mut out = Vec::new();
        for (i, def) in p.defs.iter().enumerate() {
            if let DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::IfaceMethod { .. } =
                def.kind
            {
                let d = DefId(i as u32);
                if let Some(x) = &p.fn_decl(d).body {
                    let mut b = new(Some(d));
                    self.cell_block(x, &mut b);
                    out.push(b);
                }
            }
        }
        let mut b = new(None);
        let mut given: Vec<(NodeId, &'a Expr)> =
            self.defaults.iter().map(|(id, e)| (*id, *e)).collect();
        given.sort_by_key(|g| g.0);
        for (_, e) in given {
            self.cell_expr(e, How::Value, &mut b);
        }
        for item in p.modules.iter().flat_map(|m| &m.ast.items) {
            match &item.kind {
                ItemKind::Test(t) => self.cell_block(&t.body, &mut b),
                ItemKind::Const(c) => self.cell_expr(&c.value, How::Value, &mut b),
                _ => {}
            }
        }
        out.push(b);
        out
    }

    /// The parameters that functions copy directly.
    fn copying(&self, bodies: &[Body<'a>]) -> Needs {
        let mut needs = Needs::new();
        for b in bodies {
            let Some(d) = b.of else { continue };
            for &(t, at) in &b.copies {
                for v in self.cells_in(t, &mut Vec::new()).vars {
                    let of = needs.entry(d).or_default();
                    of.entry(Need::Plain(v)).or_insert(at);
                }
            }
        }
        needs
    }

    fn needs(&self, bodies: &[Body<'a>]) -> Needs {
        work(1, &limits::OWN);
        let mut needs = self.copying(bodies);
        let of = self.p.type_info.iter();
        let mut types: Vec<_> = of.filter(|(_, ti)| !ti.generics.is_empty()).collect();
        types.sort_by_key(|(d, _)| **d);
        let mut more = true;
        while more {
            more = false;
            let mut add = |needs: &mut Needs, d: DefId, f: Found| {
                for (n, at) in f.needs {
                    let of = needs.entry(d).or_default();
                    if let Entry::Vacant(v) = of.entry(n) {
                        v.insert(at);
                        more = true;
                    }
                }
            };
            for b in bodies {
                let Some(d) = b.of else { continue };
                let mut out = Found::default();
                for s in &b.sites {
                    self.use_needs(&needs, &s.of, &mut out);
                }
                add(&mut needs, d, out);
            }
            for &(&d, ti) in &types {
                let mut out = Found::default();
                // `message` is only called implicitly on types that are an `Error`.
                let error = self.p.wk.error;
                let implicit = IMPLICIT
                    .iter()
                    .filter(|m| **m != "message" || ti.impls.contains(&error));
                for m in implicit.filter_map(|m| ti.methods.get(*m)) {
                    for (n, at) in needs.get(m).into_iter().flatten() {
                        // In a default method, `Self` is the type itself.
                        match n {
                            Need::Plain(Var::Me) => {
                                for f in fields_of(&ti.shape) {
                                    out.parts(self.cells_in(f, &mut Vec::new()), f, *at);
                                }
                            }
                            Need::Method(Var::Me, _) => {}
                            _ => {
                                out.needs.insert(n.clone(), *at);
                            }
                        }
                    }
                }
                for f in fields_of(&ti.shape) {
                    self.type_needs(&needs, f, &mut out);
                }
                add(&mut needs, d, out);
            }
        }
        needs
    }

    fn use_needs(&self, needs: &Needs, u: &Use, out: &mut Found) {
        match u {
            Use::Call(d, subs, me) => {
                for (n, at) in needs.get(d).into_iter().flatten() {
                    self.given(needs, n, *at, subs, *me, out);
                }
            }
            Use::On(t, name, subs) => self.method_needs(needs, *t, name, subs, out),
            Use::Type(t) => self.type_needs(needs, *t, out),
        }
    }

    /// The requirement `n` of a function, given the call's `subs`.
    fn given(
        &self,
        needs: &Needs,
        n: &Need,
        at: Span,
        subs: &Subs,
        me: Option<TyId>,
        out: &mut Found,
    ) {
        let t = |v: &Var| match v {
            Var::Me => me,
            Var::Param(g) => subs.iter().find(|s| s.0 == *g).map(|s| s.1),
        };
        match n {
            Need::Plain(v) => {
                if let Some(t) = t(v) {
                    out.parts(self.cells_in(t, &mut Vec::new()), t, at);
                }
            }
            Need::Method(v, name) => {
                if let Some(t) = t(v) {
                    self.method_needs(needs, t, name, &Vec::new(), out);
                }
            }
        }
    }

    /// What the method `name` requires for a value of type `t`.
    fn method_needs(&self, needs: &Needs, t: TyId, name: &str, subs: &Subs, out: &mut Found) {
        work(1, &limits::OWN);
        let types = &self.p.types;
        let t = types.base(t);
        let v = match types.get(t) {
            Ty::Shared(a) | Ty::Lend(a, _) | Ty::Opt(a) => {
                return self.method_needs(needs, *a, name, subs, out)
            }
            Ty::Param(g) => Var::Param(*g),
            Ty::SelfTy => Var::Me,
            _ => {
                let Some((d, args)) = types.decl_of(t) else {
                    return;
                };
                let Some(ti) = self.p.type_info.get(&d) else {
                    return;
                };
                let Some(m) = ti.methods.get(name) else {
                    if let Shape::Refined(b) = ti.shape {
                        self.method_needs(needs, b, name, subs, out);
                    }
                    return;
                };
                let Some(of) = needs.get(m) else { return };
                if !out.seen.insert((t, *m)) {
                    return;
                }
                let mut all = subs.clone();
                for (of, own) in self.p.params_of_impl(d, *m) {
                    if let Some(&(_, x)) = subs.iter().find(|(g, _)| *g == of) {
                        all.push((own, x));
                    }
                }
                all.extend(ti.generics.iter().copied().zip(args));
                // The interface's parameters stand for types that are written in terms of those of
                // the implementing type.
                let mut given = Subs::new();
                if let DefKind::IfaceMethod { owner, .. } = self.p.def(*m).kind {
                    let of = self.p.iface_args.get(&(d, owner)).into_iter().flatten();
                    let gs = self.p.iface_info.get(&owner);
                    let gs = gs.into_iter().flat_map(|ii| &ii.generics);
                    given.extend(gs.copied().zip(of.copied()));
                }
                for (n, at) in of {
                    match n {
                        Need::Plain(Var::Param(g)) | Need::Method(Var::Param(g), _)
                            if given.iter().any(|(h, _)| h == g) =>
                        {
                            let mut mid = Found {
                                seen: std::mem::take(&mut out.seen),
                                ..Found::default()
                            };
                            self.given(needs, n, *at, &given, None, &mut mid);
                            out.seen = mid.seen;
                            out.cell = out.cell.or(mid.cell);
                            for (n, at) in &mid.needs {
                                self.given(needs, n, *at, &all, Some(t), out);
                            }
                        }
                        _ => self.given(needs, n, *at, &all, Some(t), out),
                    }
                }
                return;
            }
        };
        let known = |d: &DefId| self.p.def(*d).name == name;
        let at = needs.iter().find(|(d, _)| known(d));
        if let Some(at) = at.and_then(|(_, n)| n.values().next()) {
            out.needs.insert(Need::Method(v, name.into()), *at);
        }
    }

    /// What the implicitly called methods require for a value of type `t`.
    fn type_needs(&self, needs: &Needs, t: TyId, out: &mut Found) {
        work(1, &limits::OWN);
        let t = self.p.types.base(t);
        match self.p.types.get(t) {
            Ty::Adt(d, args) if !args.is_empty() => {
                if let (Some(of), Some(ti)) = (needs.get(d), self.p.type_info.get(d)) {
                    let subs = ti.generics.iter().copied().zip(args.iter().copied());
                    let subs = subs.collect();
                    for (n, at) in of {
                        self.given(needs, n, *at, &subs, Some(t), out);
                    }
                }
                args.iter().for_each(|a| self.type_needs(needs, *a, out));
            }
            Ty::Tuple(ts) => ts.iter().for_each(|a| self.type_needs(needs, *a, out)),
            Ty::Opt(a)
            | Ty::List(a)
            | Ty::Set(a)
            | Ty::Array(a, _)
            | Ty::Cell(a)
            | Ty::Shared(a)
            | Ty::Lend(a, _) => self.type_needs(needs, *a, out),
            Ty::Map(a, b) | Ty::Res(a, b) => {
                self.type_needs(needs, *a, out);
                self.type_needs(needs, *b, out);
            }
            // No type arguments, so nothing is supplied from outside.
            Ty::Adt(..)
            | Ty::Range(_)
            | Ty::Seq(..)
            | Ty::Weak(_)
            | Ty::Raw(_)
            | Ty::Fn(..)
            | Ty::CFn(..)
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
            | Ty::F32
            | Ty::F64
            | Ty::Int(_)
            | Ty::Val(_)
            | Ty::Poly(_) => {}
        }
    }

    // ---- what a body does

    fn cell_block(&mut self, b: &'a Block, to: &mut Body<'a>) {
        b.stmts.iter().for_each(|s| self.cell_stmt(s, to));
    }

    fn cell_stmt(&mut self, s: &'a Stmt, to: &mut Body<'a>) {
        match &s.kind {
            StmtKind::Let { pat, value, .. }
                if self.is_seq(&value.expr) && matches!(pat.kind, PatKind::Name(_)) =>
            {
                self.cell_expr(&value.expr, How::Chain, to);
                to.seqs.insert(pat.id, &value.expr);
            }
            StmtKind::Loop {
                kind:
                    LoopKind::For {
                        binding,
                        tuple,
                        mode,
                        iter,
                    },
                body,
                ..
            } => {
                if let Some(&(m, _)) = self.p.lend.loop_methods.get(&iter.id) {
                    self.method_site(iter, &self.p.def(m).name, iter.span, to);
                }
                if let ([b], false, UseMode::Plain) = (&binding[..], tuple, mode) {
                    let (of, help) = match self.ty_of(iter).map(|t| self.p.types.get(t)) {
                        Some(Ty::Map(k, v)) => {
                            (vec![*k, *v], "name both parts: `loop (k, v) in m`")
                        }
                        _ => (
                            self.pair_of(iter, to).into_iter().collect(),
                            "name both parts: `loop (i, x) in xs.enumerate()`",
                        ),
                    };
                    let name = &b.name.name;
                    let what = format!("cannot lend an entry as `{name}`: it holds a `Cell`");
                    self.pair(&of, b.name.span, what, help, to);
                }
                self.cell_expr(iter, How::Chain, to);
                self.cell_block(body, to);
            }
            StmtKind::Yield(Some(v)) => {
                if v.mode == UseMode::Plain {
                    self.yielded(&v.expr, to);
                }
                self.cell_expr(&v.expr, How::Value, to);
            }
            _ => {
                if let StmtKind::Assign { place, .. } = &s.kind {
                    self.op_site(place, place, to);
                }
                let (es, bs) = stmt_exprs(s);
                es.into_iter()
                    .for_each(|e| self.cell_expr(e, How::Value, to));
                bs.into_iter().for_each(|b| self.cell_block(b, to));
            }
        }
    }

    /// `yield` lends a place. A block's value is a new one, so its last expression
    /// would get copied first.
    fn yielded(&mut self, e: &'a Expr, to: &Body<'a>) {
        let ret = to.of.and_then(|d| self.p.fn_sigs.get(&d)).map(|s| s.ret);
        let own = match ret.map(|t| self.p.types.get(t)) {
            Some(Ty::Seq(_, m)) => *m == Mode::Own,
            _ => false,
        };
        let mut x = e;
        while let ExprKind::Field { base, .. } | ExprKind::Index { base, .. } = &x.kind {
            x = base;
        }
        let mut tails = Vec::new();
        self.tails(x, &mut tails);
        if own || !self.is_move_ty(self.ty_of(e)) || tails.iter().any(|t| t.id == x.id) {
            return;
        }
        let Some(t) = tails.into_iter().find(|t| self.lend_root(t).is_some()) else {
            return;
        };
        let text = self.text(t.span);
        let d = Diagnostic::error(
            "E0728",
            t.span,
            format!("cannot lend `{text}` as the value of a block"),
        )
        .with_note("a block gives a value of its own, and that would be a copy of what is lent")
        .with_help("put the `yield` into the block: `unsafe { yield ... }`");
        self.emit(d);
    }

    fn cell_expr(&mut self, e: &'a Expr, how: How, to: &mut Body<'a>) {
        work(1, &limits::OWN);
        let p = self.p;
        if let Some(t) = self.copied.get(&e.id) {
            to.copies.push((*t, e.span));
        }
        if to.with_sites {
            self.uses(e, to);
        }
        if how != How::Chain && self.is_seq(e) {
            let of: Vec<TyId> = self.pair_of(e, to).into_iter().collect();
            let what = "cannot give the pairs of `enumerate` away as a `Seq`: they hold a `Cell`";
            self.pair(
                &of,
                e.span,
                what.into(),
                "go through it here: `loop (i, x) in ...`",
                to,
            );
        }
        if how != How::Tried && p.lend.lend_calls.contains_key(&e.id) {
            if let Some(Ty::Res(t, _)) = self.ty_of(e).map(|t| p.types.get(t)) {
                self.tried(e, *t, to);
            }
        }
        match &e.kind {
            ExprKind::Try(x) => return self.cell_expr(x, How::Tried, to),
            ExprKind::Call { callee, args } => {
                match callee.called() {
                    Called::Member { base, name } => {
                        self.seq_step(base, &name.name, name.span, to);
                        self.cell_expr(base, How::Chain, to);
                    }
                    Called::Plain(Expr {
                        kind: ExprKind::Name(_),
                        ..
                    }) => {}
                    Called::Plain(x) => self.cell_expr(x, How::Value, to),
                }
                args.iter()
                    .for_each(|a| self.cell_expr(&a.value.expr, How::Value, to));
                return;
            }
            _ => {}
        }
        sub_exprs(e)
            .into_iter()
            .for_each(|x| self.cell_expr(x, How::Value, to));
        sub_blocks(e)
            .into_iter()
            .for_each(|b| self.cell_block(b, to));
    }

    /// What runs at `e` itself.
    fn uses(&self, e: &'a Expr, to: &mut Body<'a>) {
        let p = self.p;
        // `try x` and `fail v` that convert the error to `Error`.
        if let Some(&from) = p.lend.into_error.get(&e.id) {
            self.dyn_sites(e.span, from, p.error_ty, to);
        }
        if let Some(&t) = p.expr_ty.get(&e.id) {
            self.becomes_dyn(e, t, to);
            if to.types.insert(t) {
                self.site(e.span, "a method of this value".into(), Use::Type(t), to);
            }
        }
        self.op_site(e, e, to);
        if let Some(c) = p.lend.index_calls.get(&e.id) {
            for m in [Some(c.method), c.len].into_iter().flatten() {
                let name = &p.def(m).name;
                let of = Use::On(c.base_ty, name.clone(), Vec::new());
                self.site(e.span, format!("`{name}`"), of, to);
            }
        }
        let name = match &e.kind {
            ExprKind::Call { callee, .. } => return self.call_site(e, callee, to),
            ExprKind::Generic { base, .. } => base,
            ExprKind::Name(_) | ExprKind::Field { .. } => e,
            _ => return,
        };
        if let Some(Res::Def(d)) = p.res.get(&name.id) {
            self.fn_site(e, *d, to);
        }
    }

    fn site(&self, at: Span, name: String, of: Use, to: &mut Body<'a>) {
        to.sites.push(Site { at, name, of });
    }

    fn fn_site(&self, e: &'a Expr, d: DefId, to: &mut Body<'a>) {
        let kind = &self.p.def(d).kind;
        if !matches!(
            kind,
            DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::IfaceMethod { .. }
        ) {
            return;
        }
        let lend = &self.p.lend;
        let subs = lend.call_subs.get(&e.id).cloned().unwrap_or_default();
        let me = lend.call_self.get(&e.id).copied();
        let name = &self.p.def(d).name;
        // `T.make()` belongs to whatever type `T` turns out to be.
        let of = match (kind, me) {
            (DefKind::IfaceMethod { .. }, Some(t)) => Use::On(t, name.clone(), subs),
            _ => Use::Call(d, subs, me),
        };
        self.site(e.span, format!("`{name}`"), of, to);
    }

    fn call_site(&self, e: &'a Expr, callee: &'a Expr, to: &mut Body<'a>) {
        let Some(c) = self.p.calls.get(&e.id) else {
            return;
        };
        let base = callee.called_base();
        let name = match &c.kind {
            CallKind::Fn(d) => return self.fn_site(e, *d, to),
            CallKind::Method(d) => &self.p.def(*d).name,
            CallKind::Dyn(m) => m,
            _ => return,
        };
        if let Some(b) = base {
            self.method_site(b, name, e.span, to);
            let subs = self.p.lend.call_subs.get(&e.id);
            if let (
                Some(Site {
                    of: Use::On(_, _, s),
                    ..
                }),
                Some(subs),
            ) = (to.sites.last_mut(), subs)
            {
                s.clone_from(subs);
            }
        }
    }

    /// A method call on the value of `recv`.
    fn method_site(&self, recv: &'a Expr, name: &str, at: Span, to: &mut Body<'a>) {
        if let Some(t) = self.ty_of(recv) {
            let of = Use::On(t, name.into(), Vec::new());
            self.site(at, format!("`{name}`"), of, to);
        }
    }

    /// `e` is an operator (spec §26), or the place of a compound assignment.
    fn op_site(&self, e: &'a Expr, recv: &'a Expr, to: &mut Body<'a>) {
        let Some(op) = self.p.lend.ops.get(&e.id) else {
            return;
        };
        // Pick the receiver like `op_modes` does: `x in c` is `c.contains(x)`.
        let recv = match &recv.kind {
            ExprKind::Binary { rhs, .. } if op.method == "contains" => rhs,
            ExprKind::Binary { lhs, .. } => lhs,
            ExprKind::Unary { expr, .. } => expr,
            _ => recv,
        };
        self.method_site(recv, &op.method, e.span, to);
    }

    /// Converting a value to an interface makes all of its methods reachable.
    fn becomes_dyn(&self, e: &'a Expr, to_ty: TyId, to: &mut Body<'a>) {
        let types = &self.p.types;
        let Some(&from) = self.p.raw_tys.get(&e.id) else {
            return;
        };
        let inner = |mut t: TyId| loop {
            match types.get(t) {
                Ty::Opt(a) | Ty::Shared(a) | Ty::Lend(a, _) | Ty::Res(a, _) => t = *a,
                _ => return t,
            }
        };
        let (from, t) = (inner(from), inner(to_ty));
        self.dyn_sites(e.span, from, t, to);
    }

    /// A value of type `from` becomes a value of the interface `t`. Later calls can run
    /// the methods of `t` and its superinterfaces.
    fn dyn_sites(&self, at: Span, from: TyId, t: TyId, to: &mut Body<'a>) {
        let types = &self.p.types;
        let Ty::Iface(d, _) = types.get(t) else {
            return;
        };
        if matches!(types.get(from), Ty::Iface(..)) {
            return;
        }
        // `all_ifaces` is the only traversal of superinterfaces.
        for i in zex_check::program::all_ifaces(&self.p.iface_info, *d) {
            if let Some(info) = self.p.iface_info.get(&i) {
                for (name, _) in &info.methods {
                    let of = Use::On(from, name.clone(), Vec::new());
                    self.site(at, format!("`{name}`"), of, to);
                }
            }
        }
    }

    // ---- pairs and errors

    /// A copy made from values of the types in `of`.
    fn pair(&mut self, of: &[TyId], at: Span, what: String, help: &str, to: &mut Body<'a>) {
        if of.iter().any(|t| self.holds_cell(*t)) {
            let d = Diagnostic::error("E0735", at, what)
                .with_note("the pair is a copy, and changes of the `Cell` in it would be lost")
                .with_help(help);
            return self.emit(d);
        }
        to.copies.extend(of.iter().map(|t| (*t, at)));
    }

    /// A method of the sequence `base` that sees each item as a whole.
    fn seq_step(&mut self, base: &'a Expr, name: &str, at: Span, to: &mut Body<'a>) {
        let whole = matches!(
            name,
            "map"
                | "flat_map"
                | "filter"
                | "take_while"
                | "skip_while"
                | "fold"
                | "any"
                | "all"
                | "each"
                | "find"
                | "min"
                | "max"
                | "enumerate"
        );
        if whole && self.is_seq(base) {
            let of: Vec<TyId> = self.pair_of(base, to).into_iter().collect();
            let what = format!("`{name}` cannot lend the pairs of `enumerate`: they hold a `Cell`");
            self.pair(
                &of,
                at,
                what,
                "go through them with `loop (i, x) in ...`",
                to,
            );
        }
    }

    /// If the items of the sequence `e` are pairs of a number and a borrowed element,
    /// the type of the elements.
    fn pair_of(&self, e: &Expr, to: &Body<'a>) -> Option<TyId> {
        match &e.kind {
            ExprKind::Name(_) => match self.p.res.get(&e.id)? {
                Res::Local(id) => self.pair_of(to.seqs.get(id)?, to),
                _ => None,
            },
            ExprKind::Call { callee, .. } => {
                let Called::Member { base, name } = callee.called() else {
                    return None;
                };
                let mut t = self.ty_of(base)?;
                while let Ty::Shared(a) | Ty::Lend(a, _) = self.p.types.get(t) {
                    t = *a;
                }
                match (self.p.types.get(t), &name.name[..]) {
                    (Ty::List(el), "enumerate") => Some(*el),
                    (Ty::Seq(el, m), "enumerate")
                        if *m != Mode::Own && !self.new_items(base, to) =>
                    {
                        Some(*el)
                    }
                    (Ty::Seq(..), "take" | "skip") => self.pair_of(base, to),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Whether the items of the sequence `e` are newly made values.
    fn new_items(&self, e: &Expr, to: &Body<'a>) -> bool {
        match &e.kind {
            ExprKind::Name(_) => match self.p.res.get(&e.id) {
                Some(Res::Local(id)) => to.seqs.get(id).is_some_and(|x| self.new_items(x, to)),
                _ => false,
            },
            ExprKind::Call { callee, .. } => {
                let Called::Member { base, name } = callee.called() else {
                    return false;
                };
                self.is_seq(base)
                    && match &name.name[..] {
                        "map" | "chunks" => true,
                        "take" | "skip" | "filter" | "take_while" | "skip_while" => {
                            self.new_items(base, to)
                        }
                        "enumerate" => self.pair_of(e, to).is_none(),
                        _ => false,
                    }
            }
            _ => false,
        }
    }

    /// A lent `T!` is made from the bytes of the `T`, unless a `try` takes
    /// it apart right away.
    fn tried(&mut self, e: &'a Expr, t: TyId, to: &mut Body<'a>) {
        if !self.holds_cell(t) {
            to.copies.push((t, e.span));
            return;
        }
        if self.unheld.contains(&e.id) {
            return;
        }
        let text = self.text(e.span);
        let t = self.p.ty_name(t);
        let d = Diagnostic::error(
            "E0735",
            e.span,
            format!("cannot use `{text}` as a `{t}!`: the `{t}` in it holds a `Cell`"),
        )
        .with_note(format!(
            "the lent `{t}` becomes a `{t}!` by copying it, and changes of the `Cell` in the copy would be lost"
        ))
        .with_help(format!("take the error away at once: `try {text}`"));
        self.emit(d);
    }
}

/// Findings for one use.
#[derive(Default)]
struct Found {
    /// A copied type that contains a `Cell`, and the position.
    cell: Option<(TyId, Span)>,
    /// What the caller has to guarantee.
    needs: BTreeMap<Need, Span>,
    seen: HashSet<(TyId, DefId)>,
}

impl Found {
    fn parts(&mut self, p: Parts, t: TyId, at: Span) {
        if p.cell {
            self.cell.get_or_insert((t, at));
        }
        for v in p.vars {
            self.needs.entry(Need::Plain(v)).or_insert(at);
        }
    }
}

/// Types of all fields of a type.
fn fields_of(s: &Shape) -> Vec<TyId> {
    match s {
        Shape::Record(fs) => fs.iter().map(|f| f.ty).collect(),
        Shape::Choice(vs) => {
            let fs = vs.iter().flat_map(|v| v.fields.iter().flatten());
            fs.map(|f| f.ty).collect()
        }
        Shape::Refined(a) => vec![*a],
        _ => Vec::new(),
    }
}
