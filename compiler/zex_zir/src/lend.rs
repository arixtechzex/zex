//! Lending calls (spec §18.1), in a `with` or used directly in an
//! expression. The code that uses the lent value is lowered in place as a
//! region and becomes the body that the lending function calls at its
//! `yield` (region.rs).

use zex_check::types::{Ty as CT, TyId as CTy};
use zex_own::LendStep;
use zex_syntax::ast as a;
use zex_syntax::ast::ExprKind as E;
use zex_syntax::ast::Mode;
use zex_syntax::ast::StmtKind as S;

use crate::expr::{V, VK};
use crate::fx::*;
use crate::ir::*;
use crate::lw::{Frame, Gen};
use crate::region::{Pending, RegionK};

/// Outcome of a call of type `Lend<T> ! E`. The code after it is lowered twice,
/// once for each outcome.
#[derive(Clone, Debug)]
pub enum Lent {
    /// The lent value.
    Ok(V),
    /// The error, which we own.
    Err(V),
}

/// Where the loans of lending calls end (`holders.rs` in zex_own).
#[derive(Clone, Copy)]
pub enum Holder<'p> {
    E(&'p a::Expr),
    S(&'p a::Stmt),
}

impl Holder<'_> {
    fn id(&self) -> a::NodeId {
        match self {
            Holder::E(e) => e.id,
            Holder::S(s) => s.id,
        }
    }
}

/// A lending call that has been started.
struct Started {
    region: Option<usize>,
    item: V,
    /// For `Lend<T> ! E`, the block where execution continues if the call failed, and
    /// the type of the error.
    err: Option<(BlockId, CTy)>,
}

impl<'a, 'p> Fx<'a, 'p> {
    // ---- yield

    /// The operand to pass for a generator's item.
    pub fn item_op(&mut self, g: Gen, v: V) -> Operand {
        let zt = self.zty(g.item);
        match g.mode {
            ItemMode::Own => {
                let v = self.coerce(v, g.item);
                let v = self.own_value(v);
                self.take(v)
            }
            ItemMode::Mut => {
                let pl = self.to_place(v);
                self.ref_of(pl, zt, true)
            }
            ItemMode::Read => {
                let v = self.coerce(v, g.item);
                if self.l.item_ty(g) == zt {
                    self.read(&v)
                } else {
                    self.borrow(v, false)
                }
            }
        }
    }

    /// Passes an item to the continuation `k`. If that returns a code other than 0,
    /// stores it in `stop` and leaves through exit `x`.
    pub fn give(&mut self, k: Place, g: Gen, item: Operand, stop: LocalId, x: Exit) {
        let kt = self.l.k_ty(g);
        let kr = self.ref_of(k, kt, false);
        let i = self.l.i32_t();
        let c = self.plain(i);
        self.call(Callee::Value, vec![kr, item], Place::local(c), false);
        let co = Operand::Copy(Place::local(c));
        let zero = Operand::Const(Const::Int(0, IntK::I32), i);
        let z = self.bin(BinOp::Eq, co.clone(), zero);
        let (go, out) = (self.new_block(), self.new_block());
        self.term(Terminator::Branch(z, go, out));
        self.switch_to(out);
        self.assign(Place::local(stop), Rvalue::Use(co));
        self.do_exit(x);
        self.switch_to(go);
    }

    /// `yield`, `yield x`, `yield mut x`, `yield own x`.
    pub fn yield_stmt(&mut self, val: Option<&'p a::Value>, sp: zex_syntax::span::Span) {
        let Some(gc) = self.gen.clone() else {
            let loc = self.loc(sp);
            self.l.err(format!("`yield` outside a generator at {loc}"));
            return;
        };
        let g = gc.g;
        let v = match val {
            None => self.v_void(),
            Some(val) if g.mode == ItemMode::Mut => {
                let Some(pl) = self.place_expr(&val.expr) else {
                    return;
                };
                self.v_place(pl, false, g.item)
            }
            Some(val) => {
                let v = self.expr(&val.expr);
                if v.is_never() {
                    return;
                }
                v
            }
        };
        let o = self.item_op(g, v);
        self.push_scope(ScopeK::Temps);
        if let (Some(&to), Some(steady)) = (self.outside.first(), self.steady) {
            // The body belongs to the caller, and so does whatever it allocates (spec
            // §21.2). So run it with the allocator that was current when this
            // function was called.
            let t = self.l.result_of("block.step_out");
            let args = [to, steady].map(|l| Operand::Copy(Place::local(l)));
            let was = self.intr("block.step_out", vec![], args.to_vec(), t);
            self.add_item(ItemK::Intr(
                "block.step_back",
                Place::local(was),
                t,
                Vec::new(),
            ));
        }
        self.give(gc.k, g, o, gc.stop, Exit::GenStop);
        self.pop_scope();
    }

