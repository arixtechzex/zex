//! Glue, i.e. the functions that the compiler generates for a type.
//!
//! A glue function takes its value by pointer in `_1`. `_2` is the other operand
//! for `eq` and `cmp`, or the `nested` flag for `to_str`. Composite types are
//! taken apart here, one level at a time. Runtime types (`str`, lists, maps,
//! sets, boxes, `shared`, interface and function values) are left to intrinsics
//! and to the backend's `Drop`, which look up the glue for their parts in the
//! module's glue table.

use zex_check::program::Shape;
use zex_check::types::{Ty as CT, TyId as CTy, VOID};
use zex_syntax::ast::Mode;

use crate::fx::*;
use crate::ir::*;
use crate::lw::{Extra, Frame, L};

impl<'p> L<'p> {
    /// Generates the glue `kind` for type `t` as the body of `f`.
    pub fn lower_glue(&mut self, t: TyId, kind: GlueKind, f: FuncId) {
        let mut fx = Fx::new(self, f, Frame::default(), VOID);
        fx.push_scope(ScopeK::Fn);
        let ok = match kind {
            GlueKind::ToStr => fx.glue_to_str(t),
            GlueKind::Eq => fx.glue_eq(t),
            GlueKind::Cmp => fx.glue_cmp(t),
            GlueKind::Hash => fx.glue_hash(t),
            GlueKind::Clone => fx.glue_clone(t),
            GlueKind::Drop => fx.glue_drop(t),
            GlueKind::Parts => fx.glue_parts(t),
            GlueKind::Free => fx.glue_free(t),
            GlueKind::Rehome => fx.glue_rehome(t),
            GlueKind::Move => fx.glue_move(t),
        };
        if !ok {
            let n = fx.l.m.ty_name(t);
            fx.l.err(format!("unsupported: glue {kind:?} for `{n}`"));
            if !fx.is_dead() {
                fx.term(Terminator::Unreachable);
            }
            fx.finish();
            return;
        }
        if !fx.is_dead() {
            fx.do_exit(Exit::Return);
        }
        fx.finish();
    }

    /// Runs a `main` that can fail. On an error, prints it to stderr and returns exit
    /// code 1 (spec §15, point 15).
    pub fn lower_start(&mut self, f: FuncId, main: FuncId, test: bool) {
        let mut fx = Fx::new(self, f, Frame::default(), VOID);
        fx.push_scope(ScopeK::Fn);
        let rt = fx.l.m.func(main).ret_ty();
        let Ty::Res(_, e) = *fx.l.m.ty(rt) else {
            return;
        };
        let r = fx.temp(rt);
        fx.call(Callee::Func(main), vec![], Place::local(r), false);
        let p = Place::local(r);
        fx.per_variant(&p, 2, |fx, v| {
            if v == 1 {
                let ep = Place::local(r).with(Proj::Variant(1)).field(0);
                match fx.message(e, &ep) {
                    Some(msg) => {
                        let st = fx.l.str_t();
                        let pre = fx.c_str(if test { "" } else { "error: " });
                        let t = fx.intr("str.concat", vec![], vec![pre, msg], st);
                        let vt = fx.l.void();
                        fx.intr(
                            if test { "test.failed" } else { "io.eprint" },
                            vec![],
                            vec![Operand::Copy(Place::local(t))],
                            vt,
                        );
                    }
                    None => fx.l.err("unsupported: the error type of `main` or a test"),
                }
            }
            let it = fx.l.i32_t();
            fx.assign(
                Place::local(LocalId(0)),
                Rvalue::Use(Operand::Const(Const::Int(i128::from(v), IntK::I32), it)),
            );
        });
        fx.do_exit(Exit::Return);
        fx.finish();
    }

    /// `fn(value, loc) -> never`: panics because a `where` condition was violated.
    pub fn lower_broken(&mut self, f: FuncId, name: &str, t: CTy, rule: &str) {
        let mut fx = Fx::new(self, f, Frame::default(), VOID);
        fx.push_scope(ScopeK::Fn);
        let mut val = Place::local(LocalId(1));
        if fx.local_ty(LocalId(1)) != fx.zty(t) {
            val = val.deref();
        }
        let val = fx.v_place(val, false, t);
        let shown = fx.display(val, true);
        let st = fx.l.str_t();
        let pre = fx.c_str(&format!("condition violated: {name}: "));
        let s = fx.read(&shown);
        let m = fx.intr("str.concat", vec![], vec![pre, s], st);
        let post = fx.c_str(&format!(" violates {rule}"));
        let m = fx.intr(
            "str.concat",
            vec![],
            vec![Operand::Copy(Place::local(m)), post],
            st,
        );
        let nt = fx.l.m.intern(Ty::Never);
        let args = vec![
            Operand::Move(Place::local(m)),
            Operand::Copy(Place::local(LocalId(2))),
        ];
        fx.intr("panic.at", vec![], args, nt);
        fx.finish();
    }

    /// `rooted(a: Allocator): (*Record)?`: gets the record from the type inside `a` if
    /// that implements `Rooted` (lib/alloc/region.zex).
    pub fn lower_rooted(&mut self, f: FuncId) {
        let p = self.p;
        let lib = |d: &zex_check::program::Def| {
            p.modules[d.module].lib_named("alloc.block") && d.name == "Rooted"
        };
        let Some(i) = p.defs.iter().position(lib) else {
            return;
        };
        let iface = zex_check::types::DefId(i as u32);
        let vts: Vec<(VtableId, TyId)> = (0..self.m.vtables.len())
            .map(|i| (VtableId(i as u32), self.m.vtables[i].ty))
            .collect();
        let mut fx = Fx::new(self, f, Frame::default(), VOID);
        fx.push_scope(ScopeK::Fn);
        let a = Place::local(LocalId(1)).deref();
        let at = fx.place_ty(&a);
        let ret = Place::local(LocalId(0));
        let bt = fx.l.bool_t();
        for (vt, t) in vts {
            let Ty::Dyn(i) = *fx.l.m.ty(at) else { break };
            let known = fx.l.decl_of(t).and_then(|(d, _)| p.type_info.get(&d));
            if fx.l.m.vtables[vt.ix()].iface != i
                || !known.is_some_and(|k| k.impls.contains(&iface))
            {
                continue;
            }
            let is = fx.plain(bt);
            fx.assign(Place::local(is), Rvalue::DynIs(a.clone(), vt));
            let (yes, no) = (fx.new_block(), fx.new_block());
            fx.term(Terminator::Branch(Operand::Copy(Place::local(is)), yes, no));
            fx.switch_to(yes);
            let pt = fx.l.m.intern(Ty::Ptr(t, false));
            let q = fx.plain(pt);
            fx.assign(Place::local(q), Rvalue::DynData(a.clone(), vt));
            if let Some(r) = fx.glue_user(t, "record", &[&Place::local(q).deref()]) {
                fx.assign(ret.clone(), Rvalue::Aggregate(AggKind::Opt, vec![r]));
                fx.do_exit(Exit::Return);
            }
            fx.switch_to(no);
        }
        fx.assign(ret, Rvalue::Aggregate(AggKind::Opt, Vec::new()));
        fx.do_exit(Exit::Return);
        fx.finish();
    }

