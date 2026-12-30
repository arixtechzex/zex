//! Records, choices, tuples and their fields; constructors, `where` checks,
//! collection literals and indexing.

use zex_check::program::{ArgSrc, DefKind, Res, Shape};
use zex_check::types::{DefId, Ty as CT, TyId as CTy, BOOL, INT, STR, VOID};
use zex_syntax::ast as a;
use zex_syntax::ast::ExprKind as E;
use zex_syntax::ast::{Mode, NodeId};
use zex_syntax::span::Span;

use crate::expr::{V, VK};
use crate::fx::*;
use crate::ir::*;
use crate::lw::{Frame, Job};

/// What to do if a `where` condition doesn't hold.
#[derive(Clone)]
pub enum WhereFail {
    /// Panics at this location.
    Panic(String),
    /// Stores `err(Invalid(...))` as type `res_cty` in `res` and jumps to
    /// `join`, first dropping whatever the scopes deeper than `depth` own. Used
    /// by `T.check(...)`.
    Invalid {
        res: LocalId,
        res_cty: CTy,
        err_cty: CTy,
        join: BlockId,
        depth: usize,
    },
}

/// A condition to test: `cond`, in which `it` (node `it_id`) is `val`.
pub struct WhereItem<'p> {
    pub name: String,
    pub cond: &'p a::Expr,
    pub it_id: NodeId,
    pub val: Place,
    pub cty: CTy,
}

impl<'a, 'p> Fx<'a, 'p> {
    // ---- fields

    /// Projections that lead from a value of type `bcty` to its field
    /// `name`, plus the field's type. Looks through refined types,
    /// `Lend<T>` and `shared T`.
    pub fn field_proj(&mut self, bcty: CTy, name: &str) -> Option<(Vec<Proj>, CTy)> {
        let mut t = bcty;
        let mut proj = Vec::new();
        loop {
            if let Some(b) = self.l.refined_base(t) {
                t = b;
                continue;
            }
            match self.l.ct(t).clone() {
                CT::Lend(x, _) => t = x,
                CT::Shared(x) => {
                    proj.push(Proj::Deref);
                    t = x;
                }
                _ => break,
            }
        }
        let decl = self.l.tys.decl_of(t);
        match decl.map_or_else(|| self.l.ct(t).clone(), |(d, a)| CT::Adt(d, a)) {
            CT::Tuple(ts) => {
                let i: usize = name.parse().ok()?;
                let ft = *ts.get(i)?;
                proj.push(Proj::Field(i as u32));
                Some((proj, ft))
            }
            CT::Adt(d, args) => {
                let fs = match self.l.p.type_info.get(&d).map(|ti| &ti.shape) {
                    Some(Shape::Record(fs)) => fs.clone(),
                    _ => return None,
                };
                let i = fs.iter().position(|f| f.name == name)?;
                let map = self.l.adt_map(d, &args);
                let ft = self.l.tys.subst(fs[i].ty, &map, None);
                proj.push(Proj::Field(i as u32));
                let zt = self.zty(t);
                if let Ty::Adt(id) = self.l.m.ty(zt).clone() {
                    if self.stored_indirect(id, None, i as u32, ft) {
                        proj.push(Proj::Deref);
                    }
                }
                Some((proj, ft))
            }
            _ => None,
        }
    }

    /// Whether field `i` of `id` (variant `v`) isn't inline but behind a box or
    /// the pointer of a view.
    pub fn stored_indirect(&mut self, id: AdtId, v: Option<u32>, i: u32, ft: CTy) -> bool {
        let zf = self.zty(ft);
        let stored = match (&self.l.m.adts[id.ix()].kind, v) {
            (AdtKind::Record(fs), None) => fs.get(i as usize).map(|f| f.ty),
            (AdtKind::Choice(vs), Some(v)) => vs
                .get(v as usize)
                .and_then(|vd| vd.fields.get(i as usize))
                .map(|f| f.ty),
            _ => None,
        };
        match stored.map(|s| self.l.m.ty(s).clone()) {
            Some(Ty::Box(x) | Ty::Ptr(x, _)) => x == zf && stored != Some(zf),
            _ => false,
        }
    }

    /// Place of field `i` (of variant `v`) in the ADT value at `base`.
    pub fn adt_field_place(
        &mut self,
        base: &Place,
        id: AdtId,
        v: Option<u32>,
        i: u32,
        ft: CTy,
    ) -> Place {
        let mut p = base.clone();
        if let Some(v) = v {
            p = p.with(Proj::Variant(v));
        }
        p = p.field(i);
        if self.stored_indirect(id, v, i, ft) {
            p = p.deref();
        }
        p
    }

    /// Part `proj` of `v`, with type `cty`. If we own `v` and the part
    /// needs dropping and isn't a refcounted copy, it's moved out: all
    /// other parts that need dropping go to temporaries of their own, and
    /// `v` as a whole is forgotten.
    pub fn part(&mut self, v: V, proj: Vec<Proj>, cty: CTy) -> V {
        let (p, owned) = match v.k {
            VK::Never => return self.v_never(cty),
            VK::Const(_) => {
                let p = self.to_place(v);
                return self.v_place(Place { proj, ..p }, false, cty);
            }
            VK::Place(p, owned) => (p, owned),
        };
        let mut full = p.clone();
        full.proj.extend(proj.iter().cloned());
        let zt = self.zty(cty);
        let through_ptr = proj
            .iter()
            .enumerate()
            .any(|(k, pr)| matches!(pr, Proj::Deref) && !(k + 1 == proj.len() && k > 0));
        if !owned || !self.l.m.needs_drop(zt) || self.l.is_copy(cty) || through_ptr {
            // A view with a `mut` field has nothing to drop, so the rest can leave it in
            // place. We still own it, it isn't lent, unless a `drop` sees it.
            let mine = owned && !through_ptr && !self.l.is_copy(cty) && self.l.m.holds_mut(zt);
            let mine = mine
                && p.as_local()
                    .is_some_and(|l| !self.drop_sees(self.local_ty(l)));
            return self.v_place(full, mine, cty);
        }
        // Move the part out of the whole.
        let Some(root) = p
            .as_local()
            .filter(|l| self.locals[l.ix()].kind == LocalKind::Owner)
        else {
            return self.v_place(full, false, cty);
        };
        let wt = self.local_ty(root);
        let (variant, idx, boxed) = match proj.as_slice() {
            [Proj::Field(i)] => (None, *i, false),
            [Proj::Field(i), Proj::Deref] => (None, *i, true),
            [Proj::Variant(vv), Proj::Field(i)] => (Some(*vv), *i, false),
            [Proj::Variant(vv), Proj::Field(i), Proj::Deref] => (Some(*vv), *i, true),
            _ => return self.v_place(full, false, cty),
        };
        // The user's `drop` needs the whole value. Use the part in place; the checker
        // doesn't let anyone take it.
        if self.drop_sees(wt) {
            return self.v_place(full, false, cty);
        }
        let sib = self.part_types(wt, variant);
        let base = match variant {
            Some(vv) => Place::local(root).with(Proj::Variant(vv)),
            None => Place::local(root),
        };
        let mut out = None;
        // Temporaries are dropped in reverse, so make the first field last (spec §16.1).
        for (j, st) in sib.iter().enumerate().rev() {
            if !self.l.m.needs_drop(*st) {
                continue;
            }
            let t = self.temp(*st);
            self.assign(
                Place::local(t),
                Rvalue::Use(Operand::Move(base.field(j as u32))),
            );
            if j as u32 == idx {
                out = Some(t);
            }
        }
        self.push(Stmt::Forget(root));
        let Some(t) = out else {
            return self.v_place(full, false, cty);
        };
        if boxed {
            let r = self.unbox(Operand::Move(Place::local(t)), zt);
            return self.v_place(Place::local(r), true, cty);
        }
        self.v_place(Place::local(t), true, cty)
    }

