//! What a value depends on (spec §16.3, §18, §19).
//!
//! Every value an expression yields falls into one of these categories:
//!
//! - a new value, owned by whoever asked for it;
//! - a value that stays where it is, *at* some places, and is borrowed;
//! - a value that itself *holds* borrows: a view, a `Seq`, a borrowing closure.
//!
//! [`Cx::val`] tells which, for every kind of expression. It has no catch-all arm
//! on purpose: whoever adds a kind of expression has to decide. Any code that names
//! a value or lets it escape goes through `val`.
//!
//! Anything that can be borrowed from is a *root*: a variable, but also an unnamed
//! value, whatever a lending function lends, or the list that a view of a fixed
//! array needs. Roots are numbered in the order they come into existence. Because
//! scopes nest, `x` may hold a value if everything it depends on is older than `x`,
//! and a value may leave a block if all of that is older than the block.

use super::*;
use std::rc::Rc;
pub(crate) use zex_check::types::Who;

/// Whether destroying a value of this type uses what it borrows. That's the case
/// for a view with its own `drop` and for anything owning one. If we can't see what
/// the type is, assume so.
pub(crate) fn drop_uses(p: &Program, t: TyId, seen: &mut Vec<DefId>) -> bool {
    work(1, &limits::OWN);
    let mut any = |t: &TyId| drop_uses(p, *t, seen);
    // Refined types are followed through their shape, after `seen`.
    match p.types.get(t) {
        Ty::Opt(a)
        | Ty::Array(a, _)
        | Ty::Range(a)
        | Ty::List(a)
        | Ty::Set(a)
        | Ty::Cell(a)
        | Ty::Shared(a)
        | Ty::Weak(a)
        | Ty::Lend(a, _)
        // In the library, what a raw pointer points to is dropped along with the value
        // containing the pointer.
        | Ty::Raw(a) => any(a),
        Ty::Res(a, b) | Ty::Map(a, b) => any(a) || any(b),
        Ty::Tuple(ts) => ts.iter().any(any),
        Ty::Adt(d, args) => {
            if args.iter().any(&mut any) {
                return true;
            }
            let Some(info) = p.type_info.get(d) else {
                return false;
            };
            if seen.contains(d) {
                return false;
            }
            seen.push(*d);
            if info.is_view && has_drop(p, info) {
                return true;
            }
            match &info.shape {
                Shape::Record(fs) => fs
                    .iter()
                    .any(|f| (!info.is_view || f.mode == Mode::Own) && drop_uses(p, f.ty, seen)),
                Shape::Choice(vs) => vs
                    .iter()
                    .flat_map(|v| v.fields.iter().flatten())
                    .any(|f| drop_uses(p, f.ty, seen)),
                Shape::Refined(a) => drop_uses(p, *a, seen),
                Shape::Opaque | Shape::Pending => false,
            }
        }
        // A sequence that's never iterated drops its arguments.
        Ty::Seq(..) => any_drop_view(p),
        // A parameter of a view type or an interface, or `Self` in a default
        // method, may stand for a view with a `drop`. The body is checked once
        // for all types, so we don't know the actual arguments here.
        // Parameters of functions and of non-view types are never views;
        // that's E0727, which also covers the default bodies of an interface
        // and all its superinterfaces.
        Ty::Param(g) => {
            let of_view = |i: &zex_check::program::TypeInfo| i.is_view && i.generics.contains(g);
            (p.type_info.values().any(of_view) || iface_param(p, *g)) && any_drop_view(p)
        }
        Ty::SelfTy => any_drop_view(p),
        // An `own fn` or interface value could own such a view, should one slip past E0726
        // or the rule against making interface values from views. Costs nothing if the
        // program has no view with a `drop`.
        Ty::Fn(..) | Ty::Iface(..) => any_drop_view(p),
        Ty::Str
        | Ty::Bytes
        | Ty::Error
        | Ty::Void
        | Ty::Never
        | Ty::Bool
        | Ty::Char
        | Ty::Duration
        | Ty::Size
        | Ty::F32
        | Ty::F64
        | Ty::Int(_)
        | Ty::CFn(..)
        | Ty::Val(_)
        | Ty::Poly(_) => false,
    }
}

/// Whether `g` is an interface's type parameter. Default bodies are checked once
/// for all implementing types, so we can't tell what it stands for.
pub(crate) fn iface_param(p: &Program, g: NodeId) -> bool {
    p.iface_info.values().any(|i| i.generics.contains(&g))
}

/// Whether any view in the program has its own `drop`.
fn any_drop_view(p: &Program) -> bool {
    p.type_info.values().any(|i| i.is_view && has_drop(p, i))
}

fn has_drop(p: &Program, i: &zex_check::program::TypeInfo) -> bool {
    i.impls.iter().any(|d| {
        let def = p.def(*d);
        def.name == "Drop" && p.modules[def.module].is_prelude
    })
}

/// Numbers from here up are for default values in a call.
pub(crate) const DEFAULTS: u32 = 100;
/// For `What::Thread` and `What::ThreadFar`, by `static` and by name.
const THREAD: u32 = 99;
const THREAD_FAR: u32 = 98;

/// The kinds of root.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum What {
    /// A variable of this function
    Var,
    /// A parameter that isn't `own`; the caller has the value
    Param,
    /// A variable from outside the closure
    Captured,
    /// What a view was already borrowing when it came in, as a parameter or from
    /// outside the closure
    Far,
    /// An unnamed value, which lives until the end of its statement
    Temp,
    /// What a lending function lends; ends with its use
    Lent,
    /// The list behind a view of a fixed array or of `bytes`; lives until
    /// the end of the block
    Array,
    /// What a borrowing closure uses is reached through an environment that stays in
    /// place where the closure is written, until the end of the block
    Env,
    /// A temporary form of a borrowed value, like the `T?` made to pass a `T`; lives
    /// until the end of the block
    Made,
    /// The current thread's copy of a `@thread_local static` (spec §25.2). Treated like
    /// a variable of the function that borrows it
    Thread,
    /// Same, but borrowed by the function around the closure
    ThreadFar,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Root {
    pub ord: u32,
    pub what: What,
    pub span: Span,
}

