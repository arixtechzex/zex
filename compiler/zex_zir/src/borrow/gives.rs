//! Decides when a closure that a call runs, or lends to another
//! function, can't have put anything that borrows into the
//! `Error` of a `T!`.
//!
//! `taken_back` assumes that an opaque result may hold everything that the memory
//! behind a lent function value holds. For a closure, that's its environment and the
//! addresses of what it captured, which would rule out `try each(3, fc(i) { .. })` in
//! any function that returns `T!`. This file only deals with one kind of result, a `T!`
//! whose `T` contains no function, interface value, sequence or pointer. The call's
//! result then holds no loan from the function value, provided all of the following is
//! true. Each point also says why nobody else has to account for what we leave out.
//!
//! 1. The value is a closure created in this function, a named function (which has
//!    no environment to look at), or a `&fn` parameter, seen through pointers that
//!    only read it. A closure from anywhere else is treated as before. What a
//!    `&fn` parameter gives away is accounted for by whoever calls this function:
//!    there the operand is a pointer to a function value, and `taken_back` looks
//!    at every one of those.
//! 2. Its environment, and the loans ON what it captured, are pointers. By its
//!    type, the result has no room for a pointer except inside the `Error`, which
//!    is a box. A box made from something that borrows is rejected in the body
//!    that makes it (`kept_for_good`), whether that's the body of the closure or
//!    of any function that the closure or the call passes it to. An `Error` can't
//!    be created in any other way.
//! 3. What the captured memory HOLDS contains nothing to take: neither it nor
//!    anything that pointers in it lead to, at any depth, is a function, a
//!    sequence, or an interface value that may hold a borrow (`hands_nothing` goes
//!    by the types, `dyn_holds` by the vtables of the whole program). Memory with
//!    any of these is treated as before: a list of closures that the closure pops,
//!    a `mut b: Say` that it replaces, a view leading to one. It doesn't matter
//!    who owns the memory, a local here or whatever a parameter points to, since
//!    only the type counts. `Cx::carries` would be the wrong test: it says yes to
//!    every view and interface value, and those get captured all the time
//!    (`tests/run/h13t_26_*`). Pointers are covered by point 2.
//! 4. A captured closure that's only read can't be moved out, just called. The same
//!    three conditions apply to it.

use super::*;

/// What `Form` knows about the closures of a function.
#[derive(Default)]
pub(super) struct Closures {
    /// Locals that always contain a named function, or a closure created here that
    /// borrows what it captures.
    locals: HashSet<LocalId>,
    /// Environments of such closures, i.e. tuples of pointers.
    envs: HashSet<LocalId>,
}

