//! Removes repeated bounds checks of the same element.
//!
//! Code like `bodies[i].x - bodies[j].x` mentions `bodies[i]` over and over, and
//! lowering checks the index every time. If nothing in between can change the
//! list or the index, the first check covers all the others: we remove those, and
//! every use reaches the element through a single pointer. The C compiler can't
//! do this for us, because as far as it knows, a store to an element might
//! overwrite the length.

use std::collections::{HashMap, HashSet};

use crate::elab;
use crate::inline::unused;
use crate::ir::*;
use crate::pay;
use crate::region::{each_place, term_places};

pub fn again(m: &mut Module) {
    for i in 0..m.funcs.len() {
        if m.funcs[i].blocks.len() < 3 {
            continue;
        }
        m.at(i);
        pay(2 * m.funcs[i].weight());
        let mut f = m.funcs[i].clone();
        let mut changed = false;
        // For `grid[y][x]`, first the row, then the element in it.
        for _ in 0..4 {
            if !round(m, &mut f) {
                break;
            }
            changed = true;
            elab::simplify(&mut f);
            unused(&mut f);
        }
        if changed {
            m.funcs[i] = f;
        }
    }
}

/// An index check at the end of a block.
#[derive(Clone)]
struct Site {
    block: usize,
    /// The list or array.
    of: Place,
    /// What the index was copied from
    at: Operand,
    /// The local holding the checked index
    ix: LocalId,
    ok: usize,
}

type Bits = Vec<u64>;

/// Limit on checks times blocks, per function.
const MOST_BITS: usize = 1 << 22;

/// The function being processed, its checks, and whether it mentions a `static
/// var`. Functions it calls may change those as well.
struct Cx<'a> {
    m: &'a Module,
    f: &'a Func,
    sites: &'a [Site],
    statics: bool,
}

fn has(b: &Bits, i: usize) -> bool {
    b[i / 64] >> (i % 64) & 1 == 1
}

fn round(m: &mut Module, f: &mut Func) -> bool {
    let sites = sites(m, f);
    if sites.len() < 2 {
        return false;
    }
    // The dataflow state has one bit per check and block, so a
    // straight-line function with thousands of statements would take
    // quadratic time. Beyond the limit we keep all the checks: the code is
    // still correct, just slower.
    if sites.len().saturating_mul(f.blocks.len()) > MOST_BITS {
        return false;
    }
    pay(3 * f.weight() + sites.len() * (1 + sites.len() / 8));
    let old = f.clone();
    let cx = &Cx {
        m,
        f: &old,
        sites: &sites,
        statics: names_static(m, f),
    };
    let state = available(cx);
    // For each check, the first equivalent one.
    let mut first: Vec<usize> = (0..sites.len()).collect();
    for (t, b) in sites.iter().enumerate() {
        let Some(st) = &state[b.block] else { continue };
        let mut st = st.clone();
        block_effect(cx, b.block, &mut st);
        let same = |s: &usize| *s != t && sites[*s].of == b.of && sites[*s].at == b.at;
        if let Some(s) = (0..sites.len()).filter(same).find(|s| has(&st, *s)) {
            first[t] = s;
        }
    }
    // Follow the chain to the check that has no earlier one.
    for t in 0..first.len() {
        let mut s = t;
        for _ in 0..first.len() {
            if first[s] == s {
                break;
            }
            s = first[s];
        }
        if first[s] != s {
            return false;
        }
        first[t] = s;
    }
    let lead: HashSet<usize> = (0..first.len())
        .filter(|&t| first[t] != t)
        .map(|t| first[t])
        .collect();
    if lead.is_empty() {
        return false;
    }
    // For the index local of each check, the first equivalent check.
    let by_ix: HashMap<LocalId, usize> = sites
        .iter()
        .enumerate()
        .filter(|(t, _)| lead.contains(&first[*t]))
        .map(|(t, s)| (s.ix, first[t]))
        .collect();
    let base = f.locals.len() as u32;
    let mut ptr: HashMap<usize, LocalId> = HashMap::new();
    let mut lead: Vec<usize> = lead.into_iter().collect();
    lead.sort();
    for (n, s) in lead.iter().enumerate() {
        ptr.insert(*s, LocalId(base + n as u32));
    }
    let mut writes: HashSet<usize> = HashSet::new();
    // `state` is indexed by the blocks of `old`, a copy of `f`.
    for (b, st) in state.iter().enumerate() {
        let Some(st) = st else { continue };
        pay(1 + st.len() / 8);
        let mut st = st.clone();
        let mut blk = f.blocks[b].clone();
        let mut swap = |p: &mut Place, st: &Bits, write: bool| {
            for (k, x) in p.proj.iter().enumerate() {
                let Proj::Index(l) = x else { continue };
                let Some(&s) = by_ix.get(l) else { continue };
                let of = &sites[s].of;
                if has(st, s) && p.root == of.root && p.proj[..k] == of.proj[..] {
                    if write {
                        writes.insert(s);
                    }
                    let mut proj = vec![Proj::Deref];
                    proj.extend(p.proj[k + 1..].iter().cloned());
                    *p = Place {
                        root: Root::Local(ptr[&s]),
                        proj,
                    };
                    return;
                }
            }
        };
        for (k, s) in blk.stmts.iter_mut().enumerate() {
            if let Stmt::Assign(dest, r) = s {
                swap(dest, &st, true);
                let write = matches!(r, Rvalue::Ref(_, true));
                for o in r.operands_mut() {
                    if let Operand::Move(p) = o {
                        swap(p, &st, true);
                    }
                }
                each_place(s, &mut |p| swap(p, &st, write));
            }
            effect(cx, &old.blocks[b].stmts[k], &mut st);
        }
        match &mut blk.term {
            Terminator::Drop { place, .. } => swap(place, &st, true),
            Terminator::Call { args, dest, .. } => {
                for a in args {
                    match a {
                        Operand::Move(p) => swap(p, &st, true),
                        Operand::Copy(p) => swap(p, &st, false),
                        Operand::Const(..) => {}
                    }
                }
                // The call happens before its result is stored.
                let mut after = st.clone();
                term_effect(cx, b, &mut after);
                swap(dest, &after, true);
            }
            t => term_places(t, &mut |p| swap(p, &st, false)),
        }
        f.blocks[b] = blk;
    }
    for (t, s) in sites.iter().enumerate() {
        if first[t] != t {
            f.blocks[s.block].term = Terminator::Goto(BlockId(s.ok as u32));
        }
    }
    for s in &lead {
        let site = &sites[*s];
        let elem = site.of.with(Proj::Index(site.ix));
        let t = m.place_ty(f, &elem).unwrap_or(TyId(0));
        let write = writes.contains(s);
        let ty = m.intern(Ty::Ptr(t, write));
        f.locals.push(LocalDecl {
            ty,
            kind: LocalKind::Plain,
            name: None,
        });
        let take = Stmt::Assign(Place::local(ptr[s]), Rvalue::Ref(elem, write));
        f.blocks[site.ok].stmts.insert(0, take);
    }
    true
}

