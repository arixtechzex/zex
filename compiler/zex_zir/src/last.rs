//! Turns the last use of an owner into a move.
//!
//! `fix to = xs[i]; at = to` creates two references, because `to` stays around until
//! the end of its scope even though nobody reads it any more. If that's the case, and
//! nobody can observe that the value has one reference less in the meantime, we replace
//! `P = retain L` by `P = move L`. Drop elaboration then removes the drop of `L`.

use std::collections::{BTreeSet, HashMap, HashSet};

use crate::flow::*;
use crate::ir::*;
use crate::pay;

/// A set of locals for each block.
struct Sets {
    words: usize,
    bits: Vec<u64>,
}

impl Sets {
    fn new(n: usize, locals: usize) -> Sets {
        let words = locals.div_ceil(64);
        Sets {
            words,
            bits: vec![0; words * n],
        }
    }
    fn row(&self, i: usize) -> &[u64] {
        &self.bits[i * self.words..(i + 1) * self.words]
    }
}

// There's one bit for each local in `Slots`. Locals don't affect each other's
// liveness, so we only track the ones we need.
fn set(s: &mut [u64], k: &Slots, l: LocalId) {
    if let Some(i) = k.of(l) {
        s[i / 64] |= 1 << (i % 64);
    }
}
fn clear(s: &mut [u64], k: &Slots, l: LocalId) {
    if let Some(i) = k.of(l) {
        s[i / 64] &= !(1 << (i % 64));
    }
}
/// Locals that aren't tracked count as live. That's always safe, since a retain then
/// stays a retain. We only ask about what `views.to` reaches, and all of that is tracked.
fn has(s: &[u64], k: &Slots, l: LocalId) -> bool {
    k.of(l).is_none_or(|i| s[i / 64] >> (i % 64) & 1 == 1)
}

fn place_uses(p: &Place, go: &mut dyn FnMut(LocalId)) {
    if let Some(l) = p.root_local() {
        go(l);
    }
    for x in &p.proj {
        if let Proj::Index(i) = x {
            go(*i);
        }
    }
}

fn operand_uses(o: &Operand, go: &mut dyn FnMut(LocalId)) {
    if let Operand::Copy(p) | Operand::Move(p) = o {
        place_uses(p, go);
    }
}

fn rvalue_uses(r: &Rvalue, go: &mut dyn FnMut(LocalId)) {
    for o in rvalue_operands(r) {
        operand_uses(o, go);
    }
    for p in rvalue_places(r) {
        place_uses(p, go);
    }
}

/// Updates `live` from after the statement to before it.
fn before_stmt(s: &Stmt, k: &Slots, live: &mut [u64]) {
    match s {
        Stmt::Assign(p, r) => {
            match p.as_local() {
                Some(l) => clear(live, k, l),
                None => place_uses(p, &mut |l| set(live, k, l)),
            }
            rvalue_uses(r, &mut |l| set(live, k, l));
        }
        Stmt::Forget(l) | Stmt::Init(l) => set(live, k, *l),
        Stmt::Line(..) | Stmt::Tidy(_) => {}
    }
}

/// What's live before the terminator. Dropping a whole local doesn't count as a use.
fn before_exit(t: &Terminator, k: &Slots, ins: &Sets, live: &mut [u64]) {
    live.fill(0);
    let join = |live: &mut [u64], b: BlockId| {
        for (x, y) in live.iter_mut().zip(ins.row(b.ix())) {
            *x |= y;
        }
    };
    for (b, unwind) in edges(t) {
        if !unwind {
            join(live, b);
        }
    }
    match t {
        Terminator::Call { dest, .. } => match dest.as_local() {
            Some(l) => clear(live, k, l),
            None => place_uses(dest, &mut |l| set(live, k, l)),
        },
        Terminator::Drop { place, .. } if place.as_local().is_none() => {
            place_uses(place, &mut |l| set(live, k, l));
        }
        _ => {}
    }
    for (b, unwind) in edges(t) {
        if unwind {
            join(live, b);
        }
    }
    for o in term_operands(t) {
        operand_uses(o, &mut |l| set(live, k, l));
    }
}