    /// Whether the type has a user-defined `drop`, which gets the whole value.
    fn drop_sees(&self, t: TyId) -> bool {
        matches!(self.l.m.ty(t), Ty::Adt(id) if self.l.m.adts[id.ix()].user_drop.is_some())
    }

    /// ZIR types of the parts of an aggregate (or of one variant).
    pub(crate) fn part_types(&mut self, t: TyId, variant: Option<u32>) -> Vec<TyId> {
        match (self.l.m.ty(t).clone(), variant) {
            (Ty::Tuple(ts), None) => ts,
            (Ty::Opt(x), Some(1)) => vec![x],
            (Ty::Res(x, _), Some(0)) => vec![x],
            (Ty::Res(_, e), Some(1)) => vec![e],
            (Ty::Range(x), None) => {
                let b = self.l.bool_t();
                vec![x, x, b]
            }
            (Ty::Adt(id), v) => match (&self.l.m.adts[id.ix()].kind, v) {
                (AdtKind::Record(fs), None) => fs.iter().map(|f| f.ty).collect(),
                (AdtKind::Choice(vs), Some(v)) => vs
                    .get(v as usize)
                    .map(|vd| vd.fields.iter().map(|f| f.ty).collect())
                    .unwrap_or_default(),
                _ => Vec::new(),
            },
            _ => Vec::new(),
        }
    }

    /// `base.name` and `base?.name`.
    pub fn field_expr(
        &mut self,
        e: &'p a::Expr,
        base: &'p a::Expr,
        name: &str,
        safe: bool,
        rt: CTy,
    ) -> V {
        if self.l.p.res.contains_key(&e.id) {
            return self.name(e, rt);
        }
        let bv = self.expr(base);
        if bv.is_never() {
            return self.v_never(rt);
        }
        if safe {
            return self.safe_field(e, bv, name, rt);
        }
        match self.field_proj(bv.cty, name) {
            Some((proj, ft)) => self.part(bv, proj, ft),
            None => {
                let n = self.l.said_name(bv.cty);
                self.unsupported(&format!("field `{name}` of `{n}`"), e)
            }
        }
    }