/// What a value depends on.
#[derive(Clone, Debug, Default)]
pub(crate) struct Val {
    /// The places the value may be at, unless it's a new value.
    pub at: Option<Vec<Loan>>,
    /// The borrows the value itself holds.
    pub held: Vec<Loan>,
    /// The names these borrows go through.
    pub parents: Vec<NodeId>,
}

pub(crate) fn add_loan(v: &mut Vec<Loan>, mut l: Loan) {
    // A shorter path means a larger place. Without this limit, a view repeatedly made
    // from itself in a loop would get ever longer paths.
    l.place.path.truncate(8);
    work(1 + v.len() / 4, &limits::OWN);
    if !v.contains(&l) {
        v.push(l);
    }
}

pub(crate) fn add_loans(v: &mut Vec<Loan>, ls: &[Loan]) {
    for l in ls {
        add_loan(v, l.clone());
    }
}

/// Loans of something somewhere inside what `ls` borrows.
fn within(ls: &[Loan]) -> Vec<Loan> {
    let mut out = ls.to_vec();
    out.iter_mut().for_each(|l| l.place.within = true);
    out
}

pub(crate) fn add_names(v: &mut Vec<NodeId>, ns: &[NodeId]) {
    work(ns.len() * v.len() / 16, &limits::OWN);
    for n in ns {
        if !v.contains(n) {
            v.push(*n);
        }
    }
}

impl Val {
    /// Everything the value depends on.
    pub fn all(&self) -> Vec<Loan> {
        let mut v = Vec::new();
        for l in self.at.iter().flatten().chain(&self.held) {
            add_loan(&mut v, l.clone());
        }
        v
    }

    fn join(&mut self, o: Val) {
        if let Some(ls) = &o.at {
            add_loans(self.at.get_or_insert_with(Vec::new), ls);
        }
        add_loans(&mut self.held, &o.held);
        add_names(&mut self.parents, &o.parents);
    }
}

/// What a borrow of some type's value can point into.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Into {
    /// Anything with its own memory, even if it's copyable
    Any,
    /// Same but without `str`: nothing can view part of a `str`, so if a function gets
    /// a copy, what it makes of it has a copy too
    Parts,
}

impl<'a> Cx<'a> {
    // ---- types

    /// Whether a value of the type is or contains a view (spec §19).
    pub(crate) fn is_view_ty(&self, t: Option<TyId>) -> bool {
        t.is_some_and(|t| {
            self.p.types.has_view(t, &|w| match w {
                Who::Type(d) => self.p.type_info.get(&d).is_some_and(|i| i.is_view),
                // An interface's parameter might be a view, whatever the checker found.
                // Same as in `drop_uses`.
                Who::Param(g) => self.p.view_params.contains(&g) || iface_param(self.p, g),
                Who::SelfTy => self.self_view,
            })
        })
    }

    /// Whether the call `e` is `R(x)` or `R.check(x)` for a refined type `R`,
    /// which yields `x` itself.
    pub(crate) fn is_refining(&self, e: &Expr) -> bool {
        match self.p.calls.get(&e.id).map(|c| &c.kind) {
            Some(CallKind::RefinedNew(_)) => true,
            Some(CallKind::Check(d)) => self.p.types.refined.contains_key(d),
            _ => false,
        }
    }

    /// Whether the type is a function, possibly refined.
    pub(crate) fn is_plain_fn(&self, t: Option<TyId>) -> bool {
        matches!(
            t.map(|t| self.p.types.get(self.p.types.base(t))),
            Some(Ty::Fn(..))
        )
    }

    /// `names` receive the value of `e`, or parts of it. Those that
    /// may contain a function don't own it, unless we know that `e`
    /// owns its functions.
    pub(crate) fn lends_fns(&mut self, names: &[NodeId], e: &Expr) {
        // Report only once for a closure in `e` that isn't allowed there, or a name
        // that can't give it up.
        if self.said_in(e.span) {
            return;
        }
        let of_fn = |b: &&NodeId| self.is_fn_ty(self.p.local_tys.get(b).copied());
        let names: Vec<NodeId> = names.iter().filter(of_fn).copied().collect();
        if !names.is_empty() && !self.owns_fn(e) {
            self.lent_fns.extend(names);
        }
    }

    /// `e` isn't a place and its value goes to someone who keeps it. Any function in it
    /// must be known to own its captures, as for names (see `lends_fns`).
    pub(crate) fn gives_fn(&mut self, e: &Expr) {
        if !self.is_fn_ty(self.ty_of(e)) || self.owns_fn(e) || self.said_in(e.span) {
            return;
        }
        let d = Diagnostic::error("E0510", e.span, "a borrowing closure cannot be given away")
            .with_help("write `own fc(...) { ... }` so the closure owns what it captures");
        self.emit(d);
    }

    /// Whether an error inside `at` has been reported.
    fn said_in(&self, at: Span) -> bool {
        let inside = |s: Span| s.file == at.file && at.lo <= s.lo && s.hi <= at.hi;
        (self.diags.list().iter()).any(|d| d.is_error() && inside(d.span))
    }

