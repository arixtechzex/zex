//! Function values: closure literals, functions used as values, and calls
//! of a function value.
//!
//! A value of type `fc(A): R` is `{code, env, drop_env}`. `code` takes a pointer to
//! the environment, followed by the parameters as they are normally passed. For a
//! borrowing closure, the environment is a tuple of pointers to the captured
//! variables and lives in the creating frame. For an `own fc`, it's a tuple of the
//! captured values in a box owned by the function value, and `drop_env` is the glue
//! `drop$box Env`. A named function used as a value is a thunk that ignores its
//! environment. That environment is an empty string in the program file, so the
//! value doesn't point into the frame that created it.

use zex_check::program::DefKind;
use zex_check::types::{Ty as CT, TyId as CTy};
use zex_syntax::ast as a;
use zex_syntax::ast::Mode;

use crate::expr::V;
use crate::fx::*;
use crate::ir::*;
use crate::lw::{ClosureJob, Job, ThunkTarget, L};

impl<'a, 'p> Fx<'a, 'p> {
    /// Lowers a closure literal: creates the environment and the function value, and
    /// queues a job for the code.
    pub fn closure(
        &mut self,
        e: &'p a::Expr,
        is_own: bool,
        params: &'p [a::ClosureParam],
        body: &'p a::Block,
        rt: CTy,
    ) -> V {
        let p = self.l.p;
        let CT::Fn(ps, r) = self.l.ct(rt).clone() else {
            return self.unsupported("a closure without a function type", e);
        };
        if ps.len() != params.len() {
            return self.unsupported("a closure whose parameters do not match its type", e);
        }
        let caps = p.captures.get(&e.id).cloned().unwrap_or_default();
        let mut places = Vec::new();
        let mut ctys = Vec::new();
        for &c in &caps {
            let Some(pl) = self.vars.get(&c).cloned() else {
                return self.unsupported("a closure that uses a local defined elsewhere", e);
            };
            let t = self.var_cty.get(&c).copied();
            let t = t.unwrap_or_else(|| p.local_tys.get(&c).copied().unwrap_or(rt));
            let t = self.subst(t);
            places.push(pl);
            ctys.push(t);
        }
        // The environment
        let mut env_tys = Vec::new();
        let mut ops = Vec::new();
        let mut muts = Vec::new();
        let lent = self.l.facts.lent.get(&e.id).cloned().unwrap_or_default();
        for (i, (&c, pl)) in caps.iter().zip(places.iter()).enumerate() {
            let zt = self.zty(ctys[i]);
            let by = lent.get(i).copied().flatten();
            if is_own && by.is_none() {
                env_tys.push(zt);
                let owned = !self.l.is_copy(ctys[i]);
                let v = self.v_place(pl.clone(), owned, ctys[i]);
                ops.push(self.take(v));
                muts.push(false);
            } else {
                let mt = by.unwrap_or_else(|| zex_own::mutates(p, body, c));
                let pt = self.l.m.intern(Ty::Ptr(zt, mt));
                env_tys.push(pt);
                let r = self.plain(pt);
                self.assign(Place::local(r), Rvalue::Ref(pl.clone(), mt));
                ops.push(Operand::Copy(Place::local(r)));
                muts.push(mt);
            }
        }
        // While the closure runs it has exclusive access to what it changes, so it must
        // not be called again before it's done (spec §16.5).
        let changes = caps.iter().any(|&c| zex_own::mutates(p, body, c));
        // An `own` parameter is dropped while the call is still running.
        let own_reach = ps
            .iter()
            .any(|&(m, t)| m == Mode::Own && self.l.reaches_fn(t, &mut Vec::new()));
        let once = p.once.contains(&e.id);
        let busy = (changes && !once && (own_reach || self.calls_unknown(body))).then(|| {
            let bt = self.l.bool_t();
            let no = Operand::Const(Const::Bool(false), bt);
            if is_own {
                env_tys.push(bt);
                ops.push(no);
            } else {
                let f = self.plain(bt);
                self.assign(Place::local(f), Rvalue::Use(no));
                let pt = self.l.m.intern(Ty::Ptr(bt, true));
                let r = self.plain(pt);
                self.assign(Place::local(r), Rvalue::Ref(Place::local(f), true));
                env_tys.push(pt);
                ops.push(Operand::Copy(Place::local(r)));
            }
            env_tys.len() as u32 - 1
        });
        let env_ty = self.l.m.intern(Ty::Tuple(env_tys));
        // The code
        let envp = self.l.m.intern(Ty::Ptr(env_ty, is_own));
        let mut code_ps = vec![envp];
        for &(m, t) in &ps {
            code_ps.push(self.l.pass_ty(m, t));
        }
        let zr = self.zty(r);
        let owner = self.l.m.funcs[self.fid.ix()].name.clone();
        let loc = self.loc(e.span);
        let func = self.l.new_func(
            format!("{owner}$closure"),
            FuncKind::Closure,
            &code_ps,
            zr,
            loc,
        );
        // It counts as part of `lib/` if the function around it does.
        self.l.m.funcs[func.ix()].lib = self.l.m.funcs[self.fid.ix()].lib;
        self.l.m.funcs[func.ix()].grouped = p.lent_to_group.contains_key(&e.id);
        self.l.exprs.insert(e.id, e);
        self.l.queue.push_back(Job::Closure(ClosureJob {
            func,
            expr: e.id,
            frame: self.fr.clone(),
            caps: caps.clone(),
            cap_tys: ctys,
            muts,
            env_ty,
            own: is_own,
            once,
            lent,
            busy,
        }));
        let fpt = self.l.m.intern(Ty::FnPtr(code_ps, zr));
        let code = Operand::Const(Const::Func(func), fpt);
        if is_own {
            let et = self.temp(env_ty);
            self.assign(Place::local(et), Rvalue::Aggregate(AggKind::Tuple, ops));
            self.l.glue(env_ty, GlueKind::Free);
            if !self.l.envs.contains(&env_ty) {
                self.l.envs.push(env_ty);
            }
            let b = self.new_box(Operand::Move(Place::local(et)), env_ty);
            self.v_rv(Rvalue::MakeFn(code, b, true), rt)
        } else {
            let env = self.plain(env_ty);
            self.assign(Place::local(env), Rvalue::Aggregate(AggKind::Tuple, ops));
            let er = self.ref_of(Place::local(env), env_ty, false);
            self.v_rv(Rvalue::MakeFn(code, er, false), rt)
        }
    }