/// What's live at the start of each block. We visit a block after its successors,
/// and again only if one of them changed, so without loops every block is visited
/// once. Repeated passes over all blocks in creation order would need one pass for
/// each step back along a chain of clean-up blocks, and those chains can be as
/// long as the function.
fn liveness(f: &Func, k: &Slots) -> Sets {
    let n = f.blocks.len();
    let mut ins = Sets::new(n, k.len());
    let mut live = vec![0u64; ins.words];
    let mut order = crate::range::order(n, |b| edges(&f.blocks[b].term));
    order.reverse();
    let mut at = vec![usize::MAX; n];
    for (i, b) in order.iter().enumerate() {
        at[*b] = i;
    }
    // Unreachable blocks go last; no reachable block jumps to them.
    for (b, i) in at.iter_mut().enumerate() {
        if *i == usize::MAX {
            *i = order.len();
            order.push(b);
        }
    }
    let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (b, blk) in f.blocks.iter().enumerate() {
        for (s, _) in edges(&blk.term) {
            preds[s.ix()].push(b);
        }
    }
    pay(1 + n / 4);
    let mut work: BTreeSet<usize> = (0..n).collect();
    while let Some(i) = work.pop_first() {
        let b = order[i];
        let blk = &f.blocks[b];
        pay(1 + blk.stmts.len() / 4 + ins.words / 8);
        before_exit(&blk.term, k, &ins, &mut live);
        for s in blk.stmts.iter().rev() {
            before_stmt(s, k, &mut live);
        }
        let row = &mut ins.bits[b * ins.words..(b + 1) * ins.words];
        if row != live.as_slice() {
            row.copy_from_slice(&live);
            pay(1 + preds[b].len() / 4);
            work.extend(preds[b].iter().map(|p| at[*p]));
        }
    }
    ins
}

/// What a value of some type may contain that another value owns.
#[derive(Clone, Copy, PartialEq, PartialOrd)]
enum Holds {
    /// Numbers and the like
    Nothing,
    /// Parts that have owners. A bitwise copy of such a part is a view of it.
    Owned,
    Borrow,
    Raw,
}

fn holds(m: &Module, t: TyId, seen: &mut HashSet<TyId>) -> Holds {
    let mut most = |ts: &[TyId], from: Holds| {
        let mut h = from;
        for t in ts {
            let x = holds(m, *t, seen);
            if x > h {
                h = x;
            }
        }
        h
    };
    match m.ty(t) {
        Ty::Void
        | Ty::Never
        | Ty::Bool
        | Ty::Char
        | Ty::Int(_)
        | Ty::F32
        | Ty::F64
        | Ty::Duration
        | Ty::Size => Holds::Nothing,
        Ty::Str | Ty::Bytes => Holds::Owned,
        Ty::List(a) | Ty::Set(a) | Ty::Shared(a) | Ty::Weak(a) | Ty::Box(a) => {
            most(&[*a], Holds::Owned)
        }
        Ty::Map(a, b) => most(&[*a, *b], Holds::Owned),
        Ty::Opt(a) | Ty::Range(a) | Ty::Array(a, _) => most(&[*a], Holds::Nothing),
        Ty::Res(a, b) => most(&[*a, *b], Holds::Nothing),
        Ty::Tuple(ts) => most(ts, Holds::Nothing),
        Ty::Adt(a) => {
            if !seen.insert(t) {
                return Holds::Nothing;
            }
            let fields: Vec<TyId> = match &m.adts[a.ix()].kind {
                AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                AdtKind::Choice(vs) => vs
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|f| f.ty))
                    .collect(),
            };
            fields
                .iter()
                .map(|t| holds(m, *t, seen))
                .fold(Holds::Nothing, |a, b| if b > a { b } else { a })
        }
        Ty::Raw(_) => Holds::Raw,
        _ => Holds::Borrow,
    }
}

/// Which locals may contain parts of which others, and what we lose track of.
struct Views {
    /// For each local, those made from it.
    to: Vec<Vec<LocalId>>,
    /// Goes to memory that we don't track.
    lost: Vec<bool>,
}

fn views(m: &Module, f: &Func) -> Views {
    let n = f.locals.len();
    let mut v = Views {
        to: vec![Vec::new(); n],
        lost: vec![false; n],
    };
    let mut known: HashMap<TyId, Holds> = HashMap::new();
    let kinds: Vec<Holds> = f
        .locals
        .iter()
        .map(|l| {
            *known
                .entry(l.ty)
                .or_insert_with(|| holds(m, l.ty, &mut HashSet::new()))
        })
        .collect();
    // Moving an owner doesn't bring along anything that belongs to others.
    let sources = |o: &Operand, from: &mut Vec<LocalId>| {
        let gives = moved(o).is_some_and(|l| {
            f.locals[l.ix()].kind == LocalKind::Owner && kinds[l.ix()] <= Holds::Owned
        });
        if !gives {
            operand_uses(o, &mut |l| from.push(l));
        }
    };
    let mut flow = |p: &Place, from: &[LocalId], least: Holds| {
        let Some(d) = p.root_local() else {
            for l in from {
                v.lost[l.ix()] = true;
            }
            return;
        };
        if kinds[d.ix()] < least {
            return;
        }
        let far = p.proj.contains(&Proj::Deref);
        for l in from {
            if far || kinds[d.ix()] == Holds::Raw {
                v.lost[l.ix()] = true;
            }
            v.to[l.ix()].push(d);
        }
    };
    for b in &f.blocks {
        for s in &b.stmts {
            let Stmt::Assign(p, r) = s else {
                continue;
            };
            if matches!(r, Rvalue::Retain(_)) {
                continue;
            }
            let mut from = Vec::new();
            for p in rvalue_places(r) {
                place_uses(p, &mut |l| from.push(l));
            }
            for o in rvalue_operands(r) {
                sources(o, &mut from);
            }
            flow(p, &from, Holds::Owned);
        }
        if let Terminator::Call {
            callee, args, dest, ..
        } = &b.term
        {
            let mut from = Vec::new();
            for a in args {
                sources(a, &mut from);
            }
            let least = match callee {
                Callee::Func(_) | Callee::Value | Callee::Virtual(..) => Holds::Borrow,
                _ => Holds::Owned,
            };
            flow(dest, &from, least);
        }
    }
    v
}

