//! Lowers method calls: user methods, interface methods (static or through `dyn`),
//! the methods every type has, and builtin methods.

use zex_check::program::{ArgSrc, DefKind, Shape};
use zex_check::types::{DefId, Ty as CT, TyId as CTy, BOOL, INT};
use zex_syntax::ast as a;
use zex_syntax::ast::ExprKind as E;
use zex_syntax::ast::Mode;
use zex_syntax::build::Tier;

use crate::expr::V;
use crate::fx::*;
use crate::ir::*;
use crate::lw::{Frame, Subs};

/// What a method call refers to, given the receiver's type.
pub(crate) enum Target {
    /// A method written in Zex, from the type or an interface default
    User(DefId, Subs, Option<CTy>),
    /// A call through the vtable of an interface value
    Virtual(IfaceId, u32),
    Builtin,
}

/// Builtins whose own result is an optional. Calling one with `?.` doesn't
/// wrap it a second time.
const OPT_BUILTINS: &[(&str, &str)] = &[
    ("int", "checked_add"),
    ("int", "checked_sub"),
    ("int", "checked_mul"),
    ("int", "to_char"),
    ("seq", "min"),
    ("seq", "max"),
    ("seq", "first"),
    ("seq", "last"),
    ("seq", "find"),
    ("weak", "get"),
];

/// Builtins that may fail at run time. They get the source location as an
/// additional last operand.
const FALLIBLE: &[&str] = &["int.pow", "float.to_int", "range.len"];

pub(crate) fn method_parts(callee: &a::Expr) -> Option<(&a::Expr, &str)> {
    match callee.called() {
        a::Called::Member { base, name } => Some((base, name.name.as_str())),
        a::Called::Plain(_) => None,
    }
}