    /// Creates the glue that the backend looks up in the table, which is the drop glue
    /// of every type that a `drop` or an intrinsic might drop. Returns whether this
    /// queued anything new.
    pub fn complete_glue(&mut self) -> bool {
        let before = self.queue.len();
        let mut drops = Vec::new();
        for f in &self.m.funcs {
            for b in &f.blocks {
                match &b.term {
                    Terminator::Drop { place, .. } => {
                        drops.extend(self.m.place_ty(f, place).ok());
                    }
                    Terminator::Call {
                        callee: Callee::Intrinsic(_, ts),
                        ..
                    } => drops.extend(ts),
                    _ => {}
                }
            }
        }
        for t in drops {
            match self.m.ty(t) {
                // The backend drops these without any glue.
                Ty::Str | Ty::Bytes | Ty::Dyn(_) | Ty::Fn(..) | Ty::Seq(..) => {}
                &Ty::Box(x) => {
                    self.glue(x, GlueKind::Free);
                }
                _ if self.m.needs_drop(t) => {
                    self.glue(t, GlueKind::Drop);
                }
                _ => {}
            }
        }
        self.queue.len() > before
    }
}

/// Scalars are compared, hashed and formatted directly by the backend.
pub fn is_scalar(t: &Ty) -> bool {
    matches!(
        t,
        Ty::Bool
            | Ty::Char
            | Ty::Int(_)
            | Ty::F32
            | Ty::F64
            | Ty::Duration
            | Ty::Size
            | Ty::Void
            | Ty::Raw(_)
            | Ty::CFn(..)
    )
}

impl<'a, 'p> Fx<'a, 'p> {
    fn ga(&self) -> Place {
        Place::local(LocalId(1)).deref()
    }
    fn gb(&self) -> Place {
        Place::local(LocalId(2)).deref()
    }
    fn ret(&self) -> Place {
        Place::local(LocalId(0))
    }

    pub fn c_str(&mut self, s: &str) -> Operand {
        let t = self.l.str_t();
        Operand::Const(Const::Str(s.to_string()), t)
    }
    fn c_bool(&mut self, b: bool) -> Operand {
        let t = self.l.bool_t();
        Operand::Const(Const::Bool(b), t)
    }
    fn c_int(&mut self, v: i128) -> Operand {
        let t = self.l.int_t();
        Operand::Const(Const::Int(v, IntK::Int), t)
    }
    fn u64_t(&mut self) -> TyId {
        self.l.m.intern(Ty::Int(IntK::U64))
    }

    /// Turns the operand into an owned value: moves a temporary, retains a borrowed
    /// `str`, and leaves a constant as it is.
    fn owned(&mut self, o: Operand) -> Operand {
        match o {
            Operand::Copy(p) => {
                if let Some(l) = p.as_local() {
                    if self.locals[l.ix()].kind == LocalKind::Owner {
                        return Operand::Move(p);
                    }
                }
                let t = self.place_ty(&p);
                if !self.l.m.needs_drop(t) {
                    return Operand::Copy(p);
                }
                let r = self.temp(t);
                self.assign(Place::local(r), Rvalue::Retain(p));
                Operand::Move(Place::local(r))
            }
            o => o,
        }
    }

    fn set_ret(&mut self, o: Operand) {
        let o = self.owned(o);
        let r = self.ret();
        self.assign(r, Rvalue::Use(o));
    }

    fn rv_local(&mut self, ty: TyId, r: Rvalue) -> Operand {
        let l = self.temp(ty);
        self.assign(Place::local(l), r);
        Operand::Copy(Place::local(l))
    }

    fn disc(&mut self, p: &Place) -> Operand {
        let it = self.l.int_t();
        self.rv_local(it, Rvalue::Discriminant(p.clone()))
    }

    /// Calls glue `kind` of `t` with pointers to the places.
    fn call_glue(
        &mut self,
        t: TyId,
        kind: GlueKind,
        ps: &[&Place],
        extra: Vec<Operand>,
    ) -> Operand {
        let g = self.l.glue(t, kind);
        let mut args = Vec::new();
        for p in ps {
            let a = self.ref_of((*p).clone(), t, false);
            args.push(a);
        }
        args.extend(extra);
        let rt = self.l.m.func(g).ret_ty();
        let r = self.temp(rt);
        self.call(Callee::Func(g), args, Place::local(r), false);
        Operand::Copy(Place::local(r))
    }

