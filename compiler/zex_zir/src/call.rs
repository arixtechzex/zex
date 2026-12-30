//! Lowering of calls.

use zex_check::program::{ArgSrc, CallKind, DefKind, Shape};
use zex_check::types::{Ty as CT, TyId as CTy};
use zex_syntax::ast as a;
use zex_syntax::ast::Mode;

use crate::expr::V;
use crate::fx::*;
use crate::ir::*;
use crate::lw::{Frame, Subs};
use crate::method::Target;

impl<'a, 'p> Fx<'a, 'p> {
    pub fn call_expr(
        &mut self,
        e: &'p a::Expr,
        callee: &'p a::Expr,
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let p = self.l.p;
        let Some(info) = p.calls.get(&e.id) else {
            // In `panic("...").f()` there's no value whose `f` we could look up.
            if let Some((base, _)) = crate::method::method_parts(callee) {
                let t = self.raw_ety(base);
                if self.is_never(t) {
                    self.expr(base);
                    return self.v_never(rt);
                }
            }
            let loc = self.loc(e.span);
            self.l.err(format!(
                "unsupported: a call without call information at {loc}"
            ));
            return self.v_never(rt);
        };
        match &info.kind {
            CallKind::Fn(d) => {
                let (mut d, (mut subs, mut self_ty)) = (*d, self.call_subs(e));
                if matches!(p.def(d).kind, DefKind::IfaceMethod { .. }) {
                    // `T.f(args)`: use the `f` of the type that `T` stands for.
                    let t = self_ty.unwrap_or(zex_check::types::ERROR);
                    let Target::User(m, s, st) = self.resolve(e, t, &p.def(d).name) else {
                        return self.unsupported("a function of a type parameter", e);
                    };
                    (d, subs, self_ty) = (m, s, st.or(Some(t)));
                }
                self.fn_call(e, d, subs, self_ty, &info.args, args, Vec::new(), rt)
            }
            CallKind::BuiltinFn(name) => self.builtin(e, name, &info.args, args, rt),
            CallKind::Ctor(d) => self.ctor(e, *d, None, &info.args, args, rt, None),
            CallKind::VariantCtor(v) => match self.as_variant(*v) {
                Some((owner, _)) => self.ctor(e, owner, Some(*v), &info.args, args, rt, None),
                None => {
                    self.l
                        .err("a variant constructor of something not a variant");
                    self.v_never(rt)
                }
            },
            CallKind::RefinedNew(d) => self.refined_new(e, *d, &info.args, args, rt),
            CallKind::Check(d) => self.check_call(e, *d, &info.args, args, rt),
            CallKind::FromInt(d) => self.from_int(*d, &info.args, args, rt),
            CallKind::CollectionNew => self.collection_new(e, rt),
            CallKind::Method(_) | CallKind::Dyn(_) => {
                self.method_call(e, callee, &info.args, args, info.safe, rt)
            }
            CallKind::Value => self.value_call(e, callee, &info.args, args, rt),
        }
    }

    /// Calls a function value: `Call value(&f, args)`.
    fn value_call(
        &mut self,
        e: &'p a::Expr,
        callee: &'p a::Expr,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let ft = self.ety(callee);
        if let CT::CFn(ps, r) = self.l.ct(ft).clone() {
            let f = self.expr(callee);
            if f.is_never() {
                return self.v_never(rt);
            }
            let f = self.read(&f);
            return self.c_call(Callee::CValue, vec![f], &ps, r, srcs, args, rt);
        }
        let CT::Fn(ps, r) = self.l.ct(ft).clone() else {
            let loc = self.loc(e.span);
            self.l
                .err(format!("a call of a value that is not a function at {loc}"));
            return self.v_never(rt);
        };
        let f = self.expr(callee);
        if f.is_never() {
            return self.v_never(rt);
        }
        let fz = f.ty;
        let fp = self.to_place(f);
        let fref = self.ref_of(fp, fz, false);
        let Some(mut ops) = self.args(&ps, srcs, args, &Frame::default()) else {
            return self.v_never(rt);
        };
        let mut all = vec![fref];
        all.append(&mut ops);
        let zr = self.zty(r);
        let never = matches!(self.l.m.ty(zr), Ty::Never);
        let dest = self.temp(zr);
        self.call(Callee::Value, all, Place::local(dest), never);
        if never {
            return self.v_never(rt);
        }
        self.v_place(Place::local(dest), true, r)
    }