    /// Whether every function in the value of `e` is known to own its captures
    /// (spec §16.5). The type doesn't tell us, and wrapping it in a refined
    /// type, `T?`, `T ! E` or a tuple hides where the function was written. So
    /// we look for proof and otherwise say no. It counts as proof if it's an
    /// `own fn`, a named function, the result of a call (the callee was checked
    /// when it returned it), or held by a name that owns it. For everything
    /// else, it's up to the parts.
    pub(crate) fn owns_fn(&self, e: &Expr) -> bool {
        work(1, &limits::OWN);
        let block = |b: &Block| match b.stmts.last().map(|s| &s.kind) {
            Some(StmtKind::Expr(e)) => self.owns_fn(e),
            _ => true,
        };
        let all = |es: &[&Expr]| es.iter().all(|x| self.owns_fn(x));
        match &e.kind {
            ExprKind::Closure { is_own, .. } => *is_own,
            ExprKind::Name(_) | ExprKind::SelfValue => match self.syn_place(e) {
                Some((root, _)) => {
                    !self.is_fn_ty(self.ty_of(e)) || self.owner_kind(root) == Kind::Owner
                }
                // A function, constant or static, all of which live forever.
                None => true,
            },
            // A view doesn't own what's in a field that isn't `own`.
            ExprKind::Field { base, .. } | ExprKind::SafeField { base, .. }
                if self.is_fn_ty(self.ty_of(e)) && self.is_view_ty(self.ty_of(base)) =>
            {
                false
            }
            // A part is like the whole.
            ExprKind::Field { base, .. }
            | ExprKind::SafeField { base, .. }
            | ExprKind::Index { base, .. }
            | ExprKind::DotIndex { base, .. } => {
                self.p.res.contains_key(&e.id)
                    || match self.syn_place(e) {
                        Some((root, _)) => self.owner_kind(root) == Kind::Owner,
                        None => self.owns_fn(base),
                    }
            }
            // For a refined type, `F(x)` and `F.check(x)` are just `x`.
            ExprKind::Call { args, .. } if self.is_refining(e) => {
                args.iter().all(|a| self.owns_fn(&a.value.expr))
            }
            ExprKind::Call { callee, args } => match self.p.calls.get(&e.id).map(|c| &c.kind) {
                Some(
                    CallKind::Fn(_)
                    | CallKind::Method(_)
                    | CallKind::Value
                    | CallKind::Ctor(_)
                    | CallKind::VariantCtor(_)
                    | CallKind::RefinedNew(_)
                    | CallKind::Check(_)
                    | CallKind::FromInt(_)
                    | CallKind::CollectionNew,
                ) => true,
                // Built-in methods may return what they were given, like `clone` does, and there's
                // no body we could have checked.
                Some(CallKind::Dyn(_) | CallKind::BuiltinFn(_)) | None => {
                    let on = match callee.called() {
                        Called::Member { base, .. } => {
                            !self.is_fn_ty(self.ty_of(base)) || self.owns_fn(base)
                        }
                        Called::Plain(_) => true,
                    };
                    on && args.iter().all(|a| {
                        let x = &a.value.expr;
                        !self.is_fn_ty(self.ty_of(x)) || self.owns_fn(x)
                    })
                }
            },
            ExprKind::If { then, els, .. } | ExprKind::ConstIf { then, els, .. } => {
                block(then) && els.as_deref().is_none_or(|x| self.owns_fn(x))
            }
            ExprKind::Match { arms, .. } => arms.iter().all(|a| self.owns_fn(&a.body)),
            ExprKind::Select(arms) => arms.iter().all(|a| self.owns_fn(&a.body)),
            ExprKind::Block(b)
            | ExprKind::Unsafe(b)
            | ExprKind::Group(b)
            | ExprKind::With { body: b, .. } => block(b),
            ExprKind::Else { lhs, rhs } => self.owns_fn(lhs) && self.owns_fn(rhs),
            ExprKind::Try(x) | ExprKind::Generic { base: x, .. } => self.owns_fn(x),
            ExprKind::Tuple(_)
            | ExprKind::List(_)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::As { .. }
            | ExprKind::Spawn(_)
            | ExprKind::Shared { .. } => all(&sub_exprs(e)),
            // These contain no functions, or don't produce a value at all.
            ExprKind::Str(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::CStr(_)
            | ExprKind::Return(_)
            | ExprKind::Fail(_)
            | ExprKind::Break(_)
            | ExprKind::Continue(_)
            | ExprKind::Error => true,
        }
    }

    pub(crate) fn is_seq_ty(&self, t: Option<TyId>) -> bool {
        matches!(t.map(|t| self.p.types.get(t)), Some(Ty::Seq(..)))
    }

    /// Whether a value of the type can hold borrows.
    pub(crate) fn holds(&self, t: Option<TyId>) -> bool {
        self.is_view_ty(t) || self.is_seq_ty(t) || self.is_fn_ty(t)
    }

    /// Whether borrowing a value of this type can give a pointer into memory that gets
    /// freed with the value.
    pub(crate) fn has_memory(&self, t: TyId, into: Into, seen: &mut Vec<DefId>) -> bool {
        work(1, &limits::OWN);
        match self.p.types.get(self.p.types.base(t)) {
            Ty::Str => into == Into::Any,
            Ty::Bytes
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Cell(_)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Fn(..) => true,
            Ty::Opt(a) | Ty::Array(a, _) | Ty::Range(a) => self.has_memory(*a, into, seen),
            Ty::Res(a, b) => self.has_memory(*a, into, seen) || self.has_memory(*b, into, seen),
            Ty::Tuple(ts) => ts.iter().any(|a| self.has_memory(*a, into, seen)),
            Ty::Adt(d, args) => {
                let Some(info) = self.p.type_info.get(d) else {
                    return true;
                };
                if seen.contains(d) {
                    return true;
                }
                seen.push(*d);
                let out = args.iter().any(|a| self.has_memory(*a, into, seen)) && !info.is_view
                    || match &info.shape {
                        Shape::Record(fs) => fs.iter().any(|f| {
                            // All other fields of a view are borrows.
                            (!info.is_view || f.mode == Mode::Own || self.p.is_copy(f.ty))
                                && self.has_memory(f.ty, into, seen)
                        }),
                        Shape::Choice(vs) => vs
                            .iter()
                            .flat_map(|v| v.fields.iter().flatten())
                            .any(|f| self.has_memory(f.ty, into, seen)),
                        Shape::Refined(a) => self.has_memory(*a, into, seen),
                        Shape::Opaque | Shape::Pending => true,
                    };
                seen.pop();
                out
            }
            Ty::Seq(..) | Ty::Lend(..) => false,
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Duration
            | Ty::Size
            | Ty::F32
            | Ty::F64
            | Ty::Int(_)
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => false,
        }
    }

    // ---- roots

    /// Adds a root, younger than all existing ones.
    pub(crate) fn root(&mut self, id: NodeId, what: What, span: Span) {
        self.fx.next += 1;
        let ord = match what {
            What::Captured | What::Far | What::Param | What::Thread | What::ThreadFar => 0,
            _ => self.fx.next,
        };
        self.fx.roots.insert(id, Root { ord, what, span });
    }

    /// The unnamed root belonging to `e`. There's one of each kind.
    pub(crate) fn nameless(&mut self, e: NodeId, what: What, span: Span) -> NodeId {
        self.nameless_of(e, what as u32, what, span)
    }

    /// Same, for when there's more than one of a kind; `n` tells them apart.
    pub(crate) fn nameless_of(&mut self, e: NodeId, n: u32, what: What, span: Span) -> NodeId {
        if let Some(id) = self.fx.nameless.get(&(e, n)).copied() {
            if !self.fx.roots.contains_key(&id) {
                self.root(id, what, span);
            }
            return id;
        }
        self.last_nameless -= 1;
        let id = NodeId(self.last_nameless);
        self.fx.nameless.insert((e, n), id);
        self.root(id, what, span);
        id
    }

    fn loan_of(root: NodeId, kind: LoanKind) -> Loan {
        Loan {
            place: Place {
                root,
                path: Vec::new(),
                within: false,
            },
            kind,
        }
    }

    /// The borrows held by the value of the variable `root`.
    pub(crate) fn held_at(&self, root: NodeId) -> Vec<Loan> {
        let mut out = Vec::new();
        let mut seen = vec![root];
        let mut i = 0;
        while i < seen.len() {
            if let Some(b) = self.fx.state.borrows.get(&seen[i]) {
                add_loans(&mut out, &b.held);
                for l in &b.loans {
                    if !seen.contains(&l.place.root) {
                        seen.push(l.place.root);
                    }
                }
            }
            i += 1;
        }
        out
    }

    // ---- values

    /// Whether borrowing a `from` as a `to` goes through a newly made value
    /// that refers to it.
    fn made(&self, from: TyId, to: TyId) -> bool {
        let mut from = from;
        while let Ty::Lend(a, _) = self.p.types.get(from) {
            from = *a;
        }
        from != to
            && !matches!(self.p.types.get(from), Ty::Never | Ty::Error)
            && matches!(
                self.p.types.get(to),
                Ty::Opt(_) | Ty::Res(..) | Ty::Iface(..)
            )
            && self.is_move_ty(Some(to))
    }

    /// The type of `e` after conversion to what's expected at this point. `ty_of` gives
    /// the type before that.
    fn last_ty(&self, e: &Expr) -> Option<TyId> {
        self.p.expr_ty.get(&e.id).copied()
    }

    /// Whether borrowing `e` borrows a value made just for that.
    pub(crate) fn made_for(&self, e: &Expr) -> bool {
        match (self.ty_of(e), self.last_ty(e)) {
            (Some(a), Some(b)) => self.made(a, b),
            _ => false,
        }
    }

    /// Makes the borrow `v` of `e` depend on what was made for it as well.
    fn add_made(&mut self, e: &Expr, v: &mut Val, kind: LoanKind) {
        if v.at.is_none() {
            return;
        }
        let (Some(first), Some(to)) = (self.ty_of(e), self.last_ty(e)) else {
            return;
        };
        let at_place = self.syn_place(e).is_some();
        let mut ways = vec![(e.id, e.span, first, to)];
        if !is_leaf(e) {
            let mut ends = Vec::new();
            self.tails(e, &mut ends);
            for x in ends {
                if let (Some(a), Some(b)) = (self.ty_of(x), self.last_ty(x)) {
                    ways.push((x.id, x.span, a, b));
                    ways.push((x.id, x.span, b, first));
                }
            }
        }
        for (id, span, from, to) in ways {
            if !self.made(from, to) {
                continue;
            }
            // If it's copied and not in a variable, the new value contains a copy, which lives
            // as long as any other unnamed value.
            let what = if self.p.is_copy(from) && !at_place {
                What::Temp
            } else {
                What::Made
            };
            let id = self.nameless(id, what, span);
            let l = Self::loan_of(id, kind);
            add_loan(v.at.get_or_insert_with(Vec::new), l);
        }
    }

    /// Whether `e`, a name defined in the program, is a `static`. Functions and
    /// variants without data are created where they're used.
    fn is_static(&self, e: &Expr) -> bool {
        match self.p.res.get(&e.id) {
            Some(Res::Def(d)) => {
                matches!(self.p.def(*d).kind, DefKind::Static { .. }) && !self.p.per_thread(*d)
            }
            _ => false,
        }
    }

    /// If `e` is a `@thread_local static` or part of one: which static, and which part,
    /// in the same form as `syn_place`.
    fn thread_place(&self, e: &Expr) -> Option<(DefId, Vec<Comp>)> {
        work(1, &limits::OWN);
        if let (ExprKind::Name(_) | ExprKind::Field { .. }, Some(Res::Def(d))) =
            (&e.kind, self.p.res.get(&e.id))
        {
            return self.p.per_thread(*d).then(|| (*d, Vec::new()));
        }
        let (base, step) = match &e.kind {
            ExprKind::Field { base, name } | ExprKind::SafeField { base, name } => {
                (base, Comp::Field(name.name.clone()))
            }
            ExprKind::Index { base, .. }
                if !self.p.lend.index_calls.contains_key(&e.id)
                    && !self.p.lend.views.contains_key(&e.id) =>
            {
                (base, Comp::Index)
            }
            _ => return None,
        };
        let (d, mut path) = self.thread_place(base)?;
        path.push(step);
        Some((d, path))
    }

    /// The loan for `e`, if it's a place in a `@thread_local static`.
    pub(crate) fn thread_loan(&mut self, e: &Expr, kind: LoanKind) -> Option<Loan> {
        let (d, path) = self.thread_place(e)?;
        let span = self.p.def(d).span;
        let root = self.nameless_of(NodeId(d.0), THREAD, What::Thread, span);
        let mut l = Self::loan_of(root, kind);
        l.place.path = path;
        Some(l)
    }

    /// If `e` is a copy that depends on a thread root, that root.
    pub(crate) fn thread_root(&self, e: &Expr) -> Option<NodeId> {
        let (d, _) = self.thread_place(e)?;
        self.fx.nameless.get(&(NodeId(d.0), THREAD)).copied()
    }

    /// The first loan in `ls` that is of a thread-local variable.
    pub(crate) fn of_thread(&self, ls: &[Loan]) -> Option<Root> {
        ls.iter()
            .filter_map(|l| self.fx.roots.get(&l.place.root))
            .find(|r| matches!(r.what, What::Thread | What::ThreadFar))
            .copied()
    }

    /// In the closure being checked, the capture `c` borrows `of`, a
    /// thread-local variable.
    pub(crate) fn thread_far(&mut self, c: NodeId, of: Root) {
        let root = self.nameless_of(c, THREAD_FAR, What::ThreadFar, of.span);
        let mut b = match self.fx.state.borrows.get(&c) {
            Some(b) => Borrow::clone(b),
            None => Borrow {
                loans: Vec::new(),
                held: Vec::new(),
                parents: Vec::new(),
                span: of.span,
            },
        };
        add_loan(&mut b.held, Self::loan_of(root, LoanKind::Read));
        self.set_borrow(c, b);
    }

    /// Whether `e` exists for as long as the program runs.
    pub(crate) fn forever(&self, e: &Expr) -> bool {
        work(1, &limits::OWN);
        if self.made_for(e) {
            return false;
        }
        // Every use of a constant is a new value; a static is a place (spec §25).
        if let Some(Res::Def(d)) = self.p.res.get(&e.id) {
            let def = self.p.def(*d);
            if let DefKind::Const { item } = &def.kind {
                return match &self.p.item(def.module, *item).kind {
                    ItemKind::Const(c) => self.forever(&c.value),
                    _ => false,
                };
            }
        }
        if let Some(Res::LocalConst(id)) = self.p.res.get(&e.id) {
            return self.consts.get(id).is_some_and(|v| self.forever(v));
        }
        match &e.kind {
            ExprKind::Name(_) => self.is_static(e),
            ExprKind::Str(parts) => !parts.iter().any(|p| matches!(p, StrPart::Interp { .. })),
            ExprKind::Field { base, .. } => {
                if self.p.res.contains_key(&e.id) {
                    self.is_static(e)
                } else {
                    self.forever(base)
                }
            }
            ExprKind::Int(..)
            | ExprKind::Float(..)
            | ExprKind::Duration(..)
            | ExprKind::Size(..)
            | ExprKind::Char(..)
            | ExprKind::Bool(..)
            | ExprKind::None
            | ExprKind::CStr(..)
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
            | ExprKind::Generic { .. }
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::SafeField { .. }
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
            | ExprKind::Error => false,
        }
    }

    /// What a borrow of `e` depends on, whether it's for one
    /// call or longer.
    pub(crate) fn borrow_of(&mut self, e: &Expr, kind: LoanKind, into: Into) -> Val {
        let t = self.ty_of(e);
        let moves = self.is_move_ty(t);
        // A `mut` borrow can change even a number.
        let reach = moves
            || kind == LoanKind::Mut
            || t.is_some_and(|t| self.has_memory(t, into, &mut Vec::new()));
        if let Some((root, path)) = self.syn_place(e) {
            if !self.p.lend.views.contains_key(&e.id) {
                let mut v = Val {
                    at: Some(Vec::new()),
                    held: Vec::new(),
                    parents: self.chain(root),
                };
                if reach {
                    v.at = Some(self.place_loans(e, root, &path, kind));
                }
                if self.holds(t) {
                    v.held = self.held_by(e, root);
                }
                self.add_made(e, &mut v, kind);
                return v;
            }
        }
        let mut v = self.val(e, kind);
        if let (true, Some(l)) = (reach, self.thread_loan(e, kind)) {
            v.at = Some(vec![l]);
            self.add_made(e, &mut v, kind);
            return v;
        }
        let own = moves
            || self.made_for(e)
            || t.is_some_and(|t| self.has_memory(t, into, &mut Vec::new()));
        if v.at.is_none() && own && !self.forever(e) {
            // Nothing is freed along with the value of such a name.
            let what = match self.p.res.get(&e.id) {
                Some(Res::Def(d))
                    if matches!(
                        self.p.def(*d).kind,
                        DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::Variant { .. }
                    ) =>
                {
                    What::Made
                }
                _ => What::Temp,
            };
            let id = self.nameless(e.id, what, e.span);
            v.at = Some(vec![Self::loan_of(id, kind)]);
        } else if v.at.is_some() && own && !is_leaf(e) {
            self.new_ends(e, &mut v, kind, into, What::Temp);
        }
        v
    }

    /// `e` chooses between places and new values. Each new value becomes a root of its
    /// own, of the kind `what`.
    pub(crate) fn new_ends(
        &mut self,
        e: &Expr,
        v: &mut Val,
        kind: LoanKind,
        into: Into,
        what: What,
    ) {
        let mut ends = Vec::new();
        self.tails(e, &mut ends);
        for x in ends {
            let o = self.ty_of(x);
            if self.is_move_ty(o) {
                if let Some(l) = self.thread_loan(x, kind) {
                    add_loan(v.at.get_or_insert_with(Vec::new), l);
                    continue;
                }
            }
            if (self.is_move_ty(o) || o.is_some_and(|t| self.has_memory(t, into, &mut Vec::new())))
                && !self.forever(x)
                && self.val(x, kind).at.is_none()
            {
                let id = self.nameless(x.id, what, x.span);
                let l = Self::loan_of(id, kind);
                add_loan(v.at.get_or_insert_with(Vec::new), l);
            }
        }
    }

    /// The borrows held by `e`, which is the variable `root` or part of it, as they
    /// were when it was read.
    fn held_by(&self, e: &Expr, root: NodeId) -> Vec<Loan> {
        match self.seen_held.get(&e.id) {
            Some(ls) => ls.clone(),
            None => self.held_at(root),
        }
    }

    /// Loans of the place `e`. What a view borrows isn't part of the view, so going
    /// through a borrowed field also adds what the view was made from.
    pub(crate) fn place_loans(
        &self,
        e: &Expr,
        root: NodeId,
        path: &[Comp],
        kind: LoanKind,
    ) -> Vec<Loan> {
        let mut at = self.loans_at(root, path, kind);
        if self.behind_view(e, false).is_some() {
            add_loans(&mut at, &within(&self.held_at(root)));
        }
        at
    }

    pub(crate) fn loans_at(&self, root: NodeId, path: &[Comp], kind: LoanKind) -> Vec<Loan> {
        self.resolve(root, path)
            .into_iter()
            .map(|place| Loan { place, kind })
            .collect()
    }

    /// What a value brings along when it's stored in a tuple,
    /// list or field.
    fn taken(&mut self, e: &Expr) -> Val {
        let v = self.val(e, LoanKind::Read);
        Val {
            at: None,
            held: v.all(),
            parents: v.parents,
        }
    }

    fn taken_all(&mut self, es: &[&Expr]) -> Val {
        let mut out = Val::default();
        for e in es {
            let v = self.taken(e);
            out.join(v);
        }
        out
    }

    /// The value of `e` after evaluation. `kind` is how it's borrowed.
    pub(crate) fn val(&mut self, e: &Expr, kind: LoanKind) -> Val {
        work(1, &limits::OWN);
        let mut v = self.val_inner(e, kind);
        self.add_made(e, &mut v, kind);
        v
    }

    fn val_inner(&mut self, e: &Expr, kind: LoanKind) -> Val {
        let t = self.ty_of(e);
        let holds = self.holds(t);
        // A copy without borrows depends on nothing, but even a number can be
        // lent for changing.
        if !holds && !self.is_move_ty(t) && kind != LoanKind::Mut {
            return Val::default();
        }
        match &e.kind {
            ExprKind::Name(_)
            | ExprKind::SelfValue
            | ExprKind::Field { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::Index { .. }
                if self.p.lend.views.contains_key(&e.id) =>
            {
                // `xs[a..b]` creates a view of `xs`.
                match &e.kind {
                    ExprKind::Index { base, .. } => self.view_of(e, base, kind),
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
                    | ExprKind::Generic { .. }
                    | ExprKind::Call { .. }
                    | ExprKind::Field { .. }
                    | ExprKind::SafeField { .. }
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
                    | ExprKind::Error => Val::default(),
                }
            }
            ExprKind::Name(_) | ExprKind::SelfValue => match self.syn_place(e) {
                Some((root, path)) => self.place_val(e, root, &path, kind, holds),
                // A constant, static or function.
                None => Val::default(),
            },
            ExprKind::Index { .. } if self.p.lend.index_calls.contains_key(&e.id) => {
                self.call_val(e)
            }
            ExprKind::Field { base, .. }
            | ExprKind::SafeField { base, .. }
            | ExprKind::Index { base, .. } => match self.syn_place(e) {
                Some((root, path)) => self.place_val(e, root, &path, kind, holds),
                None if self.p.res.contains_key(&e.id) || self.thread_place(e).is_some() => {
                    Val::default()
                }
                None => self.part_val(e, base, kind, holds),
            },
            // For a refined type, `R(x)` and `R.check(x)` are `x`, so the value holds whatever
            // `x` holds, including a closure's borrows.
            ExprKind::Call { args, .. } if self.is_refining(e) => match args.first() {
                Some(a) => self.val(&a.value.expr, kind),
                None => Val::default(),
            },
            ExprKind::Call { .. } => self.call_val(e),
            ExprKind::Unary { .. } | ExprKind::Binary { .. }
                if self.p.lend.ops.contains_key(&e.id) =>
            {
                self.call_val(e)
            }
            ExprKind::Closure { .. } => Val {
                at: None,
                held: self.closure_loans.get(&e.id).cloned().unwrap_or_default(),
                parents: Vec::new(),
            },
            ExprKind::If { then, els, .. } | ExprKind::ConstIf { then, els, .. } => {
                let mut v = self.block_val(then, kind);
                if let Some(x) = els {
                    let o = self.val(x, kind);
                    v.join(o);
                }
                v
            }
            ExprKind::Match { arms, .. } => {
                let mut v = Val::default();
                for a in arms {
                    let o = self.val(&a.body, kind);
                    v.join(o);
                }
                v
            }
            ExprKind::Else { lhs, rhs } => {
                let mut v = self.val(lhs, kind);
                let o = self.val(rhs, kind);
                v.join(o);
                v
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) | ExprKind::Group(b) => {
                self.block_val(b, kind)
            }
            ExprKind::With { body, .. } => self.block_val(body, kind),
            ExprKind::Try(x) => self.val(x, kind),
            ExprKind::Generic { base, .. } => self.val(base, kind),
            // New values, holding what their parts hold.
            ExprKind::Str(_)
            | ExprKind::Tuple(_)
            | ExprKind::List(_)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(_)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::As { .. }
            | ExprKind::Spawn(_)
            | ExprKind::Shared { .. }
            | ExprKind::Select(_) => {
                if holds {
                    self.taken_all(&sub_exprs(e))
                } else {
                    Val::default()
                }
            }
            // These never produce a value.
            ExprKind::Return(_)
            | ExprKind::Fail(_)
            | ExprKind::Break(_)
            | ExprKind::Continue(_) => Val::default(),
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::CStr(_)
            | ExprKind::Error => Val::default(),
        }
    }

    fn block_val(&mut self, b: &Block, kind: LoanKind) -> Val {
        work(1, &limits::OWN);
        match b.stmts.last().map(|s| &s.kind) {
            Some(StmtKind::Expr(e)) => self.val(e, kind),
            _ => Val::default(),
        }
    }

    /// A variable, or part of one.
    fn place_val(
        &mut self,
        e: &Expr,
        root: NodeId,
        path: &[Comp],
        kind: LoanKind,
        holds: bool,
    ) -> Val {
        let moved = self.leaving.contains(&e.id) || self.facts.moves.contains(&e.id);
        // Copying a view gives a new one.
        let copy = kind != LoanKind::Mut && !self.is_move_ty(self.ty_of(e));
        Val {
            at: (!moved && !copy).then(|| self.place_loans(e, root, path, kind)),
            held: if holds {
                self.held_by(e, root)
            } else {
                Vec::new()
            },
            parents: self.chain(root),
        }
    }

    /// A field or element of a value that isn't in a variable.
    fn part_val(&mut self, e: &Expr, base: &Expr, kind: LoanKind, holds: bool) -> Val {
        let mut v = self.borrow_of(base, kind, Into::Any);
        let copy = kind != LoanKind::Mut && !self.is_move_ty(self.ty_of(e));
        if copy || self.comes_out(e) {
            v.at = None;
        } else if self.behind_view(e, false).is_some() {
            let far = within(&v.held);
            add_loans(v.at.get_or_insert_with(Vec::new), &far);
        }
        if !holds {
            v.held.clear();
        }
        v
    }

    /// Whether `e` is a field of a newly made record or tuple. The other fields are
    /// freed and this one becomes a new value.
    fn comes_out(&self, e: &Expr) -> bool {
        work(1, &limits::OWN);
        let ExprKind::Field { base, .. } = &e.kind else {
            return false;
        };
        let t = self.ty_of(base);
        let whole = match t.map(|t| self.p.types.get(self.p.types.base(t))) {
            Some(Ty::Tuple(_)) => true,
            Some(Ty::Adt(d, _)) => self.p.type_info.get(d).is_some_and(|i| {
                matches!(i.shape, Shape::Record(_)) && !i.is_view && !has_drop(self.p, i)
            }),
            _ => false,
        };
        whole
            && match &base.kind {
                ExprKind::Call { .. } => !self.p.lend.lend_calls.contains_key(&base.id),
                ExprKind::Tuple(_) => true,
                ExprKind::Try(x) => {
                    matches!(x.kind, ExprKind::Call { .. })
                        && !self.p.lend.lend_calls.contains_key(&x.id)
                }
                ExprKind::Field { .. } => self.comes_out(base),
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
                | ExprKind::List(..)
                | ExprKind::RepeatList { .. }
                | ExprKind::Map(..)
                | ExprKind::Unary { .. }
                | ExprKind::Binary { .. }
                | ExprKind::Range { .. }
                | ExprKind::Else { .. }
                | ExprKind::Generic { .. }
                | ExprKind::Index { .. }
                | ExprKind::SafeField { .. }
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
                | ExprKind::Error => false,
            }
    }

    /// The view `e`, a slice of `base`.
    fn view_of(&mut self, e: &Expr, base: &Expr, kind: LoanKind) -> Val {
        let mut v = self.borrow_of(base, kind, Into::Any);
        let mut held = Vec::new();
        for l in v.at.iter().flatten() {
            let mut l = l.clone();
            l.place.path.push(Comp::Index);
            add_loan(&mut held, l);
        }
        add_loans(&mut held, &v.held);
        if self.has_no_list(base) {
            self.array_loans(e, base, &mut held);
        }
        v.at = None;
        v.held = held;
        v
    }

    /// What a view of `base`, a fixed array or `bytes`, needs: the variable, plus a
    /// list over it that lives until the end of the block.
    pub(crate) fn array_loans(&mut self, e: &Expr, base: &Expr, held: &mut Vec<Loan>) {
        if let Some((root, path)) = self.syn_place(base) {
            for l in self.loans_at(root, &path, LoanKind::Read) {
                add_loan(held, l);
            }
        }
        let id = self.nameless(e.id, What::Array, e.span);
        add_loan(held, Self::loan_of(id, LoanKind::Read));
    }

    pub(crate) fn call_val(&self, e: &Expr) -> Val {
        self.calls.get(&e.id).cloned().unwrap_or_default()
    }

    /// What the result of the call `e` depends on (spec §18.1 and §19, rule 3):
    /// everything it was passed as a borrow.
    pub(crate) fn result_val(&mut self, e: &Expr, args: &[ArgLoan]) {
        let t = self.ty_of(e);
        let lent = self.p.lend.lend_calls.get(&e.id).copied();
        let seq = self.is_seq_ty(t);
        let view = self.is_view_ty(t);
        if lent.is_none() && !seq && !view {
            return;
        }
        if view && lent.is_none() && !seq {
            self.view_calls.insert(e.span);
        }
        let mut v = Val::default();
        let mut deps = Vec::new();
        for a in args {
            add_names(&mut v.parents, &a.parents);
            if a.copy && !(lent.is_some() || seq) && !a.parts {
                continue;
            }
            let Some(kind) = a.kind else { continue };
            for place in &a.places {
                add_loan(
                    &mut deps,
                    Loan {
                        place: place.extend(&[Comp::Given(e.id)]),
                        kind,
                    },
                );
            }
        }
        // A pointer is free to point wherever it likes (spec §22.2).
        let raw = match &e.kind {
            ExprKind::Call { callee, .. } => match callee.called() {
                Called::Member { base, .. } => {
                    matches!(
                        self.ty_of(base).map(|t| self.p.types.get(t)),
                        Some(Ty::Raw(_))
                    )
                }
                Called::Plain(_) => false,
            },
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
            | ExprKind::Generic { .. }
            | ExprKind::Index { .. }
            | ExprKind::Field { .. }
            | ExprKind::SafeField { .. }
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
            | ExprKind::Error => false,
        };
        if raw {
            v.at = Some(deps.clone());
        } else if let Some(mode) = lent {
            let id = self.nameless(e.id, What::Lent, e.span);
            let kind = if mode == Mode::Mut {
                LoanKind::Mut
            } else {
                LoanKind::Read
            };
            add_loan(&mut deps, Self::loan_of(id, kind));
            v.at = Some(deps.clone());
        }
        if self.holds(t) {
            v.held = deps;
        }
        self.calls.insert(e.id, v);
    }

    // ---- names

    /// `b` names a value, or part of one, that depends on `v`.
    pub(crate) fn name_it(&mut self, b: NodeId, v: &Val, mutable: bool, origin: Origin, at: Span) {
        let t = self.p.local_tys.get(&b).copied();
        let kind = if mutable || self.is_move_ty(t) {
            Kind::Borrow { mutable, origin }
        } else {
            Kind::Copy
        };
        self.set_kind(b, kind);
        let mut borrow = Borrow {
            loans: Vec::new(),
            held: Vec::new(),
            parents: v.parents.clone(),
            span: at,
        };
        if kind != Kind::Copy {
            borrow.loans = v.at.clone().unwrap_or_default();
        }
        if self.holds(t) {
            borrow.held = v.held.clone();
        } else if kind != Kind::Copy {
            // A part of a view, which the view itself may only be borrowing.
            add_loans(&mut borrow.loans, &within(&v.held));
        }
        self.set_borrow(b, borrow);
    }

    pub(crate) fn set_borrow(&mut self, b: NodeId, borrow: Borrow) {
        if borrow.loans.is_empty() && borrow.held.is_empty() {
            self.fx.state.borrows.remove(&b);
        } else {
            let of = borrow.loans.iter().chain(&borrow.held);
            self.stands
                .entry(b)
                .or_default()
                .extend(of.map(|l| l.place.root));
            self.fx.state.borrows.insert(b, Rc::new(borrow));
        }
    }

    /// `b` takes over the value itself, which holds the borrows in `v`.
    pub(crate) fn give_name(&mut self, b: NodeId, v: &Val, at: Span) {
        self.bind_owned(&[b]);
        let t = self.p.local_tys.get(&b).copied();
        self.set_borrow(
            b,
            Borrow {
                loans: Vec::new(),
                held: if self.holds(t) { v.all() } else { Vec::new() },
                parents: Vec::new(),
                span: at,
            },
        );
    }

    // ---- leaving

    /// The value of `e` moves to where only things older than `since` still exist.
    /// `how` describes the destination.
    pub(crate) fn leaves(&mut self, e: &Expr, v: &Val, since: u32, how: Leave) -> bool {
        let t = self.ty_of(e);
        let seq = self.is_seq_ty(t);
        let mut ls = v.held.clone();
        // If it's just a variable that can't leave, the move reported that.
        let out = matches!(how, Leave::Function | Leave::Yield);
        if self.is_move_ty(t) && (!out || self.syn_place(e).is_none()) {
            add_loans(&mut ls, v.at.as_deref().unwrap_or_default());
        }
        let gone = ls
            .into_iter()
            .find(|l| match self.fx.roots.get(&l.place.root) {
                // Exists until the function ends, no matter where we are in it.
                Some(r) if r.what == What::Thread => out,
                Some(r) => {
                    r.ord > since
                        && match how {
                            // If a `Seq` is named, what it needs lives as long as it does.
                            Leave::Statement => {
                                r.what == What::Lent || r.what == What::Temp && !seq
                            }
                            Leave::Lent => r.what == What::Lent,
                            // What's made for a borrow belongs to the function, and only another
                            // iteration of a loop recreates it.
                            Leave::Block => r.what != What::Made,
                            _ => true,
                        }
                }
                None => false,
            });
        let changed = || {
            v.held
                .iter()
                .find(|l| out && self.fx.changed.contains(&l.place.root))
        };
        let Some(l) = gone.or_else(|| changed().cloned()) else {
            return false;
        };
        if !self.told.insert(e.id) {
            return true;
        }
        let r = self.fx.roots[&l.place.root];
        let text = self.text(e.span);
        let of = self.text(r.span);
        let is_view = self.is_view_ty(self.ty_of(e));
        let d = |m: String| Diagnostic::error("E0728", e.span, m);
        let d = match (r.what, how) {
            (What::Temp, _) => d(if is_view {
                format!("cannot keep `{text}`: it is a view of `{of}`, which ends here")
            } else {
                format!("cannot keep `{text}`: it is a part of `{of}`, which ends here")
            })
            .with_note("a value without a name is destroyed at the end of its statement (§16.1)")
            .with_help(format!("give it a name first: `fix x = {of}`")),
            (What::Lent, _) => d(format!(
                "cannot keep `{text}`: it is a part of what `{of}` lends"
            ))
            .with_note("what is lent may be a value of the lending function itself, and is given back after the use (§18.1)")
            .with_help("use it inside `with`, or keep a copy"),
            (What::Array, _) => {
                let how = match how {
                    Leave::Function => "return",
                    Leave::Yield => "yield",
                    Leave::Assign => "assign",
                    _ => "use",
                };
                d(format!(
                    "cannot {how} `{text}`: it is a view of a fixed array or of `bytes`"
                ))
                .with_note("such a view is only valid in the block that makes it")
                .with_help("make the view where it is used, or pass on what it is a view of")
            }
            (What::Made, _) => {
                let way = match how {
                    Leave::Function => "return",
                    Leave::Yield => "yield",
                    _ => "keep",
                };
                let m = format!("cannot {way} `{text}`: it borrows the value that `{of}` becomes here");
                d(m).with_note(
                    "a value that is given where a `T?`, a `T!` or an interface value is asked for becomes a new one for the time of the borrow, until the end of the block; so is a variant without data or a function",
                )
                .with_help("give what is borrowed a variable of that type that lives longer")
            }
            (What::Env, _) => {
                let way = match how {
                    Leave::Function => "return",
                    Leave::Yield => "yield",
                    _ => "keep",
                };
                d(format!(
                    "cannot {way} `{text}`: it holds a closure that borrows"
                ))
                .with_note("such a closure is only valid in the block that makes it (§16.5)")
                .with_help("make the closure where it is used, or write `own fc`")
            }
            (What::Thread, _) => {
                let way = if how == Leave::Yield { "yield" } else { "return" };
                d(format!("cannot {way} `{text}`: it is a view of `{of}`, which each thread has for itself"))
                    .with_note(IN_ITS_THREAD)
                    .with_help("make the view where it is used, or return a value of its own, such as a copy")
            }
            (What::Captured, _) => d(format!(
                "cannot return `{text}`: the closure changes `{of}`, which it is a view of"
            ))
            .with_help("return an owned value, such as a list"),
            (_, Leave::Function) => d(format!(
                "cannot return `{text}`: it is a view of a local variable"
            ))
            .with_note("a returned view may only borrow the parameters of the function; the local variable is destroyed when the function returns")
            .with_help("build the view from a parameter, or return an owned value (such as a list)"),
            (_, Leave::Yield) => d(format!(
                "cannot yield `{text}`: it borrows `{of}`, which is local to the function"
            ))
            .with_note("a `Seq<own T>` gives its elements away, and the caller may keep one after the function ends: an element may only borrow the parameters of the function (§19 rule 3)")
            .with_help("to use each element only inside the caller's loop, return `Seq<T>` and write `yield` without `own`; or build it from a borrowed parameter (not `own`)"),
            (_, Leave::Assign) => d(format!(
                "cannot keep `{text}` here: it borrows `{of}`, which ends before"
            ))
            .with_help(format!("declare `{of}` first, before the variable that keeps the view")),
            _ => d(format!("`{text}` borrows `{of}`, which ends with this block")).with_help(
                if self.is_fn_ty(self.ty_of(e)) {
                    format!("declare `{of}` before the block, or write `own fc(...)`")
                } else {
                    format!("declare `{of}` before the block, or use a value of its own, such as a copy")
                },
            ),
        };
        self.emit(d);
        true
    }
}

/// Why nothing can keep a `@thread_local static` for longer.
pub(crate) const IN_ITS_THREAD: &str = "a `@thread_local static` is as a variable of the function that borrows it: the thread may end, and its copy with it (§25.2)";

/// Where a value goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Leave {
    /// Into a name, past the end of the statement
    Statement,
    /// Out of something that was only lent for a while
    Lent,
    /// Out of a block or an arm
    Block,
    /// Out of the function
    Function,
    /// Out of a function returning `Seq<own T>`, by `yield`; as `Function`
    Yield,
    /// Into a variable that already exists
    Assign,
}
