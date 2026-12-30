//! Checks spec §19, rules 1 and 4, on the program's concrete types.
//!
//! A view may only be in another view, in `T?`, `T!`, a tuple or a `Seq`, in the
//! parameters and result of a function type, or behind a borrow in ZIR (a `&` lent
//! by a local). `Lend<T>` has been lowered to the `T` it lends. We check every type
//! in the module after generics are expanded, including locals, temporaries,
//! parameters, fields, and the type arguments of calls. Views in any other type are
//! rejected (E0727): lists, maps, sets, arrays, ranges, `shared`, `weak`, `Cell`,
//! raw memory, boxes, and records or choices that aren't views themselves. So is
//! anything not mentioned here. We don't look at how values flow: a `List<V>` is
//! wrong wherever it occurs, no matter who copies a handle to it.
//!
//! Two kinds of owners are checked where they are created rather than by type: an
//! `own fc` (`MakeFn` of a box) and an owned interface value (`MakeDyn` of a box).
//! If there's a view anywhere in what goes into the box, we report E0726 for the
//! function that creates it, and don't report the box itself again. An interface
//! value created from a pointer borrows its data (an argument for a parameter
//! without `own`), so a view is fine there. Since owned ones never contain a view,
//! the vtable of a view doesn't need a function for moving it to other memory
//! (`L::move_glue`). The closure of a task in a `group` (`Func::grouped`) is exempt
//! as well. It may contain a view (spec §31.1), because the group ends after the
//! task and holds what it borrows (`borrow`).
//!
//! The checker reports the same errors earlier and in terms of the source (E0726,
//! E0727), but safety never depends on that alone. A function type describes
//! what's passed in and out without containing any of it, so those types are
//! checked where there are values of them. What a function value captures is up to
//! the second borrow check.

use std::collections::{HashMap, HashSet};

use zex_syntax::limits::{self, work};
use zex_syntax::span::Span;
use zex_syntax::Diagnostic;

use crate::ir::*;

/// The types of memory for closures of tasks in a `group`.
fn of_groups(m: &Module) -> HashSet<TyId> {
    let mut envs = HashSet::new();
    for f in &m.funcs {
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            let Stmt::Assign(_, Rvalue::MakeFn(Operand::Const(Const::Func(g), _), o, true)) = s
            else {
                continue;
            };
            let (true, Operand::Copy(p) | Operand::Move(p)) = (m.func(*g).grouped, o) else {
                continue;
            };
            if let Some(Ty::Box(x)) = m.place_ty(f, p).ok().map(|t| m.ty(t)) {
                envs.insert(*x);
            }
        }
    }
    let of = |t: &TyId| matches!(m.ty(*t), Ty::Box(x) | Ty::Raw(x) if envs.contains(x));
    (0..m.tys.len() as u32).map(TyId).filter(of).collect()
}

/// The types that contain a view where that isn't allowed, each once, along with the view.
fn wrong(m: &Module) -> Vec<(TyId, TyId)> {
    let mut carry: HashMap<TyId, Option<TyId>> = HashMap::new();
    let mut out = Vec::new();
    for i in 0..m.tys.len() {
        let t = TyId(i as u32);
        let inside: Vec<TyId> = match m.ty(t) {
            Ty::List(a)
            | Ty::Set(a)
            | Ty::Range(a)
            | Ty::Array(a, _)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Cell(a)
            | Ty::Raw(a)
            | Ty::Box(a) => vec![*a],
            Ty::Map(a, b) => vec![*a, *b],
            Ty::Adt(a) => {
                let d = &m.adts[a.ix()];
                if d.view {
                    continue;
                }
                match &d.kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    AdtKind::Choice(vs) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| f.ty))
                        .collect(),
                }
            }
            // Either a view is allowed here, or there's no value of the inner types in it.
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
            | Ty::Tuple(_)
            | Ty::Opt(_)
            | Ty::Res(..)
            | Ty::Ptr(..)
            | Ty::Seq(..)
            | Ty::Fn(..)
            | Ty::FnPtr(..)
            | Ty::CFn(..)
            | Ty::Dyn(_) => continue,
        };
        work(1 + inside.len(), &limits::LOWER);
        if let Some(v) = inside.into_iter().find_map(|a| carries(m, a, &mut carry)) {
            out.push((t, v));
        }
    }
    out
}

