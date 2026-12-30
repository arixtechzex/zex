//! Lowers blocks, statements and loops.

use zex_check::program::{DefKind, Res};
use zex_check::types::{Ty as CT, TyId as CTy, VOID};
use zex_syntax::ast as a;
use zex_syntax::ast::ExprKind as E;
use zex_syntax::ast::StmtKind as S;
use zex_syntax::span::Span;

use crate::expr::{V, VK};
use crate::fx::*;
use crate::ir::*;

/// How to advance in a loop over a collection.
pub(crate) struct Walk {
    /// The index or entry number
    pub i: LocalId,
    /// Either the length of a list or array, or the library function that finds the
    /// next entry, with its type arguments
    end: Result<LocalId, (&'static str, Vec<TyId>)>,
}

impl<'a, 'p> Fx<'a, 'p> {
    /// The value of a block, as type `rt` (`void` if nobody uses it).
    pub fn block_value(&mut self, b: &'p a::Block, rt: CTy) -> V {
        self.block_in(b, rt, self.scopes.len().saturating_sub(1))
    }

    /// Lowers a block. If its value is a new one, it belongs to the scope `home`.
    pub fn block_in(&mut self, b: &'p a::Block, rt: CTy, home: usize) -> V {
        let mut sel = self.sel_in(home, rt);
        // A last value that nobody uses is dropped with its statement, since the block may
        // be a loop body that runs again.
        if sel.r.is_some() {
            let mut tail = Vec::new();
            crate::sel::last(b, &mut tail);
            for x in tail {
                self.sel_home(x, home);
            }
        }
        self.push_scope(ScopeK::Block);
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            self.push_scope(ScopeK::Temps);
            let v = self.stmt(s);
            if i + 1 == n && sel.r.is_some() {
                // A last statement without a value yields `void`, or
                // `ok` for `: ! E`.
                let v = match v {
                    Some(v) => v,
                    None if self.is_dead() => self.v_never(rt),
                    None => self.v_void(),
                };
                self.sel_put(&mut sel, v);
            }
            self.pop_scope();
            if self.is_dead() {
                break;
            }
            if self.never_bound(s) {
                self.pop_scope();
                return self.v_never(rt);
            }
        }
        if n == 0 && sel.r.is_some() {
            let v = self.v_void();
            self.sel_put(&mut sel, v);
        }
        self.pop_scope();
        if self.is_dead() {
            return self.v_never(rt);
        }
        self.sel_end(sel)
    }

    /// `group { ... }`, which the parser turns into a block with a variable for the
    /// tasks and the inner block with the value. Once we have the value, wait for the
    /// tasks. If the block is left in any other way, dropping the variable cancels them.
    pub fn group_in(&mut self, e: &'p a::Expr, b: &'p a::Block, rt: CTy, home: usize) -> V {
        let [begin, a::Stmt {
            kind: S::Expr(body),
            ..
        }] = &b.stmts[..]
        else {
            return self.unsupported("a group of another form", e);
        };
        let S::Let { pat, .. } = &begin.kind else {
            return self.unsupported("a group without its tasks", e);
        };
        let mut sel = self.sel_in(home, rt);
        self.push_scope(ScopeK::Block);
        self.push_scope(ScopeK::Temps);
        self.stmt(begin);
        self.pop_scope();
        self.push_scope(ScopeK::Temps);
        let v = self.expr(body);
        self.sel_put(&mut sel, v);
        self.pop_scope();
        if self.is_dead() {
            self.pop_scope();
            return self.v_never(rt);
        }
        let Some(place) = self.vars.get(&pat.id).cloned() else {
            return self.unsupported("a group without its tasks", e);
        };
        self.mark(e.span);
        let gt = self.place_ty(&place);
        let g = self.ref_of(place.clone(), gt, true);
        let void = self.l.m.intern(Ty::Void);
        if self.l.p.group_fails.contains(&e.id) {
            let zt = self.zty(rt);
            let Ty::Res(ok, _) = *self.l.m.ty(zt) else {
                return self.unsupported("a group that fails without an error", e);
            };
            let Some(r) = sel.owned() else {
                return self.unsupported("a group that gives a borrowed result", e);
            };
            let r = self.ref_of(Place::local(r), zt, true);
            self.call_named("task.end", &[], vec![g], void);
            // The first field has everything the runtime needs, and doesn't contain a borrow.
            let raw = Operand::Copy(place.field(0));
            self.call_named("task.end_error", &[ok], vec![raw, r], void);
        } else {
            self.call_named("task.end", &[], vec![g], void);
        }
        self.pop_scope();
        if self.is_dead() {
            return self.v_never(rt);
        }
        self.sel_end(sel)
    }