    /// `base?.name`, which is `none` if the base is.
    fn safe_field(&mut self, e: &'p a::Expr, bv: V, name: &str, rt: CTy) -> V {
        let CT::Opt(inner) = self.l.ct(bv.cty).clone() else {
            return self.unsupported("`?.` on a value that is not optional", e);
        };
        let zt = self.zty(rt);
        let mut r = self.temp(zt);
        let mut owned = true;
        let bp = self.to_place(bv.clone());
        let it = self.l.int_t();
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(bp));
        let some = self.new_block();
        let none = self.new_block();
        let join = self.new_block();
        self.term(Terminator::Switch(
            Operand::Copy(Place::local(d)),
            vec![(1, some)],
            none,
        ));
        self.switch_to(some);
        self.push_scope(ScopeK::Temps);
        let iv = self.part(bv, vec![Proj::Variant(1), Proj::Field(0)], inner);
        match self.field_proj(inner, name) {
            Some((proj, ft)) => {
                let fv = self.part(iv, proj, ft);
                let fv = self.coerce(fv, rt);
                if matches!(fv.k, VK::Place(_, false)) && self.l.m.holds_cell(fv.ty) {
                    // If the ownership check knows the type, it catches this earlier.
                    let t = self.l.said_name(rt);
                    self.l.err(format!(
                        "unsupported: `?.{name}` of type `{t}`, which holds a `Cell`"
                    ));
                }
                if self.is_borrowed(&fv) {
                    // The field stays in the base, so the result is a bitwise copy and never
                    // dropped, as in `wrap`.
                    owned = false;
                    r = self.plain(zt);
                    let o = self.read(&fv);
                    self.assign(Place::local(r), Rvalue::Use(o));
                } else {
                    self.store(Place::local(r), fv);
                }
            }
            None => {
                self.pop_scope();
                return self.unsupported(&format!("field `{name}`"), e);
            }
        }
        self.pop_keep();
        self.goto(join);
        self.switch_to(none);
        self.assign(Place::local(r), Rvalue::Aggregate(AggKind::Opt, vec![]));
        self.goto(join);
        self.switch_to(join);
        self.v_place(Place::local(r), owned, rt)
    }

    /// A unit variant used as a value: `Color.red`.
    pub fn unit_variant(&mut self, owner: DefId, index: usize, rt: CTy) -> V {
        let mut t = rt;
        if let CT::Opt(x) = self.l.ct(t).clone() {
            if !matches!(self.l.ct(x), CT::Opt(_))
                && matches!(self.l.ct(x), CT::Adt(d, _) if *d == owner)
            {
                t = x;
            }
        }
        let zt = self.zty(t);
        let Ty::Adt(id) = self.l.m.ty(zt).clone() else {
            self.l.err(format!(
                "unsupported: variant of `{}` used as a value",
                self.l.p.def(owner).name
            ));
            return self.v_never(rt);
        };
        self.v_rv(
            Rvalue::Aggregate(AggKind::Adt(id, Some(index as u32)), vec![]),
            t,
        )
    }

    // ---- constructors

    /// `T(a: x, ...)` for a record, `T.v(...)` for a variant.
    #[allow(clippy::too_many_arguments)]
    pub fn ctor(
        &mut self,
        e: &'p a::Expr,
        d: DefId,
        variant: Option<DefId>,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
        fail: Option<WhereFail>,
    ) -> V {
        let p = self.l.p;
        let mut t = rt;
        // `lib/` creates collections from their fields the same way.
        let targs = loop {
            match (self.l.tys.decl_of(t), self.l.ct(t).clone()) {
                (Some((x, targs)), _) if x == d => break targs,
                (_, CT::Opt(x) | CT::Res(x, _) | CT::Lend(x, _)) => t = x,
                _ => {
                    let n = self.l.said_name(rt);
                    self.l
                        .err(format!("unsupported: constructor of type `{n}`"));
                    return self.v_never(rt);
                }
            }
        };
        let zt = self.zty(t);
        let id = match self.l.m.ty(zt) {
            Ty::Adt(id) => Some(*id),
            _ => None,
        };
        let ti = p.type_info.get(&d);
        // Variant fields are always owned, even in a `view type`: the
        // checker doesn't allow modes or views there (E0729, E0726), and the
        // layout relies on that.
        let is_view = ti.is_some_and(|ti| ti.is_view) && variant.is_none();
        let (vi, fields) = match (ti.map(|ti| &ti.shape), variant) {
            (Some(Shape::Record(fs)), None) => (None, fs.clone()),
            (Some(Shape::Choice(vs)), Some(vd)) => match vs.iter().position(|v| v.def == vd) {
                Some(i) => (Some(i as u32), vs[i].fields.clone().unwrap_or_default()),
                None => {
                    self.l.err("a variant constructor of an unknown variant");
                    return self.v_never(rt);
                }
            },
            _ => {
                self.l.err("a constructor of a type without fields");
                return self.v_never(rt);
            }
        };
        let map = self.l.adt_map(d, &targs);
        let afr = Frame {
            subs: map.clone(),
            self_ty: Some(t),
        };
        let has_where = ti.is_some_and(|ti| ti.has_where);
        let mut ops = Vec::new();
        let (mut vals, mut boxes) = (Vec::new(), Vec::new());
        for (i, f) in fields.iter().enumerate() {
            let ft = self.l.tys.subst(f.ty, &map, None);
            let Some(src) = srcs.get(i) else {
                self.l.err("a constructor call with too few arguments");
                return self.v_never(rt);
            };
            let (val, default) = match src {
                ArgSrc::Arg(k) => match args.get(*k) {
                    Some(x) => (&x.value.expr, false),
                    None => return self.v_never(rt),
                },
                ArgSrc::Default(id) => match self.l.default_value(*id) {
                    Some(v) => (v, true),
                    None => {
                        self.l
                            .err("unsupported: a field default that was not found");
                        return self.v_never(rt);
                    }
                },
            };
            let saved = default.then(|| std::mem::replace(&mut self.fr, afr.clone()));
            let mode = if is_view && (f.mode == Mode::Mut || !self.l.is_copy(ft)) {
                f.mode
            } else {
                Mode::Own
            };
            let o = self.arg(mode, ft, val);
            if let Some(s) = saved {
                self.fr = s;
            }
            let Some(o) = o else {
                return self.v_never(rt);
            };
            let boxed = id.is_some_and(|id| self.l.is_boxed(id, vi, i as u32));
            let o = match (has_where, boxed) {
                (false, true) => {
                    let fz = self.zty(ft);
                    self.new_box(o, fz)
                }
                (false, false) => o,
                (true, _) => {
                    let p = self.at_place(&o);
                    let far = id.is_some_and(|id| self.stored_indirect(id, vi, i as u32, ft));
                    vals.push(if far && !boxed { p.deref() } else { p });
                    if boxed {
                        boxes.push((i, ft));
                    }
                    o
                }
            };
            ops.push(o);
        }
        // Check the conditions before the value exists as a `T`, so that a `drop` of `T`
        // never sees one that violates them.
        if has_where {
            let fail = fail.unwrap_or_else(|| WhereFail::Panic(self.loc(e.span)));
            self.adt_where(d, variant, &vals, t, &fail);
        }
        for (i, ft) in boxes {
            let fz = self.zty(ft);
            let o = std::mem::replace(&mut ops[i], Operand::Copy(Place::local(LocalId(0))));
            ops[i] = self.new_box(o, fz);
        }
        let kind = id.map_or(AggKind::Coll, |id| AggKind::Adt(id, vi));
        self.v_rv(Rvalue::Aggregate(kind, ops), t)
    }

    /// A place from which the operand can be read.
    fn at_place(&mut self, o: &Operand) -> Place {
        match o {
            Operand::Const(_, ct) => {
                let l = self.plain(*ct);
                self.assign(Place::local(l), Rvalue::Use(o.clone()));
                Place::local(l)
            }
            Operand::Copy(p) | Operand::Move(p) => p.clone(),
        }
    }

    /// Tests the field conditions of a record or variant, in field order, with all
    /// field names bound to `vals`.
    pub fn adt_where(
        &mut self,
        d: DefId,
        variant: Option<DefId>,
        vals: &[Place],
        t: CTy,
        fail: &WhereFail,
    ) {
        let p = self.l.p;
        let CT::Adt(_, targs) = self.l.ct(t).clone() else {
            return;
        };
        let map = self.l.adt_map(d, &targs);
        let (infos, decls) = match (p.type_info.get(&d).map(|ti| &ti.shape), variant) {
            (Some(Shape::Record(fs)), None) => (fs.clone(), p.record_fields(d)),
            (Some(Shape::Choice(vs)), Some(vd)) => {
                let i = vs.iter().position(|v| v.def == vd).unwrap_or(0);
                (
                    vs[i].fields.clone().unwrap_or_default(),
                    p.variant_decl(vd).fields.iter().flatten().collect(),
                )
            }
            _ => return,
        };
        let mut binds = Vec::new();
        let mut items = Vec::new();
        for (i, (f, fp)) in infos.iter().zip(vals).enumerate() {
            let ft = self.l.tys.subst(f.ty, &map, None);
            let fp = fp.clone();
            binds.push((f.id, fp.clone(), ft));
            if let Some(w) = decls.get(i).and_then(|x| x.where_clause.as_ref()) {
                items.push(WhereItem {
                    name: f.name.clone(),
                    cond: w,
                    it_id: w.id,
                    val: fp,
                    cty: ft,
                });
            }
        }
        let fr = Frame {
            subs: map,
            self_ty: Some(t),
        };
        self.where_checks(&binds, items, Some(fr), fail);
    }

    /// Tests the conditions of refined type `d` on `val`, those of its base first.
    pub fn refined_where(&mut self, d: DefId, val: &Place, t: CTy, fail: &WhereFail) {
        let p = self.l.p;
        let Some(Shape::Refined(b)) = p.type_info.get(&d).map(|ti| ti.shape.clone()) else {
            return;
        };
        let targs = match self.l.ct(t).clone() {
            CT::Adt(_, xs) => xs,
            _ => Vec::new(),
        };
        let map = self.l.adt_map(d, &targs);
        let bt = self.l.tys.subst(b, &map, None);
        if let CT::Adt(bd, _) = self.l.ct(bt).clone() {
            if matches!(
                p.type_info.get(&bd).map(|ti| &ti.shape),
                Some(Shape::Refined(_))
            ) {
                self.refined_where(bd, val, bt, fail);
            }
        }
        let a::TypeBody::Alias {
            where_clause: Some(w),
            ..
        } = &p.type_decl(d).body
        else {
            return;
        };
        let item = WhereItem {
            name: p.def(d).name.clone(),
            cond: w,
            it_id: w.id,
            val: val.clone(),
            cty: t,
        };
        let fr = Frame {
            subs: map,
            self_ty: Some(t),
        };
        self.where_checks(&[], vec![item], Some(fr), fail);
    }

    /// Lowers and tests `where` conditions in order. The first one that's false fails
    /// as described by `fail`.
    pub fn where_checks(
        &mut self,
        binds: &[(NodeId, Place, CTy)],
        items: Vec<WhereItem<'p>>,
        fr: Option<Frame>,
        fail: &WhereFail,
    ) {
        let saved = fr.map(|f| std::mem::replace(&mut self.fr, f));
        for (id, pl, t) in binds {
            self.vars.insert(*id, pl.clone());
            self.var_cty.insert(*id, *t);
        }
        for it in items {
            if self.is_dead() {
                break;
            }
            self.vars.insert(it.it_id, it.val.clone());
            self.var_cty.insert(it.it_id, it.cty);
            let bt = self.l.bool_t();
            let ok = self.plain(bt);
            self.push_scope(ScopeK::Temps);
            let c = self.where_cond(&it);
            if let Some(c) = c {
                self.assign(Place::local(ok), Rvalue::Use(c));
            }
            self.pop_scope();
            if self.is_dead() {
                break;
            }
            let good = self.new_block();
            let bad = self.new_block();
            self.term(Terminator::Branch(
                Operand::Copy(Place::local(ok)),
                good,
                bad,
            ));
            self.switch_to(bad);
            self.where_failed(&it, fail);
            self.switch_to(good);
        }
        if let Some(s) = saved {
            self.fr = s;
        }
    }

    /// Evaluates a condition to a `bool` operand.
    fn where_cond(&mut self, it: &WhereItem<'p>) -> Option<Operand> {
        let p = self.l.p;
        let w = it.cond;
        if !p.where_is_range.contains(&w.id) {
            let v = self.expr(w);
            if v.is_never() {
                return None;
            }
            return Some(self.read(&v));
        }
        let val = self.v_place(it.val.clone(), false, it.cty);
        if let E::Range { lo, hi, inclusive } = &w.kind {
            let mut acc: Option<Operand> = None;
            if let Some(lo) = lo {
                let l = self.expr(lo);
                if l.is_never() {
                    return None;
                }
                let c = self.compare(w, BinOp::Le, l, val.clone(), BOOL);
                acc = Some(self.read(&c));
            }
            if let Some(hi) = hi {
                let h = self.expr(hi);
                if h.is_never() {
                    return None;
                }
                let op = if *inclusive { BinOp::Le } else { BinOp::Lt };
                let c = self.compare(w, op, val, h, BOOL);
                let c = self.read(&c);
                acc = Some(match acc {
                    Some(x) => self.bool_and(x, c),
                    None => c,
                });
            }
            return Some(acc.unwrap_or(Operand::Const(Const::Bool(true), self.l.bool_t())));
        }
        // For a range value, test `lo <= v` and `v < hi` (or `v <= hi`).
        let r = self.expr(w);
        if r.is_never() {
            return None;
        }
        let CT::Range(et) = self.l.ct(r.cty).clone() else {
            self.l.err("a range condition that is not a range");
            return None;
        };
        let rp = self.to_place(r);
        let lo = self.v_place(rp.field(0), false, et);
        let hi = self.v_place(rp.field(1), false, et);
        let c1 = self.compare(w, BinOp::Le, lo, val.clone(), BOOL);
        let c1 = self.read(&c1);
        let lt = self.compare(w, BinOp::Lt, val.clone(), hi.clone(), BOOL);
        let le = self.compare(w, BinOp::Le, val, hi, BOOL);
        // `v < hi`, or `v <= hi` if inclusive.
        let inc = Operand::Copy(rp.field(2));
        let ltv = self.read(&lt);
        let lev = self.read(&le);
        let use_le = self.bool_and(inc.clone(), lev);
        let not_inc = self.bin_not(inc);
        let use_lt = self.bool_and(not_inc, ltv);
        let c2 = self.bool_or(use_le, use_lt);
        Some(self.bool_and(c1, c2))
    }

    pub fn bool_and(&mut self, x: Operand, y: Operand) -> Operand {
        let b = self.l.bool_t();
        let t = self.plain(b);
        self.assign(Place::local(t), Rvalue::BinOp(BinOp::BitAnd, x, y));
        Operand::Copy(Place::local(t))
    }

    pub fn bool_or(&mut self, x: Operand, y: Operand) -> Operand {
        let b = self.l.bool_t();
        let t = self.plain(b);
        self.assign(Place::local(t), Rvalue::BinOp(BinOp::BitOr, x, y));
        Operand::Copy(Place::local(t))
    }

    pub fn bin_not(&mut self, x: Operand) -> Operand {
        let b = self.l.bool_t();
        let t = self.plain(b);
        self.assign(Place::local(t), Rvalue::UnOp(UnOp::Not, x));
        Operand::Copy(Place::local(t))
    }

    /// Reports a failed condition: a panic, or `err(Invalid(...))`.
    fn where_failed(&mut self, it: &WhereItem<'p>, fail: &WhereFail) {
        let p = self.l.p;
        let st = self.l.str_t();
        let rule = p.source_text(it.cond.span).to_string();
        self.push_scope(ScopeK::Temps);
        let val = self.v_place(it.val.clone(), false, it.cty);
        match fail {
            // Each call site has its own test, but the reporting code is shared.
            WhereFail::Panic(loc) => {
                let t = self.subst(it.cty);
                let pt = self.l.pass_ty(Mode::Read, t);
                let nt = self.l.m.intern(Ty::Never);
                let f = match self.l.broken.get(&(it.cond.id, t)) {
                    Some(f) => *f,
                    None => {
                        let name = format!("broken${}", it.name);
                        let at = self.l.at_t();
                        let f = self
                            .l
                            .new_func(name, FuncKind::Glue, &[pt, at], nt, String::new());
                        self.l.broken.insert((it.cond.id, t), f);
                        let job = Job::Broken(f, it.name.clone(), t, rule);
                        self.l.queue.push_back(job);
                        f
                    }
                };
                let o = if pt == val.ty {
                    self.read(&val)
                } else {
                    self.borrow(val, false)
                };
                let d = self.plain(nt);
                let loc = self.l.at(loc.clone());
                self.call(Callee::Func(f), vec![o, loc], Place::local(d), true);
                self.scopes.pop();
            }
            WhereFail::Invalid {
                res,
                res_cty,
                err_cty,
                join,
                depth,
            } => {
                let inv_c = self.l.tys.intern(CT::Adt(p.wk.invalid, Vec::new()));
                let iz = self.zty(inv_c);
                let Ty::Adt(iid) = self.l.m.ty(iz).clone() else {
                    self.l.err("`Invalid` is not a record");
                    self.pop_scope();
                    return;
                };
                let shown = self.display(val, true);
                let s = self.take(shown);
                let ops = vec![
                    Operand::Const(Const::Str(it.name.clone()), st),
                    s,
                    Operand::Const(Const::Str(rule), st),
                ];
                let inv = self.v_rv(Rvalue::Aggregate(AggKind::Adt(iid, None), ops), inv_c);
                let ev = self.coerce(inv, *err_cty);
                let o = self.take(ev);
                let _ = res_cty;
                self.assign(
                    Place::local(*res),
                    Rvalue::Aggregate(AggKind::Res(true), vec![o]),
                );
                self.pop_scope();
                self.exits_to(*depth);
                if !self.is_dead() {
                    self.goto(*join);
                }
            }
        }
    }

    /// `Age(n)`: checks the base value.
    pub fn refined_new(
        &mut self,
        e: &'p a::Expr,
        d: DefId,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let t = self.strip_wrap(rt, d);
        let Some(b) = self.l.refined_base(t) else {
            self.l
                .err("a refined constructor of a type that is not refined");
            return self.v_never(rt);
        };
        let Some(val) = srcs.first().and_then(|s| match s {
            ArgSrc::Arg(k) => args.get(*k).map(|x| &x.value.expr),
            ArgSrc::Default(_) => None,
        }) else {
            return self.v_never(rt);
        };
        let v = self.expr(val);
        if v.is_never() {
            return self.v_never(rt);
        }
        let v = self.coerce(v, b);
        let v = self.own_temp(v);
        let v = V { cty: t, ..v };
        let pl = self.to_place(v.clone());
        let loc = self.loc(e.span);
        self.refined_where(d, &pl, t, &WhereFail::Panic(loc));
        v
    }

    /// Finds the type `d` inside a result type `T?`, `T!` or `Lend<T>`.
    fn strip_wrap(&mut self, rt: CTy, d: DefId) -> CTy {
        let mut t = rt;
        loop {
            match self.l.ct(t).clone() {
                CT::Adt(x, _) if x == d => return t,
                CT::Opt(x) | CT::Res(x, _) | CT::Lend(x, _) => t = x,
                _ => return rt,
            }
        }
    }

    /// `T.check(...)`: `ok(value)` or `err(Invalid(...))`. If a condition fails, the
    /// arguments are dropped with the statement.
    pub fn check_call(
        &mut self,
        e: &'p a::Expr,
        d: DefId,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let p = self.l.p;
        let CT::Res(okt, errt) = self.l.ct(rt).clone() else {
            return self.unsupported("`check` without a result type", e);
        };
        let zr = self.zty(rt);
        let res = self.temp(zr);
        let join = self.new_block();
        let fail = WhereFail::Invalid {
            res,
            res_cty: rt,
            err_cty: errt,
            join,
            depth: self.scopes.len(),
        };
        let refined = matches!(
            p.type_info.get(&d).map(|ti| &ti.shape),
            Some(Shape::Refined(_))
        );
        let v = if refined {
            let Some(b) = self.l.refined_base(okt) else {
                return self.v_never(rt);
            };
            let Some(val) = srcs.first().and_then(|s| match s {
                ArgSrc::Arg(k) => args.get(*k).map(|x| &x.value.expr),
                ArgSrc::Default(_) => None,
            }) else {
                return self.v_never(rt);
            };
            let v = self.expr(val);
            if v.is_never() {
                return self.v_never(rt);
            }
            let v = self.coerce(v, b);
            let v = self.own_temp(v);
            let v = V { cty: okt, ..v };
            let pl = self.to_place(v.clone());
            self.refined_where(d, &pl, okt, &fail);
            v
        } else {
            let v = self.ctor(e, d, None, srcs, args, okt, Some(fail.clone()));
            if v.is_never() {
                return self.v_never(rt);
            }
            v
        };
        if !self.is_dead() {
            let o = self.take(v);
            self.assign(
                Place::local(res),
                Rvalue::Aggregate(AggKind::Res(false), vec![o]),
            );
        }
        self.goto(join);
        self.switch_to(join);
        self.v_place(Place::local(res), true, rt)
    }

    /// `Kind.from_int(n)`: the unit variant whose value is `n`, or `none`.
    pub fn from_int(&mut self, d: DefId, srcs: &[ArgSrc], args: &'p [a::Arg], rt: CTy) -> V {
        let p = self.l.p;
        let Some(val) = srcs.first().and_then(|s| match s {
            ArgSrc::Arg(k) => args.get(*k).map(|x| &x.value.expr),
            ArgSrc::Default(_) => None,
        }) else {
            return self.v_never(rt);
        };
        let n = self.expr(val);
        if n.is_never() {
            return self.v_never(rt);
        }
        let n = self.coerce(n, INT);
        let no = self.read(&n);
        let CT::Opt(ct) = self.l.ct(rt).clone() else {
            self.l.err("`from_int` without an optional result");
            return self.v_never(rt);
        };
        let zt = self.zty(rt);
        let r = self.temp(zt);
        let vs = match p.type_info.get(&d).map(|ti| &ti.shape) {
            Some(Shape::Choice(vs)) => vs.clone(),
            _ => Vec::new(),
        };
        let join = self.new_block();
        let none = self.new_block();
        let mut cases = Vec::new();
        let mut blocks = Vec::new();
        for (i, v) in vs.iter().enumerate() {
            if v.fields.is_some() {
                continue;
            }
            let b = self.new_block();
            cases.push((v.value, b));
            blocks.push((i, b));
        }
        self.term(Terminator::Switch(no, cases, none));
        for (i, b) in blocks {
            self.switch_to(b);
            let uv = self.unit_variant(d, i, ct);
            let o = self.take(uv);
            self.assign(Place::local(r), Rvalue::Aggregate(AggKind::Opt, vec![o]));
            self.goto(join);
        }
        self.switch_to(none);
        self.assign(Place::local(r), Rvalue::Aggregate(AggKind::Opt, vec![]));
        self.goto(join);
        self.switch_to(join);
        self.v_place(Place::local(r), true, rt)
    }

    /// `List<T>()`, `Map<K, V>()`, `Set<T>()`.
    pub fn collection_new(&mut self, e: &'p a::Expr, rt: CTy) -> V {
        let t = self.lit_ty(e, rt);
        let zt = self.zty(t);
        if !matches!(self.l.m.ty(zt), Ty::List(_) | Ty::Map(..) | Ty::Set(_)) {
            return self.unsupported("a collection of an unknown kind", e);
        }
        let r = self.empty_coll(zt);
        self.v_place(Place::local(r), true, t)
    }

    // ---- literals

    /// `none`.
    pub fn none_lit(&mut self, e: &'p a::Expr, rt: CTy) -> V {
        let mut t = rt;
        let zt = self.zty(t);
        if !matches!(self.l.m.ty(zt), Ty::Opt(_)) {
            t = self.ety(e);
        }
        let zt = self.zty(t);
        if !matches!(self.l.m.ty(zt), Ty::Opt(_)) {
            return self.unsupported("`none` of a type that is not optional", e);
        }
        self.v_rv(Rvalue::Aggregate(AggKind::Opt, vec![]), t)
    }

    /// The type that determines a literal's elements: the coerced type, or the
    /// literal's own if that one is `void` or `never`.
    fn lit_ty(&mut self, e: &'p a::Expr, rt: CTy) -> CTy {
        let zt = self.zty(rt);
        if matches!(self.l.m.ty(zt), Ty::Void | Ty::Never) {
            return self.ety(e);
        }
        rt
    }

    pub fn tuple_lit(&mut self, e: &'p a::Expr, vals: &'p [a::Value], rt: CTy) -> V {
        let t = self.lit_ty(e, rt);
        let CT::Tuple(ts) = self.l.ct(t).clone() else {
            return self.unsupported("a tuple of a type that is not a tuple", e);
        };
        let mut ops = Vec::new();
        for (x, et) in vals.iter().zip(ts) {
            let v = self.expr(&x.expr);
            if v.is_never() {
                return self.v_never(rt);
            }
            let v = self.coerce(v, et);
            ops.push(self.take(v));
        }
        self.v_rv(Rvalue::Aggregate(AggKind::Tuple, ops), t)
    }

    /// Element type of a list, array or set.
    pub fn elem_ty(&mut self, t: CTy) -> Option<CTy> {
        let mut t = t;
        loop {
            if let Some(b) = self.l.refined_base(t) {
                t = b;
                continue;
            }
            return match self.l.ct(t).clone() {
                CT::Lend(x, _) => {
                    t = x;
                    continue;
                }
                CT::List(x) | CT::Set(x) | CT::Array(x, _) => Some(x),
                _ => None,
            };
        }
    }

    pub fn list_lit(&mut self, e: &'p a::Expr, vals: &'p [a::Value], rt: CTy) -> V {
        let t = self.lit_ty(e, rt);
        let Some(et) = self.elem_ty(t) else {
            return self.unsupported("a list literal of a type that is not a list", e);
        };
        let zt = self.zty(t);
        let set = matches!(self.l.m.ty(zt), Ty::Set(_));
        let mut ops = Vec::new();
        for x in vals {
            let v = self.expr(&x.expr);
            if v.is_never() {
                return self.v_never(rt);
            }
            let v = self.coerce(v, et);
            ops.push(self.take(v));
        }
        if set {
            // For a set literal, create a set and insert the elements one by one.
            let ez = self.zty(et);
            let s = self.empty_coll(zt);
            for o in ops {
                let r = self.ref_of(Place::local(s), zt, true);
                let vt = self.l.void();
                self.intr("set.add", vec![ez], vec![r, o], vt);
            }
            return self.v_place(Place::local(s), true, t);
        }
        if matches!(self.l.m.ty(zt), Ty::Array(..)) {
            return self.v_rv(Rvalue::Aggregate(AggKind::Array, ops), t);
        }
        let ez = self.zty(et);
        let l = self.list_of(ez, ops);
        self.v_place(Place::local(l), true, t)
    }

    pub fn map_lit(&mut self, e: &'p a::Expr, ents: &'p [(a::Expr, a::Value)], rt: CTy) -> V {
        let t = self.lit_ty(e, rt);
        let CT::Map(kt, vt) = self.l.ct(t).clone() else {
            return self.unsupported("a map literal of a type that is not a map", e);
        };
        let zt = self.zty(t);
        let (kz, vz) = (self.zty(kt), self.zty(vt));
        let m = self.empty_coll(zt);
        for (k, v) in ents {
            let kv = self.expr(k);
            if kv.is_never() {
                return self.v_never(rt);
            }
            let kv = self.coerce(kv, kt);
            let ko = self.take(kv);
            let vv = self.expr(&v.expr);
            if vv.is_never() {
                return self.v_never(rt);
            }
            let vv = self.coerce(vv, vt);
            let vo = self.take(vv);
            let r = self.ref_of(Place::local(m), zt, true);
            let void = self.l.void();
            self.intr("map.insert", vec![kz, vz], vec![r, ko, vo], void);
        }
        self.v_place(Place::local(m), true, t)
    }

    pub fn repeat_lit(&mut self, e: &'p a::Expr, elem: &'p a::Expr, rt: CTy) -> V {
        // Take it before lowering `elem`, which may contain literals of its own.
        let into = match self.fill_into.take() {
            Some((id, name, want)) if id == e.id => Some((name, want)),
            other => {
                self.fill_into = other;
                None
            }
        };
        let t = self.lit_ty(e, rt);
        let Some(et) = self.elem_ty(t) else {
            return self.unsupported("`[x; n]` of a type that is not a list", e);
        };
        let zt = self.zty(t);
        let ez = self.zty(et);
        let x = self.expr(elem);
        if x.is_never() {
            return self.v_never(rt);
        }
        let x = self.coerce(x, et);
        let Ty::Array(_, len) = self.l.m.ty(zt).clone() else {
            return self.unsupported("`[x; n]` of a type that is not an array", e);
        };
        if self.l.m.needs_drop(ez) && (len <= 16 || !self.owns_only(ez)) {
            // Make one copy per element, like `clone` of an array does. This scope owns
            // each of them until the array takes them all. The alternative is to fill an
            // owner that has no value yet through a pointer, and the borrow checks can't
            // follow that. So anything that may contain a borrow is made this way, no
            // matter how long the array is.
            let p = self.to_place(x);
            let ops = (0..len).map(|_| self.g_clone(ez, &p)).collect();
            return self.v_rv(Rvalue::Aggregate(AggKind::Array, ops), t);
        }
        if len > 16 && self.l.m.needs_drop(ez) {
            // Long arrays are filled by a loop: `[s; 1000000]` is a single call instead of a
            // million copies in the code. `array.repeat` allocates a heap block that no value
            // owns, fills it using `array.fill` and returns it. If a copy fails, `array.fill`
            // destroys the ones it made and the block is freed.
            //
            // The array is then moved out of the block once, as if out of a box, into the
            // local where it stays. So no local of this function is lent before it has a
            // value, and the frame never holds another copy of the array (debug builds would
            // keep each one on the stack). Elements that need dropping own everything they
            // contain here (`owns_only`, above), which means nothing that the borrow checks
            // follow is written through the pointer. `v` is lent to the call.
            let xr = self.read(&x);
            let it = self.l.int_t();
            let n = Operand::Const(Const::Int(i128::from(len), IntK::Int), it);
            let byte = self.l.m.intern(Ty::Int(IntK::U8));
            let raw = self.l.m.intern(Ty::Raw(byte));
            let b = self.intr("array.repeat", vec![zt, ez], vec![n, xr], raw);
            let r = self.unbox(Operand::Copy(Place::local(b)), zt);
            return self.v_place(Place::local(r), true, t);
        }
        if len > 16 {
            let xr = self.read(&x);
            // `array.fill` destroys what it made if it fails. When initializing a variable
            // (`fill_into`), fill it directly: with a temporary that's then copied, the frame
            // would hold two arrays.
            let r = match &into {
                Some((name, want)) if *want == t => {
                    let r = self.var_local(zt, name);
                    self.filled = Some(r);
                    r
                }
                _ => self.temp(zt),
            };
            let to = self.elems(&Place::local(r), ez, true);
            let it = self.l.int_t();
            let n = Operand::Const(Const::Int(i128::from(len), IntK::Int), it);
            let vt = self.l.void();
            self.intr("array.fill", vec![ez], vec![to, n, xr], vt);
            self.push(Stmt::Init(r));
            return self.v_place(Place::local(r), true, t);
        }
        let xo = self.read(&x);
        let ops = vec![xo; len as usize];
        self.v_rv(Rvalue::Aggregate(AggKind::Array, ops), t)
    }

    pub fn range_lit(
        &mut self,
        e: &'p a::Expr,
        lo: Option<&'p a::Expr>,
        hi: Option<&'p a::Expr>,
        incl: bool,
        rt: CTy,
    ) -> V {
        let t = self.lit_ty(e, rt);
        let CT::Range(et) = self.l.ct(t).clone() else {
            return self.unsupported("a range of a type that is not a range", e);
        };
        let (Some(lo), Some(hi)) = (lo, hi) else {
            return self.unsupported("a range without both ends outside `[...]`", e);
        };
        let l = self.expr(lo);
        if l.is_never() {
            return self.v_never(rt);
        }
        let l = self.coerce(l, et);
        let lo_o = self.take(l);
        let h = self.expr(hi);
        if h.is_never() {
            return self.v_never(rt);
        }
        let h = self.coerce(h, et);
        let hi_o = self.take(h);
        let bt = self.l.bool_t();
        self.v_rv(
            Rvalue::Aggregate(
                AggKind::Range,
                vec![lo_o, hi_o, Operand::Const(Const::Bool(incl), bt)],
            ),
            t,
        )
    }

    // ---- indexing

    /// What `base[...]` indexes, looking through refined types, `Lend` and `shared`.
    pub(crate) fn index_base(&mut self, t: CTy) -> (CTy, Vec<Proj>) {
        let mut t = t;
        let mut proj = Vec::new();
        loop {
            if let Some(b) = self.l.refined_base(t) {
                t = b;
                continue;
            }
            match self.l.ct(t).clone() {
                CT::Lend(x, _) => t = x,
                CT::Shared(x) => {
                    proj.push(Proj::Deref);
                    t = x;
                }
                _ => return (t, proj),
            }
        }
    }

    /// Whether `t` is a map, looking through refined types, `Lend` and `shared`.
    pub fn is_map(&mut self, t: CTy) -> bool {
        let (t, _) = self.index_base(t);
        matches!(self.l.ct(t), CT::Map(..))
    }

    /// Converts an index of any integer type to `int`. A `usize` that's too large
    /// becomes negative, so the bounds check rejects it.
    pub fn index_int(&mut self, iv: V) -> Operand {
        let o = self.read(&iv);
        let it = self.l.int_t();
        if iv.ty == it {
            return o;
        }
        self.cast(o, it)
    }

    /// The panic for an index out of range. It receives the index as an `int`, so for
    /// types with larger values it has to know that.
    fn index_panic(&self, iv: &V) -> &'static str {
        match self.l.m.ty(iv.ty) {
            Ty::Int(IntK::U64 | IntK::Usize) => "panic.index_u64",
            _ => "panic.index",
        }
    }

    /// Checks `0 <= i < len` and returns the index in a local. Panics with `say`
    /// if it's out of range.
    fn bounds_check(&mut self, i: Operand, len: Operand, say: &str, loc: String) -> LocalId {
        let it = self.l.int_t();
        let ix = self.plain(it);
        self.assign(Place::local(ix), Rvalue::Use(i));
        // One unsigned comparison is enough: lengths are never negative, and a negative
        // index becomes a huge unsigned number.
        let ut = self.l.m.intern(Ty::Int(IntK::U64));
        let (at, n) = (self.plain(ut), self.plain(ut));
        let x = Operand::Copy(Place::local(ix));
        self.assign(Place::local(at), Rvalue::Cast(x, ut));
        self.assign(Place::local(n), Rvalue::Cast(len.clone(), ut));
        let (at, n) = (
            Operand::Copy(Place::local(at)),
            Operand::Copy(Place::local(n)),
        );
        let bad = self.bin(BinOp::Ge, at, n);
        let ok = self.new_block();
        let badb = self.new_block();
        self.term(Terminator::Branch(bad, badb, ok));
        self.switch_to(badb);
        self.panic_intr(say, vec![Operand::Copy(Place::local(ix)), len], loc);
        self.switch_to(ok);
        ix
    }

    /// The place `base[index]` in the list or array at `bp`.
    fn elem_place(&mut self, bp: Place, index: &'p a::Expr, loc: String) -> Option<Place> {
        let iv = self.expr(index);
        if iv.is_never() {
            return None;
        }
        let say = self.index_panic(&iv);
        let io = self.index_int(iv);
        let it = self.l.int_t();
        let len = self.plain(it);
        self.assign(Place::local(len), Rvalue::Len(bp.clone()));
        let ix = self.bounds_check(io, Operand::Copy(Place::local(len)), say, loc);
        Some(bp.with(Proj::Index(ix)))
    }

    /// `base[index]` as a value.
    pub fn index_expr(
        &mut self,
        e: &'p a::Expr,
        base: &'p a::Expr,
        index: &'p a::Value,
        rt: CTy,
    ) -> V {
        if let Some(&d) = self.l.p.lend.views.get(&e.id) {
            return self.slice_view(e, d, base, &index.expr);
        }
        let bv = self.expr(base);
        if bv.is_never() {
            return self.v_never(rt);
        }
        let (t, proj) = self.index_base(bv.cty);
        let loc = self.loc(e.span);
        match self.l.ct(t).clone() {
            CT::List(et) | CT::Array(et, _) => {
                let bp = self.to_place(bv);
                let bp = Place {
                    proj: bp.proj.iter().cloned().chain(proj).collect(),
                    ..bp
                };
                let Some(pl) = self.elem_place(bp, &index.expr, loc) else {
                    return self.v_never(rt);
                };
                self.v_place(pl, false, et)
            }
            CT::Bytes => {
                let bp = self.to_place(bv);
                let iv = self.expr(&index.expr);
                if iv.is_never() {
                    return self.v_never(rt);
                }
                let io = self.index_int(iv);
                let it = self.l.int_t();
                let len = self.plain(it);
                self.assign(Place::local(len), Rvalue::Len(bp.clone()));
                let n = Operand::Copy(Place::local(len));
                let ix = self.bounds_check(io, n, "panic.index", loc);
                let u8t = self.l.m.intern(Ty::Int(IntK::U8));
                let pt = self.l.m.intern(Ty::Raw(u8t));
                let st = self.l.m.intern(Ty::Int(IntK::Isize));
                let p = self.intr("bytes.ptr", vec![], vec![Operand::Copy(bp)], pt);
                let ix = self.cast(Operand::Copy(Place::local(ix)), st);
                let args = vec![Operand::Copy(Place::local(p)), ix];
                let q = self.intr("ptr.within", vec![u8t], args, pt);
                let b = Rvalue::Use(Operand::Copy(Place::local(q).deref()));
                self.v_rv(b, rt)
            }
            CT::Map(kt, vt) => {
                let bp = self.to_place(bv);
                let Some(pl) = self.map_elem(bp, t, kt, vt, &index.expr, loc) else {
                    return self.v_never(rt);
                };
                self.v_place(pl, false, vt)
            }
            _ => {
                let n = self.l.said_name(t);
                self.unsupported(&format!("indexing `{n}`"), e)
            }
        }
    }

    /// The place of the value for key `k` in the map at `mp`. Panics if
    /// there's no such key.
    fn map_elem(
        &mut self,
        mp: Place,
        mt: CTy,
        kt: CTy,
        vt: CTy,
        k: &'p a::Expr,
        loc: String,
    ) -> Option<Place> {
        let kv = self.expr(k);
        if kv.is_never() {
            return None;
        }
        let kv = self.coerce(kv, kt);
        let mz = self.zty(mt);
        let (kz, vz) = (self.zty(kt), self.zty(vt));
        let mr = self.ref_of(mp, mz, false);
        let kr = self.borrow(kv.clone(), false);
        let pt = self.l.m.intern(Ty::Raw(vz));
        let found = self.intr("map.find", vec![kz, vz], vec![mr, kr], pt);
        let found = Place::local(found);
        let ut = self.l.m.intern(Ty::Int(IntK::Usize));
        let at = self.cast(Operand::Copy(found.clone()), ut);
        let null = Operand::Const(Const::Int(0, IntK::Usize), ut);
        let missing = self.bin(BinOp::Eq, at, null);
        let ok = self.new_block();
        let bad = self.new_block();
        self.term(Terminator::Branch(missing, bad, ok));
        self.bad_path(bad);
        let st = self.l.str_t();
        let shown = self.display(kv, true);
        let pre = Operand::Const(Const::Str("key not found: ".into()), st);
        let s = self.read(&shown);
        let m = self.intr("str.concat", vec![], vec![pre, s], st);
        self.bad_end(Operand::Move(Place::local(m)), loc, ok);
        let _ = STR;
        Some(found.deref())
    }

    /// The place that an assignment to `base[index]` writes to, or `None` if the base
    /// can't be indexed or the lowering never gets there.
    pub fn index_place(
        &mut self,
        e: &'p a::Expr,
        base: &'p a::Expr,
        index: &'p a::Value,
    ) -> Option<Place> {
        if let Some(&d) = self.l.p.lend.views.get(&e.id) {
            let v = self.slice_view(e, d, base, &index.expr);
            return (!v.is_never()).then(|| self.to_place(v));
        }
        let bp = self.place_expr(base)?;
        let bt = self.ety(base);
        let (t, proj) = self.index_base(bt);
        let bp = Place {
            proj: bp.proj.iter().cloned().chain(proj).collect(),
            ..bp
        };
        let loc = self.loc(e.span);
        match self.l.ct(t).clone() {
            CT::List(_) | CT::Array(..) => self.elem_place(bp, &index.expr, loc),
            CT::Map(kt, vt) => self.map_elem(bp, t, kt, vt, &index.expr, loc),
            _ => {
                let n = self.l.said_name(t);
                self.l
                    .err(format!("unsupported: assigning into `{n}` at {loc}"));
                None
            }
        }
    }

    /// `m[k] = v` (or `m[k] op= v`) on a map.
    pub fn map_assign(
        &mut self,
        place: &'p a::Expr,
        base: &'p a::Expr,
        index: &'p a::Value,
        value: V,
        op: Option<BinOp>,
        sp: zex_syntax::span::Span,
    ) {
        let Some(mp) = self.place_expr(base) else {
            return;
        };
        let bt = self.ety(base);
        let (t, proj) = self.index_base(bt);
        let mp = Place {
            proj: mp.proj.iter().cloned().chain(proj).collect(),
            ..mp
        };
        let CT::Map(kt, vt) = self.l.ct(t).clone() else {
            return;
        };
        let mz = self.zty(t);
        let (kz, vz) = (self.zty(kt), self.zty(vt));
        let value = match op {
            None => self.coerce(value, vt),
            Some(bop) => {
                let loc = self.loc(sp);
                let Some(old) = self.map_elem(mp.clone(), t, kt, vt, &index.expr, loc) else {
                    return;
                };
                let ov = self.v_place(old.clone(), false, vt);
                if let Some(oc) = self.l.p.lend.ops.get(&place.id) {
                    // Operator of the value's type (spec §26), as for any other place.
                    if oc.in_place {
                        self.user_op(place, &oc.method, ov, vec![value], VOID);
                        return;
                    }
                    let r = self.user_op(place, &oc.method, ov, vec![value], vt);
                    if !r.is_never() {
                        self.replace(old, r);
                    }
                    return;
                }
                let r = self.arith(sp, bop, ov, value, vt);
                if !r.is_never() {
                    self.replace(old, r);
                }
                return;
            }
        };
        let kv = self.expr(&index.expr);
        if kv.is_never() {
            return;
        }
        let kv = self.coerce(kv, kt);
        // The key belongs to someone else. Let the map clone it only if it
        // actually needs one.
        let lent = matches!(kv.k, VK::Place(_, false)) && self.l.m.needs_drop(kz);
        let ko = if lent {
            self.borrow(kv, false)
        } else {
            self.take(kv)
        };
        let vo = self.take(value);
        let r = self.ref_of(mp, mz, true);
        let void = self.l.void();
        let f = if lent { "map.put" } else { "map.insert" };
        self.intr(f, vec![kz, vz], vec![r, ko, vo], void);
    }

    /// Returns `v`, about to be assigned to `place` at `pl`, after testing the
    /// conditions of the record that contains the field. This way the record never
    /// holds a value that violates them.
    pub fn assigned(
        &mut self,
        place: &'p a::Expr,
        pl: &Place,
        v: V,
        sp: zex_syntax::span::Span,
    ) -> V {
        let E::Field { base, name } = &place.kind else {
            return v;
        };
        let bt = self.ety(base);
        let mut t = bt;
        while let CT::Lend(x, _) = self.l.ct(t).clone() {
            t = x;
        }
        let CT::Adt(d, targs) = self.l.ct(t).clone() else {
            return v;
        };
        let p = self.l.p;
        let Some((true, Shape::Record(fs))) =
            p.type_info.get(&d).map(|ti| (ti.has_where, &ti.shape))
        else {
            return v;
        };
        let zt = self.zty(t);
        let (Ty::Adt(id), Some((proj, _))) =
            (self.l.m.ty(zt).clone(), self.field_proj(bt, &name.name))
        else {
            return v;
        };
        let mut at = pl.clone();
        at.proj.truncate(at.proj.len().saturating_sub(proj.len()));
        let (ty, cty) = (v.ty, v.cty);
        let o = self.take(v);
        let new = self.at_place(&o);
        let map = self.l.adt_map(d, &targs);
        let mut vals = Vec::new();
        for (i, f) in fs.iter().enumerate() {
            let ft = self.l.tys.subst(f.ty, &map, None);
            vals.push(if f.name == name.name {
                new.clone()
            } else {
                self.adt_field_place(&at, id, None, i as u32, ft)
            });
        }
        let loc = self.loc(sp);
        self.adt_where(d, None, &vals, t, &WhereFail::Panic(loc));
        let k = match o {
            Operand::Const(c, _) => VK::Const(c),
            Operand::Copy(p) => VK::Place(p, false),
            Operand::Move(p) => VK::Place(p, true),
        };
        V { k, ty, cty }
    }

    /// Tests the `where` conditions on the parameters of `d`. The caller does this with
    /// its arguments right before the call at `sp` (spec §10).
    pub fn args_where(
        &mut self,
        d: DefId,
        fr: &Frame,
        params: &[(Mode, CTy)],
        args: &mut [Operand],
        sp: Span,
    ) {
        let decl = self.l.p.fn_decl(d);
        if decl.params.iter().all(|q| q.where_clause.is_none()) {
            return;
        }
        // The caller may itself be an instance of `d`.
        let saved = (self.vars.clone(), self.var_cty.clone());
        for ((q, &(mode, t)), o) in decl.params.iter().zip(params).zip(args.iter_mut()) {
            if let Operand::Const(_, ct) = o {
                let l = self.plain(*ct);
                self.assign(Place::local(l), Rvalue::Use(o.clone()));
                *o = Operand::Copy(Place::local(l));
            }
            let (Operand::Copy(pl) | Operand::Move(pl)) = &*o else {
                continue;
            };
            let zt = self.zty(t);
            let by_value = mode != Mode::Mut && self.l.pass_ty(mode, t) == zt;
            let pl = if by_value { pl.clone() } else { pl.deref() };
            self.vars.insert(q.id, pl);
            self.var_cty.insert(q.id, t);
        }
        let loc = self.loc(sp);
        let caller = std::mem::replace(&mut self.fr, fr.clone());
        self.param_where(&decl.params, Some(loc));
        self.fr = caller;
        (self.vars, self.var_cty) = saved;
    }

    /// Tests the `where` conditions of parameters that are variables here. Violations
    /// are reported at `at`, or at the parameter without one.
    pub fn param_where(&mut self, params: &'p [a::Param], at: Option<String>) {
        let mut items = Vec::new();
        for q in params {
            let Some(w) = &q.where_clause else { continue };
            let Some(pl) = self.vars.get(&q.id).cloned() else {
                continue;
            };
            let t = self.var_cty.get(&q.id).copied().unwrap_or(INT);
            items.push((q, w, pl, t));
        }
        for (q, w, pl, t) in items {
            let loc = at.clone().unwrap_or_else(|| self.loc(q.span));
            let item = WhereItem {
                name: q.name.name.clone(),
                cond: w,
                it_id: w.id,
                val: pl,
                cty: t,
            };
            self.where_checks(&[], vec![item], None, &WhereFail::Panic(loc));
        }
    }

    /// The variable a node refers to (`Res::Local`), for code that needs its id.
    pub fn local_of(&self, e: &a::Expr) -> Option<NodeId> {
        match self.l.p.res.get(&e.id) {
            Some(Res::Local(id)) => Some(*id),
            _ => None,
        }
    }

    /// If the definition is a variant, its owner and index.
    pub fn as_variant(&self, d: DefId) -> Option<(DefId, usize)> {
        match self.l.p.def(d).kind {
            DefKind::Variant { owner, index } => Some((owner, index)),
            _ => None,
        }
    }
}

