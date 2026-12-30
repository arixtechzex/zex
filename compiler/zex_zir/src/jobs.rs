//! The work list: function instances, tests, the static initializer and
//! compiler-generated code. Runs until nothing new turns up.

use zex_check::collect::lang_name;
use zex_check::program::DefKind;
use zex_check::types::{DefId, Ty as CT, TyId as CTy, STR, VOID};
use zex_syntax::ast::{ItemKind, Member, Mode, TypeBody};

use crate::fx::*;
use crate::ir::*;
use crate::lw::{Frame, InstKey, Job, Sig, L};

impl<'p> L<'p> {
    /// Queues the roots: `main`, the tests, all non-generic functions and methods in
    /// the user's modules, and the statics.
    pub fn roots(&mut self) {
        let p = self.p;
        if let Some(d) = p.main {
            let f = self.inst(d, Vec::new(), None);
            self.m.main = Some(f);
            let rt = self.m.func(f).ret_ty();
            if matches!(self.m.ty(rt), Ty::Res(..)) {
                let i = self.i32_t();
                let s = self.new_func("main$start".into(), FuncKind::Glue, &[], i, String::new());
                self.m.start = Some(s);
                self.queue.push_back(Job::Start(s, f, false));
            }
        }
        for t in &p.tests {
            let name = format!("test${}", t.name);
            let loc = p.location(match &p.item(t.module, t.item).kind {
                ItemKind::Test(td) => td.name_span,
                _ => p.item(t.module, t.item).span,
            });
            // The checker treats a test body as returning `void ! Error`.
            let rt = self.tys.res(VOID, p.error_ty);
            let v = self.ty(rt);
            let start = format!("{name}$start");
            let f = self.new_func(name, FuncKind::Test, &[], v, loc.clone());
            self.m.funcs[f.ix()].lib = p.modules[t.module].is_lib;
            let i = self.i32_t();
            let start = self.new_func(start, FuncKind::Glue, &[], i, String::new());
            self.m.tests.push(TestEntry {
                name: t.name.clone(),
                module: p.modules[t.module].name.clone(),
                func: f,
                start,
                loc,
                skip: t.skip.clone(),
            });
            self.queue.push_back(Job::Test(t.module, t.item, f));
            self.queue.push_back(Job::Start(start, f, true));
        }
        for it in p.modules.iter().flat_map(|m| &m.ast.items) {
            for l in it.annotations.iter().filter(|a| a.is("link")) {
                let l = l.text().unwrap_or_default();
                if !l.is_empty() && !self.m.links.contains(&l) {
                    self.m.links.push(l);
                }
            }
        }
        let (mut statics, mut init) = (Vec::new(), false);
        let imports_mem = |it: &zex_syntax::ast::Item| {
            matches!(&it.kind, ItemKind::Import(i)
                if i.path.iter().map(|x| x.name.as_str()).eq(["std", "mem"]))
        };
        let asks = !self.m.tests.is_empty()
            || p.modules
                .iter()
                .any(|m| !m.is_lib && m.ast.items.iter().any(imports_mem));
        for (i, def) in p.defs.iter().enumerate() {
            let d = zex_check::types::DefId(i as u32);
            if p.modules[def.module].is_lib {
                if let (DefKind::Static { item }, true) = (&def.kind, asks) {
                    let anns = &p.item(def.module, *item).annotations;
                    if lang_name(anns, p.modules[def.module].is_lib).is_some_and(|n| n == "ctx.at")
                    {
                        self.at = Some(self.global(d));
                    }
                }
                // Functions that the runtime and `lib/` call through C.
                if let DefKind::Fn { item } = def.kind {
                    if matches!(&p.item(def.module, item).kind, ItemKind::Fn(f)
                        if f.annotations.iter().any(|a| a.is("export")))
                    {
                        self.c_func(d);
                    }
                }
                continue;
            }
            match def.kind {
                DefKind::Fn { item } => {
                    if let ItemKind::Fn(f) = &p.item(def.module, item).kind {
                        if f.generics.is_empty() && f.body.is_some() {
                            self.inst(d, Vec::new(), None);
                            if f.annotations.iter().any(|a| a.is("export")) {
                                self.c_func(d);
                            }
                        }
                    }
                }
                DefKind::Method {
                    owner,
                    item,
                    member,
                } => {
                    if let ItemKind::Type(t) = &p.item(def.module, item).kind {
                        let plain = t.generics.is_empty()
                            && matches!(&t.body, TypeBody::Members(ms)
                                if matches!(&ms[member], Member::Method(f)
                                    if f.generics.is_empty() && f.body.is_some()));
                        let _ = owner;
                        if plain {
                            self.inst(d, Vec::new(), None);
                        }
                    }
                }
                DefKind::Static { .. } => statics.push(d),
                _ => {}
            }
        }
        let mut kept = Vec::new();
        for d in statics {
            let g = self.global(d);
            let t = self.m.globals[g.ix()].ty;
            if self.m.needs_drop(t) {
                kept.push(g);
            }
            init |= self.m.globals[g.ix()].data.is_none();
        }
        if !kept.is_empty() && !self.m.tests.is_empty() {
            let v = self.void();
            let f = self.new_func("static$keep".into(), FuncKind::Glue, &[], v, String::new());
            self.m.keep = Some(f);
            self.queue.push_back(Job::Keep(f, kept));
        }
        if init {
            let v = self.void();
            let f = self.new_func("static$init".into(), FuncKind::User, &[], v, String::new());
            self.m.init = Some(f);
            self.queue.push_back(Job::StaticInit(f));
        }
    }