pub fn last(m: &Module, f: &mut Func, weak: bool) {
    let mut found = Vec::new();
    for (b, blk) in f.blocks.iter().enumerate() {
        for (i, s) in blk.stmts.iter().enumerate() {
            if let Stmt::Assign(p, Rvalue::Retain(q)) = s {
                if let Some(l) = q.as_local() {
                    let d = &f.locals[l.ix()];
                    if d.kind == LocalKind::Owner && !m.drop_runs_code(d.ty) {
                        found.push((b, i, l, p.root_local()));
                    }
                }
            }
        }
    }
    if found.is_empty() {
        return;
    }
    pay(f.weight());
    let views = views(m, f);
    // We only need the locals that a retained value may flow to.
    let mut asked = vec![false; f.locals.len()];
    let mut next: Vec<LocalId> = found.iter().map(|x| x.2).collect();
    while let Some(x) = next.pop() {
        if !std::mem::replace(&mut asked[x.ix()], true) {
            pay(1 + views.to[x.ix()].len() / 2);
            next.extend(views.to[x.ix()].iter().filter(|y| !asked[y.ix()]));
        }
    }
    let asks = Slots::some(f.locals.len(), |l| asked[l.ix()]);
    let ins = liveness(f, &asks);
    let mut live = vec![0u64; ins.words];
    let mut shared: HashMap<TyId, bool> = HashMap::new();
    for (b, i, l, to) in found {
        pay(1 + (f.blocks[b].stmts.len() - i) / 4 + ins.words / 8);
        let t = f.locals[l.ix()].ty;
        // `weak.get()` can tell when the last `shared` is gone.
        let mut shared = || {
            let has = || holds_shared(m, t, &mut HashSet::new());
            *shared.entry(t).or_insert_with(has)
        };
        if to == Some(l) || (weak && shared()) {
            continue;
        }
        let blk = &f.blocks[b];
        before_exit(&blk.term, &asks, &ins, &mut live);
        for s in blk.stmts[i + 1..].iter().rev() {
            before_stmt(s, &asks, &mut live);
        }
        let mut all = vec![l];
        let mut seen = HashSet::from([l]);
        let mut k = 0;
        let ok = loop {
            let Some(&x) = all.get(k) else {
                break true;
            };
            if has(&live, &asks, x) || views.lost[x.ix()] || (k > 0 && to == Some(x)) {
                break false;
            }
            pay(1 + views.to[x.ix()].len() / 2);
            for y in &views.to[x.ix()] {
                if seen.insert(*y) {
                    all.push(*y);
                }
            }
            k += 1;
        };
        if ok {
            if let Stmt::Assign(_, r) = &mut f.blocks[b].stmts[i] {
                *r = Rvalue::Use(Operand::Move(Place::local(l)));
            }
        }
    }
}

fn holds_shared(m: &Module, t: TyId, seen: &mut HashSet<TyId>) -> bool {
    if !seen.insert(t) {
        return false;
    }
    match m.ty(t) {
        Ty::Shared(_) => true,
        Ty::List(a)
        | Ty::Set(a)
        | Ty::Box(a)
        | Ty::Opt(a)
        | Ty::Range(a)
        | Ty::Array(a, _)
        | Ty::Cell(a) => holds_shared(m, *a, seen),
        Ty::Map(a, b) | Ty::Res(a, b) => holds_shared(m, *a, seen) || holds_shared(m, *b, seen),
        Ty::Tuple(ts) => ts.iter().any(|t| holds_shared(m, *t, seen)),
        Ty::Adt(a) => match &m.adts[a.ix()].kind {
            AdtKind::Record(fs) => fs.iter().any(|f| holds_shared(m, f.ty, seen)),
            AdtKind::Choice(vs) => vs
                .iter()
                .any(|v| v.fields.iter().any(|f| holds_shared(m, f.ty, seen))),
        },
        // Memory of a library type.
        Ty::Raw(a) => holds_shared(m, *a, seen),
        // We don't know what's behind these, so assume there is one.
        Ty::Fn(..) | Ty::Dyn(_) | Ty::Seq(..) | Ty::Ptr(..) => true,
        // A `weak` isn't an owner and doesn't keep the value alive.
        Ty::Weak(_)
        | Ty::FnPtr(..)
        | Ty::CFn(..)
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
        | Ty::Size => false,
    }
}