    /// Whether `s`, which we've just lowered, is a `fix` whose value never comes into
    /// existence, as in `fix x = panic("...")`. Then its names aren't bound to
    /// anything, and the rest of the block is unreachable.
    fn never_bound(&mut self, s: &a::Stmt) -> bool {
        let S::Let { pat, .. } = &s.kind else {
            return false;
        };
        let mut ids = Vec::new();
        self.pat_ids(pat, &mut ids);
        ids.iter()
            .any(|id| !self.vars.contains_key(id) && !self.seqs.contains_key(id))
    }

    /// Lowers a statement. Returns the value if it's an expression statement.
    pub fn stmt(&mut self, s: &'p a::Stmt) -> Option<V> {
        self.mark(s.span);
        if let Some(steps) = self.holder_steps(s.id) {
            let v = self.run_holder(crate::lend::Holder::S(s), steps);
            return matches!(s.kind, S::Expr(_)).then_some(v);
        }
        self.stmt_inner(s)
    }

    /// Lowers a statement whose lending calls have already been started.
    pub fn stmt_inner(&mut self, s: &'p a::Stmt) -> Option<V> {
        match &s.kind {
            S::Expr(e) => {
                let v = self.expr(e);
                Some(v)
            }
            S::Let {
                is_var, pat, value, ..
            } => {
                self.let_stmt(*is_var, pat, value, s.span);
                None
            }
            S::Const(c) => {
                // Evaluated where it's used (spec §33.2).
                self.l.local_consts.insert(c.id, c);
                None
            }
            S::ConstAssert(_) => None,
            S::Assign { op, place, value } => {
                if let Some(kept) = self.run_early(s.id) {
                    self.assign_stmt(*op, place, value, s.span);
                    self.drop_early(kept);
                }
                None
            }
            S::Loop { label, kind, body } => {
                let ends =
                    self.loop_stmt(label.as_ref().map(|l| l.name.clone()), kind, body, s.span);
                (!ends).then(|| self.v_never(VOID))
            }
            S::Defer(e) => {
                self.add_defer(e);
                None
            }
            S::Yield(v) => {
                self.yield_stmt(v.as_ref(), s.span);
                None
            }
            _ => {
                let loc = self.loc(s.span);
                self.l.err(format!("unsupported: statement at {loc}"));
                None
            }
        }
    }

    /// Creates a variable `id` with the value `v`.
    pub fn bind_value(&mut self, id: a::NodeId, name: &str, v: V, t: CTy) {
        let v = self.coerce(v, t);
        if self.is_borrowed(&v) {
            // One of several borrows was selected, so make the name stand for its place.
            let pl = self.fixed_place(v);
            self.vars.insert(id, pl);
            self.var_cty.insert(id, t);
            return;
        }
        let zt = self.zty(t);
        let l = self.var_local(zt, name);
        self.store(Place::local(l), v);
        self.vars.insert(id, Place::local(l));
        self.var_cty.insert(id, t);
    }

    /// The place of `v`, unaffected by later changes to an index or pointer
    /// on the path to it.
    pub fn fixed_place(&mut self, v: V) -> Place {
        let ty = v.ty;
        let pl = self.to_place(v);
        if pl.proj.is_empty() {
            return pl;
        }
        match self.ref_of(pl, ty, false) {
            Operand::Copy(p) => p.deref(),
            _ => unreachable!("ref_of gives a copy"),
        }
    }