    /// Calls a C function. Every argument is a bitwise copy, and the callee owns none
    /// of them (spec §23). Arguments beyond `ps` belong to `...`.
    #[allow(clippy::too_many_arguments)]
    fn c_call(
        &mut self,
        callee: Callee,
        mut all: Vec<Operand>,
        ps: &[CTy],
        ret: CTy,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        for (i, s) in srcs.iter().enumerate() {
            let Some((x, _)) = self.arg_expr(s, args) else {
                return self.v_never(rt);
            };
            let t = match ps.get(i) {
                Some(t) => *t,
                None => self.ety(x),
            };
            let Some(o) = self.arg(Mode::Read, t, x) else {
                return self.v_never(rt);
            };
            let zt = self.zty(t);
            all.push(if self.l.pass_ty(Mode::Read, t) == zt {
                o
            } else {
                let pt = self.l.m.intern(Ty::Ptr(zt, false));
                let q = self.plain(pt);
                self.assign(Place::local(q), Rvalue::Use(o));
                Operand::Copy(Place::local(q).deref())
            });
        }
        let zr = self.zty(ret);
        let never = matches!(self.l.m.ty(zr), Ty::Never);
        let dest = self.temp(zr);
        self.call_c(callee, all, Place::local(dest), never);
        if never {
            return self.v_never(rt);
        }
        self.v_place(Place::local(dest), true, ret)
    }

    /// Type arguments of a call, in the caller's frame.
    pub fn call_subs(&mut self, e: &a::Expr) -> (Subs, Option<CTy>) {
        let p = self.l.p;
        let raw = p.lend.call_subs.get(&e.id).cloned().unwrap_or_default();
        let subs: Subs = raw.into_iter().map(|(g, t)| (g, self.subst(t))).collect();
        let st = p.lend.call_self.get(&e.id).copied().map(|t| self.subst(t));
        (subs, st)
    }

    /// The argument expression for parameter source `src`, and whether it's a default
    /// value, which is lowered in the callee's frame.
    pub(crate) fn arg_expr(
        &mut self,
        src: &ArgSrc,
        args: &'p [a::Arg],
    ) -> Option<(&'p a::Expr, bool)> {
        match src {
            ArgSrc::Arg(i) => args.get(*i).map(|x| (&x.value.expr, false)),
            ArgSrc::Default(id) => {
                let v = self.l.default_value(*id);
                if v.is_none() {
                    self.l
                        .err("unsupported: a default argument that was not found");
                }
                v.map(|v| (v, true))
            }
        }
    }

    /// Lowers the arguments of a call to operands for `params`.
    pub fn args(
        &mut self,
        params: &[(Mode, CTy)],
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        callee_fr: &Frame,
    ) -> Option<Vec<Operand>> {
        let mut out = Vec::new();
        for (i, src) in srcs.iter().enumerate() {
            let Some(&(mode, t)) = params.get(i) else {
                self.l.err("a call with more arguments than parameters");
                return None;
            };
            let (val, default) = self.arg_expr(src, args)?;
            let saved = if default {
                Some(std::mem::replace(&mut self.fr, callee_fr.clone()))
            } else {
                None
            };
            let o = self.arg(mode, t, val);
            if let Some(s) = saved {
                self.fr = s;
            }
            out.push(o?);
        }
        Some(out)
    }

    /// Lowers one argument for a parameter of mode `mode` and type `t`.
    pub fn arg(&mut self, mode: Mode, t: CTy, val: &'p a::Expr) -> Option<Operand> {
        match mode {
            Mode::Mut => {
                let pl = self.place_expr(val)?;
                let zt = self.zty(t);
                Some(self.ref_of(pl, zt, true))
            }
            Mode::Own => {
                let v = self.expr(val);
                if v.is_never() {
                    return None;
                }
                let v = self.coerce(v, t);
                Some(self.take(v))
            }
            _ => {
                let before = self.lend_dyn.replace(val.id);
                let v = self.expr(val);
                self.lend_dyn = before;
                if v.is_never() {
                    return None;
                }
                let v = self.coerce(v, t);
                let zt = self.zty(t);
                let pt = self.l.pass_ty(mode, t);
                if pt == zt {
                    Some(self.read(&v))
                } else {
                    Some(self.borrow(v, false))
                }
            }
        }
    }

