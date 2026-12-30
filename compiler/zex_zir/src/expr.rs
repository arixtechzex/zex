//! Lowering of expressions.

use zex_check::consteval::CVal;
use zex_check::program::{DefKind, Res};
use zex_check::types::{Ty as CT, TyId as CTy, BOOL, VOID};
use zex_syntax::ast as a;
use zex_syntax::ast::ExprKind as E;
use zex_syntax::limits::{self, work};
use zex_syntax::span::Span;

use crate::fx::*;
use crate::ir::*;
use crate::lw::Extra;

/// Where the value of an expression is.
#[derive(Clone, Debug)]
pub enum VK {
    Const(Const),
    /// A place, and whether we own the value there (a temporary, or a
    /// variable being moved from)
    Place(Place, bool),
    /// The expression never completes
    Never,
}

#[derive(Clone, Debug)]
pub struct V {
    pub k: VK,
    pub ty: TyId,
    pub cty: CTy,
}

impl V {
    pub fn is_never(&self) -> bool {
        matches!(self.k, VK::Never)
    }
}

impl<'a, 'p> Fx<'a, 'p> {
    // ---- values

    pub fn v_const(&mut self, c: Const, cty: CTy) -> V {
        let ty = self.zty(cty);
        V {
            k: VK::Const(c),
            ty,
            cty,
        }
    }

    pub fn v_void(&mut self) -> V {
        self.v_const(Const::Void, VOID)
    }

    pub fn v_never(&mut self, cty: CTy) -> V {
        let ty = self.zty(cty);
        V {
            k: VK::Never,
            ty,
            cty,
        }
    }

    pub fn v_place(&mut self, p: Place, owned: bool, cty: CTy) -> V {
        let ty = self.zty(cty);
        V {
            k: VK::Place(p, owned),
            ty,
            cty,
        }
    }

    /// Stores the result of `r` in a new temporary.
    pub fn v_rv(&mut self, r: Rvalue, cty: CTy) -> V {
        let ty = self.zty(cty);
        let t = self.temp(ty);
        self.assign(Place::local(t), r);
        V {
            k: VK::Place(Place::local(t), true),
            ty,
            cty,
        }
    }

    pub fn loc(&self, span: zex_syntax::span::Span) -> String {
        self.l.p.location(span)
    }

    /// Reads a value without taking it, as a constant or bitwise copy. If the type
    /// needs dropping, the result may only be passed on as a borrowed copy.
    pub fn read(&mut self, v: &V) -> Operand {
        match &v.k {
            VK::Const(c) => Operand::Const(c.clone(), v.ty),
            VK::Place(p, _) => Operand::Copy(p.clone()),
            VK::Never => Operand::Const(Const::Void, v.ty),
        }
    }

    /// Takes the value; the result owns it.
    pub fn take(&mut self, v: V) -> Operand {
        match v.k {
            VK::Const(c) => Operand::Const(c, v.ty),
            VK::Never => Operand::Const(Const::Void, v.ty),
            VK::Place(p, owned) => {
                if !self.l.m.needs_drop(v.ty) {
                    Operand::Copy(p)
                } else if owned || !self.l.is_copy(v.cty) {
                    // The value now belongs to the statement. If the code that follows leaves the
                    // statement, it gets dropped before any `defer` runs.
                    let named = p
                        .root_local()
                        .is_some_and(|l| self.locals[l.ix()].name.is_some());
                    if named && self.l.m.drop_runs_code(v.ty) {
                        let t = self.temp(v.ty);
                        self.assign(Place::local(t), Rvalue::Use(Operand::Move(p)));
                        return Operand::Move(Place::local(t));
                    }
                    Operand::Move(p)
                } else {
                    // Copy a refcounted value (`str`, `shared`, ...).
                    let t = self.temp(v.ty);
                    self.assign(Place::local(t), Rvalue::Retain(p));
                    Operand::Move(Place::local(t))
                }
            }
        }
    }

    /// The place of a value. Constants are stored in a new local first.
    pub fn to_place(&mut self, v: V) -> Place {
        match v.k {
            VK::Place(p, _) => p,
            VK::Const(c) => {
                let t = self.plain(v.ty);
                self.assign(Place::local(t), Rvalue::Use(Operand::Const(c, v.ty)));
                Place::local(t)
            }
            VK::Never => {
                let t = self.plain(v.ty);
                Place::local(t)
            }
        }
    }

    /// `&v` or `&mut v`, as an operand
    pub fn borrow(&mut self, v: V, mt: bool) -> Operand {
        let ty = v.ty;
        let p = self.to_place(v);
        self.ref_of(p, ty, mt)
    }

    pub fn ref_of(&mut self, p: Place, ty: TyId, mt: bool) -> Operand {
        let pt = self.l.m.intern(Ty::Ptr(ty, mt));
        let r = self.plain(pt);
        self.assign(Place::local(r), Rvalue::Ref(p, mt));
        Operand::Copy(Place::local(r))
    }

    /// Puts the value into a temporary that we own.
    pub fn own_temp(&mut self, v: V) -> V {
        if matches!(v.k, VK::Place(_, true) | VK::Never) {
            return v;
        }
        let o = self.take(v.clone());
        let t = self.temp(v.ty);
        self.assign(Place::local(t), Rvalue::Use(o));
        V {
            k: VK::Place(Place::local(t), true),
            ..v
        }
    }

    /// Stores `v` in `dest`, which must be empty.
    pub fn store(&mut self, dest: Place, v: V) {
        if v.is_never() {
            return;
        }
        let o = self.take(v);
        self.assign(dest, Rvalue::Use(o));
    }

    /// Converts a value to the type `to`, as permitted by the checker (spec §10).
    pub fn coerce(&mut self, v: V, to: CTy) -> V {
        if v.cty == to || v.is_never() {
            return v;
        }
        if self.is_never(v.cty) {
            // There are no values of type `never`, so this is unreachable.
            if !self.is_dead() {
                self.term(Terminator::Unreachable);
            }
            return self.v_never(to);
        }
        if self.l.refined_base(to).is_some() && !self.widens_to(v.cty, to) {
            // Conversion to a refined type. The checker only allows constants, which it has
            // tested (E0803). A literal is lowered as that same constant, but a folded
            // expression like `M - 3` isn't. So don't take it on trust and test it again:
            // nothing gets narrowed without a test.
            if !matches!(v.k, VK::Const(_)) {
                let same = self.zty(to) == v.ty;
                if let (CT::Adt(d, _), true) = (self.l.ct(to).clone(), same) {
                    // Read a place where it is. Put anything else into a temporary so that it's
                    // evaluated only once.
                    let v = match v.k {
                        VK::Place(..) => v,
                        _ => self.own_temp(v),
                    };
                    let v = V { cty: to, ..v };
                    let pl = self.to_place(v.clone());
                    let loc = self.loc(limits::here());
                    let fail = crate::adt::WhereFail::Panic(loc);
                    self.refined_where(d, &pl, to, &fail);
                    return v;
                }
                return self.disagree(
                    v,
                    to,
                    "a value put into a type with `where` of another layout",
                );
            }
        }
        let tz = self.zty(to);
        if tz == v.ty {
            // `Lend<T>`, `T` and refined types of it share the same ZIR type.
            return V { cty: to, ..v };
        }
        if let CT::Opt(_) = self.l.ct(v.cty) {
            let whole = match self.l.ct(to) {
                CT::Opt(_) => true,
                // Either the ok value of a `T?!` is a `T?`, or it's the unused value of the last
                // statement in a body that returns `!`.
                CT::Res(ok, _) => matches!(self.l.ct(*ok), CT::Opt(_) | CT::Void),
                _ => false,
            };
            if !whole {
                // If the checker narrowed a name, `name` has already
                // unwrapped the `some`. Any other `T?` used as a `T` might
                // not contain a value at all.
                return self.disagree(v, to, "a `T?` used as a `T` untested");
            }
        }
        match self.l.ct(to).clone() {
            CT::Opt(inner) => {
                if let CT::Opt(from) = *self.l.ct(v.cty) {
                    return self.coerce_inside(v, from, inner, to);
                }
                let v = self.coerce(v, inner);
                if v.cty == to {
                    return v;
                }
                self.wrap(v, |o| Rvalue::Aggregate(AggKind::Opt, vec![o]), to)
            }
            CT::Res(ok, bad) => {
                if let CT::Res(a, e) = *self.l.ct(v.cty) {
                    return self.coerce_either(v, (a, e), (ok, bad), to);
                }
                let v = if matches!(self.l.ct(ok), CT::Void) && v.cty != ok {
                    // The value of the last statement is unused.
                    self.discard(v);
                    self.v_void()
                } else {
                    self.coerce(v, ok)
                };
                self.wrap(v, |o| Rvalue::Aggregate(AggKind::Res(false), vec![o]), to)
            }
            CT::Iface(..) => self.make_dyn(v, to),
            _ => {
                if let Some(b) = self.l.refined_base(to) {
                    let v = self.coerce(v, b);
                    return V { cty: to, ..v };
                }
                if let Some(b) = self.l.refined_base(v.cty) {
                    let v = V { cty: b, ..v };
                    return self.coerce(v, to);
                }
                let (a, b) = (self.l.said_name(v.cty), self.l.said_name(to));
                self.l
                    .err(format!("unsupported: coercion from `{a}` to `{b}`"));
                V {
                    cty: to,
                    ty: tz,
                    ..v
                }
            }
        }
    }