    fn let_stmt(&mut self, is_var: bool, pat: &'p a::Pattern, value: &'p a::Value, sp: Span) {
        let p = self.l.p;
        let read_borrow = !is_var
            && value.mode != a::UseMode::Own
            && matches!(pat.kind, a::PatKind::Name(_))
            && self.l.facts.kinds.get(&pat.id) == Some(&zex_own::LocalKind::ReadBorrow)
            && self.is_syn_place(&value.expr);
        if read_borrow || (!is_var && value.mode == a::UseMode::Mut) {
            let mutable = !read_borrow;
            // `fix b = mut place` (spec §16.3): `b` is a name for the place.
            let Some(pl) = self.place_expr(&value.expr) else {
                return;
            };
            let t = self.ety(&value.expr);
            let raw = self.raw_ety(&value.expr);
            if self.zty(raw) != self.zty(t) {
                // `fix a: T? = x` borrows `x` as a `T?`.
                let v = self.v_place(pl, false, raw);
                let v = self.coerce(v, t);
                // The conversion may create a new value that needs dropping, such as a `dyn`
                // (or `dyn?`) with a boxed copy of a value that doesn't need it. For the
                // ownership check, the name is a borrow that lasts until the end of the block.
                // So let the name own the value until then, because a temporary would be
                // dropped at the end of the `fix`.
                let made = matches!(v.k, VK::Place(_, true)) && self.l.m.needs_drop(v.ty);
                if let (true, a::PatKind::Name(n)) = (made, &pat.kind) {
                    self.bind_value(pat.id, &n.name, v, t);
                    return;
                }
                let pl = self.to_place(v);
                self.vars.insert(pat.id, pl);
                self.var_cty.insert(pat.id, t);
                return;
            }
            let pl = if pl.proj.is_empty() {
                pl
            } else {
                let zt = self.zty(t);
                let r = self.ref_of(pl, zt, mutable);
                match r {
                    Operand::Copy(p) => p.deref(),
                    _ => unreachable!("ref_of gives a copy"),
                }
            };
            self.vars.insert(pat.id, pl);
            self.var_cty.insert(pat.id, t);
            return;
        }
        let vt = self.ety(&value.expr);
        if matches!(self.l.ct(vt), CT::Seq(..)) {
            self.let_seq(pat.id, &value.expr);
            return;
        }
        // `fix _ = x` doesn't bind anything, so the value of `x` is a temporary of the
        // statement (spec §16.1).
        let named = !matches!(pat.kind, a::PatKind::Wild);
        if named && !is_var && value.mode != a::UseMode::Own {
            let home = self.block_scope();
            self.sel_home(&value.expr, home);
        }
        match &pat.kind {
            a::PatKind::Name(n) if !p.pat_variant.contains_key(&pat.id) => {
                let t = p
                    .local_tys
                    .get(&pat.id)
                    .copied()
                    .map(|t| self.subst(t))
                    .unwrap_or_else(|| self.ety(&value.expr));
                // `[x; n]` is written directly to the variable (`repeat_lit`).
                if matches!(value.expr.kind, a::ExprKind::RepeatList { .. }) {
                    self.fill_into = Some((value.expr.id, n.name.clone(), t));
                }
                let v = self.expr(&value.expr);
                self.fill_into = None;
                let filled = self.filled.take();
                if v.is_never() || self.is_never(v.cty) {
                    return;
                }
                if let Some(r) = filled {
                    if v.cty == t && matches!(&v.k, VK::Place(p, true) if *p == Place::local(r)) {
                        self.vars.insert(pat.id, Place::local(r));
                        self.var_cty.insert(pat.id, t);
                        return;
                    }
                }
                self.bind_value(pat.id, &n.name, v, t);
            }
            a::PatKind::Tuple(_) | a::PatKind::Ctor { .. } => {
                if !is_var && value.mode != a::UseMode::Own && self.is_syn_place(&value.expr) {
                    let mut ids = Vec::new();
                    self.pat_ids(pat, &mut ids);
                    let borrows = ids
                        .iter()
                        .all(|id| self.l.facts.kinds.get(id) != Some(&zex_own::LocalKind::Owner));
                    if borrows {
                        self.let_alias(pat, &value.expr);
                        return;
                    }
                }
                self.let_pattern(pat, &value.expr);
            }
            a::PatKind::Wild => self.expr_discard(&value.expr),
            _ => {
                let loc = self.loc(sp);
                self.l.err(format!("unsupported: `fix` pattern at {loc}"));
            }
        }
    }

    /// Whether `e` is a place in a variable lowered here: the local itself, or a
    /// field or element of it.
    pub(crate) fn is_syn_place(&self, e: &a::Expr) -> bool {
        match &e.kind {
            E::Name(_) | E::SelfValue => match self.l.p.res.get(&e.id) {
                Some(Res::Local(id)) => self.vars.contains_key(id),
                _ => false,
            },
            E::Field { base, .. } | E::Index { base, .. } => self.is_syn_place(base),
            _ => false,
        }
    }