impl Cx<'_> {
    /// Finds the locals that always contain a named function or a closure created in this
    /// function that borrows what it captures. Every value assigned to them must be one
    /// of those, or a complete copy of one, and nobody may have a `&mut` to them through
    /// which another value could come in, except for the pointer in the environment of
    /// a body that doesn't change them. Starts with all candidates and removes the ones
    /// that don't qualify until nothing changes, because a loop may copy one into another.
    /// Locals from `form.outer` on are captured variables, so they weren't created here.
    pub(super) fn closures_made_here(&self, form: &Form) -> Closures {
        let (m, f, d) = (self.m, &form.f, &form.d);
        let for_body = |p: &Place| {
            p.as_local().is_some_and(|p| {
                form.idle_ptrs.contains(&p) || form.env_ptrs.get(&p).is_some_and(|c| !c.changed)
            })
        };
        let mut here: HashSet<LocalId> = (f.params + 1..form.outer)
            .map(|i| LocalId(i as u32))
            .filter(|l| matches!(m.ty(f.locals[l.ix()].ty), Ty::Fn(..)))
            .collect();
        let mut envs = HashSet::new();
        let of = |o: &Operand| match o {
            Operand::Copy(p) | Operand::Move(p) => p.as_local(),
            Operand::Const(..) => None,
        };
        loop {
            let mut not = HashSet::new();
            for b in &f.blocks {
                for s in &b.stmts {
                    pay(1);
                    let Stmt::Assign(p, r) = s else { continue };
                    match r {
                        Rvalue::Ref(q, true) if !for_body(p) => not.extend(q.root_local()),
                        _ => {}
                    }
                    let Some(l) = p.root_local().filter(|l| here.contains(l)) else {
                        continue;
                    };
                    let env = match r {
                        // The body of a loop that captures nothing has `()` as its environment, and
                        // its function isn't a `Closure`.
                        Rvalue::MakeFn(Operand::Const(Const::Func(g), _), env, false) => {
                            let t = of(env).and_then(|e| match d.get(e.ix()) {
                                Some(Def::One(Rvalue::Ref(q, false))) => q.as_local(),
                                _ => None,
                            });
                            let closure = m.func(*g).kind == FuncKind::Closure;
                            t.filter(|t| match m.ty(f.locals[t.ix()].ty) {
                                Ty::Tuple(ts) => closure || ts.is_empty(),
                                _ => false,
                            })
                        }
                        _ => None,
                    };
                    envs.extend(env);
                    let copy = match r {
                        Rvalue::Use(o) => of(o).is_some_and(|q| here.contains(&q)),
                        _ => false,
                    };
                    // A named function (`thunk_value`): compiler-generated code that uses no
                    // environment and gets the empty string in the program file instead. There's
                    // nothing that could lead anywhere.
                    let named = match r {
                        Rvalue::MakeFn(Operand::Const(Const::Func(g), _), env, false) => {
                            let none =
                                matches!(env, Operand::Const(Const::CStr(s), _) if s.is_empty());
                            none && m.func(*g).kind == FuncKind::Glue
                        }
                        _ => false,
                    };
                    if !p.proj.is_empty() || !copy && !named && env.is_none() {
                        not.insert(l);
                    }
                }
                if let Terminator::Call { dest, .. } = &b.term {
                    not.extend(dest.root_local());
                }
            }
            let before = here.len();
            here.retain(|l| !not.contains(l));
            if here.len() == before {
                return Closures { locals: here, envs };
            }
        }
    }

    /// Whether `t` is a `T!` whose error is the interface `Error` and whose success
    /// value contains neither code nor pointers.
    pub(super) fn only_error_opaque(&mut self, t: TyId) -> bool {
        let m = self.m;
        let Ty::Res(v, e) = m.ty(t) else { return false };
        let error = matches!(m.ty(*e), Ty::Dyn(i) if m.ifaces[i.ix()].name == "Error");
        let v = self.facts(*v);
        error && !v.any && !v.refs
    }

    /// Whether nothing that borrows can be taken out of a value of type `t` or
    /// anything it leads to: there's no function, no sequence, and no interface value
    /// that may hold a borrow.
    fn hands_nothing(&mut self, t: TyId) -> bool {
        if let Some(k) = self.hands_nothing.get(&t) {
            return *k;
        }
        let holds = self.dyn_holds();
        let m = self.m;
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        let mut nothing = true;
        while let Some(x) = work.pop() {
            pay(1);
            let mut next = self.parts(x);
            match m.ty(x) {
                Ty::Fn(..) | Ty::Seq(..) => nothing = false,
                Ty::Dyn(i) if holds.get(i.ix()).copied().unwrap_or(true) => nothing = false,
                Ty::Ptr(a, _) | Ty::Raw(a) => next.push(*a),
                _ => {}
            }
            if !nothing {
                break;
            }
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        self.hands_nothing.insert(t, nothing);
        nothing
    }
}

impl Flow<'_, '_> {
    /// Whether the local `l` contains a closure created here that puts nothing that
    /// borrows into an `Error` it returns (see above).
    pub(super) fn closure_gives_nothing(&mut self, l: LocalId, st: &State) -> bool {
        self.form.closures.locals.contains(&l) && {
            let held = self.held(l, st);
            self.gives_nothing(&held, true, st)
        }
    }

    /// Whether the function value to which the call gets the pointer `brought` puts
    /// nothing that borrows into the `Error` returned by the call (see above). `false`
    /// means we don't know.
    pub(super) fn error_holds_nothing(&mut self, brought: &Set, st: &State) -> bool {
        self.gives_nothing(brought, false, st)
    }