impl<'a, 'p> Fx<'a, 'p> {
    /// `base.name(args)` and `base?.name(args)`
    #[allow(clippy::too_many_arguments)]
    pub fn method_call(
        &mut self,
        e: &'p a::Expr,
        callee: &'p a::Expr,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        safe: bool,
        rt: CTy,
    ) -> V {
        let Some((base, name)) = method_parts(callee) else {
            return self.unsupported("a method call of this form", e);
        };
        let p = self.l.p;
        let mode = p.recv_modes.get(&e.id).copied().unwrap_or(Mode::Read);
        let bt = self.ety(base);
        if matches!(self.l.ct(bt), CT::Seq(..)) {
            return self.seq_method(e, base, name, args, rt);
        }
        if let Some(iv) = self.cache.get(&callee.id).cloned() {
            // `a?.m(x)`: we have `a`, and the lending calls in `x` have been started.
            return self.safe_call(e, iv, name, mode, srcs, args, rt);
        }
        let recv = if mode == Mode::Mut {
            let Some(pl) = self.place_expr(base) else {
                return self.v_never(rt);
            };
            let pl = self.narrow_place(pl, bt);
            self.v_place(pl, false, bt)
        } else {
            let v = self.expr(base);
            if v.is_never() {
                return self.v_never(rt);
            }
            v
        };
        if let [arg] = args {
            let id = arg.value.expr.id;
            if p.lend.format_puts.contains(&id) && !safe && !self.cache.contains_key(&id) {
                if let Some(copied) = self.takes_pieces(recv.cty) {
                    return self.put_pieces(e, &recv, mode, srcs, args, copied, rt);
                }
            }
        }
        if !safe {
            let v = self.method_on(e, recv, name, mode, srcs, args, false, rt);
            return self.new_clone(v, name, args);
        }
        let CT::Opt(inner) = self.l.ct(recv.cty).clone() else {
            return self.unsupported("`?.` on a value that is not optional", e);
        };
        let zt = self.zty(rt);
        let r = self.temp(zt);
        let bp = self.to_place(recv.clone());
        let it = self.l.int_t();
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(bp.clone()));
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
        let iv = if mode == Mode::Mut {
            self.v_place(bp.with(Proj::Variant(1)).field(0), false, inner)
        } else {
            self.part(recv, vec![Proj::Variant(1), Proj::Field(0)], inner)
        };
        // Read a Copy value before evaluating the arguments, which may change it.
        let iv = if mode != Mode::Mut && self.l.is_copy(iv.cty) && !args.is_empty() {
            self.own_temp(iv)
        } else {
            iv
        };
        let v = match self.holder_steps(callee.id) {
            Some(steps) => {
                self.cache.insert(callee.id, iv);
                let v = self.run_holder(crate::lend::Holder::E(e), steps);
                self.cache.remove(&callee.id);
                v
            }
            None => self.safe_call(e, iv, name, mode, srcs, args, rt),
        };
        if !v.is_never() {
            let v = self.coerce(v, rt);
            self.store(Place::local(r), v);
        }
        self.pop_keep();
        if !self.is_dead() {
            self.goto(join);
        }
        self.switch_to(none);
        if matches!(self.l.m.ty(zt), Ty::Void) {
            self.assign(
                Place::local(r),
                Rvalue::Use(Operand::Const(Const::Void, zt)),
            );
        } else {
            self.assign(Place::local(r), Rvalue::Aggregate(AggKind::Opt, vec![]));
        }
        self.goto(join);
        self.switch_to(join);
        self.v_place(Place::local(r), true, rt)
    }

    /// `a?.m(x, y)`, where `iv` is the value inside `a`.
    #[allow(clippy::too_many_arguments)]
    fn safe_call(
        &mut self,
        e: &'p a::Expr,
        iv: V,
        name: &'p str,
        mode: Mode,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let Some(kept) = self.run_early(e.id) else {
            return self.v_never(rt);
        };
        let v = self.method_on(e, iv, name, mode, srcs, args, true, rt);
        self.drop_early(kept);
        self.new_clone(v, name, args)
    }

    /// Whether to call `put` on a value of type `t` separately for each piece of a
    /// string, and if so, whether the pieces have to be copied. `None` means it gets a
    /// single string, which is also how the ownership check and the interpreter see it.
    ///
    /// A piece may be a place that's still borrowed, so nothing must change that
    /// place before the last `put` is done. The writers in `lib/` guarantee that:
    /// `fmt.Buf` and `StrBuilder` copy the bytes to their own memory, `Stdout`,
    /// `Stderr`, `File` and `Pipe` hand them to the system, and `BufWriter<W>` does
    /// one or the other if `W` is one of these. A piece can't refer to any of their
    /// fields, and none of them runs user code. A user-defined `put`, on the other
    /// hand, can modify everything it has access to and can count its calls, and an
    /// interface value may contain one.
    ///
    /// Without memory for a string (tier `core`), pieces are the only way. In that case
    /// each is a copy, made before the first `put`.
    fn takes_pieces(&mut self, t: CTy) -> Option<bool> {
        if self.only_lib(t) {
            return Some(false);
        }
        let p = self.l.p;
        (p.modules[p.root_module].tier == Tier::Core).then_some(true)
    }

    /// Whether `t` is a library type that doesn't involve any user code.
    fn only_lib(&mut self, t: CTy) -> bool {
        match self.l.ct(t).clone() {
            CT::Adt(d, args) => {
                let p = self.l.p;
                p.modules[p.def(d).module].is_lib && args.iter().all(|a| self.only_lib(*a))
            }
            // The size of a `Buf`
            CT::Val(_) => true,
            _ => false,
        }
    }

    /// `out.put("{a} and {b}")` (spec §37.3): one call per piece.
    #[allow(clippy::too_many_arguments)]
    fn put_pieces(
        &mut self,
        e: &'p a::Expr,
        recv: &V,
        mode: Mode,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        copied: bool,
        rt: CTy,
    ) -> V {
        let id = args[0].value.expr.id;
        let E::Str(parts) = &args[0].value.expr.kind else {
            return self.unsupported("a text of this form", e);
        };
        let Some(kept) = self.run_early(id) else {
            return self.v_never(rt);
        };
        let done = self.format_put(parts, copied, |fx, piece| {
            fx.cache.insert(id, piece);
            fx.method_on(e, recv.clone(), "put", mode, srcs, args, false, rt);
            fx.cache.remove(&id);
        });
        self.drop_early(kept);
        match done {
            true => self.v_const(Const::Void, rt),
            false => self.v_never(rt),
        }
    }

    /// The result of `clone()` belongs to the current allocator, including its
    /// strings (spec §21.3).
    fn new_clone(&mut self, v: V, name: &str, args: &[a::Arg]) -> V {
        let plain = name != "clone" || !args.is_empty() || !self.l.regions;
        if plain || v.is_never() || !self.l.m.needs_drop(v.ty) {
            return v;
        }
        let (ty, cty) = (v.ty, v.cty);
        let r = self.temp(ty);
        self.store(Place::local(r), v);
        self.rehome_clone(Place::local(r));
        self.v_place(Place::local(r), true, cty)
    }

    /// Finds the type to look up a method on, going through `shared` (except for `weak`
    /// and `clone`), refined types and loans.
    pub(crate) fn recv_decay(&mut self, mut v: V, name: &str) -> V {
        loop {
            match self.l.ct(v.cty).clone() {
                CT::Shared(inner) if !matches!(name, "weak" | "clone") => {
                    let pl = self.to_place(v);
                    v = self.v_place(pl.deref(), false, inner);
                }
                CT::Lend(inner, _) => v = V { cty: inner, ..v },
                _ => match self.l.refined_base(v.cty) {
                    Some(b) => v = V { cty: b, ..v },
                    None => return v,
                },
            }
        }
    }

    pub(crate) fn resolve(&mut self, e: &a::Expr, t: CTy, name: &str) -> Target {
        let p = self.l.p;
        // Types with special syntax have a declaration too.
        let ct = match self.l.tys.decl_of(t) {
            Some((d, args)) => CT::Adt(d, args),
            None => self.l.ct(t).clone(),
        };
        match ct {
            CT::Iface(..) => {
                let id = self.l.iface(t);
                match self.l.m.ifaces[id.ix()]
                    .methods
                    .iter()
                    .position(|m| m.name == name)
                {
                    Some(k) => Target::Virtual(id, k as u32),
                    None => Target::Builtin,
                }
            }
            CT::Adt(d, targs) => {
                // In the code the parser generates for `select`, names start with a `$`.
                let name = name.strip_prefix('$').unwrap_or(name);
                let Some(m) = p
                    .type_info
                    .get(&d)
                    .and_then(|ti| ti.methods.get(name).copied())
                else {
                    return Target::Builtin;
                };
                let (mut subs, st) = self.l.of_type(m, d, &targs, t);
                let (mut cs, _) = self.call_subs(e);
                for (of, own) in p.params_of_impl(d, m) {
                    if let Some(&(_, x)) = cs.iter().find(|(g, _)| *g == of) {
                        cs.push((own, x));
                    }
                }
                for (g, x) in cs {
                    if !subs.iter().any(|(h, _)| *h == g) {
                        subs.push((g, x));
                    }
                }
                subs.sort();
                Target::User(m, subs, st)
            }
            _ => Target::Builtin,
        }
    }

    /// Calls a method on `recv`, which was lowered according to `mode`. With `in_safe`,
    /// we're inside `?.` and `rt` is the optional result.
    #[allow(clippy::too_many_arguments)]
    fn method_on(
        &mut self,
        e: &'p a::Expr,
        recv: V,
        name: &str,
        mode: Mode,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        in_safe: bool,
        rt: CTy,
    ) -> V {
        let recv = self.recv_decay(recv, name);
        match self.resolve(e, recv.cty, name) {
            Target::User(m, subs, st) => self.user_method(e, m, subs, st, recv, srcs, args, rt),
            Target::Virtual(id, k) => self.virtual_call(e, id, k, recv, srcs, args, rt),
            Target::Builtin => self.builtin_method(e, recv, name, mode, srcs, args, in_safe, rt),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn user_method(
        &mut self,
        e: &'p a::Expr,
        m: DefId,
        subs: Subs,
        st: Option<CTy>,
        recv: V,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let fr = Frame {
            subs: subs.iter().copied().collect(),
            self_ty: st,
        };
        let sig = self.l.sig(m, &fr);
        let Some(&(smode, sty)) = sig.params.first() else {
            return self.unsupported("a method without `self` called on a value", e);
        };
        let zt = self.zty(sty);
        let op = match smode {
            Mode::Mut => {
                let pl = self.to_place(recv);
                self.ref_of(pl, zt, true)
            }
            Mode::Own => {
                let v = self.coerce(recv, sty);
                self.take(v)
            }
            _ => {
                let pt = self.l.pass_ty(Mode::Read, sty);
                let v = V { cty: sty, ..recv };
                if pt == zt {
                    self.read(&v)
                } else {
                    self.borrow(v, false)
                }
            }
        };
        self.fn_call(e, m, subs, st, srcs, args, vec![op], rt)
    }

    /// An operator on a user type (spec §26): calls its `core.ops` method with `me` as
    /// `self` and `rest` as the other arguments.
    pub fn user_op(&mut self, e: &'p a::Expr, method: &str, me: V, rest: Vec<V>, rt: CTy) -> V {
        let me = self.recv_decay(me, method);
        let Target::User(m, subs, st) = self.resolve(e, me.cty, method) else {
            return self.unsupported("an operator on a value without its method", e);
        };
        let fr = Frame {
            subs: subs.iter().copied().collect(),
            self_ty: st,
        };
        let sig = self.l.sig(m, &fr);
        if sig.params.len() != rest.len() + 1 {
            return self.unsupported("an operator method with other parameters", e);
        }
        let mut ops = Vec::new();
        for (v, &(mode, t)) in std::iter::once(me).chain(rest).zip(sig.params.iter()) {
            let zt = self.zty(t);
            ops.push(match mode {
                Mode::Mut => {
                    let pl = self.to_place(v);
                    self.ref_of(pl, zt, true)
                }
                Mode::Own => {
                    let v = self.coerce(v, t);
                    self.take(v)
                }
                _ => {
                    let v = self.coerce(v, t);
                    if self.l.pass_ty(Mode::Read, t) == zt {
                        self.read(&v)
                    } else {
                        self.borrow(v, false)
                    }
                }
            });
        }
        self.args_where(m, &fr, &sig.params, &mut ops, e.span);
        let f = self.l.inst(m, subs, st);
        let zr = self.zty(sig.ret);
        let never = matches!(self.l.m.ty(zr), Ty::Never);
        let dest = self.temp(zr);
        self.call(Callee::Func(f), ops, Place::local(dest), never);
        if never {
            return self.v_never(rt);
        }
        self.v_place(Place::local(dest), true, sig.ret)
    }

    #[allow(clippy::too_many_arguments)]
    fn virtual_call(
        &mut self,
        e: &'p a::Expr,
        id: IfaceId,
        k: u32,
        recv: V,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let md = self.l.iface_defs[id.ix()][k as usize];
        let (cs, _) = self.call_subs(e);
        let fr = Frame {
            subs: cs.iter().copied().collect(),
            self_ty: Some(recv.cty),
        };
        let sig = self.l.sig(md, &fr);
        let rmode = self.l.m.ifaces[id.ix()].methods[k as usize].recv;
        let op = match rmode {
            ItemMode::Mut => {
                let ty = recv.ty;
                let pl = self.to_place(recv);
                Ok(self.ref_of(pl, ty, true))
            }
            ItemMode::Read => Ok(self.borrow(recv, false)),
            // We still own it while evaluating the arguments.
            ItemMode::Own => Err(self.own_temp(recv)),
        };
        let rest = if sig.params.is_empty() {
            &[][..]
        } else {
            &sig.params[1..]
        };
        let Some(mut ops) = self.args(rest, srcs, args, &fr) else {
            return self.v_never(rt);
        };
        let mut all = vec![match op {
            Ok(o) => o,
            Err(v) => self.take(v),
        }];
        all.append(&mut ops);
        if let Some(gen) = sig.gen {
            self.pending = Some(self.pending(Callee::Virtual(id, k), all, gen));
            return self.v_void();
        }
        let zr = self.zty(sig.ret);
        let never = matches!(self.l.m.ty(zr), Ty::Never);
        let dest = self.temp(zr);
        self.call(Callee::Virtual(id, k), all, Place::local(dest), never);
        if never {
            return self.v_never(rt);
        }
        self.v_place(Place::local(dest), true, sig.ret)
    }

    /// Prefix of the intrinsic names for builtins on receiver type `t`.
    fn builtin_kind(&self, t: CTy) -> Option<&'static str> {
        Some(match self.l.ct(t) {
            CT::Int(_) => "int",
            CT::F32 | CT::F64 => "float",
            CT::Char => "char",
            CT::Bool => "bool",
            CT::Str => "str",
            CT::Bytes => "bytes",
            CT::Duration => "duration",
            CT::Size => "size",
            CT::Range(_) => "range",
            CT::List(_) => "list",
            CT::Array(..) => "array",
            CT::Map(..) => "map",
            CT::Set(_) => "set",
            CT::Seq(..) => "seq",
            CT::Shared(_) => "shared",
            CT::Weak(_) => "weak",
            CT::Cell(_) => "cell",
            _ => return None,
        })
    }

    /// Arguments of a builtin call, in parameter order.
    fn builtin_args(&mut self, srcs: &[ArgSrc], args: &'p [a::Arg]) -> Option<Vec<&'p a::Expr>> {
        let mut out = Vec::new();
        for src in srcs {
            if matches!(src, ArgSrc::Default(id) if *id == zex_check::call::NO_DEFAULT) {
                continue;
            }
            let (val, _) = self.arg_expr(src, args)?;
            out.push(val);
        }
        Some(out)
    }

    #[allow(clippy::too_many_arguments)]
    fn builtin_method(
        &mut self,
        e: &'p a::Expr,
        recv: V,
        name: &str,
        mode: Mode,
        srcs: &[ArgSrc],
        args: &'p [a::Arg],
        in_safe: bool,
        rt: CTy,
    ) -> V {
        let p = self.l.p;
        let Some(vals) = self.builtin_args(srcs, args) else {
            return self.v_never(rt);
        };
        let kind = self.builtin_kind(recv.cty);
        // The method's own result type; with `?.`, the call's type wraps it.
        let mut mt = rt;
        if in_safe {
            if let CT::Opt(x) = self.l.ct(rt).clone() {
                let own_opt = kind.is_some_and(|k| OPT_BUILTINS.contains(&(k, name)));
                if !own_opt {
                    mt = x;
                }
            }
        }
        let loc = self.loc(e.span);
        // Methods that every type with the ability has.
        match name {
            "to_str" if vals.is_empty() && kind != Some("bytes") => {
                return self.display(recv, false)
            }
            "eq" if vals.len() == 1 => {
                let y = self.expr(vals[0]);
                if y.is_never() {
                    return self.v_never(rt);
                }
                let y = self.coerce(y, recv.cty);
                return self.compare_eq(recv, y, BOOL);
            }
            "hash" if vals.len() == 1 => {
                let Some(h) = self.place_expr(vals[0]) else {
                    return self.v_never(rt);
                };
                let t = recv.ty;
                let p = self.to_place(recv);
                self.g_hash(t, &p, &h);
                return self.v_const(Const::Void, rt);
            }
            "compare" if vals.len() == 1 => {
                let y = self.expr(vals[0]);
                if y.is_never() {
                    return self.v_never(rt);
                }
                let y = self.coerce(y, recv.cty);
                let t = recv.ty;
                let (a, b) = (self.borrow(recv, false), self.borrow(y, false));
                let g = self.l.glue(t, GlueKind::Cmp);
                let it = self.l.int_t();
                let r = self.plain(it);
                self.call(Callee::Func(g), vec![a, b], Place::local(r), false);
                return self.v_place(Place::local(r), true, INT);
            }
            "clone" if vals.is_empty() => {
                if self.l.is_copy(recv.cty) {
                    let o = self.take(recv.clone());
                    return self.v_rv(Rvalue::Use(o), recv.cty);
                }
                let t = recv.ty;
                let a = self.borrow(recv.clone(), false);
                let g = self.l.glue(t, GlueKind::Clone);
                let r = self.temp(t);
                self.call(Callee::Func(g), vec![a], Place::local(r), false);
                return self.v_place(Place::local(r), true, recv.cty);
            }
            "to_int" if vals.is_empty() => {
                if let CT::Adt(d, _) = self.l.ct(recv.cty).clone() {
                    if matches!(
                        p.type_info.get(&d).map(|ti| &ti.shape),
                        Some(Shape::Choice(_))
                    ) {
                        return self.choice_to_int(recv);
                    }
                }
            }
            _ => {}
        }
        let Some(kind) = kind else {
            let n = self.l.said_name(recv.cty);
            return self.unsupported(&format!("method `{name}` of `{n}`"), e);
        };
        // Results that are sequences, loans or views need special handling.
        let later = match self.l.ct(self.l.tys.base(mt)) {
            CT::Seq(..) | CT::Lend(..) => true,
            CT::Adt(d, _) => self.l.p.type_info.get(d).is_some_and(|ti| ti.is_view),
            _ => false,
        };
        let mut closure_arg = false;
        for v in &vals {
            let t = self.ety(v);
            closure_arg |= matches!(self.l.ct(t), CT::Fn(..));
        }
        if let CT::Cell(inner) = self.l.ct(recv.cty).clone() {
            return self.cell_method(e, recv, name, &vals, inner);
        }
        if matches!(
            (kind, name),
            ("list", "view" | "cursor") | ("array" | "bytes", "view") | ("str", "cursor")
        ) {
            return self.view_method(recv, name, mt);
        }
        if later || closure_arg {
            return self.unsupported(&format!("builtin method `{kind}.{name}`"), e);
        }
        match (kind, name) {
            ("int", _) => {
                if let Some(v) = self.int_method(e, &recv, name, &vals, mt, &loc) {
                    return v;
                }
            }
            ("shared", "weak") | ("weak", "get") => {
                let (Ty::Shared(x) | Ty::Weak(x)) = *self.l.m.ty(recv.ty) else {
                    return self.unsupported("a handle", e);
                };
                let zr = self.zty(mt);
                let p = self.borrow(recv, false);
                let r = self.intr(&format!("{kind}.{name}"), vec![x], vec![p], zr);
                return self.v_place(Place::local(r), true, mt);
            }
            ("list", "ptr") => {
                let pl = self.to_place(recv);
                return self.v_place(pl.field(0), false, mt);
            }
            ("array", "len") => {
                if let Ty::Array(_, n) = *self.l.m.ty(recv.ty) {
                    return self.v_const(Const::Int(i128::from(n), IntK::Int), mt);
                }
            }
            ("array", "contains") => {
                let et = self.ety(vals[0]);
                let v = self.expr(vals[0]);
                if v.is_never() {
                    return v;
                }
                let el = self.elem_ty(recv.cty).unwrap_or(et);
                let v = self.coerce(v, el);
                return self.array_has(recv, v);
            }
            ("array", "ptr") => {
                let t = recv.ty;
                let pl = self.to_place(recv);
                let r = self.ref_of(pl, t, false);
                let zt = self.zty(mt);
                return self.v_rv(Rvalue::Cast(r, zt), mt);
            }
            ("float", "to_f32" | "to_f64") => {
                let o = self.read(&recv);
                let zt = self.zty(mt);
                let c = self.cast(o, zt);
                return self.v_rv(Rvalue::Use(c), mt);
            }
            _ => {}
        }
        // Anything else is a runtime operation.
        let modes = p.lend.call_modes.get(&e.id).cloned().unwrap_or_default();
        let rzt = recv.ty;
        let rop = if mode == Mode::Mut {
            let pl = self.to_place(recv.clone());
            self.ref_of(pl, rzt, true)
        } else {
            let pt = self.l.pass_ty(Mode::Read, recv.cty);
            if pt == rzt {
                self.read(&recv)
            } else {
                self.borrow(recv.clone(), false)
            }
        };
        let mut ops = vec![rop];
        for (i, val) in vals.iter().enumerate() {
            let m = modes.get(i).copied().unwrap_or(Mode::Read);
            let t = self.ety(val);
            let Some(o) = self.arg(m, t, val) else {
                return self.v_never(rt);
            };
            ops.push(o);
        }
        let iname = format!("{kind}.{name}");
        if FALLIBLE.contains(&iname.as_str()) {
            ops.push(self.l.at(loc));
        }
        let zr = self.zty(mt);
        let r = self.intr(&iname, vec![rzt], ops, zr);
        if matches!(self.l.m.ty(zr), Ty::Never) {
            return self.v_never(rt);
        }
        self.v_place(Place::local(r), true, mt)
    }

    /// Whether any element of the array `a` equals `x`.
    pub(crate) fn array_has(&mut self, a: V, x: V) -> V {
        let Ty::Array(el, n) = *self.l.m.ty(a.ty) else {
            return self.v_never(BOOL);
        };
        let ap = self.to_place(a);
        let it = self.l.int_t();
        let n = Operand::Const(Const::Int(i128::from(n), IntK::Int), it);
        let args = vec![self.elems(&ap, el, false), n, self.read(&x)];
        let bt = self.l.bool_t();
        let r = self.intr("array.contains", vec![el], args, bt);
        self.v_place(Place::local(r), false, BOOL)
    }

    /// `c.to_int()` of a choice without data gives the value of its variant.
    fn choice_to_int(&mut self, recv: V) -> V {
        let Ty::Adt(id) = self.l.m.ty(recv.ty).clone() else {
            self.l.err("`to_int` of something not a choice");
            return self.v_never(INT);
        };
        let values: Vec<i128> = match &self.l.m.adts[id.ix()].kind {
            AdtKind::Choice(vs) => vs.iter().map(|v| v.value).collect(),
            _ => Vec::new(),
        };
        let it = self.l.int_t();
        let pl = self.to_place(recv);
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(pl));
        if values.iter().enumerate().all(|(i, v)| *v == i as i128) {
            return self.v_place(Place::local(d), false, INT);
        }
        let r = self.plain(it);
        let join = self.new_block();
        let mut cases = Vec::new();
        let mut blocks = Vec::new();
        for (i, _) in values.iter().enumerate() {
            let b = self.new_block();
            cases.push((i as i128, b));
            blocks.push(b);
        }
        let other = self.new_block();
        self.term(Terminator::Switch(
            Operand::Copy(Place::local(d)),
            cases,
            other,
        ));
        for (b, v) in blocks.into_iter().zip(values) {
            self.switch_to(b);
            self.assign(
                Place::local(r),
                Rvalue::Use(Operand::Const(Const::Int(v, IntK::Int), it)),
            );
            self.goto(join);
        }
        self.switch_to(other);
        self.term(Terminator::Unreachable);
        self.switch_to(join);
        self.v_place(Place::local(r), false, INT)
    }

    /// Integer methods whose checks are emitted as ZIR. `None` if it's just a
    /// runtime operation.
    fn int_method(
        &mut self,
        e: &'p a::Expr,
        recv: &V,
        name: &str,
        vals: &[&'p a::Expr],
        mt: CTy,
        loc: &str,
    ) -> Option<V> {
        let Ty::Int(src) = self.l.m.ty(recv.ty).clone() else {
            return None;
        };
        let x = self.read(recv);
        if let Some(rest) = name.strip_prefix("to_") {
            if let Some(dst) = IntK::from_name(rest) {
                let lo = dst.min().max(src.min());
                let hi = dst.max().min(src.max());
                let st = recv.ty;
                if lo > src.min() {
                    let c = self.bin(
                        BinOp::Lt,
                        x.clone(),
                        Operand::Const(Const::Int(lo, src), st),
                    );
                    self.panic_if(c, "integer overflow", loc.to_string());
                }
                if hi < src.max() {
                    let c = self.bin(
                        BinOp::Gt,
                        x.clone(),
                        Operand::Const(Const::Int(hi, src), st),
                    );
                    self.panic_if(c, "integer overflow", loc.to_string());
                }
                let zt = self.zty(mt);
                let c = self.cast(x, zt);
                return Some(self.v_rv(Rvalue::Use(c), mt));
            }
            if matches!(rest, "f64" | "f32") {
                let zt = self.zty(mt);
                let c = self.cast(x, zt);
                return Some(self.v_rv(Rvalue::Use(c), mt));
            }
            return None;
        }
        let op = match name {
            "wrapping_add" | "checked_add" => BinOp::Add,
            "wrapping_sub" | "checked_sub" => BinOp::Sub,
            "wrapping_mul" | "checked_mul" => BinOp::Mul,
            "abs" => {
                if src.signed() {
                    let st = recv.ty;
                    let c = self.bin(
                        BinOp::Eq,
                        x.clone(),
                        Operand::Const(Const::Int(src.min(), src), st),
                    );
                    self.panic_if(c, "integer overflow", loc.to_string());
                }
                return None;
            }
            _ => return None,
        };
        let y = self.expr(vals.first()?);
        if y.is_never() {
            return Some(self.v_never(mt));
        }
        let y = self.coerce(y, recv.cty);
        let yo = self.read(&y);
        let b = self.l.bool_t();
        let pair = self.l.m.intern(Ty::Tuple(vec![recv.ty, b]));
        let t = self.plain(pair);
        self.assign(Place::local(t), Rvalue::CheckedBinOp(op, x, yo));
        if name.starts_with("wrapping_") {
            return Some(self.v_place(Place::local(t).field(0), false, recv.cty));
        }
        // checked_* returns `none` on overflow.
        let zt = self.zty(mt);
        let r = self.plain(zt);
        let bad = self.new_block();
        let ok = self.new_block();
        let join = self.new_block();
        self.term(Terminator::Branch(
            Operand::Copy(Place::local(t).field(1)),
            bad,
            ok,
        ));
        self.switch_to(bad);
        self.assign(Place::local(r), Rvalue::Aggregate(AggKind::Opt, vec![]));
        self.goto(join);
        self.switch_to(ok);
        self.assign(
            Place::local(r),
            Rvalue::Aggregate(AggKind::Opt, vec![Operand::Copy(Place::local(t).field(0))]),
        );
        self.goto(join);
        self.switch_to(join);
        let _ = e;
        Some(self.v_place(Place::local(r), false, mt))
    }

    /// Calls `error(msg)` from the prelude and returns the `Error`, owned.
    pub fn simple_error(&mut self, msg: Operand) -> Option<Operand> {
        let p = self.l.p;
        let d = p.defs.iter().enumerate().find_map(|(i, def)| {
            (def.name == "error"
                && matches!(def.kind, DefKind::Fn { .. })
                && p.modules[def.module].is_prelude)
                .then_some(DefId(i as u32))
        });
        let Some(d) = d else {
            self.l.err("the prelude has no `error` function");
            return None;
        };
        let f = self.l.inst(d, Vec::new(), None);
        let sig = self.l.sig(d, &Frame::default());
        let zr = self.zty(sig.ret);
        let r = self.temp(zr);
        self.call(Callee::Func(f), vec![msg], Place::local(r), false);
        Some(Operand::Move(Place::local(r)))
    }
}