    /// Works through the queue until it's empty.
    pub fn run(&mut self) {
        loop {
            self.drain();
            if !self.complete_glue() {
                break;
            }
        }
        // This function has to know all types of the program, so it comes after the rest.
        if let Some(f) = self.rooted.take() {
            self.lower_rooted(f);
            self.run();
        }
        // An interface value or closure may contain any of these.
        while self.moves {
            let n = self.m.glue.len();
            self.move_glue();
            if self.m.glue.len() == n {
                break;
            }
            self.run();
        }
    }

    /// Requests the glue that moves the data of closures and interface values into
    /// memory of another allocator.
    ///
    /// Data that contains a view is left out. The glue takes a `*V`, and raw pointers
    /// to views aren't allowed, so any program with `show(view)` would be rejected just
    /// because it has a task somewhere. Besides, nobody would ever call it:
    ///
    /// 1. The vtable's function is only called by `zx_dyn_move` in the runtime,
    ///    which implements the intrinsic `value.move` for a `Dyn`. That in turn is
    ///    only emitted by `Fx::rehome`. (`zx_fn_move` is for closures. They have
    ///    tables of their own, `self.envs`, and we request the glue for all of them.)
    /// 2. `rehome` is called on something an owner holds, or a part of it: the
    ///    result of a function or a `with allocator`, a clone, a static, a value
    ///    going into a `shared`, or, through `value.rehome` in `lib/`, one that was
    ///    passed as `own` or is in a collection, channel or task. The owner later
    ///    destroys it using `free` from the same table. An interface value that only
    ///    borrows has no owner. It's either a temporary (`Fx::lent_dyn`, or a bitwise
    ///    copy within a tuple or `T?`, `Fx::wrap`), or it's a parameter, a field of a
    ///    view or used by a closure, and then there's a `Ptr` to it, where `rehome`
    ///    stops (`needs_drop`).
    /// 3. An owned interface value is made from a box (`Fx::make_dyn`) or from
    ///    another owned one by switching tables (`Fx::up`). `views::owners` rejects
    ///    boxes containing a view (E0726). It looks at every module after generics
    ///    are expanded, no matter what the checker said, and uses the same `view_in`
    ///    as this function. Earlier checks report E0726 where they can point to the
    ///    code: `zex_check` for a list or `[T; N]` of views, a `*V`, `shared V`,
    ///    `shared v` and a field of a type that isn't a view, its `no_boxed_view` for
    ///    values passed to an owned interface value; `zex_own` for an `own fc` that
    ///    takes a view, and for the value of a borrowing field that nobody would
    ///    own.
    ///
    /// If this reasoning is wrong, the program stops. For types left out here,
    /// the table has `zx_view_moved` in this slot, and `verify` rejects a box
    /// with such a table.
    fn move_glue(&mut self) {
        let mut memo = std::collections::HashMap::new();
        let mut ts = self.envs.clone();
        for i in 0..self.m.vtables.len() {
            let t = self.m.vtables[i].ty;
            if crate::views::view_in(&self.m, t, &mut memo).is_some() {
                self.m.vtables[i].lent = true;
            } else {
                ts.push(t);
            }
        }
        for t in ts {
            self.glue(t, GlueKind::Move);
        }
    }

