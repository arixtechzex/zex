//! Drop elaboration, and cleaning up the block graph.
//!
//! Lowering emits a `drop` for every owner at every scope exit and on every
//! unwind path. The initialization dataflow then decides what becomes of each.
//! If the value is definitely there, the drop stays; if it's definitely gone,
//! the drop becomes a jump; if it depends on the path, the drop gets a drop
//! flag. After that we thread empty jumps, merge straight-line blocks and
//! remove unreachable ones.

use std::collections::{HashMap, HashSet};

use crate::flow::*;
use crate::ir::*;
use crate::last::last;
use crate::pay;

pub fn elab(m: &mut Module) {
    let bool_t = m.intern(Ty::Bool);
    find_quiet(m);
    let mut funcs = std::mem::take(&mut m.funcs);
    let weak = m.tys.iter().any(|t| matches!(t, Ty::Weak(_)));
    for (i, f) in funcs.iter_mut().enumerate() {
        if f.blocks.is_empty() {
            continue;
        }
        m.at(i);
        pay(2 * f.weight());
        packed_parts(m, f);
        no_unwind(m, f);
        last(m, f, weak);
        drops(f);
        flags(f, bool_t);
        simplify(f);
    }
    m.funcs = funcs;
}

/// Finds the functions that never panic. Those are all except the ones containing
/// something that can, and their direct and indirect callers.
fn find_quiet(m: &mut Module) {
    let n = m.funcs.len();
    m.limits = m.limits();
    m.quiet = (0..n)
        .filter(|i| !m.funcs[*i].blocks.is_empty())
        .map(|i| FuncId(i as u32))
        .collect();
    let mut callers: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut out = vec![false; n];
    let mut loud = Vec::new();
    for (i, f) in m.funcs.iter().enumerate() {
        m.at(i);
        pay(1 + f.blocks.len() / 2);
        for b in &f.blocks {
            let g = match &b.term {
                Terminator::Call {
                    callee: Callee::Func(g) | Callee::Known(g),
                    ..
                } => Some(*g),
                Terminator::Drop { place, .. } => {
                    let t = m.place_ty(f, place).ok();
                    t.and_then(|t| m.drop_glue(t))
                }
                _ => None,
            };
            if let Some(v) = g.and_then(|g| callers.get_mut(g.ix())) {
                if v.last() != Some(&i) {
                    v.push(i);
                }
            }
            if !out[i] && m.can_panic(f, &b.term) {
                out[i] = true;
                loud.push(i);
            }
        }
    }
    while let Some(i) = loud.pop() {
        m.quiet.remove(&FuncId(i as u32));
        for c in std::mem::take(&mut callers[i]) {
            if !out[c] {
                out[c] = true;
                loud.push(c);
            }
        }
    }
}

/// Lends a copy of any field of a `@packed` record, since a pointer to the field
/// itself may be misaligned. That's fine because such records only contain plain
/// data, and the checker rejects `mut` borrows of their fields.
fn packed_parts(m: &Module, f: &mut Func) {
    if !m.adts.iter().any(|a| a.layout.packed) {
        return;
    }
    for b in 0..f.blocks.len() {
        let mut i = 0;
        while i < f.blocks[b].stmts.len() {
            if let Stmt::Assign(_, Rvalue::Ref(p, false)) = &f.blocks[b].stmts[i] {
                if m.misaligned(&f.locals, p) {
                    let p = p.clone();
                    let ty = m.place_ty(f, &p).unwrap_or(TyId(0));
                    let t = LocalId(f.locals.len() as u32);
                    f.locals.push(LocalDecl {
                        ty,
                        kind: LocalKind::Plain,
                        name: None,
                    });
                    let copy = Rvalue::Use(Operand::Copy(p));
                    let s = &mut f.blocks[b].stmts;
                    pay(1 + s.len() / 64);
                    if let Stmt::Assign(_, r) = &mut s[i] {
                        *r = Rvalue::Ref(Place::local(t), false);
                    }
                    s.insert(i, Stmt::Assign(Place::local(t), copy));
                    i += 1;
                }
            }
            i += 1;
        }
    }
}

/// Removes the unwind edges of everything that can't panic.
fn no_unwind(m: &Module, f: &mut Func) {
    for b in 0..f.blocks.len() {
        if !m.can_panic(f, &f.blocks[b].term) {
            if let Some(u) = unwind_slot(&mut f.blocks[b].term) {
                *u = None;
            }
        }
    }
}

pub(crate) fn unwind_slot(t: &mut Terminator) -> Option<&mut Option<BlockId>> {
    match t {
        Terminator::Call { unwind, .. }
        | Terminator::Drop { unwind, .. }
        | Terminator::Panic { unwind, .. } => Some(unwind),
        _ => None,
    }
}

fn drop_local(t: &Terminator) -> Option<(LocalId, BlockId)> {
    match t {
        Terminator::Drop {
            place,
            flag: None,
            target,
            ..
        } => place.as_local().map(|l| (l, *target)),
        _ => None,
    }
}