    /// Calls `d`, as an instance for `subs`. `pre` has operands for the first
    /// parameters that are already lowered (the receiver).
    #[allow(clippy::too_many_arguments)]
    pub fn fn_call(
        &mut self,
        e: &'p a::Expr,
        d: zex_check::types::DefId,
        subs: Subs,
        self_ty: Option<CTy>,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        pre: Vec<Operand>,
        rt: CTy,
    ) -> V {
        let fr = Frame {
            subs: subs.iter().copied().collect(),
            self_ty,
        };
        let sig = self.l.sig(d, &fr);
        if let Some(name) = self.l.lang_fn(d) {
            let rest = &sig.params[pre.len()..];
            let bare = self.read_at_once(&name, args);
            let before = std::mem::replace(&mut self.bare, bare);
            let ops = self.args(rest, srcs, args, &fr);
            self.bare = before;
            let Some(mut ops) = ops else {
                return self.v_never(rt);
            };
            let mut all = pre;
            all.append(&mut ops);
            let tys: Vec<TyId> = subs.iter().map(|x| self.l.ty(x.1)).collect();
            self.no_opaque(&name, &subs, e.span);
            if name == "mem.transmute" {
                self.same_size(&subs, &tys, e.span);
            }
            // `lib/` never leaves the block with its pointers. This only applies if both the
            // code and the function it's in belong to `lib/`.
            let lib = self.l.p.sm.is_lib(e.span.file) && self.l.m.funcs[self.fid.ix()].is_lib();
            let name = match &name[..] {
                "ptr.offset" if lib => "ptr.within",
                n => n,
            };
            return self.lang_call(name, tys, all, sig.ret);
        }
        let decl = self.l.p.fn_decl(d);
        if decl.is_extern && decl.body.is_none() {
            let c = self.l.c_func(d);
            let ps: Vec<CTy> = sig.params.iter().map(|x| x.1).collect();
            return self.c_call(Callee::C(c), Vec::new(), &ps, sig.ret, srcs, args, rt);
        }
        // Only the holder, loop or sequence of this very call asks for it; calls in its
        // arguments don't count.
        let want = self.gen_want == Some(e.id);
        if sig.gen.is_some() && !want {
            let loc = self.loc(e.span);
            self.l.err(format!(
                "unsupported: a lending call outside a holder at {loc}"
            ));
            return self.v_never(rt);
        }
        let f = self.l.inst(d, subs, self_ty);
        let rest = &sig.params[pre.len()..];
        let Some(mut ops) = self.args(rest, srcs, args, &fr) else {
            return self.v_never(rt);
        };
        let mut all = pre;
        all.append(&mut ops);
        self.args_where(d, &fr, &sig.params, &mut all, e.span);
        if self.l.at_caller(d) {
            all.push(self.caller_loc(e.span));
        }
        if let Some(gen) = sig.gen {
            self.pending = Some(self.pending(Callee::Func(f), all, gen));
            return self.v_void();
        }
        let ret = sig.ret;
        let zr = self.zty(ret);
        let never = matches!(self.l.m.ty(zr), Ty::Never);
        // The result always goes to a new temporary, never directly to the
        // place of an argument.
        let dest = self.temp(zr);
        self.call(Callee::Func(f), all, Place::local(dest), never);
        if never {
            return self.v_never(rt);
        }
        self.v_place(Place::local(dest), true, ret)
    }

    /// The location reported by a panic in a function marked `@at_caller`
    /// that's called at `sp`.
    fn caller_loc(&mut self, sp: zex_syntax::span::Span) -> Operand {
        match self.caller {
            Some(l) => Operand::Copy(Place::local(l)),
            None => {
                let loc = self.loc(sp);
                self.l.at(loc)
            }
        }
    }

