//! Checks on the program's concrete types that everything passed to another task or
//! thread is `Send` (spec §31.1).
//!
//! Every task and thread starts from a function value, passed to `task.spawn`, `task.spawn_in`,
//! `task.loose`, `thread.spawn` or `rt.blocking` in `lib/`. Whatever the value contains goes
//! to the other side, and what its code returns comes back. The only other way across is a
//! `static`. Channels, `Mutex` and `Atomic` are accessed through a handle that got there by one
//! of these routes, so the handle's type tells us what they carry.
//!
//! The checker reports the same thing earlier, for types as written and in terms of
//! the source (E0850). We don't rely on that, but look at the actual environment of
//! the code after generics are expanded, and reject everything we don't know.
//!
//! Two things are taken on trust. For a `type T: unsafe Send`, in `lib/` or in a program, only
//! its type arguments are checked. And we trust the code in `lib/` behind the functions above.

use std::collections::{HashMap, HashSet};

use crate::ir::*;
use crate::pay;
use crate::region::block_locals;

/// `starts` are the functions above. `side` are those of `std.par`, which run the
/// function values they receive in several tasks at once. `blocking` are the ones
/// in `starts` that wait for the function value to finish, so it may borrow.
/// `promised` are the types declared `unsafe Send`, with their type arguments.
pub(crate) fn check(
    m: &Module,
    starts: &HashSet<FuncId>,
    side: &HashSet<FuncId>,
    blocking: &HashSet<FuncId>,
    promised: &HashMap<AdtId, Vec<TyId>>,
) -> Vec<String> {
    let mut errs = Vec::new();
    if starts.is_empty() {
        return errs;
    }
    let mut made: HashMap<IfaceId, Vec<TyId>> = HashMap::new();
    for v in &m.vtables {
        made.entry(v.iface).or_default().push(v.ty);
    }
    let s = Send { m, promised, made };
    for (i, f) in m.funcs.iter().enumerate() {
        m.at(i);
        pay(f.blocks.len());
        for b in &f.blocks {
            let Terminator::Call {
                callee: Callee::Func(to),
                args,
                ..
            } = &b.term
            else {
                continue;
            };
            if side.contains(to) {
                let what = &m.func(*to).name;
                for a in args.iter().filter(|a| s.is_code(f, a)) {
                    match code(f, a) {
                        Some(g) => {
                            if let Some(bad) = s.refuses_side(g) {
                                errs.push(format!("{}: `{what}` gets {bad}", f.name));
                            }
                        }
                        None => errs.push(format!(
                            "{}: what a function value for `{what}` holds is not known",
                            f.name
                        )),
                    }
                }
                continue;
            }
            if !starts.contains(to) {
                continue;
            }
            let what = &m.func(*to).name;
            match args.first().and_then(|a| code(f, a)) {
                Some(g) => {
                    if let Some(bad) = s.refuses(g, m.func(*to).grouped || blocking.contains(to)) {
                        errs.push(format!("{}: `{what}` gets {bad}", f.name));
                    }
                }
                None => errs.push(format!(
                    "{}: what the function value for `{what}` holds is not known",
                    f.name
                )),
            }
        }
    }
    for g in &m.globals {
        if g.per_thread || g.ctx.is_some() || g.lib || g.mutable {
            continue;
        }
        if let Some(bad) = s.not_send(g.ty, false, &mut HashSet::new()) {
            let bad = m.ty_name(bad);
            errs.push(format!("static {}: {bad} is not `Send`", g.name));
        }
    }
    errs
}

/// The code of the function value `a`, provided that all values it could be were
/// created in `f` from the same code.
fn code(f: &Func, a: &Operand) -> Option<FuncId> {
    let mut found: Option<FuncId> = None;
    let place = |a: &Operand| match a {
        Operand::Copy(p) | Operand::Move(p) => Some(p.clone()),
        Operand::Const(..) => None,
    };
    let mut todo = vec![place(a)?];
    let mut seen = HashSet::new();
    while let Some(p) = todo.pop() {
        let l = p.as_local()?;
        if l.ix() <= f.params && l.ix() > 0 {
            return None;
        }
        if !seen.insert(l) {
            continue;
        }
        pay(f.blocks.len());
        let mut defs = 0;
        for b in &f.blocks {
            for s in &b.stmts {
                let Stmt::Assign(to, r) = s else { continue };
                if to.root != p.root {
                    // With a `mut` borrow, we wouldn't see what gets stored there.
                    if matches!(r, Rvalue::Ref(q, true) if q.root == p.root) {
                        return None;
                    }
                    continue;
                }
                if !to.proj.is_empty() {
                    return None;
                }
                defs += 1;
                match r {
                    Rvalue::Use(o) => todo.push(place(o)?),
                    // Borrowed, as for `std.par`.
                    Rvalue::Ref(q, false) => todo.push(q.clone()),
                    Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..) => {
                        if found.is_some_and(|was| was != *g) {
                            return None;
                        }
                        found = Some(*g);
                    }
                    _ => return None,
                }
            }
            if matches!(&b.term, Terminator::Call { dest, .. } if dest.root == p.root) {
                return None;
            }
        }
        if defs == 0 {
            return None;
        }
    }
    found
}