/// All index checks that occur more than once.
fn sites(m: &Module, f: &Func) -> Vec<Site> {
    let mut preds = vec![0usize; f.blocks.len()];
    let mut taken: HashSet<LocalId> = HashSet::new();
    let mut defs = vec![0usize; f.locals.len()];
    for b in &f.blocks {
        for s in b.term.successors() {
            preds[s.ix()] += 1;
        }
        for s in &b.stmts {
            match s {
                Stmt::Assign(p, r) => {
                    if let Some(l) = p.as_local() {
                        defs[l.ix()] += 1;
                    }
                    if let Rvalue::Ref(q, true) = r {
                        if let (Root::Local(l), false) = (q.root, q.proj.contains(&Proj::Deref)) {
                            taken.insert(l);
                        }
                    }
                }
                Stmt::Init(l) => {
                    taken.insert(*l);
                }
                _ => {}
            }
        }
        if let Terminator::Call { dest, .. } = &b.term {
            if let Some(l) = dest.as_local() {
                defs[l.ix()] += 1;
            }
        }
    }
    let mut all = Vec::new();
    for (b, blk) in f.blocks.iter().enumerate() {
        let Terminator::Branch(Operand::Copy(c), _, ok) = &blk.term else {
            continue;
        };
        if blk.cleanup || preds[ok.ix()] != 1 {
            continue;
        }
        let def = |l: Option<LocalId>| {
            let l = l.filter(|l| defs[l.ix()] == 1)?;
            blk.stmts.iter().rev().find_map(|s| match s {
                Stmt::Assign(p, r) if p.as_local() == Some(l) => Some(r),
                _ => None,
            })
        };
        let number = |o: &Operand| match def(copied(o)) {
            Some(Rvalue::Cast(Operand::Copy(p), t)) if *m.ty(*t) == Ty::Int(IntK::U64) => {
                p.as_local()
            }
            _ => None,
        };
        let Some(Rvalue::BinOp(BinOp::Ge, x, n)) = def(c.as_local()) else {
            continue;
        };
        let (Some(ix), Some(n)) = (number(x), number(n)) else {
            continue;
        };
        let (Some(Rvalue::Use(at)), Some(Rvalue::Len(of))) = (def(Some(ix)), def(Some(n))) else {
            continue;
        };
        let named = match at {
            Operand::Copy(p) => p.as_local().is_some_and(|l| !taken.contains(&l)),
            Operand::Move(_) => false,
            Operand::Const(..) => true,
        };
        let elem = of.with(Proj::Index(ix));
        let list = m
            .place_ty(f, of)
            .is_ok_and(|t| matches!(m.ty(t), Ty::List(_) | Ty::Array(..)));
        let fixed = of
            .proj
            .iter()
            .all(|p| !matches!(p, Proj::Index(l) if taken.contains(l) || defs[l.ix()] != 1));
        if named && list && fixed && !m.misaligned(&f.locals, &elem) {
            all.push(Site {
                block: b,
                of: of.clone(),
                at: at.clone(),
                ix,
                ok: ok.ix(),
            });
        }
    }
    let mut times: HashMap<String, usize> = HashMap::new();
    let key = |s: &Site| format!("{:?} {:?}", s.of, s.at);
    for s in &all {
        *times.entry(key(s)).or_default() += 1;
    }
    all.retain(|s| times[&key(s)] > 1);
    all
}

