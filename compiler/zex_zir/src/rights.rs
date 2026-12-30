//! Checks that nothing is changed through a pointer or handle that only allows reading.
//!
//! A place has a *reading step* if getting to it means dereferencing a `&T` or a
//! `shared T`. Others may be looking at what's behind such a step, so nothing there
//! may be assigned, moved out, dropped or borrowed with `&mut`. A `&mut` found
//! there can't be copied either, on its own or as part of a value, because the copy
//! would be a second `&mut` next to the one that was lent.
//!
//! The check looks at one statement at a time and knows nothing about loans, so it
//! doesn't depend on anything that `borrow.rs` relies on. It runs before inlining,
//! while each function still has its own kind and the `clone`s made by the compiler
//! are separate functions.
//!
//! There are three exceptions. A `Cell` is meant to be changed while it's shared.
//! Raw pointers are the responsibility of `unsafe` code. And the environment of a
//! closure or body is passed as a `&` but belongs to that call, so whatever it
//! holds by `&mut` was lent to the call (spec §16).

use crate::flow::{rvalue_operands, term_operands};
use crate::ir::*;
use crate::pay;

pub(crate) fn check(m: &Module) -> Vec<String> {
    let mut errs = Vec::new();
    for (i, f) in m.funcs.iter().enumerate() {
        m.at(i);
        pay(f.weight());
        let mut r = Rights {
            m,
            f,
            line: None,
            errs: &mut errs,
        };
        // Visits each block once, with the line that was current on the first path to it.
        let mut done = vec![false; f.blocks.len()];
        let mut todo: Vec<(usize, Option<(u32, u32)>)> = Vec::new();
        for b in (0..f.blocks.len()).rev() {
            todo.push((b, None));
        }
        while let Some((b, line)) = todo.pop() {
            let Some(b) = done.get(b).is_some_and(|d| !d).then(|| {
                done[b] = true;
                &f.blocks[b]
            }) else {
                continue;
            };
            r.line = line;
            let end = r.ends_cell(b);
            for (i, s) in b.stmts.iter().enumerate() {
                // The `&mut` made here is only used by the call that follows.
                if !(end && i + 1 == b.stmts.len()) {
                    r.stmt(s);
                }
            }
            r.term(&b.term);
            let next = b.term.successors().into_iter().map(|s| (s.ix(), r.line));
            todo.extend(next);
        }
    }
    errs
}

struct Rights<'m, 'e> {
    m: &'m Module,
    f: &'m Func,
    line: Option<(u32, u32)>,
    errs: &'e mut Vec<String>,
}

impl Rights<'_, '_> {
    /// Whether the block ends a borrow of the contents of a `Cell`: `_n = &mut cell`,
    /// immediately followed by `cell.end_read(_n)` or `cell.end_edit(_n)`. That only
    /// changes the `Cell`'s flag, which is meant to change while the `Cell` is shared.
    /// Any other `&mut` of a `Cell` behind a reading step is an error.
    fn ends_cell(&self, b: &Block) -> bool {
        let Some(Stmt::Assign(to, Rvalue::Ref(p, true))) = b.stmts.last() else {
            return false;
        };
        let Terminator::Call { callee, args, .. } = &b.term else {
            return false;
        };
        let cell = self.m.place_ty(self.f, p);
        to.as_local().is_some()
            && matches!(callee, Callee::Intrinsic(n, _) if n == "cell.end_read" || n == "cell.end_edit")
            && matches!(&args[..], [Operand::Copy(a)] if a == to)
            && cell.is_ok_and(|t| matches!(self.m.ty(t), Ty::Cell(_)))
    }

