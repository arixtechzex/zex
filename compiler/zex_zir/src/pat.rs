//! Lowers patterns: `match`, `fix` with a pattern, and the `else`, `try` and `fail`
//! forms of `T?` and `T!`.

use zex_check::program::{Res, Shape};
use zex_check::types::{Ty as CT, TyId as CTy, BOOL, VOID};
use zex_syntax::ast as a;
use zex_syntax::ast::{NodeId, PatKind};

use crate::expr::{V, VK};
use crate::fx::*;
use crate::ir::*;
use crate::sel::Sel;

/// A name bound by a pattern: its id, the place of its part of the value,
/// and its checker type.
#[derive(Clone, Debug)]
pub struct Bind {
    pub id: NodeId,
    pub name: String,
    pub place: Place,
    pub cty: CTy,
}

/// The local of a name, shared by all alternatives of an arm.
struct NameAt {
    id: NodeId,
    local: LocalId,
    cty: CTy,
    /// Where each alternative makes it point to its part (`point_at`).
    set: Vec<(BlockId, usize)>,
}

impl NameAt {
    fn new(id: NodeId, local: LocalId, cty: CTy) -> NameAt {
        NameAt {
            id,
            local,
            cty,
            set: Vec::new(),
        }
    }
}

impl<'a, 'p> Fx<'a, 'p> {
    // ---- tests