/// The locals that matter for drop elaboration: those dropped as a whole. The
/// analysis only tracks these, because long functions have far more locals than
/// owners, and about as many blocks as lines.
fn dropped(f: &Func) -> Slots {
    let mut want = vec![false; f.locals.len()];
    for b in &f.blocks {
        if let Some((l, _)) = drop_local(&b.term) {
            want[l.ix()] = true;
        }
    }
    pay(1 + f.blocks.len() / 8);
    Slots::some(f.locals.len(), |l| want[l.ix()])
}

/// Removes drops of values that are definitely gone. An edge on which the value is
/// gone skips the drop it leads to.
fn drops(f: &mut Func) {
    let n = f.blocks.len();
    // We only remove drops here and never add any, so the set of locals stays the same.
    let slots = dropped(f);
    let at = |l: LocalId| slots.of(l).expect("a dropped local is followed");
    for _round in 0..64 {
        let ins = analyze_some(f, &slots);
        let mut changed = false;
        for b in 0..n {
            let Some(e) = &ins[b] else {
                continue;
            };
            if let Some((l, target)) = drop_local(&f.blocks[b].term) {
                if before_term_in(f, b, e, l, at(l)) == UNINIT {
                    f.blocks[b].term = Terminator::Goto(target);
                    changed = true;
                    continue;
                }
            }
            let es = edges(&f.blocks[b].term);
            let mut redirect = Vec::new();
            for (k, (to, unwind)) in es.iter().enumerate() {
                let tb = &f.blocks[to.ix()];
                if !no_code(&tb.stmts) {
                    continue;
                }
                let Some((l, target)) = drop_local(&tb.term) else {
                    continue;
                };
                let maybe = ins[to.ix()].as_ref().is_some_and(|s| s[at(l)] & INIT != 0);
                if !maybe {
                    continue;
                }
                let out = match edge_effect(&f.blocks[b].term, *unwind) {
                    Some((x, v)) if x == l => v,
                    _ => before_term_in(f, b, e, l, at(l)),
                };
                if out == UNINIT {
                    redirect.push((k, target));
                }
            }
            if !redirect.is_empty() {
                let mut succ = f.blocks[b].term.successors_mut();
                for (k, target) in redirect {
                    *succ[k] = target;
                }
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

/// Adds a drop flag for every owner that may be gone when it's dropped.
fn flags(f: &mut Func, bool_t: TyId) {
    let slots = dropped(f);
    let ins = analyze_some(f, &slots);
    let mut need = Vec::new();
    let mut seen = HashSet::new();
    for (b, e) in ins.iter().enumerate() {
        let Some(e) = e else {
            continue;
        };
        if let Some((l, _)) = drop_local(&f.blocks[b].term) {
            let Some(at) = slots.of(l) else { continue };
            if before_term_in(f, b, e, l, at) == INIT | UNINIT && seen.insert(l) {
                need.push(l);
            }
        }
    }
    if need.is_empty() {
        return;
    }
    // For each of them, the blocks that change or drop it.
    let mut blocks: HashMap<LocalId, Vec<usize>> = HashMap::new();
    for (b, blk) in f.blocks.iter().enumerate() {
        let mut see = |l: LocalId| {
            if seen.contains(&l) {
                let v = blocks.entry(l).or_default();
                if v.last() != Some(&b) {
                    v.push(b);
                }
            }
        };
        for s in &blk.stmts {
            match s {
                Stmt::Assign(p, r) => {
                    let gone = rvalue_operands(r).into_iter().filter_map(moved);
                    gone.chain(p.as_local()).for_each(&mut see);
                }
                Stmt::Forget(l) | Stmt::Init(l) => see(*l),
                Stmt::Line(..) | Stmt::Tidy(_) => {}
            }
        }
        term_operands(&blk.term)
            .into_iter()
            .filter_map(moved)
            .for_each(&mut see);
        edges(&blk.term)
            .into_iter()
            .filter_map(|(_, unwind)| edge_effect(&blk.term, unwind))
            .for_each(|(l, _)| see(l));
    }
    let mut first = Vec::new();
    for l in need {
        let fl = LocalId(f.locals.len() as u32);
        f.locals.push(LocalDecl {
            ty: bool_t,
            kind: LocalKind::Flag,
            name: None,
        });
        let set = |v: bool| {
            Stmt::Assign(
                Place::local(fl),
                Rvalue::Use(Operand::Const(Const::Bool(v), bool_t)),
            )
        };
        first.push(set(l.ix() >= 1 && l.ix() <= f.params));
        for b in blocks.remove(&l).unwrap_or_default() {
            let old = std::mem::take(&mut f.blocks[b].stmts);
            pay(1 + old.len() / 4);
            let mut new = Vec::with_capacity(old.len() + 1);
            for s in old {
                let v = stmt_effect_on(&s, l);
                new.push(s);
                new.extend(v.map(|v| set(v == INIT)));
            }
            f.blocks[b].stmts = new;
            if term_pre_on(&f.blocks[b].term, l).is_some() {
                f.blocks[b].stmts.push(set(false));
            }
            let nb = BlockId(f.blocks.len() as u32);
            let mut split = None;
            match &mut f.blocks[b].term {
                Terminator::Drop {
                    place, flag: fslot, ..
                } if place.as_local() == Some(l) => *fslot = Some(fl),
                Terminator::Call {
                    dest,
                    target: Some(t),
                    ..
                } if dest.as_local() == Some(l) => {
                    split = Some(*t);
                    *t = nb;
                }
                _ => {}
            }
            if let Some(old_t) = split {
                let cleanup = f.blocks[old_t.ix()].cleanup;
                f.blocks.push(Block {
                    stmts: vec![set(true)],
                    term: Terminator::Goto(old_t),
                    cleanup,
                });
            }
        }
    }
    // In reverse, the last one first.
    f.blocks[0].stmts.splice(0..0, first.into_iter().rev());
}

/// Threads empty jumps, merges straight-line blocks and removes unreachable ones.
/// Block 0 remains the entry.
pub(crate) fn simplify(f: &mut Func) {
    let n = f.blocks.len();
    // Thread `goto`s through empty blocks.
    pay(1 + n / 4);
    let mut fwd: Vec<BlockId> = (0..n as u32).map(BlockId).collect();
    for (b, blk) in f.blocks.iter().enumerate().skip(1) {
        if no_code(&blk.stmts) {
            if let Terminator::Goto(t) = blk.term {
                fwd[b] = t;
            }
        }
    }
    let resolve = |mut b: BlockId, fwd: &[BlockId]| {
        let mut steps = 0;
        while fwd[b.ix()] != b && steps < n {
            b = fwd[b.ix()];
            steps += 1;
        }
        pay(steps / 8);
        b
    };
    for blk in &mut f.blocks {
        for slot in blk.term.successors_mut() {
            *slot = resolve(*slot, &fwd);
        }
    }
    // Drop unwind edges to clean-up code that does nothing.
    for b in 0..n {
        let Some(Some(u)) = unwind_slot(&mut f.blocks[b].term).map(|u| *u) else {
            continue;
        };
        let ub = &f.blocks[u.ix()];
        if no_code(&ub.stmts) && matches!(ub.term, Terminator::Resume) {
            if let Some(slot) = unwind_slot(&mut f.blocks[b].term) {
                *slot = None;
            }
        }
    }
    // Merge a block into its only predecessor if that jumps to it.
    let reach = reachable(f);
    let mut preds = vec![0usize; n];
    for (blk, &r) in f.blocks.iter().zip(&reach) {
        if r {
            for s in blk.term.successors() {
                preds[s.ix()] += 1;
            }
        }
    }
    // `reach` is indexed by block; merging doesn't renumber any.
    for (b, &r) in reach.iter().enumerate() {
        if !r {
            continue;
        }
        while let Terminator::Goto(t) = f.blocks[b].term {
            if t.ix() == 0
                || t.ix() == b
                || preds[t.ix()] != 1
                || f.blocks[t.ix()].cleanup != f.blocks[b].cleanup
            {
                break;
            }
            let tb = std::mem::replace(
                &mut f.blocks[t.ix()],
                Block {
                    stmts: Vec::new(),
                    term: Terminator::Unreachable,
                    cleanup: false,
                },
            );
            f.blocks[b].stmts.extend(tb.stmts);
            f.blocks[b].term = tb.term;
        }
    }
    // Remove unreachable blocks and renumber the rest in order.
    let reach = reachable(f);
    let mut map = vec![None; f.blocks.len()];
    let mut next = 0u32;
    for (b, r) in reach.iter().enumerate() {
        if *r {
            map[b] = Some(BlockId(next));
            next += 1;
        }
    }
    let old = std::mem::take(&mut f.blocks);
    for (b, mut blk) in old.into_iter().enumerate() {
        if map[b].is_none() {
            continue;
        }
        // If there are several line marks in a row, only the last one matters.
        blk.stmts.dedup_by(|s, before| {
            let marks = matches!((&s, &before), (Stmt::Line(..), Stmt::Line(..)));
            if marks {
                std::mem::swap(s, before);
            }
            marks
        });
        for s in blk.term.successors_mut() {
            *s = map[s.ix()].expect("successor of a reached block is reached");
        }
        f.blocks.push(blk);
    }
}

/// Whether there's nothing but line marks before the terminator.
fn no_code(stmts: &[Stmt]) -> bool {
    stmts.iter().all(|s| matches!(s, Stmt::Line(..)))
}

fn reachable(f: &Func) -> Vec<bool> {
    let mut seen = vec![false; f.blocks.len()];
    let mut work = vec![0usize];
    seen[0] = true;
    while let Some(b) = work.pop() {
        for s in f.blocks[b].term.successors() {
            if !seen[s.ix()] {
                seen[s.ix()] = true;
                work.push(s.ix());
            }
        }
    }
    seen
}