/// The view in a value of type `t`, in a position where views are allowed: `t`
/// itself, or inside `T?`, `T!`, a tuple, a `Seq` or a borrow.
fn carries(m: &Module, t: TyId, memo: &mut HashMap<TyId, Option<TyId>>) -> Option<TyId> {
    if let Some(r) = memo.get(&t) {
        return *r;
    }
    // A recursive type doesn't become a view by containing itself.
    memo.insert(t, None);
    work(1, &limits::LOWER);
    let r = match m.ty(t) {
        Ty::Adt(a) if m.adts[a.ix()].view => Some(t),
        Ty::Opt(a) | Ty::Ptr(a, _) | Ty::Seq(a, _) => carries(m, *a, memo),
        Ty::Res(a, b) => carries(m, *a, memo).or_else(|| carries(m, *b, memo)),
        Ty::Tuple(ts) => ts.iter().find_map(|x| carries(m, *x, memo)),
        // `wrong` checks for views inside of these. Function types and interface values
        // don't contain any (see the module docs).
        Ty::Adt(_)
        | Ty::List(_)
        | Ty::Set(_)
        | Ty::Range(_)
        | Ty::Array(..)
        | Ty::Shared(_)
        | Ty::Weak(_)
        | Ty::Cell(_)
        | Ty::Raw(_)
        | Ty::Box(_)
        | Ty::Map(..)
        | Ty::Void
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
        | Ty::Fn(..)
        | Ty::FnPtr(..)
        | Ty::CFn(..)
        | Ty::Dyn(_) => None,
    };
    memo.insert(t, r);
    r
}

/// Whether type `t` contains type `w`, directly or behind a pointer.
fn has(m: &Module, t: TyId, w: TyId, seen: &mut HashMap<TyId, bool>) -> bool {
    if let Some(r) = seen.get(&t) {
        return *r;
    }
    seen.insert(t, false);
    work(1, &limits::LOWER);
    let r = t == w || parts(m, t).into_iter().any(|x| has(m, x, w, seen));
    seen.insert(t, r);
    r
}

/// The types of the values in a `t`: its fields, its elements, and what it points
/// to. For function types and interface values, there are none that matter here
/// (see the module docs).
fn parts(m: &Module, t: TyId) -> Vec<TyId> {
    match m.ty(t) {
        Ty::Tuple(ts) => ts.clone(),
        Ty::Adt(a) => match &m.adts[a.ix()].kind {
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
        | Ty::Cell(a)
        | Ty::Ptr(a, _)
        | Ty::Raw(a)
        | Ty::Box(a)
        | Ty::Seq(a, _) => vec![*a],
        Ty::Res(a, b) | Ty::Map(a, b) => vec![*a, *b],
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
        | Ty::Fn(..)
        | Ty::FnPtr(..)
        | Ty::CFn(..)
        | Ty::Dyn(_) => Vec::new(),
    }
}

/// Finds a view anywhere in a value of type `t`: the value itself, its fields and
/// elements, and whatever its pointers lead to. Doesn't look into function types
/// and interface values (see the module docs).
pub(crate) fn view_in(m: &Module, t: TyId, memo: &mut HashMap<TyId, Option<TyId>>) -> Option<TyId> {
    if let Some(r) = memo.get(&t) {
        return *r;
    }
    memo.insert(t, None);
    work(1, &limits::LOWER);
    if let Ty::Adt(a) = m.ty(t) {
        if m.adts[a.ix()].view {
            memo.insert(t, Some(t));
            return Some(t);
        }
    }
    let r = parts(m, t).into_iter().find_map(|x| view_in(m, x, memo));
    memo.insert(t, r);
    r
}

/// How to write a type in a message (`L::written_name`).
type Names<'a> = &'a dyn Fn(TyId) -> String;

/// Reports E0726 for `own fc`s and owned interface values created from a box that
/// contains a view, once per box type. Also returns those box types.
fn owners(m: &Module, name: Names) -> (Vec<Diagnostic>, HashSet<TyId>) {
    let mut memo = HashMap::new();
    let mut said = HashSet::new();
    let mut out = Vec::new();
    for (i, f) in m.funcs.iter().enumerate() {
        for b in &f.blocks {
            work(1 + b.stmts.len(), &limits::LOWER);
            for s in &b.stmts {
                let (o, is_fn) = match s {
                    Stmt::Assign(_, Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..))
                        if m.func(*g).grouped =>
                    {
                        continue
                    }
                    Stmt::Assign(_, Rvalue::MakeFn(_, o, true)) => (o, true),
                    Stmt::Assign(_, Rvalue::MakeDyn(o, _)) => (o, false),
                    _ => continue,
                };
                let t = match o {
                    Operand::Copy(p) | Operand::Move(p) => m.place_ty(f, p).ok(),
                    Operand::Const(_, t) => Some(*t),
                };
                // A pointer: the interface value borrows its data.
                let Some(bt) = t.filter(|t| matches!(m.ty(*t), Ty::Box(_))) else {
                    continue;
                };
                let Ty::Box(x) = *m.ty(bt) else { continue };
                let Some(v) = view_in(m, x, &mut memo) else {
                    continue;
                };
                if !said.insert(bt) {
                    continue;
                }
                let at = m.spans.get(i).copied().unwrap_or_default();
                let v = name(v);
                let d = if is_fn {
                    Diagnostic::error("E0726", at, format!("`own fc` cannot take a view ({v})"))
                        .with_note("an `own fc` may live longer than what the view is of (§19)")
                        .with_help("make the view inside the closure, or write `fc` without `own`")
                } else {
                    Diagnostic::error(
                        "E0726",
                        at,
                        format!("an interface value cannot own a view ({v})"),
                    )
                    .with_help("a parameter of an interface type without `own` borrows it")
                };
                out.push(d);
            }
        }
    }
    (out, said)
}