struct Send<'m> {
    m: &'m Module,
    promised: &'m HashMap<AdtId, Vec<TyId>>,
    /// The types that an interface value may contain.
    made: HashMap<IfaceId, Vec<TyId>>,
}

impl Send<'_> {
    /// What the code `g` of a function value has access to: the type of its environment, passed
    /// as `&` or `&mut` in the first parameter. `Some(None)` is a named function, which has no
    /// environment. Its code is generated by the compiler (`L::thunk`) and receives an address, but
    /// as we verify here, the body never mentions it. So whatever is at that address, if anything,
    /// a task can't get to it. `None` means that `g` is neither of these, or has no body to verify.
    fn env(&self, g: FuncId) -> Option<Option<TyId>> {
        let f = self.m.func(g);
        match self.m.ty(f.locals.get(1).filter(|_| f.params >= 1)?.ty) {
            Ty::Ptr(env, _) => Some(Some(*env)),
            Ty::Raw(_) if f.kind == FuncKind::Glue => {
                pay(f.weight());
                let mut blocks = f.blocks.iter();
                let named = blocks.any(|b| block_locals(b).contains(&LocalId(1)));
                (!f.blocks.is_empty() && !named).then_some(None)
            }
            _ => None,
        }
    }

    /// Why `g` can't run in another task, if so. Tasks of a `group` may borrow.
    fn refuses(&self, g: FuncId, group: bool) -> Option<String> {
        let f = self.m.func(g);
        let no = |t: TyId| format!("{}, which is not `Send`", self.m.ty_name(t));
        let Some(env) = self.env(g).filter(|_| f.params == 1) else {
            return Some(format!("`{}`, which is not a closure", f.name));
        };
        if let Some(bad) = env.and_then(|t| self.not_send(t, group, &mut HashSet::new())) {
            return Some(no(bad));
        }
        let ret = f.ret_ty();
        let bad = self.not_send(ret, false, &mut HashSet::new())?;
        Some(format!("a result of {}", no(bad)))
    }

    /// Whether `a` is a function value or a borrow of one.
    fn is_code(&self, f: &Func, a: &Operand) -> bool {
        let (Operand::Copy(p) | Operand::Move(p)) = a else {
            return false;
        };
        let Some(l) = p.as_local() else {
            return false;
        };
        let t = match self.m.ty(f.locals[l.ix()].ty) {
            Ty::Ptr(t, _) => *t,
            _ => f.locals[l.ix()].ty,
        };
        matches!(self.m.ty(t), Ty::Fn(..))
    }

    /// Why `g` can't run in several tasks at once, if so. It may borrow, but must not
    /// modify what it borrows.
    fn refuses_side(&self, g: FuncId) -> Option<String> {
        let f = self.m.func(g);
        let no = |t: TyId| format!("{}, which is not `Send`", self.m.ty_name(t));
        let Some(env) = self.env(g) else {
            return Some(format!("`{}`, which is not a closure", f.name));
        };
        if let Some(Ty::Tuple(ts)) = env.map(|t| self.m.ty(t)) {
            if let Some(bad) = ts
                .iter()
                .find(|t| matches!(self.m.ty(**t), Ty::Ptr(_, true)))
            {
                return Some(format!("{}, which it can change", self.m.ty_name(*bad)));
            }
        }
        if let Some(bad) = env.and_then(|t| self.not_send(t, true, &mut HashSet::new())) {
            return Some(no(bad));
        }
        let bad = self.not_send(f.ret_ty(), false, &mut HashSet::new())?;
        Some(format!("a result of {}", no(bad)))
    }

    /// Finds a part of `t` that isn't `Send`. With `lent`, borrows of `Send` values are fine.
    fn not_send(&self, t: TyId, lent: bool, seen: &mut HashSet<TyId>) -> Option<TyId> {
        pay(1);
        if !seen.insert(t) {
            return None;
        }
        let parts: Vec<TyId> = match self.m.ty(t) {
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
            | Ty::Size
            // Just code, with no data attached.
            | Ty::FnPtr(..)
            | Ty::CFn(..) => Vec::new(),
            Ty::Cell(_) | Ty::Raw(_) | Ty::Fn(..) | Ty::Seq(..) => return Some(t),
            Ty::Ptr(a, _) if lent => vec![*a],
            Ty::Ptr(..) => return Some(t),
            Ty::Opt(a)
            | Ty::List(a)
            | Ty::Set(a)
            | Ty::Range(a)
            | Ty::Array(a, _)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Box(a) => vec![*a],
            Ty::Res(a, b) | Ty::Map(a, b) => vec![*a, *b],
            Ty::Tuple(ts) => ts.clone(),
            Ty::Dyn(i) => self.made.get(i).cloned().unwrap_or_default(),
            Ty::Adt(a) => match self.promised.get(a) {
                Some(args) => args.clone(),
                None => {
                    let d = &self.m.adts[a.ix()];
                    if d.view && !lent {
                        return Some(t);
                    }
                    match &d.kind {
                        AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                        AdtKind::Choice(vs) => vs
                            .iter()
                            .flat_map(|v| v.fields.iter().map(|f| f.ty))
                            .collect(),
                    }
                }
            },
        };
        parts.into_iter().find_map(|p| self.not_send(p, lent, seen))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A named function has no environment, which its code confirms by never mentioning the
    /// address it receives. Every way of mentioning it is rejected, regardless of the signature.
    #[test]
    fn code_that_reads_its_address_is_no_function_with_a_name() {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let i8t = m.intern(Ty::Int(IntK::I8));
        let int = m.intern(Ty::Int(IntK::I64));
        let ints = m.intern(Ty::Array(int, 4));
        let raw = m.intern(Ty::Raw(i8t));
        let at = |i: u32| Place::local(LocalId(i));
        let with = |i: u32, x: Proj| Place {
            root: Root::Local(LocalId(i)),
            proj: vec![x],
        };
        let set = |to: u32, r: Rvalue| Stmt::Assign(at(to), r);
        let call = |args: Vec<Operand>, dest: Place| Terminator::Call {
            callee: Callee::Func(FuncId(0)),
            args,
            dest,
            target: None,
            unwind: None,
        };
        let drop = |p: Place, flag: Option<LocalId>| Terminator::Drop {
            place: p,
            flag,
            target: BlockId(0),
            unwind: None,
        };
        // `_1: *i8` is the address; `_2: *i8`, `_3: i8`, `_4: [int; 4]`, `_5: int`.
        let read = with(1, Proj::Deref);
        let own = Terminator::Return;
        let bodies = [
            // Doesn't mention `_1`: the call in a thunk, and other things a body may contain.
            (true, vec![], call(vec![], at(0))),
            (
                true,
                vec![set(2, Rvalue::Use(Operand::Copy(at(2))))],
                own.clone(),
            ),
            (
                true,
                vec![Stmt::Init(LocalId(3)), Stmt::Line(0, 1)],
                own.clone(),
            ),
            // Mentions it.
            (
                false,
                vec![set(3, Rvalue::Use(Operand::Copy(read.clone())))],
                own.clone(),
            ),
            (
                false,
                vec![set(2, Rvalue::Use(Operand::Move(at(1))))],
                own.clone(),
            ),
            (
                false,
                vec![set(2, Rvalue::Ref(read.clone(), false))],
                own.clone(),
            ),
            (
                false,
                vec![set(1, Rvalue::Use(Operand::Copy(at(2))))],
                own.clone(),
            ),
            (
                false,
                vec![set(
                    5,
                    Rvalue::Use(Operand::Copy(with(4, Proj::Index(LocalId(1))))),
                )],
                own.clone(),
            ),
            (false, vec![Stmt::Forget(LocalId(1))], own.clone()),
            (false, vec![Stmt::Init(LocalId(1))], own.clone()),
            (false, vec![], call(vec![Operand::Copy(at(1))], at(0))),
            (false, vec![], call(vec![], read.clone())),
            (false, vec![], drop(read.clone(), None)),
            (false, vec![], drop(at(2), Some(LocalId(1)))),
            (
                false,
                vec![],
                Terminator::Switch(Operand::Copy(read), vec![], BlockId(0)),
            ),
        ];
        let func = |kind, blocks| Func {
            name: "f".into(),
            kind,
            params: 1,
            locals: [void, raw, raw, i8t, ints, int]
                .iter()
                .enumerate()
                .map(|(i, t)| LocalDecl {
                    ty: *t,
                    kind: if i == 0 {
                        LocalKind::Ret
                    } else {
                        LocalKind::Plain
                    },
                    name: None,
                })
                .collect(),
            blocks,
            loc: "f.zex:1".into(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        };
        let mut want = Vec::new();
        for (ok, stmts, term) in bodies {
            let block = Block {
                stmts,
                term,
                cleanup: false,
            };
            // It also counts if the second block mentions it.
            let first = Block {
                stmts: vec![],
                term: Terminator::Goto(BlockId(1)),
                cleanup: false,
            };
            m.funcs.push(func(FuncKind::Glue, vec![block.clone()]));
            m.funcs
                .push(func(FuncKind::Glue, vec![first, block.clone()]));
            // Only the compiler generates such code.
            m.funcs.push(func(FuncKind::User, vec![block]));
            want.extend([ok, ok, false]);
        }
        // Without a body, we can't tell that it's never read.
        m.funcs.push(func(FuncKind::Glue, vec![]));
        want.push(false);
        let s = Send {
            m: &m,
            promised: &HashMap::new(),
            made: HashMap::new(),
        };
        let no = Some("`f`, which is not a closure".to_string());
        for (i, ok) in want.into_iter().enumerate() {
            let g = FuncId(i as u32);
            let said = (!ok).then(|| no.clone()).flatten();
            assert_eq!(s.refuses(g, false), said, "task, function {i}");
            assert_eq!(s.refuses(g, true), said, "task of a group, function {i}");
            assert_eq!(s.refuses_side(g), said, "side by side, function {i}");
        }
    }
}
