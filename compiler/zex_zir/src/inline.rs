//! Inlines generators and lending functions into their callers.
//!
//! A call `gen(args…, k)` of a known, non-recursive generator is replaced
//! by the generator's blocks. Each `yield` in there is a call of `k`, which
//! in turn is replaced by the blocks of the loop body that `k` stands for.
//! So `loop x in f(a) { … }` becomes a single loop in a single function, as
//! if written by hand.

use std::collections::{HashMap, HashSet};

use crate::elab;
use crate::ir::*;
use crate::pay;
use crate::region::{compact, each_place, place_locals, term_places};

/// A generator larger than this isn't inlined if it's called from
/// more than one place.
const BIG_GEN: usize = 300;
/// A body is copied to several `yield`s only if the copies together
/// aren't larger than this.
const BIG_BODY: usize = 200;
/// Stop inlining into a function that has more blocks than this.
const MAX_BLOCKS: usize = 5000;

#[cfg(feature = "internal-switches")]
thread_local! {
    /// For tests only (`crate::inline_nothing`, feature `internal-switches`).
    /// Leaves every call in place, so that a test can check that inlining never
    /// affects what the borrow check reports. It's per thread, so tests running in
    /// parallel don't notice.
    static NOTHING: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Turns inlining off or on again for this thread.
#[cfg(feature = "internal-switches")]
pub(crate) fn set_nothing(on: bool) {
    NOTHING.with(|c| c.set(on));
}

#[cfg(feature = "internal-switches")]
fn nothing() -> bool {
    NOTHING.with(|c| c.get())
}

/// A released `zex` can't turn inlining off.
#[cfg(not(feature = "internal-switches"))]
fn nothing() -> bool {
    false
}

pub fn inline(m: &mut Module) {
    let refs: Vec<Vec<FuncId>> = m.funcs.iter().map(func_refs).collect();
    // Bodies come before the function they are in, innermost first.
    let (order, cyclic) = callees_first(&refs, |f| m.funcs[f].kind != FuncKind::Body);
    let mut calls = vec![0usize; m.funcs.len()];
    for f in &m.funcs {
        for b in &f.blocks {
            if let Terminator::Call {
                callee: Callee::Func(g),
                ..
            } = &b.term
            {
                calls[g.ix()] += 1;
            }
        }
    }
    let nothing = nothing();
    let wanted = |m: &Module, g: FuncId| {
        let f = m.func(g);
        !nothing
            && f.kind == FuncKind::Generator
            && !cyclic[g.ix()]
            && (calls[g.ix()] == 1 || small(f, BIG_GEN))
            && !lends_result(m, f)
    };
    for id in order {
        m.at(id.ix());
        pay(2 * m.funcs[id.ix()].weight());
        let mut f = m.funcs[id.ix()].clone();
        let mut changed = false;
        // Generators called directly. Whatever they call has been inlined already.
        for b in 0..f.blocks.len() {
            if f.blocks[b].cleanup || f.blocks.len() > MAX_BLOCKS {
                continue;
            }
            if let Terminator::Call {
                callee: Callee::Func(g),
                ..
            } = f.blocks[b].term
            {
                if g != id && wanted(m, g) {
                    put(m, &mut f, b, g);
                    changed = true;
                }
            }
        }
        while bodies(m, &mut f) {
            changed = true;
        }
        if changed {
            pay(4 * f.weight());
            elab::simplify(&mut f);
            direct(m, &mut f);
            unused(&mut f);
            if closures(m, &mut f) {
                elab::simplify(&mut f);
                unused(&mut f);
            }
            m.funcs[id.ix()] = f;
        }
    }
    prune(m);
}

/// Makes one pass over the calls of function values. If the value is a known body, the
/// call is replaced by the body or a direct call of it. Returns whether there were any.
fn bodies(m: &Module, f: &mut Func) -> bool {
    let value = |b: &Block| {
        matches!(
            b.term,
            Terminator::Call {
                callee: Callee::Value,
                ..
            }
        )
    };
    pay(1 + f.blocks.len() / 8);
    if !f.blocks.iter().any(value) {
        return false;
    }
    pay(f.weight());
    let defs = Defs::of(m, f);
    let mut sites = Vec::new();
    for (b, blk) in f.blocks.iter().enumerate() {
        if let Terminator::Call {
            callee: Callee::Value,
            args,
            ..
        } = &blk.term
        {
            let Some(Operand::Copy(p)) = args.first() else {
                continue;
            };
            if let Some((body, env)) = defs.known_body(m, p.clone().deref()) {
                sites.push((b, body, env));
            }
        }
    }
    let mut times: HashMap<FuncId, usize> = HashMap::new();
    for (_, g, _) in &sites {
        *times.entry(*g).or_default() += 1;
    }
    for (b, g, env) in &sites {
        if let Terminator::Call { callee, args, .. } = &mut f.blocks[*b].term {
            *callee = Callee::Func(*g);
            args[0] = env.clone();
        }
        let n = times[g];
        let small = !nothing()
            && (n == 1 || small(m.func(*g), BIG_BODY / n))
            && !lends_result(m, m.func(*g));
        if small && !f.blocks[*b].cleanup && f.blocks.len() <= MAX_BLOCKS {
            put(m, f, *b, *g);
        }
    }
    !sites.is_empty()
}

/// Whether the result of `f` owns memory and `f` takes a `&` or `&mut` of `_0` or a
/// part of it. If so, `f` must not be inlined.
///
/// Such a function returns from inside a loop over a `Seq`, whose body fills `_0`
/// through a pointer created before the loop. If we inlined it, `_0` would become
/// an owner in the calling function that's lent before it contains anything, which
/// the borrow check never allows. With a call, the owner is filled in one step.
///
/// This looks at the blocks that `put` copies, right before it does so. If the answer is no, it
/// stays no: pointers to `_0` are only created during lowering (`region.rs`, `fx.rs`), not by
/// any later pass, including this one. A yes can turn into a no if the pointer was never used.
fn lends_result(m: &Module, f: &Func) -> bool {
    let of_result = |s: &Stmt| match s {
        Stmt::Assign(_, Rvalue::Ref(q, _)) => q.root_local() == Some(LocalId(0)),
        _ => false,
    };
    pay(1 + f.weight() / 4);
    m.needs_drop(f.locals[0].ty) && f.blocks.iter().any(|b| b.stmts.iter().any(of_result))
}

/// Finds values `fc(x) { … }` that are no longer called. Dropping them does nothing since
/// their environment is in the frame, so remove the drops. Returns whether there were any.
fn closures(m: &Module, f: &mut Func) -> bool {
    let mut made: HashMap<LocalId, usize> = HashMap::new();
    let mut other: HashSet<LocalId> = HashSet::new();
    for b in &mut f.blocks {
        for s in &mut b.stmts {
            match s {
                Stmt::Assign(p, Rvalue::MakeFn(Operand::Const(Const::Func(g), _), _, false))
                    if m.func(*g).kind == FuncKind::Closure && p.as_local().is_some() =>
                {
                    if let Some(l) = p.as_local() {
                        *made.entry(l).or_default() += 1;
                    }
                }
                Stmt::Forget(l) | Stmt::Init(l) => {
                    other.insert(*l);
                }
                _ => each_place(s, &mut |p| other.extend(p.root_local())),
            }
        }
        match &mut b.term {
            Terminator::Drop {
                place, flag: None, ..
            } if place.as_local().is_some() => {}
            t => term_places(t, &mut |p| other.extend(p.root_local())),
        }
    }
    let here = |l: &LocalId| {
        made.get(l) == Some(&1) && !other.contains(l) && l.ix() > f.params && l.0 != 0
    };
    let here: HashSet<LocalId> = made.keys().copied().filter(here).collect();
    if here.is_empty() {
        return false;
    }
    for l in &here {
        f.locals[l.ix()].kind = LocalKind::Plain;
    }
    for b in &mut f.blocks {
        if let Terminator::Drop { place, target, .. } = &b.term {
            if place.as_local().is_some_and(|l| here.contains(&l)) {
                b.term = Terminator::Goto(*target);
            }
        }
    }
    true
}

/// Replaces the call at the end of block `at` with the blocks of `g`.
fn put(m: &Module, f: &mut Func, at: usize, g: FuncId) {
    let callee = m.func(g);
    if callee.cleaning && !f.cleaning {
        return;
    }
    let old = std::mem::replace(&mut f.blocks[at].term, Terminator::Unreachable);
    let Terminator::Call {
        args,
        dest,
        target,
        unwind,
        ..
    } = old
    else {
        f.blocks[at].term = old;
        return;
    };
    pay(6 * callee.weight());
    let line = line_before(f, at);
    let base = f.locals.len() as u32;
    let first = f.blocks.len() as u32;
    for (i, l) in callee.locals.iter().enumerate() {
        let mut l = l.clone();
        if i == 0 {
            l.kind = if m.needs_drop(l.ty) {
                LocalKind::Owner
            } else {
                LocalKind::Plain
            };
        }
        f.locals.push(l);
    }
    for (i, a) in args.into_iter().enumerate() {
        f.blocks[at].stmts.push(Stmt::Assign(
            Place::local(LocalId(base + 1 + i as u32)),
            Rvalue::Use(a),
        ));
    }
    f.blocks[at].term = Terminator::Goto(BlockId(first));
    let result = Place::local(LocalId(base));
    let owns = f.locals[base as usize].kind == LocalKind::Owner;
    for blk in &callee.blocks {
        let mut blk = blk.clone();
        let panics = !blk.cleanup && m.can_panic(callee, &blk.term);
        let shift = &mut |p: &mut Place| {
            if let Root::Local(l) = &mut p.root {
                l.0 += base;
            }
            for x in &mut p.proj {
                if let Proj::Index(l) = x {
                    l.0 += base;
                }
            }
        };
        for s in &mut blk.stmts {
            each_place(s, shift);
            if let Stmt::Forget(l) | Stmt::Init(l) = s {
                l.0 += base;
            }
        }
        term_places(&mut blk.term, shift);
        if let Terminator::Drop { flag: Some(l), .. } = &mut blk.term {
            l.0 += base;
        }
        for b in blk.term.successors_mut() {
            b.0 += first;
        }
        if let Some(u @ None) = elab::unwind_slot(&mut blk.term) {
            if panics {
                *u = unwind;
            }
        }
        match &blk.term {
            Terminator::Return => {
                let r = if owns {
                    Operand::Move(result.clone())
                } else {
                    Operand::Copy(result.clone())
                };
                blk.stmts.push(Stmt::Assign(dest.clone(), Rvalue::Use(r)));
                blk.stmts.extend(line.clone());
                blk.term = match target {
                    Some(t) => Terminator::Goto(t),
                    None => Terminator::Unreachable,
                };
            }
            Terminator::Resume => {
                if let Some(u) = unwind {
                    blk.term = Terminator::Goto(u);
                }
            }
            _ => {}
        }
        f.blocks.push(blk);
    }
}

/// The line mark in effect at the end of block `at`: the last one in the block
/// itself, or in the nearest block before it.
fn line_before(f: &Func, at: usize) -> Option<Stmt> {
    let last = |b: usize| {
        let mut marks = f.blocks[b].stmts.iter().rev();
        marks.find(|s| matches!(s, Stmt::Line(..))).cloned()
    };
    let mut seen = HashSet::from([at]);
    let mut work = std::collections::VecDeque::from([at]);
    while let Some(b) = work.pop_front() {
        if let Some(s) = last(b) {
            return Some(s);
        }
        pay(1 + f.blocks.len() / 4);
        for (p, blk) in f.blocks.iter().enumerate() {
            if blk.term.successors().contains(&BlockId(b as u32)) && seen.insert(p) {
                work.push_back(p);
            }
        }
    }
    None
}

/// For each local, the only place that assigns it, if there is just one.
struct Defs<'f> {
    of: HashMap<LocalId, Option<&'f Rvalue>>,
    /// This is a closure that borrows its captures, so `_1.*.i.*` is a captured variable.
    lent: bool,
}