    /// Calls a `lib/` function implemented by the compiler. Whatever ZIR can express is
    /// emitted inline, the rest are runtime operations.
    fn lang_call(&mut self, name: &str, tys: Vec<TyId>, args: Vec<Operand>, ret: CTy) -> V {
        let zr = self.zty(ret);
        let usize_t = self.l.m.intern(Ty::Int(IntK::Usize));
        let mut it = args.into_iter();
        let (a, b) = (it.next(), it.next());
        match (name, a, b) {
            ("list.len", Some(Operand::Copy(xs) | Operand::Move(xs)), _) => {
                self.v_rv(Rvalue::Len(xs.deref()), ret)
            }
            ("ptr.null", ..) => {
                let zero = Operand::Const(Const::Int(0, IntK::Usize), usize_t);
                self.v_rv(Rvalue::Cast(zero, zr), ret)
            }
            ("value.rooted", Some(a), _) => {
                let f = match self.l.rooted {
                    Some(f) => f,
                    None => {
                        let (Operand::Copy(p) | Operand::Move(p)) = &a else {
                            return self.v_never(ret);
                        };
                        let t = self.place_ty(p);
                        let name = "rooted".to_string();
                        self.l
                            .new_func(name, FuncKind::Glue, &[t], zr, String::new())
                    }
                };
                self.l.rooted = Some(f);
                let d = self.temp(zr);
                self.call(Callee::Func(f), vec![a], Place::local(d), false);
                self.v_place(Place::local(d), true, ret)
            }
            ("ptr.from_addr" | "ptr.addr" | "ptr.cast" | "ptr.of" | "value.at", Some(a), _) => {
                self.v_rv(Rvalue::Cast(a, zr), ret)
            }
            ("value.ends", Some(Operand::Copy(p) | Operand::Move(p)), _) => {
                let parts = (0..3).map(|i| Operand::Copy(p.clone().field(i)));
                self.v_rv(Rvalue::Aggregate(AggKind::Tuple, parts.collect()), ret)
            }
            ("ptr.is_null", Some(a), _) => {
                let o = self.cast(a, usize_t);
                let zero = Operand::Const(Const::Int(0, IntK::Usize), usize_t);
                self.v_rv(Rvalue::BinOp(BinOp::Eq, o, zero), ret)
            }
            ("mem.size_of" | "mem.align_of", ..) => {
                let (s, a) = self.l.m.layout(tys[0]);
                let n = if name == "mem.size_of" { s } else { a };
                self.v_const(Const::Int(i128::from(n), IntK::Usize), ret)
            }
            ("int.to_le_bytes" | "int.from_le_bytes", Some(a), _) => {
                let from = match &a {
                    Operand::Copy(p) | Operand::Move(p) => self.place_ty(p),
                    Operand::Const(_, t) => *t,
                };
                let d = self.intr("mem.transmute", vec![from, zr], vec![a], zr);
                self.v_place(Place::local(d), true, ret)
            }
            ("ptr.read", Some(a), _) => {
                let p = self.ptr_place(a, &tys).deref();
                let o = if self.l.m.needs_drop(zr) {
                    Operand::Move(p)
                } else {
                    Operand::Copy(p)
                };
                let d = self.temp(zr);
                self.assign(Place::local(d), Rvalue::Use(o));
                self.v_place(Place::local(d), true, ret)
            }
            ("ptr.write", Some(a), Some(b)) => {
                let p = self.ptr_place(a, &tys).deref();
                self.assign(p, Rvalue::Use(b));
                self.v_void()
            }
            ("ptr.deref", Some(a), _) => {
                let p = self.ptr_place(a, &tys).deref();
                let t = match *self.l.ct(ret) {
                    CT::Lend(t, _) => t,
                    _ => ret,
                };
                self.v_place(p, false, t)
            }
            ("value.needs_drop", ..) => {
                let c = Const::Bool(self.l.m.needs_drop(tys[0]));
                self.v_const(c, ret)
            }
            ("value.is_float", ..) => {
                let float = matches!(self.l.m.ty(tys[0]), Ty::F32 | Ty::F64);
                self.v_const(Const::Bool(float), ret)
            }
            ("value.rehome", Some(a), Some(to)) => {
                let p = self.value_place(a, tys[0]);
                self.rehome(p, to);
                self.v_void()
            }
            (n, Some(a), b) if n.starts_with("value.") => {
                let p = self.value_place(a, tys[0]);
                // For `value.feed`, this is a `Hasher`.
                let q = b.map(|b| self.value_place(b, *tys.last().unwrap_or(&tys[0])));
                let o = self.value_op(n, tys[0], p, q);
                match o {
                    Operand::Const(c, _) => self.v_const(c, ret),
                    Operand::Copy(p) | Operand::Move(p) => {
                        let own = p
                            .as_local()
                            .is_some_and(|l| self.locals[l.ix()].kind == LocalKind::Owner);
                        self.v_place(p, own, ret)
                    }
                }
            }
            (_, a, b) => {
                let args = a.into_iter().chain(b).chain(it).collect();
                let d = self.intr(name, tys, args, zr);
                self.v_place(Place::local(d), true, ret)
            }
        }
    }