    // ---- calls

    /// Lowers the receiver and arguments of the generator or lending call `c` but
    /// doesn't emit the call. Lending from a `Cell` yields its place instead.
    pub fn gen_call(&mut self, c: &'p a::Expr) -> Result<Pending, V> {
        let Some(kept) = self.run_early(c.id) else {
            let t = self.ety(c);
            return Err(self.v_never(t));
        };
        let saved = self.gen_want.replace(c.id);
        let held = self.pending.take();
        let v = match &c.kind {
            E::Call { callee, args } => {
                let rt = self.raw_ety(c);
                self.call_expr(c, callee, args, rt)
            }
            E::Index { base, index } if self.l.p.lend.index_calls.contains_key(&c.id) => {
                self.index_call(c, base, &index.expr)
            }
            _ => self.unsupported("a lending call that is not a call", c),
        };
        self.gen_want = saved;
        self.drop_early(kept);
        match std::mem::replace(&mut self.pending, held) {
            Some(p) => Ok(p),
            None => Err(v),
        }
    }

    /// `a[i]` on a user type: calls `at` or `at_mut` (spec §26), left in `pending`. An
    /// open range starts at 0 and ends at `a.len()`.
    fn index_call(&mut self, e: &'p a::Expr, base: &'p a::Expr, index: &'p a::Expr) -> V {
        let p = self.l.p;
        let ic = p.lend.index_calls[&e.id].clone();
        let mt = p.lend.lend_calls.get(&e.id) == Some(&Mode::Mut);
        let open = matches!(&index.kind, E::Range { lo, hi, .. } if lo.is_none() || hi.is_none());
        // Don't borrow the receiver as `mut` until the index has been computed.
        let early = if mt && !open {
            let v = self.expr(index);
            if v.is_never() {
                return v;
            }
            Some(self.early_key(v, ic.method))
        } else {
            None
        };
        let me = if mt {
            let Some(pl) = self.place_expr(base) else {
                return self.unsupported("an index target", e);
            };
            let bt = self.ety(base);
            self.v_place(pl, false, bt)
        } else {
            let v = self.expr(base);
            if v.is_never() {
                return v;
            }
            v
        };
        let me = self.recv_decay(me, "at");
        let CT::Adt(d, targs) = self.l.ct(me.cty).clone() else {
            return self.unsupported("an index call on something not a type", e);
        };
        // Through a bound, the checker only knows the interface's method.
        let name = &p.def(ic.method).name;
        let own = p.type_info.get(&d).and_then(|ti| ti.methods.get(name));
        let method = own.copied().unwrap_or(ic.method);
        let of_len = self.l.subs_for(d, &targs);
        let (subs, self_ty) = self.l.of_type(method, d, &targs, me.cty);
        let fr = Frame {
            subs: subs.iter().copied().collect(),
            self_ty,
        };
        let sig = self.l.sig(method, &fr);
        let (Some(g), [(_, st), (im, it)]) = (sig.gen, sig.params.as_slice()) else {
            return self.unsupported("an index method of this form", e);
        };
        let (st, im, it) = (*st, *im, *it);
        let iv = match early {
            Some(v) => v,
            None if open => match self.open_range(index, it, ic.len, &me, &of_len) {
                Some(v) => v,
                None => return self.v_never(it),
            },
            None => {
                let v = self.expr(index);
                if v.is_never() {
                    return v;
                }
                v
            }
        };
        let mp = self.to_place(me);
        let sz = self.zty(st);
        let self_op = if !mt && self.l.pass_ty(Mode::Read, st) == sz {
            Operand::Copy(mp)
        } else {
            self.ref_of(mp, sz, mt)
        };
        let iv = self.coerce(iv, it);
        let io = if im == Mode::Own {
            self.take(iv)
        } else if self.l.pass_ty(Mode::Read, it) == iv.ty {
            self.read(&iv)
        } else {
            self.borrow(iv, false)
        };
        let mut args = vec![self_op, io];
        self.args_where(method, &fr, &sig.params, &mut args, e.span);
        let f = self.l.inst(method, subs, self_ty);
        self.pending = Some(self.pending(Callee::Func(f), args, g));
        self.v_void()
    }