    /// Sets `block.records`, which tells whether any function of the
    /// program creates a record.
    pub fn say_records(&mut self) {
        let p = self.p;
        let named = |d: &DefId| {
            let DefKind::Static { item } = p.def(*d).kind else {
                return false;
            };
            let m = &p.modules[p.def(*d).module];
            let anns = &p.item(p.def(*d).module, item).annotations;
            lang_name(anns, m.is_lib).is_some_and(|n| n == "block.records")
        };
        let Some(g) = self.statics.iter().find(|x| named(x.0)).map(|x| *x.1) else {
            return;
        };
        let maker = self.lib_fn("block.record");
        let made = self.insts.keys().any(|k| Some(k.def) == maker);
        self.m.globals[g.ix()].data = Some(Data::One(Const::Bool(made)));
    }

    fn drain(&mut self) {
        while let Some(job) = self.queue.pop_front() {
            self.lowering = match &job {
                Job::Inst(key, _) => Some(key.def),
                _ => None,
            };
            match job {
                Job::Inst(key, f) => self.lower_inst(key, f),
                Job::Test(module, item, f) => self.lower_test(module, item, f),
                Job::Start(f, of, test) => self.lower_start(f, of, test),
                Job::Checked(key, f, inst) => self.lower_checked(key, f, inst),
                Job::Broken(f, name, t, rule) => self.lower_broken(f, &name, t, &rule),
                Job::StaticInit(f) => self.lower_statics(f),
                Job::Keep(f, gs) => self.lower_keep(f, &gs),
                Job::Glue(t, kind, f) => self.lower_glue(t, kind, f),
                Job::Closure(j) => self.lower_closure(j),
                Job::Shim {
                    func,
                    ty,
                    iface,
                    name,
                } => self.lower_shim(func, ty, iface, &name),
                Job::Up { func, ty, to } => self.lower_up(func, ty, to),
                Job::Thunk { func, target, owns } => self.lower_thunk(func, target, owns),
            }
        }
    }

    fn lower_inst(&mut self, key: InstKey, f: FuncId) {
        self.m.at(f.ix());
        let p = self.p;
        let d = key.def;
        let fr = Frame {
            subs: key.subs.iter().copied().collect(),
            self_ty: key.self_ty,
        };
        let decl = p.fn_decl(d);
        let Some(body) = &decl.body else {
            let n = p.def(d).name.clone();
            self.err(format!("unsupported: function `{n}` without a body"));
            return;
        };
        let sig = self.sig(d, &fr);
        let mut fx = Fx::new(self, f, fr, sig.ret);
        fx.push_scope(ScopeK::Fn);
        if decl.params.len() != sig.params.len() {
            fx.l.err(format!(
                "`{}`: {} parameters but {} in the signature",
                p.def(d).name,
                decl.params.len(),
                sig.params.len()
            ));
        }
        for (i, (q, &(mode, t))) in decl.params.iter().zip(sig.params.iter()).enumerate() {
            let local = LocalId(i as u32 + 1);
            fx.locals[local.ix()].name = Some(q.name.name.clone());
            let place = fx.param_place(local, mode, t);
            fx.vars.insert(q.id, place);
            fx.var_cty.insert(q.id, t);
        }
        if fx.l.at_caller(d) {
            fx.caller = Some(LocalId(sig.params.len() as u32 + 1));
        }
        if let Some(g) = sig.gen {
            // The continuation is the last parameter.
            let at = u32::from(fx.l.at_caller(d));
            let k = LocalId(sig.params.len() as u32 + 1 + at);
            let i = fx.l.i32_t();
            let stop = fx.plain(i);
            let zero = Operand::Const(Const::Int(0, IntK::I32), i);
            fx.assign(Place::local(stop), Rvalue::Use(zero));
            fx.locals[k.ix()].name = Some("k".into());
            fx.gen = Some(GenCx {
                g,
                k: Place::local(k),
                stop,
            });
            let v = fx.block_value(body, VOID);
            fx.discard(v);
            if !fx.is_dead() {
                fx.do_exit(Exit::Return);
            }
            fx.finish();
            return;
        }
        let rt = sig.ret;
        let v = fx.block_value(body, rt);
        if !v.is_never() {
            let v = fx.coerce(v, rt);
            fx.store(Place::local(LocalId(0)), v);
            fx.do_exit(Exit::Return);
        }
        fx.finish();
    }