impl<'f> Defs<'f> {
    fn of(m: &Module, f: &'f Func) -> Self {
        let lent = f.kind == FuncKind::Closure
            && matches!(f.locals.get(1).map(|l| m.ty(l.ty)), Some(Ty::Ptr(_, false)));
        let mut d: HashMap<LocalId, Option<&'f Rvalue>> =
            (1..=f.params as u32).map(|i| (LocalId(i), None)).collect();
        let mut see = |p: &Place, r: Option<&'f Rvalue>| {
            let Root::Local(l) = p.root else {
                return;
            };
            if p.proj.contains(&Proj::Deref) {
                return;
            }
            let r = r.filter(|_| p.proj.is_empty() && !d.contains_key(&l));
            d.insert(l, r);
        };
        for b in &f.blocks {
            for s in &b.stmts {
                match s {
                    Stmt::Assign(p, r) => see(p, Some(r)),
                    Stmt::Init(l) => see(&Place::local(*l), None),
                    _ => {}
                }
            }
            if let Terminator::Call { dest, .. } = &b.term {
                see(dest, None);
            }
        }
        Defs { of: d, lent }
    }

    /// Rewrites `p` to skip pointers that always hold the address of the same
    /// local or a field of it.
    fn behind(&self, p: &Place) -> Option<Place> {
        let mut found = None;
        let mut p = p.clone();
        for _ in 0..100 {
            let Some(at) = p.proj.iter().position(|x| *x == Proj::Deref) else {
                break;
            };
            let ptr = Place {
                root: p.root,
                proj: p.proj[..at].to_vec(),
            };
            let Some(mut q) = self.address(&ptr, 0) else {
                break;
            };
            q.proj.extend(p.proj[at + 1..].iter().cloned());
            p = q;
            found = Some(p.clone());
        }
        found
    }

    /// Whether `q` stays in the same location while the function runs: a local,
    /// something a closure captured, or a field of either. The environment of a closure
    /// is created once, and nothing in it is ever changed to point elsewhere.
    fn stays(&self, q: &Place) -> bool {
        let rest = match &q.proj[..] {
            [Proj::Deref, Proj::Field(_), Proj::Deref, rest @ ..]
                if self.lent && q.root == Root::Local(LocalId(1)) =>
            {
                rest
            }
            all => all,
        };
        rest.iter().all(|x| matches!(x, Proj::Field(_)))
    }

    /// What the pointer at `p` points to, if that's always the same place and it `stays`.
    fn address(&self, p: &Place, depth: u32) -> Option<Place> {
        if depth > 100 {
            return None;
        }
        let p = match p.proj.contains(&Proj::Deref) {
            true => &self.behind(p).filter(|q| !q.proj.contains(&Proj::Deref))?,
            false => p,
        };
        let Root::Local(l) = p.root else {
            return None;
        };
        match ((*self.of.get(&l)?)?, &p.proj[..]) {
            (Rvalue::Ref(q, _), []) => self.stays(q).then(|| q.clone()),
            (Rvalue::Use(Operand::Copy(q)), []) => self.address(q, depth + 1),
            (Rvalue::Aggregate(AggKind::Tuple, os), [Proj::Field(i)]) => {
                match os.get(*i as usize)? {
                    Operand::Copy(q) => self.address(q, depth + 1),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// The body function behind the function value at `p`, and its environment. To find
    /// it, we follow copies, pointers to locals and environments, all of which were
    /// created by the compiler.
    fn known_body(&self, m: &Module, mut p: Place) -> Option<(FuncId, Operand)> {
        for _ in 0..1000 {
            let Root::Local(l) = p.root else {
                return None;
            };
            let def = (*self.of.get(&l)?)?;
            let (from, rest) = match (def, p.proj.first()) {
                (Rvalue::Use(Operand::Copy(q)), _) => (q, &p.proj[..]),
                (Rvalue::Ref(q, _), Some(Proj::Deref)) => (q, &p.proj[1..]),
                (Rvalue::Aggregate(AggKind::Tuple, os), Some(Proj::Field(i))) => {
                    match os.get(*i as usize)? {
                        Operand::Copy(q) => (q, &p.proj[1..]),
                        _ => return None,
                    }
                }
                (Rvalue::MakeFn(Operand::Const(Const::Func(g), _), env, false), None) => {
                    let code = matches!(m.func(*g).kind, FuncKind::Body | FuncKind::Closure);
                    return code.then(|| (*g, env.clone()));
                }
                _ => return None,
            };
            let mut q = from.clone();
            q.proj.extend(rest.iter().cloned());
            pay(1 + q.proj.len() / 4);
            p = q;
        }
        None
    }
}

/// What a body accessed through its environment is now a local right next to it, so
/// refer to that local directly. This leaves owners alone: what a body does to them
/// has been recorded as `forget` and `init` at the call.
fn direct(m: &Module, f: &mut Func) {
    let old = f.clone();
    let defs = Defs::of(m, &old);
    let near = |p: &mut Place| {
        if let Some(q) = defs.behind(p) {
            let plain = |l: LocalId| {
                let d = &old.locals[l.ix()];
                d.kind == LocalKind::Plain && !m.needs_drop(d.ty)
            };
            if matches!(q.root, Root::Local(l) if plain(l)) {
                *p = q;
            }
        }
    };
    for b in &mut f.blocks {
        for s in &mut b.stmts {
            each_place(s, &mut { near });
        }
        term_places(&mut b.term, &mut { near });
    }
}

/// Removes assignments to unused locals if they merely name or compute something,
/// and then all locals that aren't used.
pub(crate) fn unused(f: &mut Func) {
    loop {
        pay(2 * f.weight());
        let mut read = vec![false; f.locals.len()];
        for b in &mut f.blocks {
            for s in &mut b.stmts {
                let whole = match s {
                    Stmt::Assign(p, _) => p.as_local(),
                    _ => None,
                };
                let mut first = whole;
                // The assigned place comes last.
                let mut all = Vec::new();
                each_place(s, &mut |p| place_locals(p, &mut |l| all.push(*l)));
                if first.take().is_some() {
                    all.pop();
                }
                if let Stmt::Forget(l) | Stmt::Init(l) = s {
                    all.push(*l);
                }
                all.into_iter().for_each(|l| read[l.ix()] = true);
            }
            term_places(&mut b.term, &mut |p| {
                place_locals(p, &mut |l| read[l.ix()] = true)
            });
            if let Terminator::Drop { flag: Some(l), .. } = &b.term {
                read[l.ix()] = true;
            }
        }
        let mut gone = false;
        let locals = &f.locals;
        for b in &mut f.blocks {
            b.stmts.retain(|s| {
                let Stmt::Assign(p, r) = s else {
                    return true;
                };
                let idle = p
                    .as_local()
                    .is_some_and(|l| !read[l.ix()] && locals[l.ix()].kind == LocalKind::Plain);
                let names = match r {
                    Rvalue::Ref(..) | Rvalue::MakeFn(_, _, false) => true,
                    Rvalue::Use(Operand::Copy(_) | Operand::Const(..)) => true,
                    Rvalue::Len(_) | Rvalue::Cast(..) | Rvalue::BinOp(..) => true,
                    Rvalue::Aggregate(AggKind::Tuple, os) => {
                        !os.iter().any(|o| matches!(o, Operand::Move(_)))
                    }
                    _ => false,
                };
                gone |= idle && names;
                !(idle && names)
            });
        }
        if !gone {
            break;
        }
    }
    compact(&mut f.locals, &mut f.blocks, f.params);
}

/// Whether a function has at most `n` statements and blocks, not
/// counting line marks.
fn small(f: &Func, n: usize) -> bool {
    let mut sum = 0;
    f.blocks.iter().all(|b| {
        let marks = |s: &&Stmt| !matches!(s, Stmt::Line(..));
        let rest = n + 1 - sum;
        sum += 1 + b.stmts.iter().filter(marks).take(rest).count();
        sum <= n
    })
}

/// All functions that a function mentions.
fn func_refs(f: &Func) -> Vec<FuncId> {
    pay(f.weight());
    let mut f = f.clone();
    let mut v = Vec::new();
    each_func(&mut f, &mut |g| v.push(*g));
    v
}

fn each_func(f: &mut Func, go: &mut dyn FnMut(&mut FuncId)) {
    let mut op = |o: &mut Operand| {
        if let Operand::Const(Const::Func(g), _) = o {
            go(g);
        }
    };
    for b in &mut f.blocks {
        for s in &mut b.stmts {
            if let Stmt::Assign(_, r) = s {
                for o in r.operands_mut() {
                    op(o);
                }
            }
        }
        for o in b.term.operands_mut() {
            op(o);
        }
    }
    for b in &mut f.blocks {
        if let Terminator::Call {
            callee: Callee::Func(g) | Callee::Known(g),
            ..
        } = &mut b.term
        {
            go(g);
        }
    }
}

/// Orders functions so that each comes after those it mentions, and determines
/// which ones mention themselves directly or indirectly (Tarjan). Within a cycle,
/// functions with a lower `rank` come first.
pub(crate) fn callees_first(
    refs: &[Vec<FuncId>],
    rank: impl Fn(usize) -> bool,
) -> (Vec<FuncId>, Vec<bool>) {
    let n = refs.len();
    let (mut num, mut low) = (vec![0usize; n], vec![0usize; n]);
    let mut on = vec![false; n];
    let mut cyclic: Vec<bool> = (0..n)
        .map(|i| refs[i].contains(&FuncId(i as u32)))
        .collect();
    let (mut stack, mut order) = (Vec::new(), Vec::new());
    let mut next = 1;
    for start in 0..n {
        if num[start] != 0 {
            continue;
        }
        let mut walk = vec![(start, 0usize)];
        while let Some((v, i)) = walk.pop() {
            if i == 0 {
                (num[v], low[v]) = (next, next);
                next += 1;
                stack.push(v);
                on[v] = true;
            } else {
                let w = refs[v][i - 1].ix();
                if on[w] {
                    low[v] = low[v].min(low[w]);
                }
            }
            if let Some(w) = refs[v].get(i).map(|w| w.ix()) {
                walk.push((v, i + 1));
                if num[w] == 0 {
                    walk.push((w, 0));
                }
                continue;
            }
            if low[v] == num[v] {
                let at = stack.iter().rposition(|&x| x == v).unwrap_or(0);
                let mut group = stack.split_off(at);
                group.sort_by_key(|&w| (rank(w), w));
                for &w in &group {
                    on[w] = false;
                    cyclic[w] |= group.len() > 1;
                    order.push(FuncId(w as u32));
                }
            }
        }
    }
    (order, cyclic)
}

/// Removes bodies and generators that nobody mentions any more.
fn prune(m: &mut Module) {
    let n = m.funcs.len();
    let own = |f: &Func| matches!(f.kind, FuncKind::Body | FuncKind::Generator);
    let mut keep: Vec<bool> = m.funcs.iter().map(|f| !own(f)).collect();
    each_root(m, &mut |g| keep[g.ix()] = true);
    let mut work: Vec<usize> = (0..n).filter(|&i| keep[i]).collect();
    while let Some(i) = work.pop() {
        for g in func_refs(&m.funcs[i]) {
            if !keep[g.ix()] {
                keep[g.ix()] = true;
                work.push(g.ix());
            }
        }
    }
    if keep.iter().all(|k| *k) {
        return;
    }
    let mut map = vec![FuncId(0); n];
    let mut next = 0;
    for i in 0..n {
        if keep[i] {
            map[i] = FuncId(next);
            next += 1;
        }
    }
    let mut i = 0;
    m.funcs.retain(|_| {
        i += 1;
        keep[i - 1]
    });
    // Keep the spans in step with the functions, since limits are reported where the
    // function is written.
    let mut i = 0;
    m.spans.retain(|_| {
        i += 1;
        keep.get(i - 1).copied().unwrap_or(false)
    });
    let quiet = std::mem::take(&mut m.quiet);
    m.quiet = quiet
        .into_iter()
        .filter(|g| keep[g.ix()])
        .map(|g| map[g.ix()])
        .collect();
    let sends = std::mem::take(&mut m.sends);
    m.sends = sends
        .into_iter()
        .filter(|g| keep[g.ix()])
        .map(|g| map[g.ix()])
        .collect();
    each_root(m, &mut |g| *g = map[g.ix()]);
    for f in &mut m.funcs {
        each_func(f, &mut |g| *g = map[g.ix()]);
    }
}

/// The functions that the module itself refers to.
pub(crate) fn each_root(m: &mut Module, go: &mut dyn FnMut(&mut FuncId)) {
    for v in &mut m.vtables {
        v.methods.iter_mut().for_each(&mut *go);
        go(&mut v.free);
    }
    for a in &mut m.adts {
        a.user_drop.iter_mut().for_each(&mut *go);
    }
    m.glue.values_mut().for_each(&mut *go);
    for c in &mut m.cfuncs {
        c.body.iter_mut().for_each(&mut *go);
    }
    for g in [&mut m.main, &mut m.start, &mut m.init, &mut m.keep] {
        g.iter_mut().for_each(&mut *go);
    }
    for t in &mut m.tests {
        go(&mut t.func);
        go(&mut t.start);
    }
}