    /// The place of a value of type `t` that's passed either directly or by address.
    fn value_place(&mut self, o: Operand, t: TyId) -> Place {
        let from = match &o {
            Operand::Copy(p) | Operand::Move(p) => self.place_ty(p),
            Operand::Const(_, t) => *t,
        };
        match o {
            Operand::Copy(p) | Operand::Move(p) if from == t => p,
            o => {
                let l = self.plain(from);
                self.assign(Place::local(l), Rvalue::Use(o));
                let l = Place::local(l);
                if from == t {
                    l
                } else {
                    l.deref()
                }
            }
        }
    }

    /// Rejects operations that need more than the address of an opaque C type (spec §23).
    fn no_opaque(&mut self, name: &str, subs: &Subs, sp: zex_syntax::span::Span) {
        if matches!(
            name,
            "ptr.null" | "ptr.from_addr" | "ptr.cast" | "ptr.addr" | "ptr.is_null"
        ) {
            return;
        }
        for &(_, t) in subs {
            let CT::Adt(d, _) = *self.l.ct(t) else {
                continue;
            };
            let info = self.l.p.type_info.get(&d);
            if matches!(info.map(|i| &i.shape), Some(Shape::Opaque)) {
                let loc = self.loc(sp);
                let n = self.l.said_name(t);
                self.l.err(format!(
                    "{loc}: the size of the C type `{n}` is not known: only its address can be used"
                ));
            }
        }
    }

    /// Rejects `mem.transmute` between types of different sizes. Only here, with all
    /// type parameters gone, do we know the sizes.
    fn same_size(&mut self, subs: &Subs, tys: &[TyId], sp: zex_syntax::span::Span) {
        let (a, b) = (self.l.m.layout(tys[0]).0, self.l.m.layout(tys[1]).0);
        if a != b {
            let loc = self.loc(sp);
            let (x, y) = (self.l.said_name(subs[0].1), self.l.said_name(subs[1].1));
            self.l.err(format!(
                "{loc}: `mem.transmute` needs types of the same size: `{x}` has {a} bytes, `{y}` has {b}"
            ));
        }
    }

    /// Copies a pointer to its own local, since whatever it's read from may change
    /// while the place is in use.
    fn ptr_place(&mut self, o: Operand, tys: &[TyId]) -> Place {
        let t = self.l.m.intern(Ty::Raw(tys[0]));
        let l = self.plain(t);
        self.assign(Place::local(l), Rvalue::Use(o));
        Place::local(l)
    }

    /// The first argument of library function `name`, if it's a string that can't
    /// change before the call has read it. That's the case if all later arguments are
    /// plain names, because comparing strings runs no user code.
    fn read_at_once(&mut self, name: &str, args: &[a::Arg]) -> Option<a::NodeId> {
        let x = &args.first()?.value.expr;
        let t = self.ety(x);
        let names = |a: &a::Arg| matches!(a.value.expr.kind, a::ExprKind::Name(_));
        let at_once = matches!(name, "value.eq" | "value.cmp")
            && matches!(self.l.ct(t), CT::Str | CT::Bytes)
            && args[1..].iter().all(names);
        at_once.then_some(x.id)
    }