/// Reports E0727 for each static whose type contains a view, no matter where. Tuples,
/// `T?` and `T!` may only contain one as local values (spec §19), but a static lives
/// as long as the program. `statics` has the location of each declaration.
fn in_statics(m: &Module, statics: &[Span], name: Names) -> Vec<Diagnostic> {
    let mut memo = HashMap::new();
    let mut out = Vec::new();
    for (i, g) in m.globals.iter().enumerate() {
        let Some(v) = view_in(m, g.ty, &mut memo) else {
            continue;
        };
        let at = statics.get(i).copied().unwrap_or_default();
        let (v, of) = (name(v), &g.name);
        let d = Diagnostic::error(
            "E0727",
            at,
            format!("{v} is a view type: the static `{of}` cannot hold it"),
        )
        .with_help("a view is only in a local value (§19); keep what it borrows from instead");
        out.push(d);
    }
    out
}

/// Reports E0727 for each type in `m` that contains a view where that isn't allowed.
/// `adts` has the locations of the record and choice declarations. The error points
/// to a function with such a value, preferably in the program rather than the
/// library, or else to the declaration of a type with such a field. The E0726 errors
/// from `owners` come first, and boxes reported there aren't reported again.
pub(crate) fn check(m: &Module, adts: &[Span], statics: &[Span], name: Names) -> Vec<Diagnostic> {
    let (mut out, mut said) = owners(m, name);
    said.extend(of_groups(m));
    out.extend(in_statics(m, statics, name));
    for (t, v) in wrong(m) {
        if said.contains(&t) {
            continue;
        }
        let mut at = None;
        let mut seen = HashMap::new();
        let mut order: Vec<usize> = (0..m.funcs.len()).collect();
        order.sort_by_key(|f| m.funcs[*f].lib);
        for f in order {
            if m.funcs[f].locals.iter().any(|l| has(m, l.ty, t, &mut seen)) {
                at = m.spans.get(f).copied();
                break;
            }
        }
        if at.is_none() {
            at = m.adts.iter().enumerate().find_map(|(i, d)| {
                let fs: Vec<TyId> = match &d.kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    AdtKind::Choice(vs) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| f.ty))
                        .collect(),
                };
                let here = fs.into_iter().any(|x| has(m, x, t, &mut seen));
                here.then(|| adts.get(i).copied()).flatten()
            });
        }
        let (v, t) = (name(v), name(t));
        let d = Diagnostic::error(
            "E0727",
            at.unwrap_or_default(),
            format!("{v} is a view type: it cannot be in `{t}`"),
        )
        .with_help(
            "a view is only in another view, `T?`, `T!`, a tuple, a function type, `Lend` \
             or `Seq` (§19); keep what it borrows from instead",
        );
        out.push(d);
    }
    out
}