    /// The place that is assigned or borrowed as `mut`.
    pub fn place_expr(&mut self, e: &'p a::Expr) -> Option<Place> {
        let p = self.l.p;
        if let Some(v) = self.cache.get(&e.id).cloned() {
            return Some(self.to_place(v));
        }
        if let E::Try(x) = &e.kind {
            if let Some(crate::lend::Lent::Ok(v)) = self.lent.get(&x.id).cloned() {
                return Some(self.to_place(v));
            }
        }
        match &e.kind {
            E::Name(_) | E::SelfValue => match p.res.get(&e.id) {
                Some(Res::Local(id)) => match self.vars.get(id).cloned() {
                    // If the checker has narrowed the name, it stands for the value inside
                    // `some`, the same as in `name`. Use the type before coercion for
                    // this. With the coerced type (an interface or `T?`), we'd get the
                    // entire optional instead.
                    Some(pl) => {
                        let t = self.raw_ety(e);
                        Some(self.narrow_place(pl, t))
                    }
                    None => {
                        let loc = self.loc(e.span);
                        self.l
                            .err(format!("unsupported: a local defined elsewhere at {loc}"));
                        None
                    }
                },
                Some(Res::Def(d)) if matches!(p.def(*d).kind, DefKind::Static { .. }) => {
                    let g = self.l.global(*d);
                    Some(Place {
                        root: Root::Global(g),
                        proj: Vec::new(),
                    })
                }
                _ => {
                    let loc = self.loc(e.span);
                    self.l.err(format!("unsupported: place at {loc}"));
                    None
                }
            },
            E::Field { base, name } => {
                let bp = self.place_expr(base)?;
                let bt = self.ety(base);
                let bp = self.narrow_place(bp, bt);
                match self.field_proj(bt, &name.name) {
                    Some((proj, _)) => Some(Place {
                        proj: bp.proj.iter().cloned().chain(proj).collect(),
                        ..bp
                    }),
                    None => {
                        let loc = self.loc(e.span);
                        self.l
                            .err(format!("unsupported: field place `{}` at {loc}", name.name));
                        None
                    }
                }
            }
            E::Index { base, index } => {
                if let Some(steps) = self.holder_steps(e.id) {
                    return self.held_index_place(e, base, index, steps);
                }
                let kept = self.run_early(e.id)?;
                let pl = self.index_place(e, base, index);
                self.drop_early(kept);
                pl
            }
            _ => {
                let loc = self.loc(e.span);
                self.l.err(format!("unsupported: place at {loc}"));
                None
            }
        }
    }

    /// `m[k]` as a place if the key `k` is lent (spec §18.1). The loan only lasts for
    /// the lookup. After that, the place is accessed through a pointer to the element,
    /// which doesn't move as long as the map isn't changed.
    fn held_index_place(
        &mut self,
        e: &'p a::Expr,
        base: &'p a::Expr,
        index: &'p a::Value,
        steps: &'p [zex_own::LendStep],
    ) -> Option<Place> {
        let t = self.ety(e);
        let zt = self.zty(t);
        let pt = self.l.m.intern(Ty::Ptr(zt, true));
        let r = self.plain(pt);
        let mut got = false;
        let mut body = |fx: &mut Self| {
            let Some(kept) = fx.run_early(e.id) else {
                return;
            };
            if let Some(pl) = fx.index_place(e, base, index) {
                fx.assign(Place::local(r), Rvalue::Ref(pl, true));
                got = true;
            }
            fx.drop_early(kept);
        };
        self.holder_step(e.id, steps, 0, &mut body);
        got.then(|| Place::local(r).deref())
    }

    /// If the checker has narrowed an optional to `t`, returns the place of the
    /// value inside `some`.
    pub fn narrow_place(&mut self, pl: Place, t: CTy) -> Place {
        let pt = self.place_ty(&pl);
        let zt = self.zty(t);
        if pt == zt {
            return pl;
        }
        match self.l.m.ty(pt).clone() {
            Ty::Opt(x) if x == zt => pl.with(Proj::Variant(1)).field(0),
            _ => pl,
        }
    }

    fn assign_stmt(&mut self, op: a::AssignOp, place: &'p a::Expr, value: &'p a::Value, sp: Span) {
        if let E::Index { base, index } = &place.kind {
            let bt = self.ety(base);
            if self.is_map(bt) {
                let v = self.expr(&value.expr);
                if v.is_never() {
                    return;
                }
                let bop = assign_binop(op);
                match self.holder_steps(place.id) {
                    // The key is lent (spec §18.1) for the duration of the assignment, which
                    // doesn't lower `m[k]` as an expression.
                    Some(steps) => {
                        let mut body =
                            |fx: &mut Self| fx.map_assign(place, base, index, v.clone(), bop, sp);
                        self.holder_step(place.id, steps, 0, &mut body);
                    }
                    None => self.map_assign(place, base, index, v, bop, sp),
                }
                return;
            }
        }
        let Some(pl) = self.place_expr(place) else {
            return;
        };
        let pt = self.ety(place);
        let v = self.expr(&value.expr);
        if v.is_never() {
            return;
        }
        let v = match assign_binop(op) {
            None => self.coerce(v, pt),
            Some(bop) => {
                if let Some(oc) = self.l.p.lend.ops.get(&place.id) {
                    let old = self.v_place(pl.clone(), false, pt);
                    if oc.in_place {
                        // `a += b` through `AddAssign`: the method modifies the target itself, and
                        // there's no condition on it to test.
                        self.user_op(place, &oc.method, old, vec![v], VOID);
                        return;
                    }
                    let r = self.user_op(place, &oc.method, old, vec![v], pt);
                    if r.is_never() {
                        return;
                    }
                    let r = self.assigned(place, &pl, r, sp);
                    self.replace(pl, r);
                    return;
                }
                let old = self.v_place(pl.clone(), false, pt);
                let r = self.arith(sp, bop, old, v, pt);
                if r.is_never() {
                    return;
                }
                r
            }
        };
        let v = self.assigned(place, &pl, v, sp);
        self.replace(pl, v);
    }