    fn builtin(
        &mut self,
        e: &'p a::Expr,
        name: &'static str,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let loc = self.loc(e.span);
        let mut vals = Vec::new();
        for src in srcs {
            if matches!(src, ArgSrc::Default(id) if *id == zex_check::call::NO_DEFAULT) {
                continue;
            }
            let Some((val, _)) = self.arg_expr(src, args) else {
                return self.v_never(rt);
            };
            let v = self.expr(val);
            if v.is_never() {
                return self.v_never(rt);
            }
            vals.push(v);
        }
        let vt = self.l.void();
        match name {
            "Cell" => {
                let (Some(v), CT::Cell(inner)) = (vals.pop(), self.l.ct(rt).clone()) else {
                    return self.unsupported("a `Cell` of this form", e);
                };
                let v = self.coerce(v, inner);
                let v = self.own_value(v);
                let o = self.take(v);
                let (iz, zr) = (self.zty(inner), self.zty(rt));
                let r = self.intr("cell.new", vec![iz], vec![o], zr);
                self.v_place(Place::local(r), true, rt)
            }
            "print" | "eprint" => {
                let Some(v) = vals.pop() else {
                    return self.v_never(rt);
                };
                let s = self.display(v, false);
                let o = self.read(&s);
                let n = if name == "print" {
                    "io.print"
                } else {
                    "io.eprint"
                };
                self.intr(n, vec![], vec![o], vt);
                self.v_const(Const::Void, rt)
            }
            "panic" | "test.fail" => {
                let Some(v) = vals.pop() else {
                    return self.v_never(rt);
                };
                let o = self.take(v);
                // Nobody can make use of a location inside the allocator.
                let p = self.l.p;
                let block = p
                    .modules
                    .iter()
                    .any(|m| m.lib_named("alloc.block") && m.ast.file == e.span.file);
                let loc = if block { String::new() } else { loc };
                if let Some(c) = self.caller {
                    let nt = self.l.m.intern(Ty::Never);
                    let c = Operand::Copy(Place::local(c));
                    self.intr("panic.at", vec![], vec![o, c], nt);
                    return self.v_never(rt);
                }
                let unwind = self.unwind();
                self.term(Terminator::Panic {
                    msg: o,
                    loc,
                    never: false,
                    unwind,
                });
                self.v_never(rt)
            }
            "assert" => {
                let mut it = vals.into_iter();
                let Some(c) = it.next() else {
                    return self.v_never(rt);
                };
                let co = self.read(&c);
                let ok = self.new_block();
                let bad = self.new_block();
                self.term(Terminator::Branch(co, ok, bad));
                self.bad_path(bad);
                let st = self.l.str_t();
                match it.next() {
                    Some(m) => {
                        let pre = Operand::Const(Const::Str("assertion failed: ".into()), st);
                        let mo = self.read(&m);
                        let r = self.intr("str.concat", vec![], vec![pre, mo], st);
                        self.bad_end(Operand::Move(Place::local(r)), loc, ok);
                    }
                    None => {
                        let msg = Operand::Const(Const::Str("assertion failed".into()), st);
                        self.bad_end(msg, loc, ok);
                    }
                }
                self.v_const(Const::Void, rt)
            }
            "assert_eq" => {
                let mut it = vals.into_iter();
                let (Some(x), Some(y)) = (it.next(), it.next()) else {
                    return self.v_never(rt);
                };
                // `T` compared to `T?`: convert one side to the type of the other.
                let (x, y) = if x.ty == y.ty {
                    (x, y)
                } else if matches!(self.l.ct(y.cty), CT::Opt(_)) {
                    let t = y.cty;
                    (self.coerce(x, t), y)
                } else {
                    let t = x.cty;
                    let y = self.coerce(y, t);
                    (x, y)
                };
                let bt = zex_check::types::BOOL;
                let eq = self.compare_eq(x.clone(), y.clone(), bt);
                let co = self.read(&eq);
                let ok = self.new_block();
                let bad = self.new_block();
                self.term(Terminator::Branch(co, ok, bad));
                self.bad_path(bad);
                let st = self.l.str_t();
                let sx = self.display(x, true);
                let sy = self.display(y, true);
                let pre = Operand::Const(Const::Str("assertion failed: ".into()), st);
                let a1 = self.read(&sx);
                let m1 = self.intr("str.concat", vec![], vec![pre, a1], st);
                let mid = Operand::Const(Const::Str(" != ".into()), st);
                let m2 = self.intr(
                    "str.concat",
                    vec![],
                    vec![Operand::Copy(Place::local(m1)), mid],
                    st,
                );
                let a2 = self.read(&sy);
                let m3 = self.intr(
                    "str.concat",
                    vec![],
                    vec![Operand::Copy(Place::local(m2)), a2],
                    st,
                );
                self.bad_end(Operand::Move(Place::local(m3)), loc, ok);
                self.v_const(Const::Void, rt)
            }
            "test.expect_fail" => match vals.pop() {
                Some(v) => self.expect_fail(v, loc, rt),
                None => self.v_never(rt),
            },
            "mem.swap" | "mem.replace" | "mem.take" | "mem.drop" => {
                self.mem_op(&name["mem.".len()..], vals, rt)
            }
            "Size.zero" => self.v_const(Const::Size(0), rt),
            _ => {
                // Everything else is a runtime operation on plain values.
                let mut ops = Vec::new();
                for v in &vals {
                    let o = if name.starts_with("math.") && matches!(self.l.m.ty(v.ty), Ty::Int(_))
                    {
                        let f = self.l.m.intern(Ty::F64);
                        let o = self.read(v);
                        self.cast(o, f)
                    } else {
                        self.read(v)
                    };
                    ops.push(o);
                }
                let zr = self.zty(rt);
                let r = self.intr(name, vec![], ops, zr);
                if matches!(self.l.m.ty(zr), Ty::Never) {
                    return self.v_never(rt);
                }
                self.v_place(Place::local(r), true, rt)
            }
        }
    }