    /// The key of `a[k] = …`, evaluated before the receiver is borrowed. If the method
    /// only reads the key and it's in a place we don't own (`w.keys`), we borrow it
    /// there instead of moving it. The key stays where it was, and thanks to the
    /// borrow, evaluating the receiver can't change it before the call. Any other key
    /// goes to a temporary.
    fn early_key(&mut self, v: V, method: zex_check::types::DefId) -> V {
        let read = self
            .l
            .p
            .fn_sigs
            .get(&method)
            .and_then(|s| s.params.first())
            .is_some_and(|pi| pi.mode == Mode::Read);
        match &v.k {
            VK::Place(pl, false) if read && !self.l.is_copy(v.cty) => {
                let pt = self.l.m.intern(Ty::Ptr(v.ty, false));
                let r = self.plain(pt);
                self.assign(Place::local(r), Rvalue::Ref(pl.clone(), false));
                self.v_place(Place::local(r).deref(), false, v.cty)
            }
            _ => self.own_temp(v),
        }
    }

    /// Creates the range `lo..hi` of type `rt`, filling in missing ends.
    fn open_range(
        &mut self,
        index: &'p a::Expr,
        rt: CTy,
        len: Option<zex_check::types::DefId>,
        me: &V,
        subs: &crate::lw::Subs,
    ) -> Option<V> {
        let E::Range { lo, hi, inclusive } = &index.kind else {
            return None;
        };
        let et = match self.l.ct(rt) {
            CT::Range(t) => *t,
            _ => zex_check::types::INT,
        };
        let lv = match lo {
            Some(x) => {
                let v = self.expr(x);
                if v.is_never() {
                    return None;
                }
                let v = self.coerce(v, et);
                self.own_temp(v)
            }
            None => {
                let c = self.num_const(0, et);
                self.v_const(c, et)
            }
        };
        let hv = match (hi, len) {
            (Some(x), _) => {
                let v = self.expr(x);
                if v.is_never() {
                    return None;
                }
                self.coerce(v, et)
            }
            (None, Some(d)) => {
                let f = self.l.inst(d, subs.clone(), None);
                let mz = me.ty;
                let mp = self.to_place(me.clone());
                let mo = if self.l.pass_ty(Mode::Read, me.cty) == mz {
                    Operand::Copy(mp)
                } else {
                    self.ref_of(mp, mz, false)
                };
                let it = self.l.int_t();
                let r = self.plain(it);
                self.call(Callee::Func(f), vec![mo], Place::local(r), false);
                self.v_place(Place::local(r), false, zex_check::types::INT)
            }
            (None, None) => {
                self.l.err("unsupported: an open range without `len`");
                return None;
            }
        };
        let (a, b) = (self.read(&lv), self.read(&hv));
        let bt = self.l.bool_t();
        let inc = Operand::Const(Const::Bool(*inclusive && hi.is_some()), bt);
        Some(self.v_rv(Rvalue::Aggregate(AggKind::Range, vec![a, b, inc]), rt))
    }

    /// Starts the lending call `c`. Code lowered after this runs while the loan lasts.
    /// `None` if evaluating the arguments never completes.
    fn start_lend(&mut self, c: &'p a::Expr) -> Option<Started> {
        let pd = match self.gen_call(c) {
            Ok(p) => p,
            Err(v) if v.is_never() => return None,
            Err(v) => {
                return Some(Started {
                    region: None,
                    item: v,
                    err: None,
                })
            }
        };
        let g = pd.gen;
        let it = self.l.item_ty(g);
        let ez = g.err.map(|e| self.zty(e));
        let (r, item) = self.open_region(RegionK::Lend, pd.callee, pd.args, it, false, ez);
        let item = self.v_place(Place::local(item).deref(), false, g.item);
        let err = match (self.regions[r].err_b, g.err) {
            (Some(b), Some(e)) => Some((b, e)),
            _ => None,
        };
        Some(Started {
            region: Some(r),
            item,
            err,
        })
    }

    /// The error of a lending call that failed before lending anything. Use this at the
    /// start of its error block.
    fn lend_error(&mut self, r: usize, et: CTy) -> V {
        let code = self.regions[r].code;
        let src = Place::local(code).with(Proj::Variant(1)).field(0);
        let zt = self.zty(et);
        if !self.l.m.needs_drop(zt) {
            return self.v_place(src, false, et);
        }
        let t = self.temp(zt);
        self.assign(Place::local(t), Rvalue::Use(Operand::Move(src)));
        self.push(Stmt::Forget(code));
        self.v_place(Place::local(t), true, et)
    }

    // ---- with