    fn lower_checked(&mut self, key: InstKey, f: FuncId, inst: FuncId) {
        let decl = self.p.fn_decl(key.def);
        let fr = Frame {
            subs: key.subs.iter().copied().collect(),
            self_ty: key.self_ty,
        };
        let sig = self.sig(key.def, &fr);
        let mut fx = Fx::new(self, f, fr, sig.ret);
        fx.push_scope(ScopeK::Fn);
        let mut args = Vec::new();
        for (i, (q, &(mode, t))) in decl.params.iter().zip(sig.params.iter()).enumerate() {
            let local = LocalId(i as u32 + 1);
            let place = fx.param_place(local, mode, t);
            fx.vars.insert(q.id, place);
            fx.var_cty.insert(q.id, t);
            args.push(if mode == Mode::Own {
                Operand::Move(Place::local(local))
            } else {
                Operand::Copy(Place::local(local))
            });
        }
        fx.param_where(&decl.params, None);
        fx.pass_on(&sig, inst, args);
    }

    /// Generates the vtable entry of method `name` for the concrete type `ty`. It calls
    /// the type's method (or the interface's default) with the data pointer as `self`
    /// and passes on the other parameters.
    fn lower_shim(&mut self, f: FuncId, ty: CTy, iface: CTy, name: &str) {
        let p = self.p;
        let target = match self.ct(ty).clone() {
            CT::Adt(d, targs) => p
                .type_info
                .get(&d)
                .and_then(|ti| ti.methods.get(name).copied())
                .map(|m| {
                    let (subs, st) = self.of_type(m, d, &targs, ty);
                    (m, subs, st)
                }),
            _ => None,
        };
        let Some((m, subs, st)) = target else {
            if name == "to_str" {
                // `Display`, which every type has even if it isn't written out.
                let mut fx = Fx::new(self, f, Frame::default(), STR);
                fx.push_scope(ScopeK::Fn);
                let v = fx.v_place(Place::local(LocalId(1)).deref(), false, ty);
                let v = fx.display(v, false);
                fx.store(Place::local(LocalId(0)), v);
                fx.do_exit(Exit::Return);
                fx.finish();
                return;
            }
            let (tn, iname) = (self.said_name(ty), self.said_name(iface));
            self.err(format!("unsupported: `{tn}` as `{iname}` through `dyn`"));
            return;
        };
        let fr = Frame {
            subs: subs.iter().copied().collect(),
            self_ty: st,
        };
        let sig = self.sig(m, &fr);
        let callee = self.inst_checked(m, subs, st);
        let mut fx = Fx::new(self, f, fr, sig.ret);
        fx.push_scope(ScopeK::Fn);
        let Some(&(smode, sty)) = sig.params.first() else {
            fx.l.err(format!("`{name}` without `self` in a vtable"));
            return;
        };
        let recv = Place::local(LocalId(1));
        let first = match smode {
            Mode::Mut => Operand::Copy(recv),
            Mode::Own => {
                // This consumes the interface value: free its block and hand the
                // contents to the method.
                let zt = fx.zty(sty);
                let v = fx.unbox(Operand::Copy(recv), zt);
                let v = fx.v_place(Place::local(v), true, sty);
                fx.take(v)
            }
            _ => {
                let zt = fx.zty(sty);
                if fx.l.pass_ty(Mode::Read, sty) == zt {
                    Operand::Copy(recv.deref())
                } else {
                    Operand::Copy(recv)
                }
            }
        };
        let mut args = vec![first];
        for (i, &(mode, t)) in sig.params.iter().enumerate().skip(1) {
            let l = LocalId(i as u32 + 1);
            args.push(if mode == Mode::Own {
                // The caller gave this up, so it's ours until we pass it on, as in any function
                // with an `own` parameter.
                let pl = fx.param_place(l, mode, t);
                let v = fx.v_place(pl, true, t);
                fx.take(v)
            } else {
                Operand::Copy(Place::local(l))
            });
        }
        fx.pass_on(&sig, callee, args);
    }