    /// `std.mem` (spec §16.6), expanded into moves between places.
    fn mem_op(&mut self, name: &str, vals: Vec<V>, rt: CTy) -> V {
        let mut it = vals.into_iter();
        let (Some(x), y) = (it.next(), it.next()) else {
            return self.v_never(rt);
        };
        let (t, ct) = (x.ty, x.cty);
        if name == "drop" {
            self.push_scope(ScopeK::Temps);
            let o = self.take(x);
            let d = self.temp(t);
            self.assign(Place::local(d), Rvalue::Use(o));
            self.pop_scope();
            return self.v_void();
        }
        let y = match (name, y) {
            // What gets stored in the first place: the value of the second place, the
            // new value, or `none`.
            ("swap" | "replace", Some(y)) => y,
            _ => self.v_rv(Rvalue::Aggregate(AggKind::Opt, vec![]), ct),
        };
        let pl = self.to_place(x);
        let moved = |fx: &Self, p: &Place| {
            if fx.l.m.needs_drop(t) {
                Operand::Move(p.clone())
            } else {
                Operand::Copy(p.clone())
            }
        };
        let old = self.temp(t);
        let o = moved(self, &pl);
        self.assign(Place::local(old), Rvalue::Use(o));
        if name != "swap" {
            let o = self.take(y);
            self.assign(pl, Rvalue::Use(o));
            return self.v_place(Place::local(old), true, rt);
        }
        let other = self.to_place(y);
        let o = moved(self, &other);
        self.assign(pl, Rvalue::Use(o));
        let o = moved(self, &Place::local(old));
        self.assign(other, Rvalue::Use(o));
        self.v_void()
    }

    /// `x == y` for any type that supports equality.
    pub fn compare_eq(&mut self, x: V, y: V, bool_cty: CTy) -> V {
        let zt = self.l.m.ty(x.ty);
        let scalar = crate::glue::is_scalar(zt) && !matches!(zt, Ty::Void);
        if scalar {
            let (a, b) = (self.read(&x), self.read(&y));
            return self.v_rv(Rvalue::BinOp(BinOp::Eq, a, b), bool_cty);
        }
        let t = x.ty;
        let (a, b) = (self.borrow(x, false), self.borrow(y, false));
        let g = self.l.glue(t, GlueKind::Eq);
        let bt = self.l.bool_t();
        let r = self.plain(bt);
        self.call(Callee::Func(g), vec![a, b], Place::local(r), false);
        self.v_place(Place::local(r), true, bool_cty)
    }

    pub fn is_method(&self, d: zex_check::types::DefId) -> bool {
        matches!(self.l.p.def(d).kind, DefKind::Method { .. })
    }
}