    /// `pl = v`. The old value of a variable is dropped after computing the new one,
    /// and that of a field after storing the new one.
    pub fn replace(&mut self, pl: Place, v: V) {
        let zt = self.place_ty(&pl);
        if self.l.m.needs_drop(zt) && pl.as_local().is_some() {
            // A variable may have been moved out of. Drop elaboration decides whether to drop
            // its old value, and adds a flag if necessary.
            let o = self.take(v);
            // `v = own v`
            let o = match o {
                Operand::Move(p) if p.root == pl.root => {
                    let t = self.temp(zt);
                    self.assign(Place::local(t), Rvalue::Use(Operand::Move(p)));
                    Operand::Move(Place::local(t))
                }
                o => o,
            };
            let after = self.new_block();
            // If dropping the old value panics, the variable still gets the new one, because
            // a `defer` may use it.
            let unwind = self.unwind().map(|next| {
                let b = self.new_block();
                self.blocks[b.ix()].cleanup = true;
                self.blocks[b.ix()].stmts = vec![Stmt::Assign(pl.clone(), Rvalue::Use(o.clone()))];
                self.blocks[b.ix()].term = Terminator::Goto(next);
                self.done[b.ix()] = true;
                b
            });
            self.term(Terminator::Drop {
                place: pl.clone(),
                flag: None,
                target: after,
                unwind,
            });
            self.switch_to(after);
            self.assign(pl, Rvalue::Use(o));
        } else if self.l.m.needs_drop(zt) {
            let o = self.take(v);
            let old = self.temp(zt);
            self.assign(Place::local(old), Rvalue::Use(Operand::Move(pl.clone())));
            self.assign(pl, Rvalue::Use(o));
        } else {
            self.store(pl, v);
        }
    }

    // ---- loops

    pub fn new_loop(&mut self, label: Option<String>, brk: BlockId, cont: BlockId) -> u32 {
        let uid = self.next_loop;
        self.next_loop += 1;
        let (brk, cont) = (self.jump_here(brk), self.jump_here(cont));
        self.loops.push(LoopCx {
            label,
            brk,
            cont,
            uid,
        });
        uid
    }

    /// Lowers a loop. Returns `false` if it has no `break`, so the code after it is unreachable.
    fn loop_stmt(
        &mut self,
        label: Option<String>,
        kind: &'p a::LoopKind,
        body: &'p a::Block,
        sp: Span,
    ) -> bool {
        match kind {
            a::LoopKind::Infinite => {
                let head = self.new_block();
                let brk = self.new_block();
                self.goto(head);
                self.switch_to(head);
                self.new_loop(label, brk, head);
                let v = self.block_value(body, VOID);
                self.discard(v);
                self.goto(head);
                self.loops.pop();
                let used = self
                    .blocks
                    .iter()
                    .zip(&self.done)
                    .any(|(b, d)| *d && b.term.successors().contains(&brk));
                self.switch_to(brk);
                return used;
            }
            a::LoopKind::While(cond) => {
                let head = self.new_block();
                let bodyb = self.new_block();
                let brk = self.new_block();
                self.goto(head);
                self.switch_to(head);
                let bt = self.l.bool_t();
                let c = self.plain(bt);
                self.push_scope(ScopeK::Temps);
                let v = self.expr(cond);
                if !v.is_never() {
                    let o = self.read(&v);
                    self.assign(Place::local(c), Rvalue::Use(o));
                }
                self.pop_scope();
                self.term(Terminator::Branch(
                    Operand::Copy(Place::local(c)),
                    bodyb,
                    brk,
                ));
                self.switch_to(bodyb);
                self.new_loop(label, brk, head);
                let v = self.block_value(body, VOID);
                self.discard(v);
                self.goto(head);
                self.loops.pop();
                self.switch_to(brk);
            }
            a::LoopKind::For {
                binding,
                iter,
                mode,
                tuple,
            } => {
                if let (
                    E::Range {
                        lo: Some(lo),
                        hi: Some(hi),
                        inclusive,
                    },
                    a::UseMode::Plain,
                    [b],
                ) = (&iter.kind, mode, binding.as_slice())
                {
                    self.range_loop(label, b, lo, hi, *inclusive, body);
                    return true;
                }
                if matches!(mode, a::UseMode::Plain | a::UseMode::Mut)
                    && self.coll_loop(label.clone(), binding, iter, *mode, body, sp)
                {
                    return true;
                }
                self.push_scope(ScopeK::Temps);
                if let Some(s) = self.loop_seq(iter) {
                    if let Some(s) = s {
                        self.seq_loop(label, binding, *tuple, &s, body);
                    }
                    self.pop_scope();
                    return true;
                }
                self.pop_scope();
                if *mode == a::UseMode::Own && self.own_loop(label, binding, *tuple, iter, body) {
                    return true;
                }
                let loc = self.loc(sp);
                self.l.err(format!("unsupported: loop at {loc}"));
            }
        }
        true
    }