impl Fx<'_, '_> {
    /// Whether values of `t` own everything they contain: no borrow,
    /// closure, interface value, sequence, raw pointer or `Cell` anywhere
    /// inside. Such values may be copied into memory that the borrow checks
    /// can't see (`repeat_lit`).
    fn owns_only(&mut self, t: TyId) -> bool {
        let mut seen = std::collections::HashSet::from([t]);
        let mut todo = vec![t];
        while let Some(x) = todo.pop() {
            crate::pay(1);
            let parts: Vec<TyId> = match self.l.m.ty(x).clone() {
                Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Bytes
                | Ty::Duration
                | Ty::Size => Vec::new(),
                Ty::Tuple(ts) => ts,
                Ty::Adt(a) => match &self.l.m.adts[a.ix()].kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    AdtKind::Choice(vs) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| f.ty))
                        .collect(),
                },
                Ty::Opt(a)
                | Ty::List(a)
                | Ty::Set(a)
                | Ty::Range(a)
                | Ty::Array(a, _)
                | Ty::Shared(a)
                | Ty::Weak(a)
                | Ty::Box(a) => vec![a],
                Ty::Res(a, b) | Ty::Map(a, b) => vec![a, b],
                Ty::Cell(_)
                | Ty::Ptr(..)
                | Ty::Raw(_)
                | Ty::Fn(..)
                | Ty::FnPtr(..)
                | Ty::CFn(..)
                | Ty::Dyn(_)
                | Ty::Seq(..) => return false,
            };
            for p in parts {
                if seen.insert(p) {
                    todo.push(p);
                }
            }
        }
        true
    }
}