    /// Whether anything in `body` can reach code we don't know, which might have this
    /// very closure. Closure literals in there can't have it; for those we look at
    /// their bodies instead.
    fn calls_unknown(&mut self, body: &a::Block) -> bool {
        let p = self.l.p;
        zex_own::any_expr(body, &mut |e| {
            let Some(&t) = p.expr_ty.get(&e.id) else {
                return false;
            };
            let t = self.subst(t);
            match (&e.kind, self.l.ct(t)) {
                (a::ExprKind::Closure { .. }, _) => return false,
                (a::ExprKind::Call { .. }, CT::Seq(..)) => return false,
                (a::ExprKind::Name(_) | a::ExprKind::Field { .. }, CT::Fn(..))
                    if matches!(p.res.get(&e.id), Some(zex_check::program::Res::Def(_))) =>
                {
                    return false
                }
                _ => {}
            }
            self.l.reaches_fn(t, &mut Vec::new())
        })
    }

    /// A named function used as a value: a thunk that ignores its environment.
    pub fn fn_value(&mut self, e: &'p a::Expr, d: zex_check::types::DefId, rt: CTy) -> V {
        let (subs, self_ty) = self.call_subs(e);
        let fr = crate::lw::Frame {
            subs: subs.iter().copied().collect(),
            self_ty,
        };
        let sig = self.l.sig(d, &fr);
        if sig.gen.is_some() {
            return self.unsupported("a generator used as a value", e);
        }
        let f = self.l.inst_checked(d, subs, self_ty);
        let mut ps = Vec::new();
        for &(m, t) in &sig.params {
            ps.push(self.l.pass_ty(m, t));
        }
        let zr = self.zty(sig.ret);
        let key = self.l.m.funcs[f.ix()].name.clone();
        let owns = sig.params.iter().map(|x| x.0 == Mode::Own).collect();
        let th = self.l.thunk(key, ThunkTarget::Func(f), &ps, owns, zr);
        self.thunk_value(th, ps, zr, rt)
    }