    /// `loop x in lo..hi` and `lo..=hi` as a counting loop. The
    /// inclusive form ends before it would increment past `hi`, so `MAX`
    /// doesn't overflow.
    #[allow(clippy::too_many_arguments)]
    fn range_loop(
        &mut self,
        label: Option<String>,
        b: &'p a::BindName,
        lo: &'p a::Expr,
        hi: &'p a::Expr,
        inclusive: bool,
        body: &'p a::Block,
    ) {
        let lt = self.ety(lo);
        let et = match self.l.ct(lt).clone() {
            CT::Range(t) => t,
            _ => self.ety(lo),
        };
        let (zt, k) = self.counter(et);
        let i = self.new_local(zt, LocalKind::Plain, None);
        let h = self.plain(zt);
        self.push_scope(ScopeK::Temps);
        let lv = self.expr(lo);
        if lv.is_never() {
            self.pop_scope();
            return;
        }
        let lv = self.coerce(lv, et);
        let lo = self.read(&lv);
        self.count_from(i, lo, et);
        let hv = self.expr(hi);
        if hv.is_never() {
            self.pop_scope();
            return;
        }
        let hv = self.coerce(hv, et);
        let hi = self.read(&hv);
        self.count_from(h, hi, et);
        self.pop_scope();
        let head = self.new_block();
        let bodyb = self.new_block();
        let cont = self.new_block();
        let brk = self.new_block();
        let ci = Operand::Copy(Place::local(i));
        let ch = Operand::Copy(Place::local(h));
        if inclusive {
            let past = self.bin(BinOp::Gt, ci.clone(), ch.clone());
            self.term(Terminator::Branch(past, brk, head));
        } else {
            self.goto(head);
        }
        self.switch_to(head);
        if inclusive {
            self.goto(bodyb);
        } else {
            let go = self.bin(BinOp::Lt, ci.clone(), ch.clone());
            self.term(Terminator::Branch(go, bodyb, brk));
        }
        self.switch_to(bodyb);
        let xt = self.zty(et);
        let x = self.new_local(xt, LocalKind::Plain, Some(b.name.name.clone()));
        self.count_item(x, ci.clone(), et, cont);
        self.vars.insert(b.id, Place::local(x));
        self.var_cty.insert(b.id, et);
        self.new_loop(label, brk, cont);
        let v = self.block_value(body, VOID);
        self.discard(v);
        self.goto(cont);
        self.loops.pop();
        self.switch_to(cont);
        let next = self.new_block();
        if inclusive {
            let end = self.bin(BinOp::Eq, ci.clone(), ch);
            self.term(Terminator::Branch(end, brk, next));
        } else {
            self.goto(next);
        }
        self.switch_to(next);
        let one = Operand::Const(Const::Int(1, k), zt);
        self.assign(Place::local(i), Rvalue::BinOp(BinOp::Add, ci, one));
        self.goto(head);
        self.switch_to(brk);
    }

    /// The type used to count through a range of `et`: the type itself for integers,
    /// and code points for characters.
    pub fn counter(&mut self, et: CTy) -> (TyId, IntK) {
        let zt = self.zty(et);
        match self.l.m.ty(zt) {
            Ty::Int(k) => (zt, *k),
            _ => (self.l.m.intern(Ty::Int(IntK::U32)), IntK::U32),
        }
    }

    /// Sets a counter to a bound of the range.
    pub fn count_from(&mut self, to: LocalId, o: Operand, et: CTy) {
        let zt = self.zty(et);
        let rv = match self.l.m.ty(zt) {
            Ty::Int(_) => Rvalue::Use(o),
            _ => {
                let ct = self.counter(et).0;
                Rvalue::Cast(o, ct)
            }
        };
        self.assign(Place::local(to), rv);
    }