    /// Whether a value of type `from` can be used as a `to` unchanged: it's the same
    /// type, the type it lends, or a base of its refined type.
    fn widens_to(&mut self, from: CTy, to: CTy) -> bool {
        let mut t = match self.l.ct(from) {
            CT::Lend(x, _) => *x,
            _ => from,
        };
        // Refining an optional is not allowed (E0421), so this loop ends.
        for _ in 0..64 {
            if t == to {
                return true;
            }
            match self.l.refined_base(t) {
                Some(b) => t = b,
                None => return false,
            }
        }
        false
    }

    /// The checker produced a value that can't be converted without a test, which it
    /// said wasn't necessary. That's a compiler bug. Stop with E0441 instead of reading
    /// something that may not be there.
    fn disagree(&mut self, v: V, to: CTy, what: &str) -> V {
        let (a, b) = (self.l.said_name(v.cty), self.l.said_name(to));
        let loc = self.loc(limits::here());
        self.l.err(format!(
            "internal [E0441]: {what}: `{a}` as `{b}` at {loc}; the checker typed this value \
             wrong; please report this error of the compiler"
        ));
        let ty = self.zty(to);
        V { cty: to, ty, ..v }
    }

    /// Converts `v`, an optional `from`, to the optional type `to` containing `inner`.
    fn coerce_inside(&mut self, v: V, from: CTy, inner: CTy, to: CTy) -> V {
        let (zt, lent) = (self.zty(to), self.is_borrowed(&v));
        let r = if lent { self.plain(zt) } else { self.temp(zt) };
        let r = Place::local(r);
        let (p, it) = (self.to_place(v.clone()), self.l.int_t());
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(p));
        let (some, none, join) = (self.new_block(), self.new_block(), self.new_block());
        let d = Operand::Copy(Place::local(d));
        self.term(Terminator::Switch(d, vec![(1, some)], none));
        self.switch_to(some);
        // If an interface value is lent, it points into `v` and not to something created here.
        self.push_scope(ScopeK::Temps);
        let x = self.part(v, vec![Proj::Variant(1), Proj::Field(0)], from);
        self.put_inside(&r, lent, x, inner, AggKind::Opt, to);
        self.goto(join);
        self.switch_to(none);
        self.assign(r.clone(), Rvalue::Aggregate(AggKind::Opt, Vec::new()));
        self.goto(join);
        self.switch_to(join);
        self.v_place(r, !lent, to)
    }

    /// Converts `v`, a result `from`, to the result type `to` with the types `into`.
    fn coerce_either(&mut self, v: V, from: (CTy, CTy), into: (CTy, CTy), to: CTy) -> V {
        let (zt, lent) = (self.zty(to), self.is_borrowed(&v));
        let r = if lent { self.plain(zt) } else { self.temp(zt) };
        let r = Place::local(r);
        let (p, it) = (self.to_place(v.clone()), self.l.int_t());
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(p));
        let (good, bad, join) = (self.new_block(), self.new_block(), self.new_block());
        let d = Operand::Copy(Place::local(d));
        self.term(Terminator::Switch(d, vec![(0, good)], bad));
        let ways = [(good, from.0, into.0), (bad, from.1, into.1)];
        for (k, (b, from, into)) in ways.into_iter().enumerate() {
            self.switch_to(b);
            self.push_scope(ScopeK::Temps);
            let part = vec![Proj::Variant(k as u32), Proj::Field(0)];
            let x = self.part(v.clone(), part, from);
            self.put_inside(&r, lent, x, into, AggKind::Res(k == 1), to);
            self.goto(join);
        }
        self.switch_to(join);
        self.v_place(r, !lent, to)
    }

    /// Stores `x` as an `inner` in `r`, of type `to`, which is either `lent` or owns
    /// its contents. Then closes the scope of the temporaries this needed.
    fn put_inside(&mut self, r: &Place, lent: bool, x: V, inner: CTy, how: AggKind, to: CTy) {
        let x = self.coerce(x, inner);
        let x = self.wrap(x, |o| Rvalue::Aggregate(how.clone(), vec![o]), to);
        let o = if lent { self.read(&x) } else { self.take(x) };
        self.assign(r.clone(), Rvalue::Use(o));
        self.pop_scope();
    }

    /// Whether `v` is read through a borrow and has a type that moves, so that we
    /// mustn't take it. A view with a `mut` field has nothing to drop but is still
    /// unique, and when lent it's a pointer to the view.
    pub fn is_borrowed(&self, v: &V) -> bool {
        matches!(v.k, VK::Place(_, false))
            && (self.l.m.needs_drop(v.ty) || self.l.m.holds_mut(v.ty))
            && !self.l.is_copy(v.cty)
    }

    /// Wraps `v` in a larger value. If `v` is borrowed so is the result: it's a bitwise
    /// copy and never dropped.
    fn wrap(&mut self, v: V, f: impl Fn(Operand) -> Rvalue, to: CTy) -> V {
        if !self.is_borrowed(&v) {
            let o = self.take(v);
            return self.v_rv(f(o), to);
        }
        if self.l.m.holds_cell(v.ty) {
            // If the ownership check knows the type, it catches this earlier.
            let (a, b) = (self.l.said_name(v.cty), self.l.said_name(to));
            self.l.err(format!(
                "unsupported: lending a generic value of type `{a}`, which holds a `Cell`, as `{b}`"
            ));
        }
        let o = self.read(&v);
        let zt = self.zty(to);
        let t = self.plain(zt);
        self.assign(Place::local(t), f(o));
        self.v_place(Place::local(t), false, to)
    }

    /// `x as T`: if the interface value contains a `T`, `some` with a copy of it,
    /// otherwise `none`. The interface value is only read. If the data needs dropping,
    /// it's copied using its clone glue.
    fn as_expr(&mut self, x: &'p a::Expr, rt: CTy) -> V {
        let v = self.expr(x);
        if v.is_never() {
            return self.v_never(rt);
        }
        let CT::Opt(t) = self.l.ct(rt).clone() else {
            return self.unsupported("`as` without an optional type", x);
        };
        let (zt, zr) = (self.zty(t), self.zty(rt));
        let vt = self.l.vtable(t, v.cty);
        let p = self.to_place(v);
        let d = Place::local(self.temp(zr));
        let bt = self.l.bool_t();
        let is = self.plain(bt);
        self.assign(Place::local(is), Rvalue::DynIs(p.clone(), vt));
        let (yes, no, join) = (self.new_block(), self.new_block(), self.new_block());
        self.term(Terminator::Branch(Operand::Copy(Place::local(is)), yes, no));
        self.switch_to(yes);
        self.push_scope(ScopeK::Temps);
        let pt = self.l.m.intern(Ty::Ptr(zt, false));
        let q = self.plain(pt);
        self.assign(Place::local(q), Rvalue::DynData(p, vt));
        let o = self.g_clone(zt, &Place::local(q).deref());
        self.assign(d.clone(), Rvalue::Aggregate(AggKind::Opt, vec![o]));
        self.pop_scope();
        self.goto(join);
        self.switch_to(no);
        self.assign(d.clone(), Rvalue::Aggregate(AggKind::Opt, Vec::new()));
        self.goto(join);
        self.switch_to(join);
        self.v_place(d, true, rt)
    }

    /// Makes an interface value from a concrete value.
    pub fn make_dyn(&mut self, mut v: V, to: CTy) -> V {
        // Refined types have no methods of their own, so use the base, which has
        // the same ZIR type.
        while let Some(b) = self.l.refined_base(v.cty) {
            v = V { cty: b, ..v };
        }
        if matches!(self.l.ct(v.cty), CT::Iface(..)) {
            return self.up(v, to);
        }
        let vt = self.l.vtable(v.cty, to);
        if self.is_borrowed(&v) {
            return self.lent_dyn(v, to);
        }
        let zt = v.ty;
        let o = self.take(v);
        let b = self.new_box(o, zt);
        self.v_rv(Rvalue::MakeDyn(b, vt), to)
    }

    /// Upcasts the interface value `v` to `to`, an interface that its own one extends.
    /// Same data, different vtable.
    fn up(&mut self, v: V, to: CTy) -> V {
        let (id, k) = self.l.extra(v.cty, Extra::Up(to));
        let zt = self.zty(to);
        let (from, d, owned) = if self.is_borrowed(&v) {
            (self.borrow(v, false), self.plain(zt), false)
        } else {
            (self.take(v), self.temp(zt), true)
        };
        self.call(Callee::Virtual(id, k), vec![from], Place::local(d), false);
        self.v_place(Place::local(d), owned, to)
    }

    /// Makes an interface value that points to `v` itself.
    fn lent_dyn(&mut self, mut v: V, to: CTy) -> V {
        while let Some(b) = self.l.refined_base(v.cty) {
            v = V { cty: b, ..v };
        }
        let vt = self.l.vtable(v.cty, to);
        let r = self.borrow(v, false);
        let zt = self.zty(to);
        let t = self.plain(zt);
        self.assign(Place::local(t), Rvalue::MakeDyn(r, vt));
        self.v_place(Place::local(t), false, to)
    }

    /// Moves `o`, of type `t`, into a new box.
    pub fn new_box(&mut self, o: Operand, t: TyId) -> Operand {
        let bt = self.l.m.intern(Ty::Box(t));
        let size = self.l.m.layout(t);
        let block = self.new_memory(size, false);
        let b = self.temp(bt);
        self.assign(Place::local(b), Rvalue::BoxNew(block, o));
        Operand::Move(Place::local(b))
    }

    /// Calls the library to allocate a block with this size and alignment. For size
    /// zero it still allocates one byte, so that every block can be freed the same way.
    /// `steady` means not in a region.
    pub fn new_memory(&mut self, (size, align): (u64, u64), steady: bool) -> Operand {
        let ut = self.l.m.intern(Ty::Int(IntK::Usize));
        let n = |v: u64| Operand::Const(Const::Int(i128::from(v), IntK::Usize), ut);
        let byte = self.l.m.intern(Ty::Int(IntK::U8));
        let raw = self.l.m.intern(Ty::Raw(byte));
        let name = if steady {
            "block.new_steady"
        } else {
            "block.new"
        };
        let b = self.intr(name, vec![], vec![n(size.max(1)), n(align)], raw);
        Operand::Copy(Place::local(b))
    }

    /// Frees memory obtained from `new_memory`.
    pub fn free_memory(&mut self, p: Operand, (_, align): (u64, u64)) {
        let ut = self.l.m.intern(Ty::Int(IntK::Usize));
        let byte = self.l.m.intern(Ty::Int(IntK::U8));
        let raw = self.l.m.intern(Ty::Raw(byte));
        let p = self.cast(p, raw);
        let n = Operand::Const(Const::Int(i128::from(align), IntK::Usize), ut);
        let vt = self.l.void();
        self.intr("block.free", vec![], vec![p, n], vt);
    }

    /// Moves the value of type `t` out of a box and frees the
    /// box. Nothing in here panics, so it's safe while a value is
    /// half taken apart.
    pub fn unbox(&mut self, b: Operand, t: TyId) -> LocalId {
        let rt = self.l.m.intern(Ty::Raw(t));
        let p = self.plain(rt);
        self.assign(Place::local(p), Rvalue::Cast(b, rt));
        let r = self.temp(t);
        let from = Place::local(p).deref();
        let o = if self.l.m.needs_drop(t) {
            Operand::Move(from)
        } else {
            Operand::Copy(from)
        };
        self.assign(Place::local(r), Rvalue::Use(o));
        let size = self.l.m.layout(t);
        self.free_memory(Operand::Copy(Place::local(p)), size);
        r
    }

    // ---- expressions

    /// Lowers an expression to a value of its type after coercion.
    pub fn expr(&mut self, e: &'p a::Expr) -> V {
        let outer = limits::at(e.span);
        work(4, &limits::LOWER);
        let v = self.expr_now(e);
        limits::at(outer);
        v
    }

    fn expr_now(&mut self, e: &'p a::Expr) -> V {
        if let Some(v) = self.cache.get(&e.id).cloned() {
            return self.coerced(e, v);
        }
        if let Some(l) = self.lent.get(&e.id).cloned() {
            let to = self.ety(e);
            return self.lent_value(l, to);
        }
        if let Some(steps) = self.holder_steps(e.id) {
            return self.run_holder(crate::lend::Holder::E(e), steps);
        }
        if self.l.facts.early_safe.contains_key(&e.id) {
            return self.expr_inner(e);
        }
        let Some(kept) = self.run_early(e.id) else {
            let t = self.ety(e);
            return self.v_never(t);
        };
        let v = self.expr_inner(e);
        self.drop_early(kept);
        v
    }

    /// Gives `v`, the value of `e`, its own reference if the place it's in might be
    /// overwritten while the value is in use. For variables and parts of them, the
    /// ownership check has already worked that out. It doesn't consider where the
    /// values of other expressions live.
    fn counted(&mut self, e: &a::Expr, v: V) -> V {
        let lent = matches!(v.k, VK::Place(_, false));
        if self.bare == Some(e.id) || !lent || !self.l.is_copy(v.cty) || !self.l.m.needs_drop(v.ty)
        {
            return v;
        }
        if self.l.facts.keep.contains(&e.id) || !self.l.is_var_place(e) && !self.in_temp(&v) {
            return self.own_temp(v);
        }
        v
    }

    /// Whether `v` is part of an unnamed value that we own, so that nothing
    /// else can change it.
    fn in_temp(&self, v: &V) -> bool {
        let VK::Place(p, _) = &v.k else {
            return false;
        };
        let owned = p.root_local().is_some_and(|l| {
            let l = &self.locals[l.ix()];
            l.kind == LocalKind::Owner && l.name.is_none()
        });
        owned && !p.proj.contains(&Proj::Deref)
    }

    /// Lowers the parts of an expression or assignment that have to be evaluated before
    /// it (`OwnFacts::early`), keeping their values in `cache`. Returns the parts that
    /// were kept, or `None` if one of them never completes.
    pub fn run_early(&mut self, id: a::NodeId) -> Option<Vec<a::NodeId>> {
        let f = self.l.facts;
        match f.early.get(&id).or_else(|| f.early_safe.get(&id)) {
            Some(plan) => self.run_parts(plan),
            None => Some(Vec::new()),
        }
    }

    /// Lowers the parts in `plan`, in order, each into a temporary; borrowed values
    /// stay where they are. Returns the parts kept in `cache`, or `None` if one of
    /// them never completes.
    pub fn run_parts(&mut self, plan: &[a::NodeId]) -> Option<Vec<a::NodeId>> {
        let mut kept = Vec::new();
        for id in plan {
            if self.cache.contains_key(id) {
                continue;
            }
            // A lending call that's started by its holder, like the key in `m[k()] = v`, which
            // starts after the right side (spec §18.1).
            if self.l.p.lend.lend_calls.contains_key(id) && self.holder_steps(*id).is_none() {
                continue;
            }
            let Some(&x) = self.l.exprs.get(id) else {
                self.l
                    .err("internal: a part to evaluate early that was not found");
                continue;
            };
            let v = self.expr(x);
            if v.is_never() {
                self.drop_early(kept);
                return None;
            }
            let facts = self.l.facts;
            // If it's being moved out of its variable, there's nothing left to borrow.
            let v = if facts.held.contains(id) && !facts.moves.contains(id) {
                self.held_ref(v)
            } else if self.l.is_copy(v.cty) {
                self.own_temp(v)
            } else {
                self.moved_out(v)
            };
            self.cache.insert(*id, v);
            kept.push(*id);
        }
        Some(kept)
    }

    /// Keeps a part as a borrow of its place (`OwnFacts::held`). It's a reference, so
    /// the place can't change until the part is used. A variable or field of this frame
    /// is borrowed the same way (`m[k] = f(mut k)`).
    fn held_ref(&mut self, v: V) -> V {
        let VK::Place(p, _) = &v.k else {
            return v;
        };
        let pt = self.l.m.intern(Ty::Ptr(v.ty, false));
        let r = self.plain(pt);
        self.assign(Place::local(r), Rvalue::Ref(p.clone(), false));
        // Reborrow right away: this borrow starts here, whereas an argument's would wait
        // for the rest of the expression.
        let now = self.plain(pt);
        let at = Place::local(r).deref();
        self.assign(Place::local(now), Rvalue::Ref(at, false));
        V {
            k: VK::Place(Place::local(now).deref(), false),
            ..v
        }
    }

    /// A moved variable is empty from here on, and the following code may refill
    /// it. So move the value to a temporary, which is dropped with the statement
    /// if nobody takes it.
    fn moved_out(&mut self, v: V) -> V {
        let VK::Place(p, true) = &v.k else {
            return v;
        };
        let named = |l: LocalId| self.locals[l.ix()].name.is_some();
        if !p.root_local().is_some_and(named) {
            return v;
        }
        let o = match self.l.m.needs_drop(v.ty) {
            true => Operand::Move(p.clone()),
            false => Operand::Copy(p.clone()),
        };
        let t = self.temp(v.ty);
        self.assign(Place::local(t), Rvalue::Use(o));
        V {
            k: VK::Place(Place::local(t), true),
            ..v
        }
    }

    pub fn drop_early(&mut self, kept: Vec<a::NodeId>) {
        for id in kept {
            self.cache.remove(&id);
        }
    }

    /// Like `expr`, once the lending calls inside have started.
    pub fn expr_inner(&mut self, e: &'p a::Expr) -> V {
        let t = self.ety(e);
        if matches!(self.l.ct(t), CT::Seq(..)) {
            return match self.seq_plan(e) {
                Some(s) => self.seq_value(s, t),
                None => self.v_never(t),
            };
        }
        let v = self.expr_raw(e);
        if v.is_never() {
            let t = self.ety(e);
            return self.v_never(t);
        }
        let v = self.counted(e, v);
        self.coerced(e, v)
    }

    /// Converts `v`, the value of `e`, to the type `e` has after coercion.
    fn coerced(&mut self, e: &a::Expr, v: V) -> V {
        let to = self.ety(e);
        let iface = |t| matches!(self.l.ct(t), CT::Iface(..));
        if self.lend_dyn == Some(e.id) && iface(to) && !iface(v.cty) && !v.is_never() {
            return self.lent_dyn(v, to);
        }
        self.coerce(v, to)
    }

    /// Lowers an expression only for its effects.
    pub fn expr_discard(&mut self, e: &'p a::Expr) {
        let v = self.expr(e);
        self.discard(v);
    }

    /// Destroys an unused value. An owned temporary is already dropped
    /// along with its scope.
    pub fn discard(&mut self, v: V) {
        let _ = v;
    }

    pub(crate) fn unsupported(&mut self, what: &str, e: &a::Expr) -> V {
        let loc = self.loc(e.span);
        self.l.err(format!("unsupported: {what} at {loc}"));
        let t = self.ety(e);
        self.v_never(t)
    }

    /// Lowers an expression to a value of its type before coercion.
    fn expr_raw(&mut self, e: &'p a::Expr) -> V {
        let p = self.l.p;
        let rt = self.raw_ety(e);
        match &e.kind {
            E::Int(n) => {
                let n = *n as i128;
                let c = self.num_const(n, rt);
                self.v_const(c, rt)
            }
            E::Float(f) => {
                let zt = self.zty(rt);
                let f32 = matches!(self.l.m.ty(zt), Ty::F32);
                let x = if f32 { *f as f32 as f64 } else { *f };
                self.v_const(Const::Float(x, f32), rt)
            }
            E::Duration(n) => self.v_const(Const::Duration(*n), rt),
            E::Size(n) => self.v_const(Const::Size(*n), rt),
            E::Char(c) => self.v_const(Const::Char(*c), rt),
            E::Bool(b) => self.v_const(Const::Bool(*b), rt),
            E::CStr(s) => self.v_const(Const::CStr(s.clone()), rt),
            E::Str(parts) => self.str_lit(parts, rt),
            E::Name(_) | E::SelfValue => self.name(e, rt),
            E::Generic { base, .. } => {
                if p.res.contains_key(&e.id) {
                    self.name(e, rt)
                } else {
                    self.expr(base)
                }
            }
            E::Unary { op, expr } => self.unary(e, *op, expr, rt),
            E::Binary { op, lhs, rhs } => self.binary(e, *op, lhs, rhs, rt),
            E::If { cond, then, els } => self.if_expr(e, cond, then, els.as_deref(), rt),
            E::Block(b) | E::Unsafe(b) => {
                let here = self.scopes.len().saturating_sub(1);
                let home = self.homes.remove(&e.id).unwrap_or(here);
                self.block_in(b, rt, home)
            }
            E::Group(b) => {
                let here = self.scopes.len().saturating_sub(1);
                let home = self.homes.remove(&e.id).unwrap_or(here);
                self.group_in(e, b, rt, home)
            }
            E::With { name, expr, body } => self.with_expr(e, name.is_some(), expr, body, rt),
            E::Return(_) if self.gen.is_some() => {
                self.do_exit(Exit::Return);
                self.v_never(rt)
            }
            E::Return(x) => {
                match x {
                    Some(x) => {
                        let v = self.expr(x);
                        if v.is_never() {
                            return self.v_never(rt);
                        }
                        let rc = self.ret_cty;
                        let v = self.coerce(v, rc);
                        let rp = self.ret_place.clone();
                        self.store(rp, v);
                    }
                    None => {
                        let rp = self.ret_place.clone();
                        let vt = self.l.void();
                        if self.place_ty(&rp) == vt {
                            self.assign(rp, Rvalue::Use(Operand::Const(Const::Void, vt)));
                        } else {
                            // `return` in a `-> ! E` function means `ok`.
                            let v = self.v_void();
                            let rc = self.ret_cty;
                            let v = self.coerce(v, rc);
                            self.store(rp, v);
                        }
                    }
                }
                self.do_exit(Exit::Return);
                self.v_never(rt)
            }
            E::Break(l) | E::Continue(l) => {
                let brk = matches!(e.kind, E::Break(_));
                let label = l.as_ref().map(|x| x.name.clone());
                let lc = match &label {
                    Some(n) => self
                        .loops
                        .iter()
                        .rev()
                        .find(|c| c.label.as_deref() == Some(n.as_str())),
                    None => self.loops.last(),
                };
                match lc.map(|c| c.uid) {
                    Some(uid) => {
                        self.do_exit(if brk {
                            Exit::Break(uid)
                        } else {
                            Exit::Continue(uid)
                        });
                    }
                    None => {
                        self.l.err("`break` outside a loop");
                        self.term(Terminator::Unreachable);
                    }
                }
                self.v_never(rt)
            }
            E::Call { callee, args } => self.call_expr(e, callee, args, rt),
            E::Field { base, name } => self.field_expr(e, base, &name.name, false, rt),
            E::SafeField { base, name } => self.field_expr(e, base, &name.name, true, rt),
            E::None => self.none_lit(e, rt),
            E::Tuple(vs) => self.tuple_lit(e, vs, rt),
            E::List(vs) => self.list_lit(e, vs, rt),
            E::Map(es) => self.map_lit(e, es, rt),
            // The length is part of the type.
            E::RepeatList { elem, .. } => self.repeat_lit(e, elem, rt),
            E::Shared { expr, .. } => self.shared_expr(expr, rt),
            E::Range { lo, hi, inclusive } => {
                self.range_lit(e, lo.as_deref(), hi.as_deref(), *inclusive, rt)
            }
            E::Index { base, index } => self.index_expr(e, base, index, rt),
            E::Match {
                mode,
                scrutinee,
                arms,
            } => self.match_expr(e, *mode, scrutinee, arms, rt),
            E::Else { lhs, rhs } => self.else_expr(e, lhs, rhs, rt),
            E::Try(x) => self.try_expr(x, rt),
            E::Fail(x) => self.fail_expr(x, rt),
            E::As { expr, .. } => self.as_expr(expr, rt),
            E::Closure {
                is_own,
                params,
                body,
                ..
            } => self.closure(e, *is_own, params, body, rt),
            k => {
                let d = format!("{k:?}");
                let name = d
                    .split(|c: char| !c.is_alphanumeric())
                    .next()
                    .unwrap_or("")
                    .to_string();
                self.unsupported(&format!("expression {name}"), e)
            }
        }
    }

    /// Emits a constant as the value the checker computed, like a literal. If we
    /// lowered its expression at every use, including the constants in there,
    /// the code could grow exponentially (`const F2 = F1 + F0`, ...). Values
    /// with heap memory are still created anew at each use. Returns `None` if
    /// some part of the value isn't supported here, in which case the expression
    /// is lowered after all.
    fn known(&mut self, k: &CVal, e: &'p a::Expr) -> Option<V> {
        let t = self.raw_ety(e);
        if !self.makes(k, t) {
            return None;
        }
        let v = self.make_known(k, t);
        Some(self.coerced(e, v))
    }

    /// Whether `make_known` can create `k` as a value of type `t`.
    fn makes(&mut self, k: &CVal, t: CTy) -> bool {
        work(1, &limits::LOWER);
        if self.l.refined_base(t).is_some() {
            return false;
        }
        match (k, self.l.ct(t).clone()) {
            (CVal::Int(_), CT::Int(_))
            | (CVal::Float(_), CT::F64)
            | (CVal::Bool(_), CT::Bool)
            | (CVal::Char(_), CT::Char)
            | (CVal::Str(_), CT::Str)
            | (CVal::Dur(_), CT::Duration)
            | (CVal::Size(_), CT::Size)
            | (CVal::None, CT::Opt(_)) => true,
            (_, CT::Opt(x)) => self.makes(k, x),
            (CVal::Tuple(vs), CT::Tuple(ts)) => {
                vs.len() == ts.len() && vs.iter().zip(ts).all(|(v, t)| self.makes(v, t))
            }
            (CVal::List(vs), CT::List(x)) => vs.iter().all(|v| self.makes(v, x)),
            (CVal::List(vs), CT::Array(x, _)) => {
                let zt = self.zty(t);
                let n = matches!(self.l.m.ty(zt), Ty::Array(_, n) if *n as usize == vs.len());
                n && vs.iter().all(|v| self.makes(v, x))
            }
            // The checker computes `f32` as `f64`. Ranges and everything else are created
            // from the expression.
            (
                CVal::Int(_)
                | CVal::Float(_)
                | CVal::Bool(_)
                | CVal::Char(_)
                | CVal::Str(_)
                | CVal::Dur(_)
                | CVal::Size(_)
                | CVal::None
                | CVal::Tuple(_)
                | CVal::List(_)
                | CVal::Range(..)
                | CVal::Other,
                _,
            ) => false,
        }
    }

    /// Creates the value `k` of type `t`. Requires that `makes` returned true.
    fn make_known(&mut self, k: &CVal, t: CTy) -> V {
        match (k, self.l.ct(t).clone()) {
            (CVal::None, CT::Opt(_)) => self.v_rv(Rvalue::Aggregate(AggKind::Opt, vec![]), t),
            (_, CT::Opt(x)) => {
                let v = self.make_known(k, x);
                self.coerce(v, t)
            }
            (CVal::Int(n), _) => {
                let c = self.num_const(*n, t);
                self.v_const(c, t)
            }
            (CVal::Float(x), _) => self.v_const(Const::Float(*x, false), t),
            (CVal::Bool(b), _) => self.v_const(Const::Bool(*b), t),
            (CVal::Char(c), _) => self.v_const(Const::Char(*c), t),
            (CVal::Str(s), _) => {
                // Every use puts another copy into the code, and into the generated C. So charge
                // one step per 8 bytes, not one for the whole string.
                work(s.len() / 8, &limits::LOWER);
                self.v_const(Const::Str(s.to_string()), t)
            }
            (CVal::Dur(n), _) => self.v_const(Const::Duration(*n as i64), t),
            (CVal::Size(n), _) => self.v_const(Const::Size(*n as i64), t),
            (CVal::Tuple(vs), CT::Tuple(ts)) => {
                let mut ops = Vec::new();
                for (v, et) in vs.iter().zip(ts) {
                    let v = self.make_known(v, et);
                    ops.push(self.take(v));
                }
                self.v_rv(Rvalue::Aggregate(AggKind::Tuple, ops), t)
            }
            (CVal::List(vs), CT::List(x) | CT::Array(x, _)) => {
                let mut ops = Vec::new();
                for v in vs.iter() {
                    let v = self.make_known(v, x);
                    ops.push(self.take(v));
                }
                let zt = self.zty(t);
                if matches!(self.l.m.ty(zt), Ty::Array(..)) {
                    return self.v_rv(Rvalue::Aggregate(AggKind::Array, ops), t);
                }
                let ez = self.zty(x);
                let l = self.list_of(ez, ops);
                self.v_place(Place::local(l), true, t)
            }
            _ => {
                self.l.err("a known constant of another type");
                self.v_never(t)
            }
        }
    }

    /// An integer literal as a constant of the numeric type `t`.
    pub fn num_const(&mut self, n: i128, t: CTy) -> Const {
        let zt = self.zty(t);
        match self.l.m.ty(zt).clone() {
            Ty::Int(k) => Const::Int(n, k),
            Ty::F64 => Const::Float(n as f64, false),
            Ty::F32 => Const::Float(n as f32 as f64, true),
            _ => Const::Int(n, IntK::Int),
        }
    }

    pub(crate) fn name(&mut self, e: &'p a::Expr, rt: CTy) -> V {
        let p = self.l.p;
        match p.res.get(&e.id) {
            Some(Res::Local(id)) if p.lend.value_param_uses.contains(&e.id) => {
                let c = match self.fr.subs.get(id).map(|t| self.l.ct(*t).clone()) {
                    Some(CT::Val(c)) => c,
                    _ => return self.unsupported("a value parameter without a value", e),
                };
                let t = p.lend.value_params.get(id).copied().unwrap_or(rt);
                let t = self.subst(t);
                self.cv_value(&c, t)
            }
            Some(Res::LocalConst(id)) => {
                let Some(c) = self.l.local_consts.get(id).copied() else {
                    return self.unsupported("a constant defined elsewhere", e);
                };
                let v = match p.const_vals.locals.get(id) {
                    Some(k) => self.known(k, &c.value),
                    None => None,
                };
                let v = v.unwrap_or_else(|| self.expr(&c.value));
                match p.local_tys.get(id) {
                    Some(t) => {
                        let t = self.subst(*t);
                        self.coerce(v, t)
                    }
                    None => v,
                }
            }
            Some(Res::Local(id)) => {
                let Some(pl) = self.vars.get(id).cloned() else {
                    return self.unsupported("a local defined elsewhere", e);
                };
                let moved = self.l.facts.moves.contains(&e.id);
                let t = self.var_cty.get(id).copied().unwrap_or(rt);
                let v = self.v_place(pl, moved, t);
                // The checker narrowed this name to the value inside its `some`
                // (`local_ty`). It's unwrapped here because the checker says so, and nowhere
                // else (see `coerce`).
                match self.l.ct(t).clone() {
                    CT::Opt(inner) if t != rt && inner == rt => {
                        self.part(v, vec![Proj::Variant(1), Proj::Field(0)], inner)
                    }
                    _ => v,
                }
            }
            Some(Res::Def(d)) => {
                let d = *d;
                match p.def(d).kind {
                    DefKind::Const { .. } => {
                        let decl = p.const_decl(d);
                        let ct = p.const_tys.get(&d).copied().unwrap_or(rt);
                        let ct = self.subst(ct);
                        let v = match p.const_vals.globals.get(&d) {
                            Some(k) => self.known(k, &decl.value),
                            None => None,
                        };
                        let v = v.unwrap_or_else(|| self.expr(&decl.value));
                        self.coerce(v, ct)
                    }
                    DefKind::Static { .. } => {
                        let g = self.l.global(d);
                        let ct = p.const_tys.get(&d).copied().unwrap_or(rt);
                        self.v_place(
                            Place {
                                root: Root::Global(g),
                                proj: Vec::new(),
                            },
                            false,
                            ct,
                        )
                    }
                    DefKind::Variant { owner, index } => self.unit_variant(owner, index, rt),
                    _ if self.is_fn_def(d) && p.fn_decl(d).is_extern => {
                        let c = self.l.c_func(d);
                        self.v_const(Const::CFunc(c), rt)
                    }
                    _ if self.is_fn_def(d) => self.fn_value(e, d, rt),
                    _ => self.unsupported("a type used as a value", e),
                }
            }
            Some(Res::Builtin(b)) => match *b {
                "math.pi" => self.v_const(Const::Float(std::f64::consts::PI, false), rt),
                "math.e" => self.v_const(Const::Float(std::f64::consts::E, false), rt),
                b => self.builtin_value(e, b, rt),
            },
            _ => self.unsupported("an unresolved name", e),
        }
    }

    // ---- operators

    fn unary(&mut self, e: &'p a::Expr, op: a::UnOp, x: &'p a::Expr, rt: CTy) -> V {
        if let Some(oc) = self.l.p.lend.ops.get(&e.id) {
            let v = self.expr(x);
            if v.is_never() {
                return v;
            }
            return self.user_op(e, &oc.method, v, Vec::new(), rt);
        }
        if let (a::UnOp::Neg, E::Int(n)) = (op, &x.kind) {
            let n = -(*n as i128);
            let c = self.num_const(n, rt);
            if let Const::Int(v, k) = c {
                if !k.fits(v) {
                    let loc = self.loc(e.span);
                    self.panic_const("integer overflow".into(), loc);
                    return self.v_never(rt);
                }
            }
            return self.v_const(c, rt);
        }
        let v = self.expr(x);
        if v.is_never() {
            return v;
        }
        let zt = v.ty;
        let o = self.read(&v);
        match (op, self.l.m.ty(zt).clone()) {
            (a::UnOp::Neg, Ty::Int(k)) => {
                let zero = Operand::Const(Const::Int(0, k), zt);
                self.checked(e.span, BinOp::Sub, zero, o, rt)
            }
            (a::UnOp::Neg, Ty::Duration | Ty::Size) => {
                let zero = Operand::Const(
                    if matches!(self.l.m.ty(zt), Ty::Duration) {
                        Const::Duration(0)
                    } else {
                        Const::Size(0)
                    },
                    zt,
                );
                self.checked(e.span, BinOp::Sub, zero, o, rt)
            }
            (a::UnOp::Neg, _) => self.v_rv(Rvalue::UnOp(UnOp::Neg, o), rt),
            (a::UnOp::Not, _) => self.v_rv(Rvalue::UnOp(UnOp::Not, o), rt),
            (a::UnOp::BitNot, _) => self.v_rv(Rvalue::UnOp(UnOp::BitNot, o), rt),
        }
    }

    /// `a op b`, panics on overflow.
    pub fn checked(&mut self, sp: Span, op: BinOp, x: Operand, y: Operand, rt: CTy) -> V {
        let zt = self.zty(rt);
        let b = self.l.bool_t();
        let pair = self.l.m.intern(Ty::Tuple(vec![zt, b]));
        let t = self.plain(pair);
        self.assign(Place::local(t), Rvalue::CheckedBinOp(op, x, y));
        let loc = self.loc(sp);
        self.panic_if(
            Operand::Copy(Place::local(t).field(1)),
            "integer overflow",
            loc,
        );
        self.v_place(Place::local(t).field(0), false, rt)
    }

    /// Panics with `msg` if `cond` is true.
    pub fn panic_if(&mut self, cond: Operand, msg: &str, loc: String) {
        let ok = self.new_block();
        let bad = self.new_block();
        self.term(Terminator::Branch(cond, bad, ok));
        self.switch_to(bad);
        self.panic_const(msg.to_string(), loc);
        self.switch_to(ok);
    }

    pub fn bin(&mut self, op: BinOp, x: Operand, y: Operand) -> Operand {
        let b = self.l.bool_t();
        let t = self.plain(b);
        self.assign(Place::local(t), Rvalue::BinOp(op, x, y));
        Operand::Copy(Place::local(t))
    }

    fn binary(
        &mut self,
        e: &'p a::Expr,
        op: a::BinOp,
        lhs: &'p a::Expr,
        rhs: &'p a::Expr,
        rt: CTy,
    ) -> V {
        if matches!(op, a::BinOp::And | a::BinOp::Or) {
            return self.short_circuit(op == a::BinOp::And, lhs, rhs, rt);
        }
        if matches!(op, a::BinOp::Eq | a::BinOp::Ne) {
            // `x == none` only needs the tag.
            let x = match (&lhs.kind, &rhs.kind) {
                (_, E::None) => Some(lhs),
                (E::None, _) => Some(rhs),
                _ => None,
            };
            if let Some(x) = x {
                return self.is_none(x, op == a::BinOp::Eq, rt);
            }
        }
        let x = self.expr(lhs);
        if x.is_never() {
            return x;
        }
        let y = self.expr(rhs);
        if y.is_never() {
            return y;
        }
        if let (a::BinOp::Eq, VK::Const(Const::Int(a, _)), VK::Const(Const::Int(b, _))) =
            (op, &x.k, &y.k)
        {
            let same = a == b;
            return self.v_const(Const::Bool(same), rt);
        }
        if let Some(oc) = self.l.p.lend.ops.get(&e.id) {
            return match op {
                // `a in c` calls `c.contains(a)`.
                a::BinOp::In => self.user_op(e, &oc.method, y, vec![x], rt),
                a::BinOp::NotIn => {
                    let r = self.user_op(e, &oc.method, y, vec![x], rt);
                    if r.is_never() {
                        return r;
                    }
                    let o = self.read(&r);
                    self.v_rv(Rvalue::UnOp(UnOp::Not, o), rt)
                }
                _ => self.user_op(e, &oc.method, x, vec![y], rt),
            };
        }
        let cmp = match op {
            a::BinOp::Eq => Some(BinOp::Eq),
            a::BinOp::Ne => Some(BinOp::Ne),
            a::BinOp::Lt => Some(BinOp::Lt),
            a::BinOp::Le => Some(BinOp::Le),
            a::BinOp::Gt => Some(BinOp::Gt),
            a::BinOp::Ge => Some(BinOp::Ge),
            _ => None,
        };
        if let Some(c) = cmp {
            return self.compare(e, c, x, y, rt);
        }
        if matches!(op, a::BinOp::In | a::BinOp::NotIn) {
            let r = self.in_op(e, x, y);
            if op == a::BinOp::In || r.is_never() {
                return r;
            }
            let o = self.read(&r);
            return self.v_rv(Rvalue::UnOp(UnOp::Not, o), rt);
        }
        let bop = match op {
            a::BinOp::Add => BinOp::Add,
            a::BinOp::Sub => BinOp::Sub,
            a::BinOp::Mul => BinOp::Mul,
            a::BinOp::Div => BinOp::Div,
            a::BinOp::Rem => BinOp::Rem,
            a::BinOp::BitAnd => BinOp::BitAnd,
            a::BinOp::BitOr => BinOp::BitOr,
            a::BinOp::BitXor => BinOp::BitXor,
            a::BinOp::Shl => BinOp::Shl,
            a::BinOp::Shr => BinOp::Shr,
            _ => unreachable!("handled above"),
        };
        self.arith(e.span, bop, x, y, rt)
    }

    fn is_none(&mut self, x: &'p a::Expr, want: bool, rt: CTy) -> V {
        let v = self.expr(x);
        if v.is_never() {
            return v;
        }
        let pl = self.to_place(v);
        let it = self.l.int_t();
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(pl));
        let zero = Operand::Const(Const::Int(0, IntK::Int), it);
        let op = if want { BinOp::Eq } else { BinOp::Ne };
        self.v_rv(Rvalue::BinOp(op, Operand::Copy(Place::local(d)), zero), rt)
    }

    /// `x in y`. For a range, compares with the bounds. For a collection or string,
    /// calls `T.contains` with the element glue of `y`.
    fn in_op(&mut self, e: &'p a::Expr, x: V, y: V) -> V {
        let (t, proj) = self.index_base(y.cty);
        let yp = self.to_place(y);
        let yp = Place {
            proj: yp.proj.iter().cloned().chain(proj).collect(),
            ..yp
        };
        let ct = self.l.ct(t).clone();
        let bt = self.l.bool_t();
        if let CT::Range(et) = ct {
            let x = self.coerce(x, et);
            let xp = self.to_place(x);
            let r = self.plain(bt);
            let lo = self.v_place(yp.field(0), false, et);
            let xv = self.v_place(xp.clone(), false, et);
            let c = self.compare(e, BinOp::Le, lo, xv, BOOL);
            let c = self.read(&c);
            let upper = self.new_block();
            let no = self.new_block();
            let incl = self.new_block();
            let excl = self.new_block();
            let join = self.new_block();
            self.term(Terminator::Branch(c, upper, no));
            self.switch_to(no);
            self.assign(
                Place::local(r),
                Rvalue::Use(Operand::Const(Const::Bool(false), bt)),
            );
            self.goto(join);
            self.switch_to(upper);
            self.term(Terminator::Branch(Operand::Copy(yp.field(2)), incl, excl));
            for (b, op) in [(incl, BinOp::Le), (excl, BinOp::Lt)] {
                self.switch_to(b);
                let xv = self.v_place(xp.clone(), false, et);
                let hi = self.v_place(yp.field(1), false, et);
                let c = self.compare(e, op, xv, hi, BOOL);
                let c = self.read(&c);
                self.assign(Place::local(r), Rvalue::Use(c));
                self.goto(join);
            }
            self.switch_to(join);
            return self.v_place(Place::local(r), false, BOOL);
        }
        // Type arguments: those of the collection, or the string type and the type of
        // what we're looking for.
        let yz = self.zty(t);
        let (kind, el, tys) = match ct {
            CT::List(el) => ("list", el, vec![self.zty(el)]),
            CT::Array(el, _) => ("array", el, vec![]),
            CT::Set(el) => ("set", el, vec![self.zty(el)]),
            CT::Map(k, v) => ("map", k, vec![self.zty(k), self.zty(v)]),
            CT::Str => ("str", x.cty, vec![yz, x.ty]),
            _ => {
                let n = self.l.said_name(t);
                return self.unsupported(&format!("`in` on `{n}`"), e);
            }
        };
        let x = if kind == "str" { x } else { self.coerce(x, el) };
        if kind == "array" {
            let y = self.v_place(yp, false, t);
            return self.array_has(y, x);
        }
        let yr = self.ref_of(yp, yz, false);
        let xr = if kind == "str" {
            self.read(&x)
        } else {
            self.borrow(x.clone(), false)
        };
        let r = self.intr(&format!("{kind}.contains"), tys, vec![yr, xr], bt);
        self.v_place(Place::local(r), false, BOOL)
    }

    /// Arithmetic on integers, floats, units and strings, including its checks.
    pub fn arith(&mut self, sp: Span, op: BinOp, x: V, y: V, rt: CTy) -> V {
        let xt = self.l.m.ty(x.ty).clone();
        let yt = self.l.m.ty(y.ty).clone();
        let loc = self.loc(sp);
        match (&xt, &yt) {
            (Ty::Str, Ty::Str) => {
                let s = self.l.str_t();
                let (a, b) = (self.read(&x), self.read(&y));
                let r = self.intr("str.concat", vec![], vec![a, b], s);
                self.v_place(Place::local(r), true, rt)
            }
            (Ty::F64 | Ty::F32, _) => {
                let (a, b) = (self.read(&x), self.read(&y));
                self.v_rv(Rvalue::BinOp(op, a, b), rt)
            }
            (Ty::Int(k), Ty::Int(_)) => {
                let k = *k;
                let (a, b) = (self.read(&x), self.read(&y));
                self.int_arith(sp, op, a, b, k, x.ty, rt, loc)
            }
            (Ty::Duration | Ty::Size, Ty::Duration | Ty::Size) => {
                let (a, b) = (self.read(&x), self.read(&y));
                if matches!(op, BinOp::Div | BinOp::Rem) {
                    self.div_zero_check(b.clone(), x.ty, loc.clone());
                }
                if op == BinOp::Div {
                    // `unit / unit` gives an `int`.
                    let it = self.l.int_t();
                    let ac = self.cast(a, it);
                    let bc = self.cast(b, it);
                    return self.checked(sp, BinOp::Div, ac, bc, rt);
                }
                self.checked(sp, op, a, b, rt)
            }
            (Ty::Duration | Ty::Size, Ty::Int(_)) | (Ty::Int(_), Ty::Duration | Ty::Size) => {
                let (unit, n) = if matches!(xt, Ty::Int(_)) {
                    (y, x)
                } else {
                    (x, y)
                };
                let ut = unit.ty;
                let a = self.read(&unit);
                let b = self.read(&n);
                let b = self.cast_checked(b, n.ty, ut);
                if op == BinOp::Div {
                    self.div_zero_check(b.clone(), ut, loc);
                }
                self.checked(sp, op, a, b, rt)
            }
            _ => {
                let (a, b) = (self.l.m.ty_name(x.ty), self.l.m.ty_name(y.ty));
                self.l.err(format!(
                    "unsupported: `{}` on {a} and {b} at {loc}",
                    op.name()
                ));
                self.v_never(rt)
            }
        }
    }

    pub fn cast(&mut self, o: Operand, to: TyId) -> Operand {
        let t = self.plain(to);
        self.assign(Place::local(t), Rvalue::Cast(o, to));
        Operand::Copy(Place::local(t))
    }

    /// Converts an `int` to a unit's count, panicking if it doesn't fit.
    fn cast_checked(&mut self, o: Operand, from: TyId, to: TyId) -> Operand {
        let it = self.l.int_t();
        if from == it {
            return self.cast(o, to);
        }
        let o = self.cast(o, it);
        self.cast(o, to)
    }

    fn div_zero_check(&mut self, b: Operand, t: TyId, loc: String) {
        let zero = match self.l.m.ty(t) {
            Ty::Int(k) => Const::Int(0, *k),
            Ty::Duration => Const::Duration(0),
            Ty::Size => Const::Size(0),
            _ => Const::Int(0, IntK::Int),
        };
        let z = self.bin(BinOp::Eq, b, Operand::Const(zero, t));
        self.panic_if(z, "division by zero", loc);
    }

    #[allow(clippy::too_many_arguments)]
    fn int_arith(
        &mut self,
        sp: Span,
        op: BinOp,
        a: Operand,
        b: Operand,
        k: IntK,
        zt: TyId,
        rt: CTy,
        loc: String,
    ) -> V {
        // With a constant on the right, we know the outcome of the checks already.
        let known = match &b {
            Operand::Const(Const::Int(n, _), _) => Some(*n),
            _ => None,
        };
        match op {
            BinOp::Add | BinOp::Sub | BinOp::Mul => self.checked(sp, op, a, b, rt),
            BinOp::Div | BinOp::Rem if known.is_some_and(|n| n > 0) => {
                self.v_rv(Rvalue::BinOp(op, a, b), rt)
            }
            BinOp::Shl | BinOp::Shr if known.is_some_and(|n| 0 <= n && n < k.bits() as i128) => {
                if op == BinOp::Shl {
                    self.checked(sp, op, a, b, rt)
                } else {
                    self.v_rv(Rvalue::BinOp(op, a, b), rt)
                }
            }
            BinOp::Div | BinOp::Rem => {
                self.div_zero_check(b.clone(), zt, loc);
                self.checked(sp, op, a, b, rt)
            }
            BinOp::Shl | BinOp::Shr => {
                // The shift count has to be in `0 ..< bits`.
                let neg = self.bin(BinOp::Lt, b.clone(), Operand::Const(Const::Int(0, k), zt));
                self.panic_if(neg, "integer overflow", loc.clone());
                let big = self.bin(
                    BinOp::Ge,
                    b.clone(),
                    Operand::Const(Const::Int(k.bits() as i128, k), zt),
                );
                self.panic_if(big, "integer overflow", loc);
                if op == BinOp::Shl {
                    self.checked(sp, op, a, b, rt)
                } else {
                    self.v_rv(Rvalue::BinOp(op, a, b), rt)
                }
            }
            _ => self.v_rv(Rvalue::BinOp(op, a, b), rt),
        }
    }

    /// `==`, `<` and so on: directly for scalars, through glue for other types.
    pub(crate) fn compare(&mut self, e: &a::Expr, op: BinOp, x: V, y: V, rt: CTy) -> V {
        let zt = self.l.m.ty(x.ty);
        let scalar = crate::glue::is_scalar(zt) && !matches!(zt, Ty::Void);
        if scalar {
            let (a, b) = (self.read(&x), self.read(&y));
            return self.v_rv(Rvalue::BinOp(op, a, b), rt);
        }
        let t = x.ty;
        let i = self.l.int_t();
        let (a, b) = (self.borrow(x, false), self.borrow(y, false));
        if matches!(op, BinOp::Eq | BinOp::Ne) {
            let g = self.l.glue(t, GlueKind::Eq);
            let bt = self.l.bool_t();
            let r = self.plain(bt);
            self.call(Callee::Func(g), vec![a, b], Place::local(r), false);
            if op == BinOp::Eq {
                return self.v_place(Place::local(r), true, rt);
            }
            return self.v_rv(Rvalue::UnOp(UnOp::Not, Operand::Copy(Place::local(r))), rt);
        }
        let _ = e;
        let g = self.l.glue(t, GlueKind::Cmp);
        let r = self.plain(i);
        self.call(Callee::Func(g), vec![a, b], Place::local(r), false);
        self.v_rv(
            Rvalue::BinOp(
                op,
                Operand::Copy(Place::local(r)),
                Operand::Const(Const::Int(0, IntK::Int), i),
            ),
            rt,
        )
    }

    /// Whether the float `x` sorts before `y` in the order of `compare`, where NaNs are
    /// equal to each other and come after all numbers. Plain `not (x >= y)` is wrong
    /// only if `x` is a NaN.
    pub(crate) fn float_before(&mut self, x: Operand, y: Operand) -> Operand {
        let bt = self.l.bool_t();
        let ge = self.bin(BinOp::Ge, x.clone(), y);
        let not = self.plain(bt);
        self.assign(Place::local(not), Rvalue::UnOp(UnOp::Not, ge));
        let number = self.bin(BinOp::Eq, x.clone(), x);
        self.bin(BinOp::BitAnd, Operand::Copy(Place::local(not)), number)
    }

    fn short_circuit(&mut self, and: bool, lhs: &'p a::Expr, rhs: &'p a::Expr, rt: CTy) -> V {
        let bt = self.l.bool_t();
        let r = self.plain(bt);
        let x = self.expr(lhs);
        if x.is_never() {
            return x;
        }
        let c = self.read(&x);
        let right = self.new_block();
        let short = self.new_block();
        let join = self.new_block();
        if and {
            self.term(Terminator::Branch(c, right, short));
        } else {
            self.term(Terminator::Branch(c, short, right));
        }
        self.switch_to(short);
        self.assign(
            Place::local(r),
            Rvalue::Use(Operand::Const(Const::Bool(!and), bt)),
        );
        self.goto(join);
        self.switch_to(right);
        self.push_scope(ScopeK::Temps);
        let y = self.expr(rhs);
        if !y.is_never() {
            let o = self.read(&y);
            self.assign(Place::local(r), Rvalue::Use(o));
        }
        self.pop_scope();
        self.goto(join);
        self.switch_to(join);
        self.v_place(Place::local(r), false, rt)
    }

    // ---- control

    fn if_expr(
        &mut self,
        e: &'p a::Expr,
        cond: &'p a::Expr,
        then: &'p a::Block,
        els: Option<&'p a::Expr>,
        rt: CTy,
    ) -> V {
        let c = self.expr(cond);
        if c.is_never() {
            return self.v_never(rt);
        }
        // The condition is on a value parameter, and the other branch may make no sense
        // for these arguments.
        let known = match c.k {
            VK::Const(Const::Bool(b)) => Some(b),
            _ => None,
        };
        let co = self.read(&c);
        let mut s = self.sel_start(e, rt);
        let has_value = s.r.is_some();
        let tb = self.new_block();
        let eb = self.new_block();
        let join = self.new_block();
        self.term(match known {
            Some(b) => Terminator::Goto(if b { tb } else { eb }),
            None => Terminator::Branch(co, tb, eb),
        });
        if known != Some(false) {
            self.switch_to(tb);
            let v = self.block_in(then, if has_value { rt } else { VOID }, s.home);
            if has_value {
                self.sel_put(&mut s, v);
            }
            self.goto(join);
        }
        if known == Some(true) {
            self.switch_to(join);
            return self.sel_end(s);
        }
        self.switch_to(eb);
        if let Some(x) = els {
            self.push_scope(ScopeK::Temps);
            let v = self.expr(x);
            if has_value {
                self.sel_put(&mut s, v);
            }
            self.pop_scope();
        }
        self.goto(join);
        self.switch_to(join);
        self.sel_end(s)
    }
}