    /// Same for a function of `std` that the compiler knows by name.
    pub fn builtin_value(&mut self, e: &'p a::Expr, name: &str, rt: CTy) -> V {
        if let Some(d) = self.l.lib_fn(name) {
            return self.fn_value(e, d, rt);
        }
        // Its own type, not the one it may get lifted to in this context.
        let CT::Fn(params, ret) = self.l.ct(rt).clone() else {
            return self.unsupported("a builtin of this form used as a value", e);
        };
        let ps: Vec<_> = params.iter().map(|&(m, t)| self.l.pass_ty(m, t)).collect();
        let zr = self.zty(ret);
        let owns = vec![false; ps.len()];
        let target = ThunkTarget::Intrinsic(name.to_string(), Vec::new());
        let th = self.l.thunk(name.to_string(), target, &ps, owns, zr);
        self.thunk_value(th, ps, zr, rt)
    }

    fn thunk_value(&mut self, th: FuncId, ps: Vec<TyId>, zr: TyId, rt: CTy) -> V {
        let envp = self.l.at_t();
        let mut tps = vec![envp];
        tps.extend(ps);
        let fpt = self.l.m.intern(Ty::FnPtr(tps, zr));
        // It isn't a place in this function, so the value borrows nothing and may leave it.
        let env = Operand::Const(Const::CStr(String::new()), envp);
        let code = Operand::Const(Const::Func(th), fpt);
        self.v_rv(Rvalue::MakeFn(code, env, false), rt)
    }

    /// A local for a copy of `p`, which doesn't need dropping.
    fn plain_like(&mut self, p: &Place) -> LocalId {
        let t = self.place_ty(p);
        self.plain(t)
    }

    /// Panics if `busy` says the closure is already running, otherwise sets it until
    /// the end of the function.
    fn no_second_call(&mut self, busy: Place, loc: String) {
        let (bad, on) = (self.new_block(), self.new_block());
        self.term(Terminator::Branch(Operand::Copy(busy.clone()), bad, on));
        self.switch_to(bad);
        let text = "a closure that changes what it captured is called again before it is done";
        let st = self.l.m.intern(Ty::Str);
        let unwind = self.unwind();
        self.term(Terminator::Panic {
            msg: Operand::Const(Const::Str(text.into()), st),
            loc,
            never: false,
            unwind,
        });
        self.switch_to(on);
        let bt = self.l.bool_t();
        let yes = Operand::Const(Const::Bool(true), bt);
        self.assign(busy.clone(), Rvalue::Use(yes));
        // The call isn't over until its `own` parameters are gone too, because their
        // `drop` may get back to the closure (spec §16.5). So the flag goes first in the
        // function's scope, which means it's reset last.
        let serial = self.next_serial();
        if let Some(s) = self.scopes.last_mut() {
            s.items.insert(
                0,
                Item {
                    serial,
                    k: ItemK::Idle(busy),
                },
            );
        }
    }

    /// Whether `d` is a function that can be used as a value.
    pub fn is_fn_def(&self, d: zex_check::types::DefId) -> bool {
        matches!(
            self.l.p.def(d).kind,
            DefKind::Fn { .. } | DefKind::Method { .. }
        )
    }
}