    /// `with x = call { body }`.
    pub fn with_expr(
        &mut self,
        e: &'p a::Expr,
        named: bool,
        x: &'p a::Expr,
        body: &'p a::Block,
        rt: CTy,
    ) -> V {
        let (call, tried) = match &x.kind {
            E::Try(i) => (&**i, true),
            _ => (x, false),
        };
        let mut zt = self.zty(rt);
        let has = !matches!(self.l.m.ty(zt), Ty::Void | Ty::Never);
        // If the body ends in a value that nobody uses, it's a temporary of the `with`
        // statement (spec §16.1). It's dropped only after the loan has ended, so its
        // `drop` may borrow the same thing again.
        let mut unused = None;
        if !has {
            let mut tail = Vec::new();
            crate::sel::last(body, &mut tail);
            if let Some(&x) = tail.first() {
                let xt = self.ety(x);
                let xz = self.zty(xt);
                if self.l.m.needs_drop(xz) {
                    (unused, zt) = (Some(xt), xz);
                }
            }
        }
        let out = (has || unused.is_some()).then(|| self.temp(zt));
        let vt = unused.unwrap_or(rt);
        self.push_scope(ScopeK::Temps);
        let calls = &self.l.p.calls;
        let alloc = self.l.regions
            && calls
                .get(&call.id)
                .is_some_and(|c| crate::lw::is_allocator(self.l.p, &c.kind));
        let outside = alloc.then(|| {
            let rec = self.l.record_t();
            if self.gen.is_some() && self.steady.is_none() {
                self.steady = Some(self.intr("block.steady", vec![], vec![], rec));
            }
            self.intr("block.current", vec![], vec![], rec)
        });
        let Some(st) = self.start_lend(call) else {
            self.pop_scope();
            return self.v_never(rt);
        };
        self.outside.extend(outside);
        if named {
            let pl = self.to_place(st.item.clone());
            self.vars.insert(e.id, pl);
            self.var_cty.insert(e.id, st.item.cty);
        }
        let v = self.block_value(body, vt);
        if let (Some(r), false) = (out, v.is_never()) {
            let v = self.coerce(v, vt);
            self.store(Place::local(r), v);
            if let Some(l) = outside {
                self.rehome(Place::local(r), Operand::Copy(Place::local(l)));
            }
        }
        if outside.is_some() {
            self.outside.pop();
            if self.outside.is_empty() {
                self.steady = None;
            }
        }
        if let Some(r) = st.region {
            self.close_region(r);
            if let Some((eb, et)) = st.err {
                let join = self.new_block();
                self.goto(join);
                self.switch_to(eb);
                self.push_scope(ScopeK::Temps);
                let ev = self.lend_error(r, et);
                if tried {
                    self.fail_with(ev);
                } else {
                    self.l.err("`with` on a call that can fail, without `try`");
                }
                self.pop_scope();
                self.switch_to(join);
            }
        }
        self.pop_scope();
        match out {
            Some(_) if unused.is_some() => self.v_void(),
            Some(r) => self.v_place(Place::local(r), true, rt),
            None if self.is_never(rt) => {
                self.term(Terminator::Unreachable);
                self.v_never(rt)
            }
            None => self.v_const(Const::Void, rt),
        }
    }

    // ---- holders