    fn stmt(&mut self, s: &Stmt) {
        match s {
            Stmt::Line(f, n) => self.line = Some((*f, *n)),
            Stmt::Tidy(_) => {}
            Stmt::Assign(p, r) => {
                for o in rvalue_operands(r) {
                    self.operand(o);
                }
                match r {
                    Rvalue::Ref(q, true) => self.write(q, "borrows to change"),
                    // Copies the whole value and increments its reference counts.
                    Rvalue::Retain(q) => self.copy(q),
                    Rvalue::Cast(o, t) => self.cast(o, *t),
                    // The address of the data. The local's type says if it's for writing.
                    Rvalue::DynData(q, _) => {
                        let to = self.ty(p).map(|t| self.m.ty(t));
                        if matches!(to, Some(Ty::Ptr(_, true) | Ty::Raw(_))) {
                            self.write(q, "borrows to change");
                        }
                    }
                    // These only look at a place, or use the operands checked above.
                    Rvalue::Ref(_, false)
                    | Rvalue::Use(_)
                    | Rvalue::BinOp(..)
                    | Rvalue::CheckedBinOp(..)
                    | Rvalue::UnOp(..)
                    | Rvalue::Aggregate(..)
                    | Rvalue::Discriminant(_)
                    | Rvalue::Len(_)
                    | Rvalue::BoxNew(..)
                    | Rvalue::MakeDyn(..)
                    | Rvalue::DynIs(..)
                    | Rvalue::MakeFn(..)
                    | Rvalue::SharedNew(..) => {}
                }
                self.write(p, "assigns");
            }
            Stmt::Forget(_) | Stmt::Init(_) => {}
        }
    }

    fn term(&mut self, t: &Terminator) {
        for o in term_operands(t) {
            self.operand(o);
        }
        match t {
            Terminator::Call { dest, .. } => self.write(dest, "assigns"),
            Terminator::Drop { place, .. } => self.write(place, "drops"),
            Terminator::Goto(_)
            | Terminator::Branch(..)
            | Terminator::Switch(..)
            | Terminator::Return
            | Terminator::Panic { .. }
            | Terminator::Resume
            | Terminator::Unreachable => {}
        }
    }

    fn operand(&mut self, o: &Operand) {
        match o {
            Operand::Copy(p) => self.copy(p),
            Operand::Move(p) => self.write(p, "moves out"),
            Operand::Const(..) => {}
        }
    }

    fn write(&mut self, p: &Place, does: &str) {
        if let Some(step) = self.reading(p) {
            self.err(format!("{does} what is only read, behind {step}"));
        }
    }

    fn copy(&mut self, p: &Place) {
        let Some(t) = self.ty(p) else {
            return;
        };
        if !self.m.holds_mut(t) {
            return;
        }
        if let Some(step) = self.reading(p) {
            self.err(format!(
                "copies the `&mut` in a {}, which is only read, behind {step}",
                self.m.ty_name(t)
            ));
        }
    }

    /// A cast must never turn a `&` or a handle into a `&mut`.
    fn cast(&mut self, o: &Operand, to: TyId) {
        let (Operand::Copy(p) | Operand::Move(p)) = o else {
            return;
        };
        let Some(t) = self.ty(p) else {
            return;
        };
        let reads = matches!(self.m.ty(t), Ty::Ptr(_, false) | Ty::Shared(_));
        if reads && matches!(self.m.ty(to), Ty::Ptr(_, true)) {
            let (a, b) = (self.m.ty_name(t), self.m.ty_name(to));
            self.err(format!("makes a {b} of a {a}"));
        }
    }

    /// The type of `p`. `verify` rejects places without a type. If we get one anyway,
    /// we can't tell what's allowed there, so it's an error.
    fn ty(&mut self, p: &Place) -> Option<TyId> {
        match self.m.place_ty(self.f, p) {
            Ok(t) => Some(t),
            Err(e) => {
                self.err(format!("uses a place that has no type ({e})"));
                None
            }
        }
    }