    /// Tests the value of type `cty` at `place` against `pat`. Continues
    /// if it matches, otherwise jumps to `fail`. With `in_match`, a
    /// pattern on a `T?` that's listed in `Program::pat_some` matches the
    /// value inside it (spec §13.2).
    pub fn pat_test(
        &mut self,
        pat: &'p a::Pattern,
        place: Place,
        cty: CTy,
        in_match: bool,
        fail: BlockId,
        binds: &mut Vec<Bind>,
    ) {
        let p = self.l.p;
        if matches!(pat.kind, PatKind::Wild | PatKind::Error) {
            return;
        }
        let mut cty = cty;
        while let Some(b) = self.l.refined_base(cty) {
            cty = b;
        }
        if let CT::Lend(x, _) = self.l.ct(cty).clone() {
            cty = x;
        }
        if let CT::Opt(inner) = self.l.ct(cty).clone() {
            // The checker determines which patterns look inside the optional, based on the
            // type as written. In `match x` with `x: T`, a `y` binds the whole value even if
            // `T` is `int?`. The interpreter does the same.
            if in_match && p.pat_some.contains(&pat.id) {
                self.disc_test(&place, 1, fail);
                // `x` matching a `T?` where `T` is itself optional: `T?` is the same as `T`, so
                // `x` is the whole value.
                if let PatKind::Name(_) = &pat.kind {
                    let bid = match p.res.get(&pat.id) {
                        Some(Res::Local(x)) => *x,
                        _ => pat.id,
                    };
                    let bt = p.local_tys.get(&bid).map(|&t| self.subst(t));
                    if bt == Some(cty) && !p.pat_variant.contains_key(&pat.id) {
                        return self.pat_test(pat, place, cty, false, fail, binds);
                    }
                }
                let payload = place.with(Proj::Variant(1)).field(0);
                return self.pat_test(pat, payload, inner, in_match, fail, binds);
            }
        }
        match &pat.kind {
            PatKind::Wild | PatKind::Error => {}
            PatKind::None => self.disc_test(&place, 0, fail),
            PatKind::Name(id) => {
                if let Some(vd) = p.pat_variant.get(&pat.id) {
                    let ix = self.as_variant(*vd).map(|(_, i)| i).unwrap_or(0);
                    self.disc_test(&place, ix as i128, fail);
                    return;
                }
                let bid = match p.res.get(&pat.id) {
                    Some(Res::Local(x)) => *x,
                    _ => pat.id,
                };
                let bt = p
                    .local_tys
                    .get(&bid)
                    .copied()
                    .map(|t| self.subst(t))
                    .unwrap_or(cty);
                binds.push(Bind {
                    id: bid,
                    name: id.name.clone(),
                    place,
                    cty: bt,
                });
            }
            PatKind::Lit(x) => {
                let lv = self.expr(x);
                let lv = self.coerce(lv, cty);
                let me = self.v_place(place, false, cty);
                let c = self.compare_eq(me, lv, BOOL);
                let co = self.read(&c);
                self.branch_or(co, fail);
            }
            PatKind::Range { lo, hi, inclusive } => {
                let lo = self.expr(lo);
                let lo = self.coerce(lo, cty);
                let hi = self.expr(hi);
                let hi = self.coerce(hi, cty);
                let (lo, hi) = (self.read(&lo), self.read(&hi));
                let v = Operand::Copy(place);
                let c1 = self.bin(BinOp::Le, lo, v.clone());
                self.branch_or(c1, fail);
                let op = if *inclusive { BinOp::Le } else { BinOp::Lt };
                let c2 = self.bin(op, v, hi);
                self.branch_or(c2, fail);
            }
            PatKind::Tuple(ps) => {
                let ts = match self.l.ct(cty).clone() {
                    CT::Tuple(ts) => ts,
                    _ => {
                        self.l.err("a tuple pattern on a value that is not a tuple");
                        return;
                    }
                };
                for (i, (sp, t)) in ps.iter().zip(ts).enumerate() {
                    self.pat_test(sp, place.field(i as u32), t, in_match, fail, binds);
                }
            }
            PatKind::Ctor { subs, .. } => {
                let CT::Adt(d, args) = self.l.ct(cty).clone() else {
                    let n = self.l.said_name(cty);
                    self.l
                        .err(format!("unsupported: a constructor pattern on `{n}`"));
                    return;
                };
                let zt = self.zty(cty);
                let Ty::Adt(id) = self.l.m.ty(zt).clone() else {
                    self.l
                        .err("a constructor pattern on a type that is not an ADT");
                    return;
                };
                let (vi, fields) = match (
                    p.type_info.get(&d).map(|ti| &ti.shape),
                    p.pat_variant.get(&pat.id),
                ) {
                    (Some(Shape::Record(fs)), None) => (None, fs.clone()),
                    (Some(Shape::Choice(vs)), Some(vd)) => {
                        match vs.iter().position(|v| v.def == *vd) {
                            Some(i) => (Some(i as u32), vs[i].fields.clone().unwrap_or_default()),
                            None => {
                                self.l.err("a pattern of an unknown variant");
                                return;
                            }
                        }
                    }
                    _ => {
                        self.l.err("a constructor pattern of a type without fields");
                        return;
                    }
                };
                if let Some(v) = vi {
                    self.disc_test(&place, v as i128, fail);
                }
                let map = self.l.adt_map(d, &args);
                for (i, sp) in subs.iter().enumerate() {
                    let idx = match &sp.name {
                        Some(n) => match fields.iter().position(|f| f.name == n.name) {
                            Some(k) => k,
                            None => {
                                self.l
                                    .err(format!("a pattern of an unknown field `{}`", n.name));
                                return;
                            }
                        },
                        None => i,
                    };
                    let Some(f) = fields.get(idx) else {
                        self.l.err("a pattern with too many fields");
                        return;
                    };
                    let ft = self.l.tys.subst(f.ty, &map, None);
                    let fp = self.adt_field_place(&place, id, vi, idx as u32, ft);
                    self.pat_test(&sp.pat, fp, ft, in_match, fail, binds);
                }
            }
        }
    }