    /// Checks conditions 1 to 4 for all loans in `brought`. `known` says that the
    /// function value is known to be a closure created here.
    fn gives_nothing(&mut self, brought: &Set, mut known: bool, st: &State) -> bool {
        let m = self.cx.m;
        let a_fn = |t: TyId| matches!(m.ty(t), Ty::Ptr(a, false) if matches!(m.ty(*a), Ty::Fn(..)));
        let mut seen = HashSet::new();
        // `brought` also contains what the closure holds (`brings`), and what's held by
        // closures it captured.
        let mut work = brought.0.clone();
        while let Some(x) = work.pop() {
            pay(1);
            if !seen.insert(x) {
                continue;
            }
            if let Some(i) = x.checked_sub(PARAM) {
                let Some(l) = self.f.locals.get(i as usize) else {
                    return false;
                };
                if a_fn(l.ty) {
                    known = true;
                } else if !self.cx.hands_nothing(l.ty) {
                    return false;
                }
                continue;
            }
            let loan = &self.loans[x as usize];
            let (l, ty) = (loan.place.as_local(), loan.ty);
            let read = loan.kind == Kind::Read;
            match l {
                Some(l) if read && self.form.closures.locals.contains(&l) => {
                    known = true;
                    work.extend(self.held(l, st).0);
                }
                // Each pointer in it has contributed a loan of its target, or a parameter. Here we
                // check the types of those targets as well.
                Some(l) if read && self.form.closures.envs.contains(&l) => {
                    for t in self.cx.parts(ty) {
                        if !a_fn(t) && !self.cx.hands_nothing(t) {
                            return false;
                        }
                    }
                }
                _ => {
                    if !self.cx.hands_nothing(ty) {
                        return false;
                    }
                }
            }
        }
        known
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Tests which locals count as containing a closure created here: every condition
    /// of `named`, plus values that are neither such a closure nor a named function.
    ///
    /// Nothing but this test guards the conditions of `named`. If it accepted every function
    /// value that doesn't own its environment, the only additional thing accepted, out of
    /// all that lowering generates, would be the code of a loop that captures variables.
    /// None of the programs we tried, valid or not, gave a different result.
    #[test]
    fn which_function_values_are_made_here() {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let i8t = m.intern(Ty::Int(IntK::I8));
        let raw = m.intern(Ty::Raw(i8t));
        let int = m.intern(Ty::Int(IntK::I64));
        let pi = m.intern(Ty::Ptr(int, false));
        let env = m.intern(Ty::Tuple(vec![pi]));
        let envp = m.intern(Ty::Ptr(env, false));
        let fun = m.intern(Ty::Fn(Vec::new(), void));
        let code_t = m.intern(Ty::FnPtr(vec![raw], void));
        let local = |ty, kind| LocalDecl {
            ty,
            kind,
            name: None,
        };
        let func = |kind, params, locals, blocks| Func {
            name: "f".into(),
            kind,
            params,
            locals,
            blocks,
            loc: "f.zex:1".into(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        };
        let ret = || vec![local(void, LocalKind::Ret)];
        m.funcs.push(func(FuncKind::Glue, 0, ret(), Vec::new()));
        m.funcs.push(func(FuncKind::Closure, 0, ret(), Vec::new()));
        let (glue, closure) = (FuncId(0), FuncId(1));
        let at = |i: u32| Place::local(LocalId(i));
        let text = |s: &str| Operand::Const(Const::CStr(s.into()), raw);
        let made = |to: u32, g, env, own| {
            let code = Operand::Const(Const::Func(g), code_t);
            Stmt::Assign(at(to), Rvalue::MakeFn(code, env, own))
        };
        let copy = |to: u32, of: u32| Stmt::Assign(at(to), Rvalue::Use(Operand::Copy(at(of))));
        // `_1: &env` is a parameter, `_2: int`, `_3 = &_2`, `_4 = (_3)`, `_5 = &_4`.
        let stmts = vec![
            Stmt::Assign(at(3), Rvalue::Ref(at(2), false)),
            Stmt::Assign(
                at(4),
                Rvalue::Aggregate(AggKind::Tuple, vec![Operand::Copy(at(3))]),
            ),
            Stmt::Assign(at(5), Rvalue::Ref(at(4), false)),
            made(6, glue, text(""), false), // a function with a name
            made(7, closure, Operand::Copy(at(5)), false), // a closure made here
            copy(8, 6),
            made(9, closure, text(""), false), // not code of the compiler
            made(10, glue, text("x"), false),  // not the empty text
            made(11, closure, Operand::Copy(at(1)), false), // the environment of somebody else
            made(12, glue, text(""), true),    // it owns its environment
            copy(13, 11),                      // a copy of what is not made here
            made(14, glue, text(""), false),   // one that is, and one that is not
            copy(14, 11),
        ];
        let mut locals = ret();
        locals.extend([envp, int, pi, env, envp].map(|t| local(t, LocalKind::Plain)));
        locals.extend((6..15).map(|_| local(fun, LocalKind::Plain)));
        let block = Block {
            stmts,
            term: Terminator::Return,
            cleanup: false,
        };
        m.funcs.push(func(FuncKind::User, 1, locals, vec![block]));
        let form = Cx::new(&m).form(FuncId(2));
        let mut got: Vec<u32> = form.closures.locals.iter().map(|l| l.0).collect();
        got.sort();
        assert_eq!(got, [6, 7, 8]);
    }
}