    /// The last reading step on the way to `p`, unless a `Cell` or raw pointer after it
    /// lifts the restriction.
    fn reading(&self, p: &Place) -> Option<String> {
        let mut step = None;
        for (k, x) in p.proj.iter().enumerate() {
            if !matches!(x, Proj::Deref) {
                continue;
            }
            let before = Place {
                root: p.root,
                proj: p.proj[..k].to_vec(),
            };
            let t = match self.m.place_ty(self.f, &before) {
                Ok(t) => t,
                Err(e) => return Some(format!("a place that has no type ({e})")),
            };
            match self.m.ty(t) {
                Ty::Ptr(_, false) if k == 0 && self.env(p.root) => {}
                Ty::Ptr(_, false) | Ty::Shared(_) => {
                    step = Some(format!("a {}", self.m.ty_name(t)));
                }
                Ty::Cell(_) | Ty::Raw(_) => step = None,
                // Reading through a `&mut` or a box doesn't add a restriction of its own.
                Ty::Ptr(_, true) | Ty::Box(_) => {}
                // No other type can be dereferenced.
                _ => step = Some(format!("a {}", self.m.ty_name(t))),
            }
        }
        step
    }

    /// Whether `r` is the parameter with the environment of a closure or body.
    fn env(&self, r: Root) -> bool {
        matches!(self.f.kind, FuncKind::Closure | FuncKind::Body) && r == Root::Local(LocalId(1))
    }

    fn err(&mut self, what: String) {
        let at = match self
            .line
            .and_then(|(f, n)| Some((self.m.files.get(f as usize)?, n)))
        {
            Some((f, n)) => format!("{f}:{n}"),
            None if self.f.loc.is_empty() => "code made by the compiler".into(),
            None => self.f.loc.clone(),
        };
        self.errs
            .push(format!("in `{}`: {at}: {what}", self.f.name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `check` reports for a function of this kind with the statements from
    /// `body`, where the parameter `_1` has the type made by `ty`. The type checker
    /// rejects programs that would lower to these, so we build them by hand.
    fn says(
        kind: FuncKind,
        ty: impl Fn(&mut Module) -> TyId,
        body: impl Fn(&mut Module, &mut Func) -> Vec<Stmt>,
    ) -> String {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let one = ty(&mut m);
        let local = |ty, kind| LocalDecl {
            ty,
            kind,
            name: None,
        };
        let mut f = Func {
            name: "f".into(),
            kind,
            params: 1,
            locals: vec![local(void, LocalKind::Ret), local(one, LocalKind::Plain)],
            blocks: Vec::new(),
            loc: String::new(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        };
        let stmts = body(&mut m, &mut f);
        f.blocks.push(Block {
            stmts,
            term: Terminator::Return,
            cleanup: false,
        });
        m.funcs.push(f);
        check(&m).join("\n")
    }

    /// Adds a local of this type.
    fn new(f: &mut Func, ty: TyId) -> Place {
        f.locals.push(LocalDecl {
            ty,
            kind: LocalKind::Plain,
            name: None,
        });
        Place::local(LocalId(f.locals.len() as u32 - 1))
    }

    fn one() -> Place {
        Place::local(LocalId(1))
    }

    /// `(&mut str, bool)`, which is what a view with a `mut` field looks like in ZIR.
    fn view(m: &mut Module) -> TyId {
        let s = m.intern(Ty::Str);
        let (p, b) = (m.intern(Ty::Ptr(s, true)), m.intern(Ty::Bool));
        m.intern(Ty::Tuple(vec![p, b]))
    }

    fn by_ref(m: &mut Module) -> TyId {
        let v = view(m);
        m.intern(Ty::Ptr(v, false))
    }

    /// `_2 = copy _1.*`, as in a `clone` made by the compiler.
    fn copy_all(m: &mut Module, f: &mut Func) -> Vec<Stmt> {
        let v = view(m);
        let to = new(f, v);
        let o = Operand::Copy(one().deref());
        vec![Stmt::Assign(to, Rvalue::Use(o))]
    }

    /// Copies only the `&mut`, into an optional.
    fn copy_part(m: &mut Module, f: &mut Func) -> Vec<Stmt> {
        let s = m.intern(Ty::Str);
        let p = m.intern(Ty::Ptr(s, true));
        let t = m.intern(Ty::Opt(p));
        let to = new(f, t);
        let o = Operand::Copy(one().deref().field(0));
        vec![Stmt::Assign(to, Rvalue::Aggregate(AggKind::Opt, vec![o]))]
    }

    const COPIES: &str = "copies the `&mut` in a";

    #[test]
    fn no_function_copies_a_mut_borrow_from_behind_a_read_one() {
        for kind in [FuncKind::Glue, FuncKind::User, FuncKind::Generator] {
            assert!(says(kind, by_ref, copy_all).contains(COPIES));
            assert!(says(kind, by_ref, copy_part).contains(COPIES));
        }
        // The other part isn't a `&mut`, so copying it is fine.
        let flag = |m: &mut Module, f: &mut Func| {
            let b = m.intern(Ty::Bool);
            let o = Operand::Copy(one().deref().field(1));
            vec![Stmt::Assign(new(f, b), Rvalue::Use(o))]
        };
        assert_eq!(says(FuncKind::Glue, by_ref, flag), "");
    }

    #[test]
    fn what_a_body_has_by_mut_in_its_environment_is_lent_to_it() {
        assert_eq!(says(FuncKind::Body, by_ref, copy_part), "");
        assert_eq!(says(FuncKind::Closure, by_ref, copy_part), "");
    }

    #[test]
    fn nothing_is_changed_behind_a_handle() {
        let handle = |m: &mut Module| {
            let s = m.intern(Ty::Str);
            let h = m.intern(Ty::Shared(s));
            let o = m.intern(Ty::Opt(h));
            m.intern(Ty::Ptr(o, true))
        };
        let inside = || {
            let some = one().deref().with(Proj::Variant(1));
            some.field(0).deref()
        };
        let lend = move |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let p = m.intern(Ty::Ptr(s, true));
            vec![Stmt::Assign(new(f, p), Rvalue::Ref(inside(), true))]
        };
        let said = says(FuncKind::User, handle, lend);
        assert!(said.contains("borrows to change"), "{said}");
        let set = move |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let o = Operand::Copy(new(f, s));
            vec![Stmt::Assign(inside(), Rvalue::Use(o))]
        };
        assert!(says(FuncKind::User, handle, set).contains("assigns"));
        let take = move |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let o = Operand::Move(inside());
            vec![Stmt::Assign(new(f, s), Rvalue::Use(o))]
        };
        assert!(says(FuncKind::User, handle, take).contains("moves out"));
        let look = move |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let p = m.intern(Ty::Ptr(s, false));
            vec![Stmt::Assign(new(f, p), Rvalue::Ref(inside(), false))]
        };
        assert_eq!(says(FuncKind::User, handle, look), "");
    }