    /// Continues if the discriminant of `place` is `v`, otherwise jumps to `fail`.
    fn disc_test(&mut self, place: &Place, v: i128, fail: BlockId) {
        let it = self.l.int_t();
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(place.clone()));
        let c = self.bin(
            BinOp::Eq,
            Operand::Copy(Place::local(d)),
            Operand::Const(Const::Int(v, IntK::Int), it),
        );
        self.branch_or(c, fail);
    }

    /// Continues if `c` is true, otherwise jumps to `fail`.
    fn branch_or(&mut self, c: Operand, fail: BlockId) {
        let ok = self.new_block();
        self.term(Terminator::Branch(c, ok, fail));
        self.switch_to(ok);
    }

    // ---- taking values apart

    /// Moves the parts named by the bindings `bs` out of the value at `place`
    /// (which we own, of ZIR type `ty`) into the locals `dests`. Any other
    /// parts that need dropping go to temporaries of their own. The paths are
    /// relative to `place`. If a local held the whole value, it's forgotten
    /// once the parts are out.
    fn explode(&mut self, place: Place, ty: TyId, bs: &[(LocalId, Vec<Proj>)]) {
        if let Some((d, _)) = bs.iter().find(|(_, p)| p.is_empty()) {
            self.assign(Place::local(*d), Rvalue::Use(Operand::Move(place)));
            return;
        }
        if bs.is_empty() {
            if self.l.m.needs_drop(ty) {
                let t = self.temp(ty);
                self.assign(Place::local(t), Rvalue::Use(Operand::Move(place)));
            }
            return;
        }
        match bs[0].1[0].clone() {
            Proj::Deref => {
                let Ty::Box(x) = self.l.m.ty(ty).clone() else {
                    self.l
                        .err("unsupported: taking a part out through a pointer");
                    return;
                };
                let r = self.unbox(Operand::Move(place), x);
                let rest: Vec<_> = bs.iter().map(|(d, p)| (*d, p[1..].to_vec())).collect();
                self.explode(Place::local(r), x, &rest);
            }
            first @ (Proj::Variant(_) | Proj::Field(_)) => {
                let (variant, skip) = match first {
                    Proj::Variant(v) => (Some(v), 1),
                    _ => (None, 0),
                };
                let base = match variant {
                    Some(v) => place.with(Proj::Variant(v)),
                    None => place.clone(),
                };
                let parts = self.part_types(ty, variant);
                // Unnamed parts are to be dropped in field order. The last temporary is dropped
                // first, so go backwards.
                for (j, pt) in parts.iter().enumerate().rev() {
                    let sub: Vec<_> = bs
                        .iter()
                        .filter(|(_, p)| matches!(p.get(skip), Some(Proj::Field(k)) if *k as usize == j))
                        .map(|(d, p)| (*d, p[skip + 1..].to_vec()))
                        .collect();
                    if sub.is_empty() && !self.l.m.needs_drop(*pt) {
                        continue;
                    }
                    self.explode(base.field(j as u32), *pt, &sub);
                }
                if let Some(l) = place.as_local() {
                    self.push(Stmt::Forget(l));
                }
            }
            _ => self
                .l
                .err("unsupported: taking apart a value at this place"),
        }
    }

    /// Makes the bindings own their parts of the value in the owner `root`. Names
    /// that need dropping take their part by move, and the rest of the value goes to
    /// temporaries that are dropped after the names. Other names get a copy.
    /// Anything borrowed by a view stays where it is. The innermost scope owns the
    /// names. `made` contains the locals created for them so far, which all
    /// alternatives of an arm share.
    fn own_binds(&mut self, root: LocalId, bs: &[Bind], temps: bool, made: &mut Vec<NameAt>) {
        let mut moved = Vec::new();
        let mut locals = Vec::new();
        for b in bs {
            let zt = self.zty(b.cty);
            let borrowed = !self.l.is_copy(b.cty) && self.through_ptr(&b.place);
            let drops = self.l.m.needs_drop(zt) && !borrowed;
            let there = made.iter().position(|m| m.id == b.id);
            let at = match there {
                Some(at) => at,
                None => {
                    let (t, kind) = match (borrowed, drops) {
                        (true, _) => (self.l.m.intern(Ty::Ptr(zt, true)), LocalKind::Plain),
                        (_, true) => (zt, LocalKind::Owner),
                        _ => (zt, LocalKind::Plain),
                    };
                    let l = self.new_local(t, kind, Some(b.name.clone()));
                    made.push(NameAt::new(b.id, l, b.cty));
                    made.len() - 1
                }
            };
            let l = made[at].local;
            if borrowed {
                self.point_at(&mut made[at], b.place.clone());
                self.vars.insert(b.id, Place::local(l).deref());
                self.var_cty.insert(b.id, b.cty);
                continue;
            }
            if drops && !self.l.is_copy(b.cty) {
                moved.push((l, b.place.proj.clone()));
            } else {
                let o = match drops {
                    true => Rvalue::Retain(b.place.clone()),
                    false => Rvalue::Use(Operand::Copy(b.place.clone())),
                };
                self.assign(Place::local(l), o);
            }
            locals.push((b.id, l, b.cty, drops && there.is_none()));
        }
        if !moved.is_empty() {
            let rt = self.local_ty(root);
            self.explode(Place::local(root), rt, &moved);
        }
        for (id, l, cty, owner) in locals {
            if owner {
                self.add_owner_at(l, temps);
            }
            self.vars.insert(id, Place::local(l));
            self.var_cty.insert(id, cty);
        }
    }

    /// Makes the name `n`, which is a pointer, point to `place`, in the block of one
    /// alternative. It's only a `&mut` if none of the alternatives gets there through a `&`
    /// or a `shared`, since something reached by reading must not be borrowed as `mut`.
    fn point_at(&mut self, n: &mut NameAt, place: Place) {
        let Ty::Ptr(to, mut change) = *self.l.m.ty(self.local_ty(n.local)) else {
            return self.l.err("internal: a name of a pattern is no pointer");
        };
        if change && self.reads(&place) {
            change = false;
            self.locals[n.local.ix()].ty = self.l.m.intern(Ty::Ptr(to, false));
            for (b, i) in &n.set {
                if let Stmt::Assign(_, Rvalue::Ref(_, m)) = &mut self.blocks[b.ix()].stmts[*i] {
                    *m = false;
                }
            }
        }
        self.assign(Place::local(n.local), Rvalue::Ref(place, change));
        n.set
            .push((self.cur, self.blocks[self.cur.ix()].stmts.len() - 1));
    }

    /// Whether the path to `p` dereferences a `&` or a `shared`.
    fn reads(&mut self, p: &Place) -> bool {
        (0..p.proj.len()).any(|i| {
            p.proj[i] == Proj::Deref && {
                let base = Place {
                    proj: p.proj[..i].to_vec(),
                    ..p.clone()
                };
                let t = self.place_ty(&base);
                matches!(self.l.m.ty(t), Ty::Ptr(_, false) | Ty::Shared(_))
            }
        })
    }

    /// Whether `p` is behind a pointer stored in its local, such as a
    /// borrowed field of a view.
    fn through_ptr(&mut self, p: &Place) -> bool {
        (0..p.proj.len()).any(|i| {
            p.proj[i] == Proj::Deref && {
                let base = Place {
                    proj: p.proj[..i].to_vec(),
                    ..p.clone()
                };
                let t = self.place_ty(&base);
                matches!(self.l.m.ty(t), Ty::Ptr(..))
            }
        })
    }

    /// Binds the names directly to their places (`match` and `match mut`).
    fn alias_binds(&mut self, bs: &[Bind], read: bool) {
        for b in bs {
            self.var_cty.insert(b.id, b.cty);
            if read && self.l.m.misaligned(&self.locals, &b.place) {
                // A field of a `@packed` record may not be aligned well enough for a pointer. Copy
                // it instead, which is fine because such records only contain plain data and
                // nobody borrows their fields as `mut`.
                let zt = self.place_ty(&b.place);
                let l = self.new_local(zt, LocalKind::Plain, Some(b.name.clone()));
                self.assign(Place::local(l), Rvalue::Use(Operand::Copy(b.place.clone())));
                self.vars.insert(b.id, Place::local(l));
                continue;
            }
            self.vars.insert(b.id, b.place.clone());
        }
    }

    /// Gives names of a Copy type their own copy, if the matched value changes while
    /// they are in use (`keep`), or for `all` of them.
    fn keep_binds(&mut self, bs: &[Bind], all: bool) {
        for b in bs {
            if !self.l.is_copy(b.cty) || !all && !self.l.facts.keep.contains(&b.id) {
                continue;
            }
            let zt = self.zty(b.cty);
            let Some(from) = self.vars.get(&b.id).cloned() else {
                continue;
            };
            let l = if self.l.m.needs_drop(zt) {
                let l = self.new_local(zt, LocalKind::Owner, Some(b.name.clone()));
                self.assign(Place::local(l), Rvalue::Retain(from));
                self.add_owner_at(l, !all);
                l
            } else {
                let l = self.new_local(zt, LocalKind::Plain, Some(b.name.clone()));
                self.assign(Place::local(l), Rvalue::Use(Operand::Copy(from)));
                l
            };
            self.vars.insert(b.id, Place::local(l));
        }
    }

    // ---- match

    pub fn match_expr(
        &mut self,
        e: &'p a::Expr,
        mode: a::UseMode,
        scrut: &'p a::Expr,
        arms: &'p [a::Arm],
        rt: CTy,
    ) -> V {
        let (root, sc, own) = match mode {
            a::UseMode::Mut => {
                let Some(pl) = self.place_expr(scrut) else {
                    return self.v_never(rt);
                };
                let t = self.ety(scrut);
                let pl = self.narrow_place(pl, t);
                (pl, t, false)
            }
            _ => {
                let v = self.expr(scrut);
                if v.is_never() {
                    return self.v_never(rt);
                }
                let sc = v.cty;
                if mode == a::UseMode::Own && self.l.m.needs_drop(v.ty) {
                    let ty = v.ty;
                    let o = self.take(v);
                    let t = self.temp(ty);
                    self.assign(Place::local(t), Rvalue::Use(o));
                    (Place::local(t), sc, true)
                } else {
                    (self.to_place(v), sc, false)
                }
            }
        };
        let mut sel = self.sel_start(e, rt);
        let join = self.new_block();
        for arm in arms {
            let next = self.new_block();
            self.push_scope(ScopeK::Temps);
            // For each alternative, test it and record where its names are.
            let mut alts: Vec<Vec<Bind>> = Vec::new();
            if arm.pats.len() == 1 {
                let mut bs = Vec::new();
                self.pat_test(&arm.pats[0], root.clone(), sc, true, next, &mut bs);
                self.alias_binds(&bs, mode != a::UseMode::Mut);
                alts.push(bs);
            } else {
                // Use one pointer per name, set by whichever alternative matched, plus the number
                // of that alternative (for `match own`).
                let found = self.new_block();
                let it = self.l.int_t();
                let which = self.plain(it);
                let mut ptrs: Vec<NameAt> = Vec::new();
                for (k, pat) in arm.pats.iter().enumerate() {
                    let fail = if k + 1 == arm.pats.len() {
                        next
                    } else {
                        self.new_block()
                    };
                    let mut bs = Vec::new();
                    self.pat_test(pat, root.clone(), sc, true, fail, &mut bs);
                    for b in &bs {
                        let bt = self.zty(b.cty);
                        let at = match ptrs.iter().position(|x| x.id == b.id) {
                            Some(at) => at,
                            None => {
                                let pt = self.l.m.intern(Ty::Ptr(bt, mode == a::UseMode::Mut));
                                let l = self.plain(pt);
                                ptrs.push(NameAt::new(b.id, l, b.cty));
                                ptrs.len() - 1
                            }
                        };
                        self.point_at(&mut ptrs[at], b.place.clone());
                    }
                    self.assign(
                        Place::local(which),
                        Rvalue::Use(Operand::Const(Const::Int(k as i128, IntK::Int), it)),
                    );
                    alts.push(bs);
                    self.goto(found);
                    self.switch_to(fail);
                }
                self.switch_to(found);
                for n in &ptrs {
                    self.vars.insert(n.id, Place::local(n.local).deref());
                    self.var_cty.insert(n.id, n.cty);
                }
                if own {
                    // Take out the parts as the alternative that matched says.
                    let guard_ok = self.guard(arm, next);
                    if guard_ok {
                        let body = self.new_block();
                        let blocks: Vec<BlockId> = alts.iter().map(|_| self.new_block()).collect();
                        let other = self.new_block();
                        let cases = blocks
                            .iter()
                            .enumerate()
                            .map(|(i, b)| (i as i128, *b))
                            .collect();
                        self.term(Terminator::Switch(
                            Operand::Copy(Place::local(which)),
                            cases,
                            other,
                        ));
                        self.switch_to(other);
                        self.term(Terminator::Unreachable);
                        let rl = root.as_local().expect("an owned scrutinee is a local");
                        let mut made = Vec::new();
                        for (k, b) in blocks.into_iter().enumerate() {
                            self.switch_to(b);
                            self.own_binds(rl, &alts[k], true, &mut made);
                            self.goto(body);
                        }
                        self.switch_to(body);
                    }
                    self.arm_body(arm, &mut sel, join);
                    self.switch_to(next);
                    continue;
                }
            }
            if !self.guard(arm, next) {
                self.arm_body(arm, &mut sel, join);
                self.switch_to(next);
                continue;
            }
            let bs = alts.pop().unwrap_or_default();
            if own {
                let rl = root.as_local().expect("an owned scrutinee is a local");
                self.own_binds(rl, &bs, true, &mut Vec::new());
            } else if mode == a::UseMode::Plain {
                self.keep_binds(&bs, false);
            }
            self.arm_body(arm, &mut sel, join);
            self.switch_to(next);
        }
        // The checker has proved that some arm always matches.
        if !self.is_dead() {
            self.term(Terminator::Unreachable);
        }
        self.switch_to(join);
        if self.is_never(rt) {
            self.term(Terminator::Unreachable);
            return self.v_never(rt);
        }
        self.sel_end(sel)
    }

    /// Lowers the guard of an arm. If it's false, jumps to `next`. Returns
    /// whether it ever completes.
    fn guard(&mut self, arm: &'p a::Arm, next: BlockId) -> bool {
        let Some(g) = &arm.guard else {
            return true;
        };
        self.push_scope(ScopeK::Temps);
        let gv = self.expr(g);
        if gv.is_never() {
            self.pop_scope();
            return false;
        }
        let bt = self.l.bool_t();
        let c = self.plain(bt);
        let o = self.read(&gv);
        self.assign(Place::local(c), Rvalue::Use(o));
        self.pop_scope();
        self.branch_or(Operand::Copy(Place::local(c)), next);
        true
    }

    /// Lowers the body of an arm as one of the choices of `sel`, then ends the arm's
    /// scope and jumps to `join`.
    fn arm_body(&mut self, arm: &'p a::Arm, sel: &mut Sel, join: BlockId) {
        if !self.is_dead() {
            self.mark(arm.body.span);
            let v = self.expr(&arm.body);
            self.sel_put(sel, v);
        }
        self.pop_scope();
        if !self.is_dead() {
            self.goto(join);
        }
    }

    // ---- let

    /// `fix` or `var` with a pattern that always matches. The names own their
    /// parts of the value.
    pub fn let_pattern(&mut self, pat: &'p a::Pattern, value: &'p a::Expr) {
        let v = self.expr(value);
        if v.is_never() {
            return;
        }
        let sc = v.cty;
        let ty = v.ty;
        if self.is_borrowed(&v) {
            let pl = self.to_place(v);
            return self.let_alias_of(pat, pl, sc);
        }
        let owned = self.l.m.needs_drop(ty);
        let root = if owned {
            let o = self.take(v);
            let t = self.temp(ty);
            self.assign(Place::local(t), Rvalue::Use(o));
            t
        } else {
            let o = self.read(&v);
            let t = self.plain(ty);
            self.assign(Place::local(t), Rvalue::Use(o));
            t
        };
        let fail = self.new_block();
        let mut bs = Vec::new();
        self.pat_test(pat, Place::local(root), sc, false, fail, &mut bs);
        let here = self.cur;
        self.switch_to(fail);
        self.term(Terminator::Unreachable);
        self.switch_to(here);
        self.own_binds(root, &bs, false, &mut Vec::new());
    }

    /// Collects the ids of the names that a pattern binds.
    pub fn pat_ids(&self, pat: &a::Pattern, out: &mut Vec<NodeId>) {
        let p = self.l.p;
        match &pat.kind {
            PatKind::Name(_) if !p.pat_variant.contains_key(&pat.id) => out.push(pat.id),
            PatKind::Ctor { subs, .. } => {
                for s in subs {
                    self.pat_ids(&s.pat, out);
                }
            }
            PatKind::Tuple(ps) => {
                for s in ps {
                    self.pat_ids(s, out);
                }
            }
            _ => {}
        }
    }

    /// `fix` with a pattern on a place, where the names borrow its parts.
    pub fn let_alias(&mut self, pat: &'p a::Pattern, value: &'p a::Expr) {
        let Some(pl) = self.place_expr(value) else {
            return;
        };
        let t = self.ety(value);
        let pl = self.narrow_place(pl, t);
        self.let_alias_of(pat, pl, t);
    }

    fn let_alias_of(&mut self, pat: &'p a::Pattern, pl: Place, t: CTy) {
        let fail = self.new_block();
        let mut bs = Vec::new();
        self.pat_test(pat, pl, t, false, fail, &mut bs);
        let here = self.cur;
        self.switch_to(fail);
        self.term(Terminator::Unreachable);
        self.switch_to(here);
        self.alias_binds(&bs, true);
        // The value may change while the names are in use.
        self.keep_binds(&bs, true);
    }

    // ---- T? and T!

    /// `lhs else rhs`.
    pub fn else_expr(&mut self, e: &'p a::Expr, lhs: &'p a::Expr, rhs: &'p a::Expr, rt: CTy) -> V {
        // The left side may itself be a choice, so register the scope
        // before lowering it.
        if !self.homes.contains_key(&e.id) {
            self.sel_home(e, self.scopes.len().saturating_sub(1));
        }
        let v = self.expr(lhs);
        if v.is_never() {
            return self.v_never(rt);
        }
        let v = self.keep(v);
        let (is_res, ok_cty, err_cty) = match self.l.ct(v.cty).clone() {
            CT::Opt(x) => (false, x, VOID),
            CT::Res(x, e) => (true, x, e),
            _ => {
                let n = self.l.said_name(v.cty);
                self.l.err(format!("`else` on a value of type `{n}`"));
                return self.v_never(rt);
            }
        };
        let zt = self.zty(rt);
        let mut sel = self.sel_start(e, rt);
        let p = self.to_place(v.clone());
        let it = self.l.int_t();
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(p));
        let (okb, badb, join) = (self.new_block(), self.new_block(), self.new_block());
        let (ok_ix, bad_ix) = if is_res { (0, 1) } else { (1, 0) };
        self.term(Terminator::Switch(
            Operand::Copy(Place::local(d)),
            vec![(ok_ix, okb), (bad_ix, badb)],
            badb,
        ));
        // There is a value.
        self.switch_to(okb);
        self.push_scope(ScopeK::Temps);
        if sel.r.is_some() {
            let whole = !is_res && zt == v.ty;
            let x = if whole {
                v.clone()
            } else {
                self.part(
                    v.clone(),
                    vec![Proj::Variant(ok_ix as u32), Proj::Field(0)],
                    ok_cty,
                )
            };
            self.sel_put(&mut sel, x);
        }
        self.pop_scope();
        self.goto(join);
        // There is none.
        self.switch_to(badb);
        self.push_scope(ScopeK::Temps);
        if is_res {
            let whole = match v.k.clone() {
                VK::Place(p, _) if self.l.facts.err_takes.contains(&e.id) => V {
                    k: VK::Place(p, true),
                    ..v.clone()
                },
                _ => v.clone(),
            };
            let ev = self.part(whole, vec![Proj::Variant(1), Proj::Field(0)], err_cty);
            if self.l.m.needs_drop(ev.ty) && !self.is_borrowed(&ev) {
                // Either `own err` takes it, or it's dropped at the end of the right side.
                let l = self.new_local(ev.ty, LocalKind::Owner, Some("err".to_string()));
                self.add_owner(l);
                self.store(Place::local(l), ev);
                self.vars.insert(e.id, Place::local(l));
            } else if self.is_borrowed(&ev) && !self.l.is_copy(ev.cty) {
                let ep = self.fixed_place(ev);
                self.vars.insert(e.id, ep);
            } else {
                let ev = self.own_temp(ev);
                let VK::Place(ep, _) = ev.k.clone() else {
                    unreachable!("own_temp gives a place")
                };
                self.vars.insert(e.id, ep);
            }
            self.var_cty.insert(e.id, err_cty);
        }
        let x = self.expr(rhs);
        self.sel_put(&mut sel, x);
        self.pop_scope();
        self.goto(join);
        self.switch_to(join);
        self.sel_end(sel)
    }

    /// Puts `v` in a temporary that we own, unless it's borrowed.
    fn keep(&mut self, v: V) -> V {
        if self.is_borrowed(&v) {
            return v;
        }
        self.own_temp(v)
    }

    /// `x?` or `try x`: the value inside, or else returns `none` or the error.
    pub fn try_expr(&mut self, x: &'p a::Expr, rt: CTy) -> V {
        match self.lent.get(&x.id).cloned() {
            Some(crate::lend::Lent::Ok(v)) => return self.coerce(v, rt),
            Some(crate::lend::Lent::Err(v)) => {
                self.fail_with(v);
                return self.v_never(rt);
            }
            None => {}
        }
        let v = self.expr(x);
        if v.is_never() {
            return self.v_never(rt);
        }
        let v = self.keep(v);
        let (is_res, ok_cty, err_cty) = match self.l.ct(v.cty).clone() {
            CT::Opt(x) => (false, x, VOID),
            CT::Res(x, e) => (true, x, e),
            _ => {
                let n = self.l.said_name(v.cty);
                self.l.err(format!("`try` on a value of type `{n}`"));
                return self.v_never(rt);
            }
        };
        let p = self.to_place(v.clone());
        let it = self.l.int_t();
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(p));
        let (okb, badb) = (self.new_block(), self.new_block());
        let (ok_ix, bad_ix) = if is_res { (0, 1) } else { (1, 0) };
        self.term(Terminator::Switch(
            Operand::Copy(Place::local(d)),
            vec![(ok_ix, okb), (bad_ix, badb)],
            badb,
        ));
        self.switch_to(badb);
        self.push_scope(ScopeK::Temps);
        if is_res {
            // If a variable owns the value, the error moves out of it.
            let whole = match v.k.clone() {
                VK::Place(p, _) if self.l.facts.err_takes.contains(&x.id) => V {
                    k: VK::Place(p, true),
                    ..v.clone()
                },
                _ => v.clone(),
            };
            let ev = self.part(whole, vec![Proj::Variant(1), Proj::Field(0)], err_cty);
            self.fail_with(ev);
        } else {
            let rp = self.ret_place.clone();
            self.assign(rp, Rvalue::Aggregate(AggKind::Opt, vec![]));
            let x = self.ret_exit();
            self.do_exit(x);
        }
        self.pop_scope();
        self.switch_to(okb);
        let out = self.part(v, vec![Proj::Variant(ok_ix as u32), Proj::Field(0)], ok_cty);
        self.coerce(out, rt)
    }

    /// `test.expect_fail(v)`: the error in `v`. Panics if there isn't one.
    pub fn expect_fail(&mut self, v: V, loc: String, rt: CTy) -> V {
        let v = self.keep(v);
        let CT::Res(ok_cty, err_cty) = *self.l.ct(v.cty) else {
            return self.v_never(rt);
        };
        let et = self.zty(err_cty);
        if self.is_borrowed(&v) && self.l.m.needs_drop(et) && !self.l.is_copy(err_cty) {
            self.l.err("internal: `test.expect_fail` of a borrow");
        }
        let p = self.to_place(v.clone());
        let it = self.l.int_t();
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(p));
        let (okb, badb) = (self.new_block(), self.new_block());
        self.term(Terminator::Switch(
            Operand::Copy(Place::local(d)),
            vec![(0, okb)],
            badb,
        ));
        self.bad_path(okb);
        let st = self.l.str_t();
        let x = self.part(v.clone(), vec![Proj::Variant(0), Proj::Field(0)], ok_cty);
        let x = self.display(x, true);
        let x = self.read(&x);
        let pre = self.c_str("expected an error, found ");
        let msg = self.intr("str.concat", vec![], vec![pre, x], st);
        self.bad_end(Operand::Move(Place::local(msg)), loc, badb);
        let e = self.part(v, vec![Proj::Variant(1), Proj::Field(0)], err_cty);
        self.coerce(e, rt)
    }

    /// Returns from the function with the error `v` (spec §10.2).
    pub fn fail_with(&mut self, v: V) {
        let ret_err = match self.l.ct(self.ret_cty).clone() {
            CT::Res(_, e) => e,
            _ => v.cty,
        };
        let v = self.coerce(v, ret_err);
        let o = self.take(v);
        let rp = self.ret_place.clone();
        self.assign(rp, Rvalue::Aggregate(AggKind::Res(true), vec![o]));
        let x = self.ret_exit();
        self.do_exit(x);
    }

    /// `fail x`: returns from the function with the error `x`.
    pub fn fail_expr(&mut self, x: &'p a::Expr, rt: CTy) -> V {
        let v = self.expr(x);
        if v.is_never() {
            return self.v_never(rt);
        }
        let err = match self.l.ct(self.ret_cty).clone() {
            CT::Res(_, e) => e,
            _ => {
                self.l.err("`fail` in a function that does not return `T!`");
                return self.v_never(rt);
            }
        };
        let v = self.coerce(v, err);
        let o = self.take(v);
        let rp = self.ret_place.clone();
        self.assign(rp, Rvalue::Aggregate(AggKind::Res(true), vec![o]));
        let x = self.ret_exit();
        self.do_exit(x);
        self.v_never(rt)
    }
}