fn copied(o: &Operand) -> Option<LocalId> {
    match o {
        Operand::Copy(p) => p.as_local(),
        _ => None,
    }
}

/// The checks that hold at the start of each block, along every path to it.
fn available(cx: &Cx) -> Vec<Option<Bits>> {
    let (f, sites) = (cx.f, cx.sites);
    let words = sites.len().div_ceil(64);
    let mut state: Vec<Option<Bits>> = vec![None; f.blocks.len()];
    state[0] = Some(vec![0; words]);
    let mut work = vec![0usize];
    while let Some(b) = work.pop() {
        pay(1 + f.blocks[b].stmts.len() / 4);
        let mut st = state[b].clone().unwrap_or_else(|| vec![0; words]);
        block_effect(cx, b, &mut st);
        term_effect(cx, b, &mut st);
        for s in f.blocks[b].term.successors() {
            let mut out = st.clone();
            pay(1 + sites.len() / 8);
            for (i, x) in sites.iter().enumerate() {
                if x.block == b && x.ok == s.ix() {
                    out[i / 64] |= 1 << (i % 64);
                }
            }
            let new = match &state[s.ix()] {
                None => out,
                Some(old) => old.iter().zip(&out).map(|(a, b)| a & b).collect(),
            };
            if state[s.ix()].as_ref() != Some(&new) {
                state[s.ix()] = Some(new);
                work.push(s.ix());
            }
        }
    }
    state
}

fn block_effect(cx: &Cx, b: usize, st: &mut Bits) {
    for s in &cx.f.blocks[b].stmts {
        effect(cx, s, st);
    }
}

/// Removes the checks that a statement may invalidate.
fn effect(cx: &Cx, s: &Stmt, st: &mut Bits) {
    if st.iter().all(|w| *w == 0) {
        return;
    }
    match s {
        Stmt::Assign(dest, r) => {
            for o in crate::flow::rvalue_operands(r) {
                if let Operand::Move(p) = o {
                    change(cx, p, st);
                }
            }
            change(cx, dest, st);
        }
        Stmt::Forget(_) | Stmt::Init(_) => st.fill(0),
        Stmt::Line(..) | Stmt::Tidy(_) => {}
    }
}

fn term_effect(cx: &Cx, b: usize, st: &mut Bits) {
    if st.iter().all(|w| *w == 0) {
        return;
    }
    match &cx.f.blocks[b].term {
        Terminator::Call {
            callee, args, dest, ..
        } => {
            let shared = cx.statics && matches!(callee, Callee::Func(_));
            if shared || !harmless(cx.m, cx.f, callee, args) {
                st.fill(0);
                return;
            }
            change(cx, dest, st);
        }
        Terminator::Drop { .. } => st.fill(0),
        _ => {}
    }
}

/// Operations that only compute something.
const NUMBERS: &[&str] = &[
    "bits.",
    "char.",
    "count.",
    "duration.",
    "float.",
    "hash.",
    "int.",
    "math.",
    "range.",
    "size.",
];

/// Whether a call can't modify any list or index of the caller.
fn harmless(m: &Module, f: &Func, callee: &Callee, args: &[Operand]) -> bool {
    match callee {
        Callee::Intrinsic(n, _) => {
            NUMBERS.iter().any(|g| n.starts_with(g))
                || matches!(
                    &n[..],
                    "str.len" | "str.eq" | "str.ptr" | "str.block" | "bytes.len"
                )
                || matches!(
                    &n[..],
                    "bytes.ptr" | "array.len" | "ptr.offset" | "ptr.within" | "ptr.read"
                )
        }
        Callee::Func(_) => args.iter().all(|a| match a {
            Operand::Const(..) => true,
            Operand::Move(_) => false,
            Operand::Copy(p) => m.place_ty(f, p).is_ok_and(|t| match m.ty(t) {
                Ty::Ptr(x, false) => flat(m, *x, true, &mut HashSet::new()),
                _ => flat(m, t, false, &mut HashSet::new()),
            }),
        }),
        _ => false,
    }
}