    /// Sets `x` to the value for counter `c`. Surrogates aren't characters, so for
    /// those it goes to `skip`.
    pub fn count_item(&mut self, x: LocalId, c: Operand, et: CTy, skip: BlockId) {
        let zt = self.zty(et);
        if matches!(self.l.m.ty(zt), Ty::Int(_)) {
            self.assign(Place::local(x), Rvalue::Use(c));
            return;
        }
        let ct = self.counter(et).0;
        let k = |n| Operand::Const(Const::Int(n, IntK::U32), ct);
        let m = self.plain(ct);
        self.assign(
            Place::local(m),
            Rvalue::BinOp(BinOp::BitAnd, c.clone(), k(0xFFFF_F800)),
        );
        let bad = self.bin(BinOp::Eq, Operand::Copy(Place::local(m)), k(0xD800));
        let ok = self.new_block();
        self.term(Terminator::Branch(bad, skip, ok));
        self.switch_to(ok);
        self.assign(Place::local(x), Rvalue::Cast(c, zt));
    }

    /// `loop x in xs` and `loop x in mut xs` for a `List`, fixed array, `Map` or
    /// `Set`, as a loop over the indices or entry numbers. The names stand for the
    /// places of the elements, so nothing is copied. Returns `false` if `iter`
    /// isn't such a collection.
    fn coll_loop(
        &mut self,
        label: Option<String>,
        binding: &'p [a::BindName],
        iter: &'p a::Expr,
        mode: a::UseMode,
        body: &'p a::Block,
        sp: Span,
    ) -> bool {
        let it = self.ety(iter);
        let (t, proj) = self.index_base(it);
        let ct = self.l.ct(t).clone();
        if !matches!(ct, CT::List(_) | CT::Array(..) | CT::Map(..) | CT::Set(_)) {
            return false;
        }
        let mt = mode == a::UseMode::Mut;
        self.push_scope(ScopeK::Temps);
        let base = if mt {
            match self.place_expr(iter) {
                Some(pl) => pl,
                None => {
                    self.pop_scope();
                    let loc = self.loc(sp);
                    self.l
                        .err(format!("unsupported: `loop in mut` over a value at {loc}"));
                    return true;
                }
            }
        } else {
            let v = self.expr(iter);
            if v.is_never() {
                self.pop_scope();
                return true;
            }
            self.to_place(v)
        };
        let base = Place {
            proj: base.proj.iter().cloned().chain(proj).collect(),
            ..base
        };
        let walk = self.walk_start(&base, t);
        let i = walk.i;
        let head = self.new_block();
        let bodyb = self.new_block();
        let cont = self.new_block();
        let brk = self.new_block();
        self.goto(head);
        self.switch_to(head);
        let ci = Operand::Copy(Place::local(i));
        let go = self.walk_more(&walk);
        self.term(Terminator::Branch(go, bodyb, brk));
        self.switch_to(bodyb);
        self.push_scope(ScopeK::Temps);
        // The places that the names stand for, with their checker types.
        let mut parts: Vec<(Place, CTy)> = Vec::new();
        match ct {
            CT::List(et) | CT::Array(et, _) => {
                let el = base.with(Proj::Index(i));
                match self.l.ct(et).clone() {
                    CT::Tuple(ts) if binding.len() > 1 => {
                        for (k, et) in ts.iter().enumerate() {
                            parts.push((el.field(k as u32), *et));
                        }
                    }
                    _ => parts.push((el, et)),
                }
            }
            CT::Set(et) => {
                parts.push((self.walk_part(&base, "set.at", &[et], ci.clone(), et), et));
            }
            CT::Map(kt, vt) => {
                let of = [kt, vt];
                let k = self.walk_part(&base, "map.key", &of, ci.clone(), kt);
                let v = self.walk_part(&base, "map.val", &of, ci.clone(), vt);
                let pair = binding.first().and_then(|b| self.l.p.local_tys.get(&b.id));
                match pair.copied().map(|t| self.subst(t)) {
                    // A single name for both gets a pair that lends them.
                    Some(t) if binding.len() == 1 => {
                        let zt = self.zty(t);
                        let x = self.plain(zt);
                        let of_both = vec![Operand::Copy(k), Operand::Copy(v)];
                        self.assign(Place::local(x), Rvalue::Aggregate(AggKind::Tuple, of_both));
                        parts.push((Place::local(x), t));
                    }
                    _ => parts.extend([(k, kt), (v, vt)]),
                }
            }
            _ => unreachable!(),
        }
        if parts.len() != binding.len() {
            self.pop_scope();
            self.pop_scope();
            let loc = self.loc(sp);
            self.l.err(format!("unsupported: loop names at {loc}"));
            return true;
        }
        for (b, (pl, et)) in binding.iter().zip(parts) {
            let bt = self
                .l
                .p
                .local_tys
                .get(&b.id)
                .copied()
                .map(|t| self.subst(t))
                .unwrap_or(et);
            let pl = self.narrow_place(pl, bt);
            self.vars.insert(b.id, pl);
            self.var_cty.insert(b.id, bt);
        }
        self.new_loop(label, brk, cont);
        let v = self.block_value(body, VOID);
        self.discard(v);
        self.pop_scope();
        self.goto(cont);
        self.loops.pop();
        self.switch_to(cont);
        self.walk_next(&base, &walk);
        self.goto(head);
        self.switch_to(brk);
        self.pop_scope();
        true
    }