    /// The parts of the record, tuple, range or variant at `p`, as stored
    /// types and places.
    fn parts(&mut self, t: TyId, p: &Place, variant: Option<u32>) -> Vec<(TyId, Place)> {
        match (self.l.m.ty(t).clone(), variant) {
            (Ty::Tuple(ts), _) => ts
                .iter()
                .enumerate()
                .map(|(i, &x)| (x, p.field(i as u32)))
                .collect(),
            (Ty::Range(x), _) => vec![(x, p.field(0)), (x, p.field(1))],
            (Ty::Opt(x), Some(1)) => vec![(x, p.with(Proj::Variant(1)).field(0))],
            (Ty::Opt(_), _) => Vec::new(),
            (Ty::Res(x, _), Some(0)) => vec![(x, p.with(Proj::Variant(0)).field(0))],
            (Ty::Res(_, e), Some(_)) => vec![(e, p.with(Proj::Variant(1)).field(0))],
            (Ty::Adt(id), v) => {
                let fs: Vec<TyId> = match (&self.l.m.adts[id.ix()].kind, v) {
                    (AdtKind::Record(fs), _) => fs.iter().map(|f| f.ty).collect(),
                    (AdtKind::Choice(vs), Some(v)) => {
                        vs[v as usize].fields.iter().map(|f| f.ty).collect()
                    }
                    _ => Vec::new(),
                };
                let base = match v {
                    Some(v) if matches!(self.l.m.adts[id.ix()].kind, AdtKind::Choice(_)) => {
                        p.with(Proj::Variant(v))
                    }
                    _ => p.clone(),
                };
                fs.iter()
                    .enumerate()
                    .map(|(i, &x)| (x, base.field(i as u32)))
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// Number of variants of a choice-like type: `T?`, `T!` or a choice.
    fn variants(&self, t: TyId) -> Option<u32> {
        match self.l.m.ty(t) {
            Ty::Opt(_) | Ty::Res(..) => Some(2),
            Ty::Adt(id) => match &self.l.m.adts[id.ix()].kind {
                AdtKind::Choice(vs) => Some(vs.len() as u32),
                AdtKind::Record(_) => None,
            },
            _ => None,
        }
    }

    /// Switches on the variant of the value at `p`. `each` lowers a single variant and
    /// has to end where its code continues. Joins all of them afterwards.
    fn per_variant(&mut self, p: &Place, n: u32, mut each: impl FnMut(&mut Self, u32)) {
        let d = self.disc(p);
        let join = self.new_block();
        let blocks: Vec<BlockId> = (0..n).map(|_| self.new_block()).collect();
        let other = self.new_block();
        let cases = blocks
            .iter()
            .enumerate()
            .map(|(i, &b)| (i as i128, b))
            .collect();
        self.term(Terminator::Switch(d, cases, other));
        self.switch_to(other);
        self.term(Terminator::Unreachable);
        for (v, b) in blocks.into_iter().enumerate() {
            self.switch_to(b);
            self.push_scope(ScopeK::Temps);
            each(self, v as u32);
            self.pop_scope();
            if !self.is_dead() {
                self.goto(join);
            }
        }
        self.switch_to(join);
    }

    // ---- user-defined methods

    /// Calls the user's method `name` of an ADT with these places: first the receiver,
    /// then the other parameters, each passed as the method expects it.
    fn glue_user(&mut self, t: TyId, name: &str, ps: &[&Place]) -> Option<Operand> {
        let (d, args) = self.l.decl_of(t)?;
        let p = self.l.p;
        let md = *p.type_info.get(&d)?.methods.get(name)?;
        p.fn_decl(md).body.as_ref()?;
        let ct = self.l.tys.intern(CT::Adt(d, args.clone()));
        let (subs, st) = self.l.of_type(md, d, &args, ct);
        let f = self.l.inst(md, subs, st);
        let params: Vec<TyId> = {
            let func = self.l.m.func(f);
            (1..=func.params).map(|i| func.locals[i].ty).collect()
        };
        // Modes of all parameters, starting with `self`. If a value is passed by copy to a
        // parameter that only reads it, it still belongs to the caller. Don't clone it
        // then, because the callee would never drop the clone.
        let modes: Vec<Mode> = {
            let s = p.fn_sigs.get(&md)?;
            s.self_mode
                .into_iter()
                .chain(s.params.iter().map(|pi| pi.mode))
                .collect()
        };
        if params.len() != ps.len() || modes.len() != ps.len() {
            return None;
        }
        let mut ops = Vec::new();
        for ((pl, &pt), &mode) in ps.iter().zip(&params).zip(&modes) {
            let o = match self.l.m.ty(pt).clone() {
                Ty::Ptr(x, mt) if x == t => self.ref_of((*pl).clone(), t, mt),
                Ty::Raw(_) => Operand::Copy((*pl).clone()),
                _ if pt == t => match mode {
                    Mode::Own => self.g_clone(t, pl),
                    Mode::Read => Operand::Copy((*pl).clone()),
                    Mode::Mut | Mode::Const => return None,
                },
                _ => return None,
            };
            ops.push(o);
        }
        let rt = self.l.m.func(f).ret_ty();
        let r = self.temp(rt);
        self.call(Callee::Func(f), ops, Place::local(r), false);
        Some(Operand::Copy(Place::local(r)))
    }

    /// Virtual call of the interface method `name`, which takes no arguments.
    fn dyn_method(&mut self, t: TyId, name: &str, p: &Place) -> Option<Operand> {
        let Ty::Dyn(i) = self.l.m.ty(t).clone() else {
            return None;
        };
        let k = self.l.m.ifaces[i.ix()]
            .methods
            .iter()
            .position(|m| m.name == name && m.params.is_empty())?;
        let rt = self.l.m.ifaces[i.ix()].methods[k].ret;
        let a = self.ref_of(p.clone(), t, false);
        let r = self.temp(rt);
        self.call(
            Callee::Virtual(i, k as u32),
            vec![a],
            Place::local(r),
            false,
        );
        Some(Operand::Copy(Place::local(r)))
    }

    // ---- parts

    /// Formats the value at `p`. Returns an owned temporary or a constant.
    fn g_str(&mut self, t: TyId, p: &Place, nested: Operand) -> Operand {
        match self.l.m.ty(t).clone() {
            Ty::Box(x) | Ty::Shared(x) | Ty::Ptr(x, _) => self.g_str(x, &p.deref(), nested),
            Ty::Weak(_) => self.c_str("weak"),
            Ty::Cell(_) => self.c_str("Cell"),
            Ty::Fn(..) | Ty::FnPtr(..) | Ty::CFn(..) => self.c_str("<fn>"),
            Ty::Raw(_) => self.c_str("<ptr>"),
            Ty::Seq(..) => self.c_str("<seq>"),
            x if is_scalar(&x) || matches!(x, Ty::Str | Ty::Bytes) => {
                self.simple_text(t, Operand::Copy(p.clone()), nested)
            }
            _ => self.call_glue(t, GlueKind::ToStr, &[p], vec![nested]),
        }
    }

    /// Compares the values at `p` and `q` for equality, giving a `bool`.
    fn g_eq(&mut self, t: TyId, p: &Place, q: &Place) -> Operand {
        let bt = self.l.bool_t();
        match self.l.m.ty(t).clone() {
            Ty::Box(x) | Ty::Shared(x) | Ty::Ptr(x, _) => self.g_eq(x, &p.deref(), &q.deref()),
            Ty::Void => self.c_bool(true),
            x if is_scalar(&x) => self.rv_local(
                bt,
                Rvalue::BinOp(
                    BinOp::Eq,
                    Operand::Copy(p.clone()),
                    Operand::Copy(q.clone()),
                ),
            ),
            _ => self.call_glue(t, GlueKind::Eq, &[p, q], Vec::new()),
        }
    }

    /// -1, 0 or 1 if `x` is less than, equal to or greater than `y`.
    fn cmp3(&mut self, x: Operand, y: Operand) -> Operand {
        self.cmp3_by(x, y, false)
    }

    fn cmp3_by(&mut self, x: Operand, y: Operand, float: bool) -> Operand {
        let it = self.l.int_t();
        let bt = self.l.bool_t();
        let r = self.plain(it);
        let (less, notless, more, same, join) = (
            self.new_block(),
            self.new_block(),
            self.new_block(),
            self.new_block(),
            self.new_block(),
        );
        let lt = if float {
            self.float_before(x.clone(), y.clone())
        } else {
            self.rv_local(bt, Rvalue::BinOp(BinOp::Lt, x.clone(), y.clone()))
        };
        self.term(Terminator::Branch(lt, less, notless));
        self.switch_to(less);
        let m1 = self.c_int(-1);
        self.assign(Place::local(r), Rvalue::Use(m1));
        self.goto(join);
        self.switch_to(notless);
        let gt = if float {
            self.float_before(y, x)
        } else {
            self.rv_local(bt, Rvalue::BinOp(BinOp::Gt, x, y))
        };
        self.term(Terminator::Branch(gt, more, same));
        self.switch_to(more);
        let p1 = self.c_int(1);
        self.assign(Place::local(r), Rvalue::Use(p1));
        self.goto(join);
        self.switch_to(same);
        let z = self.c_int(0);
        self.assign(Place::local(r), Rvalue::Use(z));
        self.goto(join);
        self.switch_to(join);
        Operand::Copy(Place::local(r))
    }

    /// Orders the values at `p` and `q`, giving an `int`: -1, 0 or 1.
    fn g_cmp(&mut self, t: TyId, p: &Place, q: &Place) -> Operand {
        match self.l.m.ty(t).clone() {
            Ty::Box(x) | Ty::Shared(x) | Ty::Ptr(x, _) => self.g_cmp(x, &p.deref(), &q.deref()),
            Ty::Void => self.c_int(0),
            x if is_scalar(&x) => {
                let float = matches!(x, Ty::F32 | Ty::F64);
                self.cmp3_by(Operand::Copy(p.clone()), Operand::Copy(q.clone()), float)
            }
            _ => self.call_glue(t, GlueKind::Cmp, &[p, q], Vec::new()),
        }
    }

    /// Feeds the contents of the value at `p` to the `Hasher` at `h`. What one value
    /// feeds is never a prefix of what another value of the same type does, so a
    /// sequence of values can't be confused with a different one.
    pub(crate) fn g_hash(&mut self, t: TyId, p: &Place, h: &Place) {
        match self.l.m.ty(t).clone() {
            Ty::Box(x) | Ty::Shared(x) | Ty::Ptr(x, _) => self.g_hash(x, &p.deref(), h),
            Ty::Void => {}
            x if is_scalar(&x) => {
                let ut = self.u64_t();
                let r = self.intr("hash.bits", vec![t], vec![Operand::Copy(p.clone())], ut);
                self.hash_word(Operand::Copy(Place::local(r)), h);
            }
            _ => {
                let to = self.hasher(h);
                self.call_glue(t, GlueKind::Hash, &[p], vec![to]);
            }
        }
    }

    fn hasher(&mut self, h: &Place) -> Operand {
        let t = self.l.hasher_t();
        self.ref_of(h.clone(), t, true)
    }

    /// Feeds a `u64` to the `Hasher` at `h`.
    fn hash_word(&mut self, x: Operand, h: &Place) {
        let (to, vt) = (self.hasher(h), self.l.void());
        self.intr("hash.word", vec![], vec![to, x], vt);
    }

    /// Hashes a type that has its own `hash` method, which feeds the relevant
    /// parts to a `Hasher`.
    fn own_hash(&mut self, t: TyId, p: &Place, h: &Place) -> Option<()> {
        let (d, _) = self.l.decl_of(t)?;
        let m = *self.l.p.type_info.get(&d)?.methods.get("hash")?;
        self.l.p.fn_decl(m).body.as_ref()?;
        let vt = self.l.void();
        let (o, to) = (self.ref_of(p.clone(), t, false), self.hasher(h));
        self.intr("hash.own", vec![t], vec![o, to], vt);
        Some(())
    }

    /// Clones the value at `p`; the copy owns its parts.
    pub(crate) fn g_clone(&mut self, t: TyId, p: &Place) -> Operand {
        if !self.l.m.needs_drop(t) {
            return Operand::Copy(p.clone());
        }
        match self.l.m.ty(t).clone() {
            Ty::Str | Ty::Bytes | Ty::Shared(_) | Ty::Weak(_) => {
                let r = self.temp(t);
                self.assign(Place::local(r), Rvalue::Retain(p.clone()));
                Operand::Move(Place::local(r))
            }
            Ty::Box(x) => {
                let inner = self.g_clone(x, &p.deref());
                self.new_box(inner, x)
            }
            _ => {
                let o = self.call_glue(t, GlueKind::Clone, &[p], Vec::new());
                self.owned(o)
            }
        }
    }

    /// Drops the value at `p` if its type needs it.
    fn g_drop(&mut self, t: TyId, p: Place) {
        if self.l.m.needs_drop(t) {
            self.drop_place(p);
        }
    }

    /// Implements the functions of `core.value` for the value at `p`
    /// (and the one at `q`).
    pub(crate) fn value_op(&mut self, name: &str, t: TyId, p: Place, q: Option<Place>) -> Operand {
        match (name, q) {
            ("value.show", _) => {
                let nested = self.c_bool(true);
                self.g_str(t, &p, nested)
            }
            ("value.eq", Some(q)) => self.g_eq(t, &p, &q),
            ("value.cmp", Some(q)) => self.g_cmp(t, &p, &q),
            ("value.feed", Some(h)) => {
                self.g_hash(t, &p, &h);
                let vt = self.l.void();
                Operand::Const(Const::Void, vt)
            }
            ("value.copy", _) => self.g_clone(t, &p),
            ("value.destroy", _) => {
                self.g_drop(t, p);
                let vt = self.l.void();
                Operand::Const(Const::Void, vt)
            }
            _ => {
                self.l.err(format!("unsupported: `{name}`"));
                let vt = self.l.void();
                Operand::Const(Const::Void, vt)
            }
        }
    }

    /// The `message` of the error value at `p` (spec §13).
    fn message(&mut self, e: TyId, p: &Place) -> Option<Operand> {
        match self.l.m.ty(e).clone() {
            Ty::Str => Some(Operand::Copy(p.clone())),
            Ty::Box(x) | Ty::Shared(x) => self.message(x, &p.deref()),
            Ty::Adt(_) => self.glue_user(e, "message", &[p]),
            Ty::Dyn(_) => self.dyn_method(e, "message", p),
            _ => None,
        }
    }

    /// Glue for library collections just calls their method.
    fn coll_glue(&mut self, t: TyId, name: &str, ps: &[&Place]) -> bool {
        match self.glue_user(t, name, ps) {
            Some(r) => {
                self.set_ret(r);
                true
            }
            None => false,
        }
    }

    /// Address of the first element of the array at `p`. `mt` tells whether we're going
    /// to write there. If not, the array may be lent for reading only, and then nobody
    /// may take a `&mut` to it (`rights.rs`).
    pub(crate) fn elems(&mut self, p: &Place, x: TyId, mt: bool) -> Operand {
        let t = self.place_ty(p);
        let r = self.ref_of(p.clone(), t, mt);
        let rt = self.l.m.intern(Ty::Raw(x));
        self.cast(r, rt)
    }

    // ---- to_str

    fn glue_to_str(&mut self, t: TyId) -> bool {
        let a = self.ga();
        let q = Operand::Copy(Place::local(LocalId(2)));
        let tz = self.l.m.ty(t).clone();
        match tz {
            Ty::List(_) | Ty::Map(..) | Ty::Set(_) => {
                return self.coll_glue(t, "to_str", &[&a]);
            }
            Ty::Array(x, n) => {
                let st = self.l.str_t();
                let (p, n) = (self.elems(&a, x, false), self.c_int(i128::from(n)));
                let r = self.intr("array.to_str", vec![x], vec![p, n], st);
                self.set_ret(Operand::Copy(Place::local(r)));
            }
            Ty::Tuple(_) => {
                let parts = self.parts(t, &a, None);
                self.show_fields("(", &[], &parts);
            }
            Ty::Range(x) => {
                let st = self.l.str_t();
                let tr = self.c_bool(true);
                let lo = self.g_str(x, &a.field(0), tr.clone());
                let hi = self.g_str(x, &a.field(1), tr);
                let sep = self.plain(st);
                let (inc, exc, join) = (self.new_block(), self.new_block(), self.new_block());
                self.term(Terminator::Branch(Operand::Copy(a.field(2)), inc, exc));
                for (b, s) in [(inc, "..="), (exc, "..")] {
                    self.switch_to(b);
                    let c = self.c_str(s);
                    self.assign(Place::local(sep), Rvalue::Use(c));
                    self.goto(join);
                }
                self.switch_to(join);
                let b = self.text_start(16);
                for s in [lo, Operand::Copy(Place::local(sep)), hi] {
                    self.text_add(b, s);
                }
                let s = self.text_end(b);
                self.set_ret(s);
            }
            Ty::Opt(x) => {
                self.per_variant(&a, 2, |fx, v| {
                    if v == 0 {
                        let c = fx.c_str("none");
                        fx.set_ret(c);
                    } else {
                        let p = a.with(Proj::Variant(1)).field(0);
                        let s = fx.g_str(x, &p, q.clone());
                        fx.set_ret(s);
                    }
                });
            }
            Ty::Res(x, e) => {
                let mut ok = true;
                self.per_variant(&a, 2, |fx, v| {
                    if v == 0 {
                        let p = a.with(Proj::Variant(0)).field(0);
                        let s = fx.g_str(x, &p, q.clone());
                        fx.set_ret(s);
                    } else {
                        let p = a.with(Proj::Variant(1)).field(0);
                        match fx.message(e, &p) {
                            Some(s) => fx.set_ret(s),
                            None => {
                                ok = false;
                                fx.term(Terminator::Unreachable);
                            }
                        }
                    }
                });
                return ok;
            }
            Ty::Adt(id) => {
                if let Some(s) = self.glue_user(t, "to_str", &[&a]) {
                    self.set_ret(s);
                    return true;
                }
                let (d, _) = self.l.adt_src[id.ix()].clone();
                let p = self.l.p;
                let tname = p.def(d).name.clone();
                let shape = p.type_info.get(&d).map(|ti| ti.shape.clone());
                match self.l.m.adts[id.ix()].kind.clone() {
                    AdtKind::Record(fs) => {
                        let names: Vec<String> = fs.iter().map(|f| f.name.clone()).collect();
                        let parts = self.parts(t, &a, None);
                        self.show_fields(&format!("{tname}("), &names, &parts);
                    }
                    AdtKind::Choice(vs) => {
                        let n = vs.len() as u32;
                        self.per_variant(&a, n, |fx, v| {
                            let vd = &vs[v as usize];
                            let paren = match &shape {
                                Some(Shape::Choice(cs)) => {
                                    cs.get(v as usize).is_some_and(|c| c.fields.is_some())
                                }
                                _ => !vd.fields.is_empty(),
                            };
                            let head = format!("{tname}.{}", vd.name);
                            if !paren {
                                let c = fx.c_str(&head);
                                fx.set_ret(c);
                                return;
                            }
                            let names: Vec<String> =
                                vd.fields.iter().map(|f| f.name.clone()).collect();
                            let parts = fx.parts(t, &a, Some(v));
                            fx.show_fields(&format!("{head}("), &names, &parts);
                        });
                    }
                }
            }
            Ty::Dyn(i) => {
                // Only the code that created the value knows its type.
                let it = self.l.iface_src[i.ix()];
                let (i, k) = self.l.extra(it, Extra::Show);
                let (r, st) = (self.ref_of(a, t, false), self.l.str_t());
                let s = self.temp(st);
                self.call(Callee::Virtual(i, k), vec![r, q], Place::local(s), false);
                self.set_ret(Operand::Copy(Place::local(s)));
            }
            Ty::Box(_) | Ty::Shared(_) | Ty::Weak(_) | Ty::Cell(_) | Ty::Fn(..) | Ty::Seq(..) => {
                let s = self.g_str(t, &a, q);
                self.set_ret(s);
            }
            x if is_scalar(&x) || matches!(x, Ty::Str | Ty::Bytes) => {
                let s = self.simple_text(t, Operand::Copy(a), q);
                self.set_ret(s);
            }
            _ => return false,
        }
        true
    }

    /// Returns `head`, the fields with their names, and `)`.
    fn show_fields(&mut self, head: &str, names: &[String], parts: &[(TyId, Place)]) {
        let b = self.text_start(head.len() + 1 + parts.len() * 16);
        let mut label = head.to_string();
        for (i, (x, p)) in parts.iter().enumerate() {
            if i > 0 {
                label.push_str(", ");
            }
            if let Some(n) = names.get(i) {
                label.push_str(n);
                label.push_str(": ");
            }
            self.text_const(b, &label);
            label.clear();
            if matches!(self.l.m.ty(*x), Ty::Int(_)) {
                self.text_direct(b, *x, Operand::Copy(p.clone()));
                continue;
            }
            let tr = self.c_bool(true);
            let s = self.g_str(*x, p, tr);
            self.text_add(b, s);
        }
        label.push(')');
        self.text_const(b, &label);
        let s = self.text_end(b);
        self.set_ret(s);
    }

    // ---- eq

    /// Branches to `fail` at the first pair that isn't equal, otherwise to `pass`.
    fn eq_chain(&mut self, parts: Vec<(TyId, Place, Place)>, pass: BlockId, fail: BlockId) {
        for (x, p, q) in parts {
            let r = self.g_eq(x, &p, &q);
            let next = self.new_block();
            self.term(Terminator::Branch(r, next, fail));
            self.switch_to(next);
        }
        self.goto(pass);
    }

    fn pairs(&mut self, t: TyId, v: Option<u32>) -> Vec<(TyId, Place, Place)> {
        let (a, b) = (self.ga(), self.gb());
        let pa = self.parts(t, &a, v);
        let pb = self.parts(t, &b, v);
        pa.into_iter()
            .zip(pb)
            .map(|((x, p), (_, q))| (x, p, q))
            .collect()
    }

    fn glue_eq(&mut self, t: TyId) -> bool {
        let (a, b) = (self.ga(), self.gb());
        let tz = self.l.m.ty(t).clone();
        match tz {
            Ty::List(_) => return self.coll_glue(t, "eq", &[&a, &b]),
            Ty::Array(x, n) => {
                let bt = self.l.bool_t();
                let args = vec![
                    self.elems(&a, x, false),
                    self.elems(&b, x, false),
                    self.c_int(i128::from(n)),
                ];
                let r = self.intr("array.eq", vec![x], args, bt);
                self.set_ret(Operand::Copy(Place::local(r)));
                return true;
            }
            _ => {}
        }
        if matches!(tz, Ty::Map(..) | Ty::Set(_)) {
            return self.coll_glue(t, "eq", &[&a, &b]);
        }
        if matches!(tz, Ty::Str | Ty::Bytes) {
            let r = self.ret();
            self.call(
                Callee::Intrinsic("str.eq".into(), vec![t]),
                vec![Operand::Copy(a), Operand::Copy(b)],
                r,
                false,
            );
            return true;
        }
        if is_scalar(&tz) || matches!(tz, Ty::Box(_) | Ty::Shared(_)) {
            let r = self.g_eq(t, &a, &b);
            self.set_ret(r);
            return true;
        }
        if let Some(r) = self.glue_user(t, "eq", &[&a, &b]) {
            self.set_ret(r);
            return true;
        }
        let (pass, fail, join) = (self.new_block(), self.new_block(), self.new_block());
        match (&tz, self.variants(t)) {
            (Ty::Tuple(_) | Ty::Range(_), _) | (Ty::Adt(_), None) => {
                let mut ps = self.pairs(t, None);
                if matches!(tz, Ty::Range(_)) {
                    let bt = self.l.bool_t();
                    ps.insert(0, (bt, a.field(2), b.field(2)));
                }
                self.eq_chain(ps, pass, fail);
            }
            (_, Some(n)) => {
                let it = self.l.int_t();
                let da = self.disc(&a);
                let db = self.disc(&b);
                let bt = self.l.bool_t();
                let same = self.rv_local(bt, Rvalue::BinOp(BinOp::Eq, da.clone(), db));
                let next = self.new_block();
                self.term(Terminator::Branch(same, next, fail));
                self.switch_to(next);
                let blocks: Vec<BlockId> = (0..n).map(|_| self.new_block()).collect();
                let other = self.new_block();
                let cases = blocks
                    .iter()
                    .enumerate()
                    .map(|(i, &b)| (i as i128, b))
                    .collect();
                self.term(Terminator::Switch(da, cases, other));
                self.switch_to(other);
                self.term(Terminator::Unreachable);
                for (v, blk) in blocks.into_iter().enumerate() {
                    self.switch_to(blk);
                    let ps = self.pairs(t, Some(v as u32));
                    self.eq_chain(ps, pass, fail);
                }
                let _ = it;
            }
            _ => {
                for blk in [pass, fail, join] {
                    self.switch_to(blk);
                    self.term(Terminator::Unreachable);
                }
                return false;
            }
        }
        for (blk, v) in [(pass, true), (fail, false)] {
            self.switch_to(blk);
            let c = self.c_bool(v);
            let r = self.ret();
            self.assign(r, Rvalue::Use(c));
            self.goto(join);
        }
        self.switch_to(join);
        true
    }

    // ---- cmp

    /// At the first pair that differs, stores its order in `_0` and jumps to `join`. If
    /// all are equal, jumps to `same`.
    fn cmp_chain(&mut self, parts: Vec<(TyId, Place, Place)>, same: BlockId, join: BlockId) {
        let bt = self.l.bool_t();
        for (x, p, q) in parts {
            let c = self.g_cmp(x, &p, &q);
            let z = self.c_int(0);
            let e = self.rv_local(bt, Rvalue::BinOp(BinOp::Eq, c.clone(), z));
            let (next, ne) = (self.new_block(), self.new_block());
            self.term(Terminator::Branch(e, next, ne));
            self.switch_to(ne);
            let r = self.ret();
            self.assign(r, Rvalue::Use(c));
            self.goto(join);
            self.switch_to(next);
        }
        self.goto(same);
    }

    fn glue_cmp(&mut self, t: TyId) -> bool {
        let (a, b) = (self.ga(), self.gb());
        let tz = self.l.m.ty(t).clone();
        if let Ty::Array(x, n) = tz {
            let it = self.l.int_t();
            let n = self.c_int(i128::from(n));
            let args = vec![
                self.elems(&a, x, false),
                n.clone(),
                self.elems(&b, x, false),
                n,
            ];
            let r = self.intr("array.compare", vec![x], args, it);
            self.set_ret(Operand::Copy(Place::local(r)));
            return true;
        }
        if matches!(tz, Ty::Str | Ty::Bytes) {
            let name = if matches!(tz, Ty::Str) {
                "str.cmp"
            } else {
                "bytes.cmp"
            };
            let it = self.l.int_t();
            let r = self.intr(name, vec![], vec![Operand::Copy(a), Operand::Copy(b)], it);
            self.set_ret(Operand::Copy(Place::local(r)));
            return true;
        }
        if is_scalar(&tz) || matches!(tz, Ty::Box(_) | Ty::Shared(_)) {
            let r = self.g_cmp(t, &a, &b);
            self.set_ret(r);
            return true;
        }
        if let Some(r) = self.glue_user(t, "compare", &[&a, &b]) {
            let z = self.c_int(0);
            let s = self.cmp3(r, z);
            self.set_ret(s);
            return true;
        }
        let (same, join) = (self.new_block(), self.new_block());
        match (&tz, self.variants(t)) {
            (Ty::Tuple(_), _) | (Ty::Adt(_), None) => {
                let ps = self.pairs(t, None);
                self.cmp_chain(ps, same, join);
            }
            (Ty::Opt(_) | Ty::Adt(_), Some(n)) => {
                let it = self.l.int_t();
                let da = self.disc(&a);
                let db = self.disc(&b);
                let first = self.ga();
                let _ = (first, it);
                // Compare the variant index first, so `none` comes before any value.
                let c = self.cmp3(da.clone(), db);
                let bt = self.l.bool_t();
                let z = self.c_int(0);
                let e = self.rv_local(bt, Rvalue::BinOp(BinOp::Eq, c.clone(), z));
                let (next, ne) = (self.new_block(), self.new_block());
                self.term(Terminator::Branch(e, next, ne));
                self.switch_to(ne);
                let r = self.ret();
                self.assign(r, Rvalue::Use(c));
                self.goto(join);
                self.switch_to(next);
                let blocks: Vec<BlockId> = (0..n).map(|_| self.new_block()).collect();
                let other = self.new_block();
                let cases = blocks
                    .iter()
                    .enumerate()
                    .map(|(i, &b)| (i as i128, b))
                    .collect();
                self.term(Terminator::Switch(da, cases, other));
                self.switch_to(other);
                self.term(Terminator::Unreachable);
                for (v, blk) in blocks.into_iter().enumerate() {
                    self.switch_to(blk);
                    let ps = self.pairs(t, Some(v as u32));
                    self.cmp_chain(ps, same, join);
                }
            }
            _ => {
                for blk in [same, join] {
                    self.switch_to(blk);
                    self.term(Terminator::Unreachable);
                }
                return false;
            }
        }
        self.switch_to(same);
        let z = self.c_int(0);
        let r = self.ret();
        self.assign(r, Rvalue::Use(z));
        self.goto(join);
        self.switch_to(join);
        true
    }

    // ---- hash

    fn glue_hash(&mut self, t: TyId) -> bool {
        let (a, h) = (self.ga(), self.gb());
        let (tz, vt) = (self.l.m.ty(t).clone(), self.l.void());
        self.set_ret(Operand::Const(Const::Void, vt));
        if matches!(tz, Ty::Str | Ty::Bytes) {
            let name = if matches!(tz, Ty::Str) {
                "str.hash"
            } else {
                "bytes.hash"
            };
            let to = self.hasher(&h);
            self.intr(name, vec![], vec![Operand::Copy(a), to], vt);
            return true;
        }
        if is_scalar(&tz) || matches!(tz, Ty::Box(_) | Ty::Shared(_)) {
            self.g_hash(t, &a, &h);
            return true;
        }
        if matches!(tz, Ty::Adt(_)) && self.own_hash(t, &a, &h).is_some() {
            return true;
        }
        match (&tz, self.variants(t)) {
            (&Ty::List(x), _) => {
                let (p, n) = (a.field(0), a.field(1));
                let args = vec![Operand::Copy(p), Operand::Copy(n), self.hasher(&h)];
                self.intr("array.hash", vec![x], args, vt);
            }
            (&Ty::Array(x, n), _) => {
                let n = self.c_int(i128::from(n));
                let args = vec![self.elems(&a, x, false), n, self.hasher(&h)];
                self.intr("array.hash", vec![x], args, vt);
            }
            (Ty::Tuple(_), _) | (Ty::Adt(_), None) => {
                for (x, p) in self.parts(t, &a, None) {
                    self.g_hash(x, &p, &h);
                }
            }
            (_, Some(n)) => {
                let it = self.l.int_t();
                let d = self.disc(&a);
                let dp = match &d {
                    Operand::Copy(p) => p.clone(),
                    _ => return false,
                };
                self.g_hash(it, &dp, &h);
                self.per_variant(&a, n, |fx, v| {
                    for (x, p) in fx.parts(t, &a, Some(v)) {
                        fx.g_hash(x, &p, &h);
                    }
                });
            }
            _ => return false,
        }
        true
    }

    // ---- clone

    fn glue_clone(&mut self, t: TyId) -> bool {
        let a = self.ga();
        let tz = self.l.m.ty(t).clone();
        if !self.l.m.needs_drop(t) {
            let r = self.ret();
            self.assign(r, Rvalue::Use(Operand::Copy(a)));
            return true;
        }
        if matches!(tz, Ty::Adt(id) if self.l.m.adts[id.ix()].own_clone) {
            return self.coll_glue(t, "clone", &[&a]);
        }
        // If the checker knows the type, it catches this earlier (E0417). With two owners,
        // a resource would be released twice.
        if matches!(tz, Ty::Adt(id) if self.l.m.adts[id.ix()].user_drop.is_some()) {
            return false;
        }
        match (&tz, self.variants(t)) {
            (Ty::List(_) | Ty::Map(..) | Ty::Set(_), _) => {
                return self.coll_glue(t, "clone", &[&a]);
            }
            (&Ty::Array(x, n), _) => {
                // Same as for a tuple: this scope owns each copy until all of them exist, so
                // if one panics, the earlier ones are dropped. The alternative is to write
                // through a pointer to memory that has no owner yet, which the ownership
                // checks can't follow.
                let ops = (0..n)
                    .map(|i| self.g_clone(x, &a.with(Proj::ConstIndex(i))))
                    .collect();
                let r = self.ret();
                self.assign(r, Rvalue::Aggregate(AggKind::Array, ops));
            }
            (Ty::Str | Ty::Bytes | Ty::Shared(_) | Ty::Weak(_) | Ty::Box(_), _) => {
                let o = self.g_clone(t, &a);
                self.set_ret(o);
            }
            (Ty::Tuple(_) | Ty::Range(_), _) | (Ty::Adt(_), None) => {
                let mut ops = Vec::new();
                for (x, p) in self.parts(t, &a, None) {
                    ops.push(self.g_clone(x, &p));
                }
                let kind = match tz {
                    Ty::Tuple(_) => AggKind::Tuple,
                    Ty::Range(_) => {
                        ops.push(Operand::Copy(a.field(2)));
                        AggKind::Range
                    }
                    Ty::Adt(id) => AggKind::Adt(id, None),
                    _ => unreachable!(),
                };
                let r = self.ret();
                self.assign(r, Rvalue::Aggregate(kind, ops));
            }
            (_, Some(n)) => {
                self.per_variant(&a, n, |fx, v| {
                    let mut ops = Vec::new();
                    for (x, p) in fx.parts(t, &a, Some(v)) {
                        ops.push(fx.g_clone(x, &p));
                    }
                    let kind = match tz {
                        Ty::Opt(_) => AggKind::Opt,
                        Ty::Res(..) => AggKind::Res(v == 1),
                        Ty::Adt(id) => AggKind::Adt(id, Some(v)),
                        _ => unreachable!(),
                    };
                    let r = fx.ret();
                    fx.assign(r, Rvalue::Aggregate(kind, ops));
                });
            }
            _ => return false,
        }
        true
    }

    // ---- drop

    fn glue_drop(&mut self, t: TyId) -> bool {
        let a = self.ga();
        let tz = self.l.m.ty(t).clone();
        match (&tz, self.variants(t)) {
            (Ty::List(_) | Ty::Map(..), _) => {
                if self.glue_user(t, "drop", &[&a]).is_none() {
                    return false;
                }
            }
            (Ty::Set(_), _) => {
                let p = a.field(0);
                let pt = self.place_ty(&p);
                self.g_drop(pt, p);
            }
            (&(Ty::Shared(x) | Ty::Weak(x)), _) => {
                let name = match tz {
                    Ty::Shared(_) => "shared.drop",
                    _ => "weak.drop",
                };
                let vt = self.l.void();
                let p = Operand::Copy(Place::local(LocalId(1)));
                self.intr(name, vec![x], vec![p], vt);
            }
            (Ty::Cell(x), _) => {
                let x = *x;
                self.g_drop(x, a.deref());
            }
            (&Ty::Array(x, n), _) => {
                let args = vec![self.elems(&a, x, true), self.c_int(i128::from(n))];
                let vt = self.l.void();
                self.intr("block.destroy", vec![x], args, vt);
            }
            (Ty::Tuple(_) | Ty::Range(_), _) | (Ty::Adt(_), None) => {
                self.push_scope(ScopeK::Temps);
                self.end_parts(t, &a, None);
                self.user_drop(t);
                self.pop_scope();
            }
            (Ty::Adt(id), Some(_)) if self.l.m.adts[id.ix()].user_drop.is_some() => {
                // The user's `drop` may change the variant.
                let g = self.l.glue(t, GlueKind::Parts);
                self.push_scope(ScopeK::Temps);
                self.add_item(ItemK::Glue(g));
                self.user_drop(t);
                self.pop_scope();
            }
            (_, Some(_)) => return self.glue_parts(t),
            _ => return false,
        }
        let vt = self.l.void();
        let r = self.ret();
        self.assign(r, Rvalue::Use(Operand::Const(Const::Void, vt)));
        true
    }

    /// Drops the parts of the variant that the value currently has.
    fn glue_parts(&mut self, t: TyId) -> bool {
        let Some(n) = self.variants(t) else {
            return false;
        };
        let a = self.ga();
        self.per_variant(&a, n, |fx, v| fx.end_parts(t, &a, Some(v)));
        let vt = self.l.void();
        let r = self.ret();
        self.assign(r, Rvalue::Use(Operand::Const(Const::Void, vt)));
        true
    }

    /// Drops a value that has a block of its own, then frees the block.
    fn glue_free(&mut self, t: TyId) -> bool {
        let a = self.ga();
        self.push_scope(ScopeK::Temps);
        self.add_item(ItemK::Free(t));
        self.g_drop(t, a);
        self.pop_scope();
        let vt = self.l.void();
        let r = self.ret();
        self.assign(r, Rvalue::Use(Operand::Const(Const::Void, vt)));
        true
    }

    // ---- rehome

    /// Moves everything that the value at `p` owns into memory from the allocator `to`,
    /// except for `shared` values and what's already there.
    pub(crate) fn rehome(&mut self, p: Place, to: Operand) {
        let t = self.place_ty(&p);
        if !self.l.m.needs_drop(t) {
            return;
        }
        let vt = self.l.void();
        match *self.l.m.ty(t) {
            Ty::Shared(_) | Ty::Weak(_) | Ty::Seq(..) => {}
            Ty::Str | Ty::Bytes => {
                let name = match self.l.m.ty(t) {
                    Ty::Str => "str.rehome",
                    _ => "bytes.rehome",
                };
                let r = self.ref_of(p, t, true);
                self.intr(name, vec![], vec![r, to], vt);
            }
            Ty::Box(x) => {
                let raw = self.l.m.intern(Ty::Raw(x));
                let at = self.l.m.intern(Ty::Raw(raw));
                let r = self.ref_of(p, t, true);
                let q = self.plain(at);
                let o = self.cast(r, at);
                self.assign(Place::local(q), Rvalue::Use(o));
                let g = self.l.glue(x, GlueKind::Move);
                let bytes = self.bytes_t();
                let d = self.plain(bytes);
                let to = self.cast(to, bytes);
                let args = vec![Operand::Copy(Place::local(q).deref()), to];
                self.call(Callee::Func(g), args, Place::local(d), false);
                let o = self.cast(Operand::Copy(Place::local(d)), raw);
                self.assign(Place::local(q).deref(), Rvalue::Use(o));
            }
            Ty::Dyn(_) | Ty::Fn(..) => {
                self.l.moves = true;
                let r = self.ref_of(p, t, true);
                let bytes = self.bytes_t();
                let to = self.cast(to, bytes);
                self.intr("value.move", vec![t], vec![r, to], vt);
            }
            _ => {
                let r = self.ref_of(p, t, true);
                let g = self.l.glue(t, GlueKind::Rehome);
                let d = self.plain(vt);
                self.call(Callee::Func(g), vec![r, to], Place::local(d), false);
            }
        }
    }

    fn rehome_parts(&mut self, t: TyId, p: &Place, variant: Option<u32>, to: &Operand) {
        for (_, p) in self.parts(t, p, variant) {
            self.rehome(p, to.clone());
        }
    }

    fn glue_rehome(&mut self, t: TyId) -> bool {
        let a = self.ga();
        let to = Operand::Copy(Place::local(LocalId(2)));
        let to_p = Place::local(LocalId(2));
        // The collections in `lib/` know where their blocks are.
        let own = self.l.decl_of(t).is_some_and(|(d, _)| {
            let p = self.l.p;
            p.modules[p.def(d).module].is_lib
                && p.type_info
                    .get(&d)
                    .is_some_and(|i| i.methods.contains_key("rehome"))
        });
        let tz = self.l.m.ty(t).clone();
        match (&tz, self.variants(t)) {
            _ if own => {
                if self.glue_user(t, "rehome", &[&a, &to_p]).is_none() {
                    return false;
                }
            }
            (Ty::Cell(_), _) => self.rehome(a.deref(), to),
            (&Ty::Array(x, n), _) => {
                let args = vec![self.elems(&a, x, true), self.c_int(i128::from(n)), to];
                let vt = self.l.void();
                self.intr("block.rehome", vec![x], args, vt);
            }
            (Ty::Tuple(_) | Ty::Range(_), _) | (Ty::Adt(_), None) => {
                self.rehome_parts(t, &a, None, &to);
            }
            (_, Some(n)) => self.per_variant(&a, n, |fx, v| {
                fx.rehome_parts(t, &a, Some(v), &to);
            }),
            _ => return false,
        }
        let vt = self.l.void();
        let r = self.ret();
        self.assign(r, Rvalue::Use(Operand::Const(Const::Void, vt)));
        true
    }

    /// `*u8`
    fn bytes_t(&mut self) -> TyId {
        let byte = self.l.m.intern(Ty::Int(IntK::U8));
        self.l.m.intern(Ty::Raw(byte))
    }

    fn glue_move(&mut self, t: TyId) -> bool {
        let p = Place::local(LocalId(1));
        let rec = self.l.record_t();
        let to = self.cast(Operand::Copy(Place::local(LocalId(2))), rec);
        self.rehome(p.clone().deref(), to.clone());
        let (size, align) = self.l.m.layout(t);
        let ut = self.l.m.intern(Ty::Int(IntK::Usize));
        let n = |v: u64| Operand::Const(Const::Int(i128::from(v), IntK::Usize), ut);
        let bytes = self.bytes_t();
        let b = self.cast(Operand::Copy(p), bytes);
        let q = self.intr("block.move", vec![], vec![b, n(size), n(align), to], bytes);
        let r = self.ret();
        self.assign(r, Rvalue::Use(Operand::Copy(Place::local(q))));
        true
    }

    /// Drops the parts of the value at `p` at the end of the innermost scope, one after
    /// another, even if one of them panics.
    fn end_parts(&mut self, t: TyId, p: &Place, variant: Option<u32>) {
        for (x, p) in self.parts(t, p, variant).into_iter().rev() {
            if self.l.m.needs_drop(x) {
                self.add_item(ItemK::Drop(p));
            }
        }
    }

    /// Calls the user's `drop` (spec §17), before the fields are dropped.
    fn user_drop(&mut self, t: TyId) {
        let Ty::Adt(id) = self.l.m.ty(t).clone() else {
            return;
        };
        let Some(f) = self.l.m.adts[id.ix()].user_drop else {
            return;
        };
        let vt = self.l.void();
        let d = self.plain(vt);
        self.call(
            Callee::Func(f),
            vec![Operand::Copy(Place::local(LocalId(1)))],
            Place::local(d),
            false,
        );
    }
}