/// Whether the function mentions a `static var`, which others can change too.
fn names_static(m: &Module, f: &Func) -> bool {
    let mut f = f.clone();
    let mut found = false;
    let mut see = |p: &mut Place| {
        found |= matches!(p.root, Root::Global(g) if m.globals[g.ix()].mutable);
    };
    for b in &mut f.blocks {
        for s in &mut b.stmts {
            each_place(s, &mut see);
        }
        term_places(&mut b.term, &mut see);
    }
    found
}

/// Whether values of the type contain no pointers to anything mutable: numbers,
/// strings and aggregates of them. With `lists`, collections of them count as well.
fn flat(m: &Module, t: TyId, lists: bool, seen: &mut HashSet<TyId>) -> bool {
    if !seen.insert(t) {
        return true;
    }
    let mut all = |ts: &[TyId]| ts.iter().all(|t| flat(m, *t, lists, seen));
    match m.ty(t) {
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
        | Ty::Size => true,
        Ty::Tuple(ts) => all(ts),
        Ty::Opt(a) | Ty::Range(a) | Ty::Array(a, _) => all(&[*a]),
        Ty::Res(a, b) => all(&[*a, *b]),
        Ty::List(a) | Ty::Set(a) => lists && all(&[*a]),
        Ty::Map(a, b) => lists && all(&[*a, *b]),
        Ty::Adt(a) => match &m.adts[a.ix()].kind {
            AdtKind::Record(fs) => fs.iter().all(|x| flat(m, x.ty, lists, seen)),
            AdtKind::Choice(vs) => vs
                .iter()
                .all(|v| v.fields.iter().all(|x| flat(m, x.ty, lists, seen))),
        },
        // Pointers, or types that may have some inside.
        Ty::Shared(_)
        | Ty::Weak(_)
        | Ty::Cell(_)
        | Ty::Ptr(..)
        | Ty::Raw(_)
        | Ty::Box(_)
        | Ty::Fn(..)
        | Ty::FnPtr(..)
        | Ty::CFn(..)
        | Ty::Dyn(_)
        | Ty::Seq(..) => false,
    }
}

/// `p` is overwritten or moved from.
fn change(cx: &Cx, p: &Place, st: &mut Bits) {
    let (m, f) = (cx.m, cx.f);
    let inside = inside(m, f, p);
    let calm = !inside
        && m.place_ty(f, p)
            .is_ok_and(|t| flat(m, t, false, &mut HashSet::new()));
    let whole = p.as_local();
    pay(1 + cx.sites.len() / 8);
    for (i, s) in cx.sites.iter().enumerate() {
        if !has(st, i) {
            continue;
        }
        let named = whole.is_some_and(|l| {
            s.of.root == Root::Local(l)
                || copied(&s.at) == Some(l)
                || s.of.proj.contains(&Proj::Index(l))
        });
        let gone = if p.root == s.of.root && !inside {
            overlap(&p.proj, &s.of.proj) && !reaches_in(p, s)
        } else {
            // If nobody has a pointer to a local, a deref can't lead to it.
            !calm && (p.proj.contains(&Proj::Deref) || s.of.proj.contains(&Proj::Deref))
        };
        if named || gone {
            st[i / 64] &= !(1 << (i % 64));
        }
    }
}

/// Whether `p` is an element of the list of `s`, or inside one.
fn reaches_in(p: &Place, s: &Site) -> bool {
    let n = s.of.proj.len();
    matches!(p.proj.get(n), Some(Proj::Index(_) | Proj::ConstIndex(_)))
}

/// Whether two paths from the same root may overlap, one being a prefix of the other.
fn overlap(a: &[Proj], b: &[Proj]) -> bool {
    for (x, y) in a.iter().zip(b) {
        if let (Proj::Field(i), Proj::Field(j)) = (x, y) {
            if i != j {
                return false;
            }
        }
    }
    true
}

/// Whether `p` goes through a raw pointer, or is a field of the record that
/// implements a collection in `lib/`.
fn inside(m: &Module, f: &Func, p: &Place) -> bool {
    let mut q = Place {
        root: p.root,
        proj: Vec::new(),
    };
    for x in &p.proj {
        let at = m.place_ty(f, &q).map(|t| m.ty(t));
        match (x, at) {
            (_, Ok(Ty::Raw(_))) => return true,
            (Proj::Field(_), Ok(Ty::List(_) | Ty::Map(..) | Ty::Set(_))) => return true,
            _ => {}
        }
        q.proj.push(x.clone());
    }
    false
}