    /// Generates the vtable entry that turns the data, a `ty`, into an interface value
    /// of type `to`. It's up to the caller whether that now owns the data.
    fn lower_up(&mut self, f: FuncId, ty: CTy, to: CTy) {
        let vt = self.vtable(ty, to);
        let mut fx = Fx::new(self, f, Frame::default(), to);
        fx.push_scope(ScopeK::Fn);
        let data = Operand::Copy(Place::local(LocalId(1)));
        fx.assign(Place::local(LocalId(0)), Rvalue::MakeDyn(data, vt));
        fx.do_exit(Exit::Return);
        fx.finish();
    }

    fn lower_test(&mut self, module: usize, item: usize, f: FuncId) {
        let p = self.p;
        let ItemKind::Test(t) = &p.item(module, item).kind else {
            self.err("a test that is not a test item");
            return;
        };
        let rt = self.tys.res(VOID, p.error_ty);
        let mut fx = Fx::new(self, f, Frame::default(), rt);
        fx.push_scope(ScopeK::Fn);
        let v = fx.block_value(&t.body, rt);
        if !v.is_never() {
            let v = fx.coerce(v, rt);
            fx.store(Place::local(LocalId(0)), v);
            fx.do_exit(Exit::Return);
        }
        fx.finish();
    }

    /// Runs the initializers of all statics that don't have a value from the start,
    /// in declaration order.
    fn lower_statics(&mut self, f: FuncId) {
        let p = self.p;
        let mut fx = Fx::new(self, f, Frame::default(), VOID);
        fx.push_scope(ScopeK::Fn);
        for (i, def) in p.defs.iter().enumerate() {
            if !matches!(def.kind, DefKind::Static { .. }) || p.modules[def.module].is_lib {
                continue;
            }
            let d = zex_check::types::DefId(i as u32);
            let g = fx.l.global(d);
            if fx.l.m.globals[g.ix()].data.is_some() {
                continue;
            }
            let decl = p.static_decl(d);
            let t = p.const_tys.get(&d).copied().unwrap_or(VOID);
            fx.push_scope(ScopeK::Temps);
            let v = fx.expr(&decl.value);
            let v = fx.coerce(v, t);
            fx.store(
                Place {
                    root: Root::Global(g),
                    proj: Vec::new(),
                },
                v,
            );
            fx.pop_scope();
        }
        fx.end_void();
    }

    fn lower_keep(&mut self, f: FuncId, gs: &[GlobalId]) {
        let mut fx = Fx::new(self, f, Frame::default(), VOID);
        fx.push_scope(ScopeK::Fn);
        for g in gs {
            fx.rehome_clone(Place {
                root: Root::Global(*g),
                proj: Vec::new(),
            });
        }
        fx.end_void();
    }
}

impl<'a, 'p> Fx<'a, 'p> {
    fn end_void(mut self) {
        if !self.is_dead() {
            let vt = self.l.void();
            self.assign(
                Place::local(LocalId(0)),
                Rvalue::Use(Operand::Const(Const::Void, vt)),
            );
            self.do_exit(Exit::Return);
        }
        self.finish();
    }

    /// The place of a parameter's variable. Also registers it as an owner if
    /// the function owns it.
    pub fn param_place(&mut self, local: LocalId, mode: Mode, t: zex_check::types::TyId) -> Place {
        let zt = self.zty(t);
        let pt = self.local_ty(local);
        if pt != zt {
            // Passed by pointer because it's `mut`, or a read of a type that isn't Copy.
            return Place::local(local).deref();
        }
        if mode == Mode::Own && self.l.m.needs_drop(zt) && !matches!(self.l.ct(t), CT::Never) {
            self.locals[local.ix()].kind = LocalKind::Owner;
            self.add_owner(local);
        }
        Place::local(local)
    }
}

impl Fx<'_, '_> {
    /// Finishes a function that merely forwards its parameters to `to`, which has
    /// signature `sig`: calls it with `args` and returns its result. A generator also
    /// passes on the continuation it was given.
    fn pass_on(mut self, sig: &Sig, to: FuncId, mut args: Vec<Operand>) {
        let never = match sig.gen {
            Some(_) => {
                let k = LocalId(sig.params.len() as u32 + 1);
                args.push(Operand::Copy(Place::local(k)));
                false
            }
            None => {
                let zr = self.zty(sig.ret);
                matches!(self.l.m.ty(zr), Ty::Never)
            }
        };
        self.call(Callee::Func(to), args, Place::local(LocalId(0)), never);
        if !never {
            self.do_exit(Exit::Return);
        }
        self.finish();
    }
}