    // Walks a collection by index for lists and arrays, or by entry number for maps
    // and sets, skipping removed entries.

    pub(crate) fn walk_start(&mut self, base: &Place, t: CTy) -> Walk {
        let it = self.l.int_t();
        let i = self.plain(it);
        let zero = Operand::Const(Const::Int(0, IntK::Int), it);
        let (seek, of) = match self.l.ct(t).clone() {
            CT::Map(k, v) => ("map.seek", vec![k, v]),
            CT::Set(x) => ("set.seek", vec![x]),
            _ => {
                let n = self.plain(it);
                self.assign(Place::local(n), Rvalue::Len(base.clone()));
                self.assign(Place::local(i), Rvalue::Use(zero));
                return Walk { i, end: Ok(n) };
            }
        };
        let of: Vec<TyId> = of.into_iter().map(|x| self.zty(x)).collect();
        let w = Walk {
            i,
            end: Err((seek, of)),
        };
        self.seek(base, &w, zero);
        w
    }

    fn seek(&mut self, base: &Place, w: &Walk, from: Operand) {
        if let Err((seek, of)) = &w.end {
            let it = self.l.int_t();
            let t = self.place_ty(base);
            let r = self.ref_of(base.clone(), t, false);
            let n = self.intr(seek, of.clone(), vec![r, from], it);
            self.assign(
                Place::local(w.i),
                Rvalue::Use(Operand::Copy(Place::local(n))),
            );
        }
    }

    pub(crate) fn walk_more(&mut self, w: &Walk) -> Operand {
        let i = Operand::Copy(Place::local(w.i));
        match &w.end {
            Ok(n) => self.bin(BinOp::Lt, i, Operand::Copy(Place::local(*n))),
            Err(_) => {
                let it = self.l.int_t();
                let zero = Operand::Const(Const::Int(0, IntK::Int), it);
                self.bin(BinOp::Ge, i, zero)
            }
        }
    }

    pub(crate) fn walk_next(&mut self, base: &Place, w: &Walk) {
        let it = self.l.int_t();
        let one = Operand::Const(Const::Int(1, IntK::Int), it);
        let i = Operand::Copy(Place::local(w.i));
        self.assign(Place::local(w.i), Rvalue::BinOp(BinOp::Add, i.clone(), one));
        self.seek(base, w, i);
    }

    /// The place of type `t` that the library function `name` returns for entry `i` of
    /// the map or set at `base`.
    pub(crate) fn walk_part(
        &mut self,
        base: &Place,
        name: &str,
        of: &[CTy],
        i: Operand,
        t: CTy,
    ) -> Place {
        let of: Vec<TyId> = of.iter().map(|&x| self.zty(x)).collect();
        let bt = self.place_ty(base);
        let r = self.ref_of(base.clone(), bt, false);
        let z = self.zty(t);
        let pt = self.l.m.intern(Ty::Raw(z));
        let p = self.intr(name, of, vec![r, i], pt);
        Place::local(p).deref()
    }

    pub fn is_str(&self, v: &V) -> bool {
        matches!(v.k, VK::Const(Const::Str(_)))
    }
}

pub fn assign_binop(op: a::AssignOp) -> Option<BinOp> {
    Some(match op {
        a::AssignOp::Assign => return None,
        a::AssignOp::Add => BinOp::Add,
        a::AssignOp::Sub => BinOp::Sub,
        a::AssignOp::Mul => BinOp::Mul,
        a::AssignOp::Div => BinOp::Div,
        a::AssignOp::Rem => BinOp::Rem,
        a::AssignOp::BitAnd => BinOp::BitAnd,
        a::AssignOp::BitOr => BinOp::BitOr,
        a::AssignOp::BitXor => BinOp::BitXor,
        a::AssignOp::Shl => BinOp::Shl,
        a::AssignOp::Shr => BinOp::Shr,
    })
}