    #[test]
    fn a_cast_gives_no_right() {
        let read = |m: &mut Module| {
            let s = m.intern(Ty::Str);
            m.intern(Ty::Ptr(s, false))
        };
        let cast = |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let p = m.intern(Ty::Ptr(s, true));
            vec![Stmt::Assign(
                new(f, p),
                Rvalue::Cast(Operand::Copy(one()), p),
            )]
        };
        assert!(says(FuncKind::User, read, cast).contains("makes a &mut str of a &str"));
    }

    /// `_2 = &mut _1.*` for a `Cell` behind a handle, then the statements of `more`,
    /// then a call of `name` with `_2`.
    fn cell(name: &str, more: fn() -> Vec<Stmt>) -> String {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let s = m.intern(Ty::Str);
        let c = m.intern(Ty::Cell(s));
        let (h, p) = (m.intern(Ty::Shared(c)), m.intern(Ty::Ptr(c, true)));
        let l = |n| Place::local(LocalId(n));
        let local = |ty, kind| LocalDecl {
            ty,
            kind,
            name: None,
        };
        let mut stmts = vec![Stmt::Assign(l(2), Rvalue::Ref(l(1).deref(), true))];
        stmts.extend(more());
        let end = |term, stmts| Block {
            stmts,
            term,
            cleanup: false,
        };
        let call = Terminator::Call {
            callee: Callee::Intrinsic(name.into(), vec![s]),
            args: vec![Operand::Copy(l(2))],
            dest: l(0),
            target: Some(BlockId(1)),
            unwind: None,
        };
        m.funcs.push(Func {
            name: "f".into(),
            kind: FuncKind::User,
            params: 1,
            locals: vec![
                local(void, LocalKind::Ret),
                local(h, LocalKind::Plain),
                local(p, LocalKind::Plain),
                local(p, LocalKind::Plain),
            ],
            blocks: vec![end(call, stmts), end(Terminator::Return, Vec::new())],
            loc: String::new(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        });
        check(&m).join("\n")
    }

    #[test]
    fn only_the_end_of_its_own_borrow_changes_a_cell_that_is_shared() {
        assert_eq!(cell("cell.end_read", Vec::new), "");
        assert_eq!(cell("cell.end_edit", Vec::new), "");
        // The same borrow, passed to anything else.
        for name in ["cell.begin_edit", "cell.check_edit", "cell.new", "mem.swap"] {
            assert!(cell(name, Vec::new).contains("borrows to change"), "{name}");
        }
        // The same call, but the borrow is also stored somewhere else.
        let keep = || {
            let o = Operand::Copy(Place::local(LocalId(2)));
            vec![Stmt::Assign(Place::local(LocalId(3)), Rvalue::Use(o))]
        };
        assert!(cell("cell.end_read", keep).contains("borrows to change"));
    }

    /// `(&(&mut str),)` behind a `&`: the environment of a body that holds a pointer to
    /// the environment of the closure around it.
    fn env_in_env(m: &mut Module) -> TyId {
        let s = m.intern(Ty::Str);
        let p = m.intern(Ty::Ptr(s, true));
        let env = m.intern(Ty::Tuple(vec![p]));
        let to = m.intern(Ty::Ptr(env, false));
        let body = m.intern(Ty::Tuple(vec![to]));
        m.intern(Ty::Ptr(body, false))
    }

    /// A function only has exclusive use of its own environment. If a body has a pointer
    /// to the environment of the closure around it, that's a `&` like any other. Lowering
    /// avoids this by borrowing the captured variables in the closure (`captured_in` in
    /// region.rs), and if it doesn't, this check won't make up for it.
    #[test]
    fn the_environment_of_another_function_is_only_read() {
        let set = |at: fn() -> Place| {
            move |m: &mut Module, f: &mut Func| {
                let s = m.intern(Ty::Str);
                let o = Operand::Move(new(f, s));
                vec![Stmt::Assign(at(), Rvalue::Use(o))]
            }
        };
        let lend = |at: fn() -> Place| {
            move |m: &mut Module, f: &mut Func| {
                let s = m.intern(Ty::Str);
                let p = m.intern(Ty::Ptr(s, true));
                vec![Stmt::Assign(new(f, p), Rvalue::Ref(at(), true))]
            }
        };
        let own = || one().deref().field(0).deref();
        let around = || one().deref().field(0).deref().field(0).deref();
        for kind in [FuncKind::Closure, FuncKind::Body] {
            // `_1.*.0.*`, where the field is a `&mut`.
            assert_eq!(says(kind, by_ref, set(own)), "");
            assert_eq!(says(kind, by_ref, lend(own)), "");
            // `_1.*.0.*.0.*`, through the environment of the closure around it.
            assert!(says(kind, env_in_env, set(around)).contains("assigns what is only read"));
            assert!(says(kind, env_in_env, lend(around)).contains("borrows to change"));
        }
        // In other functions, `_1` isn't an environment.
        assert!(says(FuncKind::User, by_ref, set(own)).contains("assigns what is only read"));
        assert!(says(FuncKind::User, by_ref, lend(own)).contains("borrows to change"));
    }

    #[test]
    fn what_is_beside_a_cell_is_only_read() {
        // The contents of a `Cell` are reached through the `Cell`, and that isn't tested
        // here. Whatever is next to the `Cell` or around it is read-only.
        let beside = |m: &mut Module| {
            let s = m.intern(Ty::Str);
            let c = m.intern(Ty::Cell(s));
            let t = m.intern(Ty::Tuple(vec![c, s]));
            m.intern(Ty::Ptr(t, false))
        };
        let lend = |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let p = m.intern(Ty::Ptr(s, true));
            let q = one().deref().field(1);
            vec![Stmt::Assign(new(f, p), Rvalue::Ref(q, true))]
        };
        assert!(says(FuncKind::User, beside, lend).contains("borrows to change"));
        let whole = |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let c = m.intern(Ty::Cell(s));
            let t = m.intern(Ty::Tuple(vec![c, s]));
            let p = m.intern(Ty::Ptr(t, true));
            let q = one().deref();
            vec![Stmt::Assign(new(f, p), Rvalue::Ref(q, true))]
        };
        assert!(says(FuncKind::User, beside, whole).contains("borrows to change"));
        let set = |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let c = m.intern(Ty::Cell(s));
            let o = Operand::Move(new(f, c));
            let q = one().deref().field(0);
            vec![Stmt::Assign(q, Rvalue::Use(o))]
        };
        assert!(says(FuncKind::User, beside, set).contains("assigns"));
    }

    #[test]
    fn an_array_that_is_read_gives_no_mut_borrow() {
        let arr = |m: &mut Module| {
            let s = m.intern(Ty::Str);
            let a = m.intern(Ty::Array(s, 2));
            m.intern(Ty::Ptr(a, false))
        };
        let lend = |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let a = m.intern(Ty::Array(s, 2));
            let p = m.intern(Ty::Ptr(a, true));
            vec![Stmt::Assign(new(f, p), Rvalue::Ref(one().deref(), true))]
        };
        assert!(says(FuncKind::Glue, arr, lend).contains("borrows to change"));
    }
    #[test]
    fn what_has_no_type_is_refused() {
        let int = |m: &mut Module| m.intern(Ty::Int(IntK::Int));
        // There's no such local, and an `int` can't be dereferenced.
        let copies = |m: &mut Module, f: &mut Func| {
            let i = m.intern(Ty::Int(IntK::Int));
            let from = Place::local(LocalId(99));
            vec![Stmt::Assign(new(f, i), Rvalue::Use(Operand::Copy(from)))]
        };
        assert!(says(FuncKind::User, int, copies).contains("has no type"));
        let retains = |m: &mut Module, f: &mut Func| {
            let i = m.intern(Ty::Int(IntK::Int));
            vec![Stmt::Assign(new(f, i), Rvalue::Retain(one().deref()))]
        };
        assert!(says(FuncKind::User, int, retains).contains("has no type"));
        let casts = |m: &mut Module, f: &mut Func| {
            let i = m.intern(Ty::Int(IntK::Int));
            let p = m.intern(Ty::Ptr(i, true));
            let from = Operand::Copy(one().deref());
            vec![Stmt::Assign(new(f, p), Rvalue::Cast(from, p))]
        };
        assert!(says(FuncKind::User, int, casts).contains("has no type"));
        let writes = |_: &mut Module, _: &mut Func| {
            let to = one().deref().deref();
            vec![Stmt::Assign(
                to,
                Rvalue::Use(Operand::Const(Const::Void, TyId(0))),
            )]
        };
        assert!(says(FuncKind::User, int, writes).contains("assigns what is only read"));
    }

    #[test]
    fn the_data_of_a_lent_interface_value_is_not_borrowed_to_change_it() {
        let lent = |m: &mut Module| {
            m.ifaces.push(IfaceDef {
                name: "I".into(),
                methods: Vec::new(),
            });
            let d = m.intern(Ty::Dyn(IfaceId(0)));
            m.intern(Ty::Ptr(d, false))
        };
        let change = |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let p = m.intern(Ty::Ptr(s, true));
            vec![Stmt::Assign(
                new(f, p),
                Rvalue::DynData(one().deref(), VtableId(0)),
            )]
        };
        assert!(says(FuncKind::User, lent, change).contains("borrows to change"));
        let look = |m: &mut Module, f: &mut Func| {
            let s = m.intern(Ty::Str);
            let p = m.intern(Ty::Ptr(s, false));
            vec![Stmt::Assign(
                new(f, p),
                Rvalue::DynData(one().deref(), VtableId(0)),
            )]
        };
        assert_eq!(says(FuncKind::User, lent, look), "");
    }
}