    /// The lending calls of `id`, if it's a holder that isn't being lowered already.
    pub fn holder_steps(&self, id: a::NodeId) -> Option<&'p [LendStep]> {
        if self.active.contains(&id) {
            return None;
        }
        self.l.facts.lend_holders.get(&id).map(|v| v.as_slice())
    }

    /// Lowers a holder. Starts its lending calls, each after the parts of
    /// the holder that precede it, runs the holder, then finishes the calls
    /// in reverse order.
    pub fn run_holder(&mut self, h: Holder<'p>, steps: &'p [LendStep]) -> V {
        let x = match h {
            Holder::E(e) => Some(e),
            Holder::S(s) => match &s.kind {
                S::Expr(e) => Some(e),
                S::Let { value, .. } => Some(&value.expr),
                _ => None,
            },
        };
        let rt = match x {
            Some(x) => self.ety(x),
            None => zex_check::types::VOID,
        };
        let zt = self.zty(rt);
        let has = !matches!(self.l.m.ty(zt), Ty::Void | Ty::Never);
        let out = has.then(|| self.temp(zt));
        let id = h.id();
        let mut body = |fx: &mut Self| match (x, h) {
            (Some(x), _) => {
                let v = fx.expr(x);
                if let (Some(r), false) = (out, v.is_never()) {
                    let v = fx.coerce(v, rt);
                    let v = fx.own_value(v);
                    fx.store(Place::local(r), v);
                }
            }
            (None, Holder::S(s)) => {
                fx.stmt_inner(s);
            }
            (None, Holder::E(_)) => {}
        };
        self.holder_step(id, steps, 0, &mut body);
        let v = match out {
            Some(r) => self.v_place(Place::local(r), true, rt),
            None if self.is_never(rt) => {
                if !self.is_dead() {
                    self.term(Terminator::Unreachable);
                }
                self.v_never(rt)
            }
            None => self.v_const(Const::Void, rt),
        };
        if let Holder::S(s) = h {
            if let (S::Let { value, .. }, false) = (&s.kind, v.is_never()) {
                // The name only gets bound after the loans have ended.
                self.cache.insert(value.expr.id, v.clone());
                self.stmt_inner(s);
                self.cache.remove(&value.expr.id);
            }
        }
        v
    }

    /// Starts the lending call of step `i` and all later ones, runs `body` (once for
    /// each outcome of the fallible ones), then ends them.
    pub fn holder_step(
        &mut self,
        id: a::NodeId,
        steps: &'p [LendStep],
        i: usize,
        body: &mut dyn FnMut(&mut Self),
    ) {
        let Some(step) = steps.get(i) else {
            self.active.insert(id);
            self.push_scope(ScopeK::Temps);
            body(self);
            self.pop_scope();
            self.active.remove(&id);
            return;
        };
        self.push_scope(ScopeK::Temps);
        let Some(kept) = self.run_parts(&step.pre) else {
            self.pop_scope();
            return;
        };
        let started = match self.l.exprs.get(&step.call).copied() {
            Some(c) => self.start_lend(c),
            None => {
                self.l.err("internal: a lending call that was not found");
                None
            }
        };
        let Some(st) = started else {
            self.drop_early(kept);
            self.pop_scope();
            return;
        };
        if st.err.is_some() {
            self.lent.insert(step.call, Lent::Ok(st.item));
        } else {
            self.cache.insert(step.call, st.item);
        }
        self.holder_step(id, steps, i + 1, body);
        if let Some(r) = st.region {
            self.close_region(r);
            if let Some((eb, et)) = st.err {
                let join = self.new_block();
                self.goto(join);
                self.switch_to(eb);
                self.push_scope(ScopeK::Temps);
                let ev = self.lend_error(r, et);
                self.lent.insert(step.call, Lent::Err(ev));
                self.holder_step(id, steps, i + 1, body);
                self.pop_scope();
                self.goto(join);
                self.switch_to(join);
            }
        }
        self.lent.remove(&step.call);
        self.cache.remove(&step.call);
        self.drop_early(kept);
        self.pop_scope();
    }

    /// The result of a fallible lending call with a known outcome: `ok` with a
    /// read-only bitwise copy of the lent value, or `err`.
    pub fn lent_value(&mut self, l: Lent, rt: CTy) -> V {
        let zt = self.zty(rt);
        match l {
            Lent::Ok(v) if self.l.is_copy(v.cty) => {
                let o = self.take(v);
                self.v_rv(Rvalue::Aggregate(AggKind::Res(false), vec![o]), rt)
            }
            Lent::Ok(v) => {
                let o = match v.k {
                    VK::Place(p, _) => Operand::Copy(p),
                    VK::Const(c) => Operand::Const(c, v.ty),
                    VK::Never => return self.v_never(rt),
                };
                let t = self.plain(zt);
                self.assign(
                    Place::local(t),
                    Rvalue::Aggregate(AggKind::Res(false), vec![o]),
                );
                self.v_place(Place::local(t), false, rt)
            }
            Lent::Err(v) => {
                let o = self.take(v);
                self.v_rv(Rvalue::Aggregate(AggKind::Res(true), vec![o]), rt)
            }
        }
    }

    /// Makes sure we own the value. If its type moves and we only have a borrow, it
    /// gets cloned (spec §14: `T: Clone`).
    pub fn own_value(&mut self, v: V) -> V {
        let owned = matches!(v.k, VK::Place(_, true) | VK::Const(_) | VK::Never);
        if owned || !self.l.m.needs_drop(v.ty) || self.l.is_copy(v.cty) {
            return v;
        }
        let (t, ct) = (v.ty, v.cty);
        let a = self.borrow(v, false);
        let g = self.l.glue(t, GlueKind::Clone);
        let r = self.temp(t);
        self.call(Callee::Func(g), vec![a], Place::local(r), false);
        if self.l.regions {
            self.rehome_clone(Place::local(r));
        }
        self.v_place(Place::local(r), true, ct)
    }

    /// Moves the value at `p` to the current allocator. The strings in a clone have to
    /// be there too (spec §21.3).
    pub fn rehome_clone(&mut self, p: Place) {
        let rec = self.l.record_t();
        let to = self.intr("block.current", vec![], vec![], rec);
        self.rehome(p, Operand::Copy(Place::local(to)));
    }
}