impl<'p> L<'p> {
    /// Lowers the code of a closure literal.
    pub(crate) fn lower_closure(&mut self, j: ClosureJob) {
        let Some(&e) = self.exprs.get(&j.expr) else {
            self.err("a closure job without its expression");
            return;
        };
        let a::ExprKind::Closure { params, body, .. } = &e.kind else {
            self.err("a closure job for something not a closure");
            return;
        };
        let mut fx = Fx::new(self, j.func, j.frame.clone(), zex_check::types::VOID);
        // The literal's own type, the same one `closure` used for the value. In context it
        // may get lifted, e.g. to `F?` in `x: F? = fc ...`.
        let ft = fx.raw_ety(e);
        let CT::Fn(ps, r) = fx.l.ct(ft).clone() else {
            fx.l.err("internal error: a closure without a function type");
            return;
        };
        fx.ret_cty = r;
        fx.push_scope(ScopeK::Fn);
        let env = Place::local(LocalId(1)).deref();
        if j.once {
            // It runs only once, so move the captures to locals and free the environment.
            let rt = fx.l.m.intern(Ty::Raw(j.env_ty));
            let p = fx.plain(rt);
            fx.assign(
                Place::local(p),
                Rvalue::Cast(Operand::Copy(Place::local(LocalId(1))), rt),
            );
            let all = Place::local(p).deref();
            for (i, &c) in j.caps.iter().enumerate() {
                let zt = fx.zty(j.cap_tys[i]);
                let from = all.clone().field(i as u32);
                if j.lent.get(i).copied().flatten().is_some() {
                    let l = fx.plain_like(&from);
                    fx.assign(Place::local(l), Rvalue::Use(Operand::Copy(from)));
                    fx.vars.insert(c, Place::local(l).deref());
                    fx.var_cty.insert(c, j.cap_tys[i]);
                    continue;
                }
                let o = if fx.l.m.needs_drop(zt) {
                    Operand::Move(from)
                } else {
                    Operand::Copy(from)
                };
                let l = fx.var_local(zt, "captured");
                fx.assign(Place::local(l), Rvalue::Use(o));
                fx.vars.insert(c, Place::local(l));
                fx.var_cty.insert(c, j.cap_tys[i]);
            }
            let size = fx.l.m.layout(j.env_ty);
            fx.free_memory(Operand::Copy(Place::local(p)), size);
        }
        for (i, &c) in j.caps.iter().enumerate().filter(|_| !j.once) {
            let f = env.clone().field(i as u32);
            let pl = if j.own { f } else { f.deref() };
            fx.vars.insert(c, pl);
            fx.var_cty.insert(c, j.cap_tys[i]);
        }
        for (i, (q, &(mode, t))) in params.iter().zip(ps.iter()).enumerate() {
            let local = LocalId(i as u32 + 2);
            fx.locals[local.ix()].name = Some(q.name.name.clone());
            let place = fx.param_place(local, mode, t);
            fx.vars.insert(q.id, place);
            fx.var_cty.insert(q.id, t);
        }
        if let Some(i) = j.busy {
            let f = env.clone().field(i);
            let f = if j.own { f } else { f.deref() };
            let loc = fx.loc(e.span);
            fx.no_second_call(f, loc);
        }
        let v = fx.block_value(body, r);
        if !v.is_never() {
            let v = fx.coerce(v, r);
            fx.store(Place::local(LocalId(0)), v);
            fx.do_exit(Exit::Return);
        }
        fx.finish();
    }

    /// Generates the code of a function used as a value, which passes on its parameters.
    pub(crate) fn lower_thunk(&mut self, f: FuncId, target: ThunkTarget, owns: Vec<bool>) {
        let n = self.m.funcs[f.ix()].params;
        let ret = self.m.funcs[f.ix()].ret_ty();
        let never = matches!(self.m.ty(ret), Ty::Never);
        let mut args = Vec::new();
        for i in 1..n {
            let l = LocalId(i as u32 + 1);
            args.push(if owns.get(i - 1).copied().unwrap_or(false) {
                // The thunk owns an `own` parameter until the call takes it. That covers all
                // paths, as there's nothing but the call.
                let ty = self.m.funcs[f.ix()].locals[l.ix()].ty;
                if self.m.needs_drop(ty) {
                    self.m.funcs[f.ix()].locals[l.ix()].kind = LocalKind::Owner;
                }
                Operand::Move(Place::local(l))
            } else {
                Operand::Copy(Place::local(l))
            });
        }
        let callee = match target {
            ThunkTarget::Func(g) => Callee::Func(g),
            ThunkTarget::Intrinsic(name, tys) => Callee::Intrinsic(name, tys),
        };
        let target = if never { None } else { Some(BlockId(1)) };
        let fun = &mut self.m.funcs[f.ix()];
        fun.blocks = vec![Block {
            stmts: Vec::new(),
            term: Terminator::Call {
                callee,
                args,
                dest: Place::local(LocalId(0)),
                target,
                unwind: None,
            },
            cleanup: false,
        }];
        if !never {
            fun.blocks.push(Block {
                stmts: Vec::new(),
                term: Terminator::Return,
                cleanup: false,
            });
        }
    }
}
