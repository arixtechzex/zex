//! Initialization dataflow: for each local and program point, whether it may hold
//! a value (`INIT`) and whether it may not (`UNINIT`). Used by both drop
//! elaboration and the verifier.

use crate::ir::*;
use crate::pay;
use std::rc::Rc;

pub const INIT: u8 = 1;
pub const UNINIT: u8 = 2;

/// The state of all locals, with two bits each.
///
/// The bits are stored in pages, which copies of a state share until one of them modifies
/// a page. A long function has one state per block and as many locals as blocks, so with
/// full copies time and memory would be quadratic in its length. There are about as many
/// words in a page as there are pages, which makes a copy that changes only a few locals
/// cost about the square root of the number of locals.
/// root of the number of locals.
#[derive(Clone)]
pub struct State {
    pages: Vec<Rc<Vec<u64>>>,
    len: usize,
    /// Number of words in a page.
    page: usize,
    /// For each of our pages, the page of another state that `join` last merged
    /// into it, as long as ours has only grown since. Merging that page again
    /// would be a no-op. This helps blocks where many paths meet, like the
    /// clean-up after every panic of a long function: they look at a page once
    /// each time it changes, not once per path. We hold on to the page so that its
    /// address can't be reused.
    took: Vec<Option<Rc<Vec<u64>>>>,
}

impl PartialEq for State {
    fn eq(&self, o: &State) -> bool {
        self.len == o.len && (0..self.len.div_ceil(32)).all(|i| self.word(i) == o.word(i))
    }
}

impl State {
    pub fn new(len: usize) -> State {
        let words = len.div_ceil(32);
        let page = words.isqrt().max(8);
        let pages = (0..words.div_ceil(page))
            .map(|i| Rc::new(vec![0; page.min(words - i * page)]))
            .collect();
        let took = vec![None; words.div_ceil(page)];
        State {
            pages,
            len,
            page,
            took,
        }
    }
    fn word(&self, i: usize) -> u64 {
        self.pages[i / self.page][i % self.page]
    }
    fn word_mut(&mut self, i: usize) -> &mut u64 {
        self.took[i / self.page] = None;
        let p = &mut self.pages[i / self.page];
        if Rc::strong_count(p) > 1 {
            pay(1 + self.page / 16);
        }
        &mut Rc::make_mut(p)[i % self.page]
    }
    pub fn set(&mut self, i: usize, v: u8) {
        let at = i % 32 * 2;
        if self.word(i / 32) >> at & 3 == u64::from(v) {
            return;
        }
        let w = self.word_mut(i / 32);
        *w = *w & !(3 << at) | u64::from(v) << at;
    }
    pub fn get(&self, i: usize) -> Option<u8> {
        (i < self.len).then(|| self[i])
    }
    /// Extends the state to `len` locals, with the new ones set to `v`.
    pub fn grow(&mut self, len: usize, v: u8) {
        if len <= self.len {
            return;
        }
        pay(1 + len / 1024);
        let words = len.div_ceil(32);
        let mut have: usize = self.pages.iter().map(|p| p.len()).sum();
        while have < words {
            match self.pages.last_mut() {
                Some(p) if p.len() < self.page => {
                    let more = (self.page - p.len()).min(words - have);
                    if let Some(t) = self.took.last_mut() {
                        *t = None;
                    }
                    let p = Rc::make_mut(p);
                    p.resize(p.len() + more, 0);
                    have += more;
                }
                _ => {
                    let more = self.page.min(words - have);
                    self.pages.push(Rc::new(vec![0; more]));
                    self.took.push(None);
                    have += more;
                }
            }
        }
        let old = self.len;
        self.len = len;
        for i in old..len {
            self.set(i, v);
        }
    }

    /// Merges `o` into this state. Returns whether anything changed.
    pub fn join(&mut self, o: &State) -> bool {
        if self.page != o.page {
            // Created for different numbers of locals, so compare word by word.
            let n = self.len.div_ceil(32).min(o.len.div_ceil(32));
            pay(1 + n / 16);
            let mut new = false;
            for i in 0..n {
                let y = o.word(i);
                if y & !self.word(i) != 0 {
                    *self.word_mut(i) |= y;
                    new = true;
                }
            }
            return new;
        }
        pay(1 + self.pages.len() / 8);
        let mut new = false;
        for ((x, y), took) in self.pages.iter_mut().zip(&o.pages).zip(&mut self.took) {
            if Rc::ptr_eq(x, y) || took.as_ref().is_some_and(|t| Rc::ptr_eq(t, y)) {
                continue;
            }
            pay(1 + self.page / 16);
            if !x.iter().zip(y.iter()).all(|(a, b)| b & !a == 0) {
                new = true;
                for (a, b) in Rc::make_mut(x).iter_mut().zip(y.iter()) {
                    *a |= b;
                }
            }
            *took = Some(y.clone());
        }
        new
    }

    /// The cost of a copy, which shares the pages.
    pub fn size(&self) -> usize {
        self.pages.len()
    }

    /// The bits of locals `32 * w` to `32 * w + 31`, two for each.
    /// Zero past the end.
    pub fn word_of(&self, w: usize) -> u64 {
        match self.pages.get(w / self.page) {
            Some(p) => p.get(w % self.page).copied().unwrap_or(0),
            None => 0,
        }
    }
}

impl std::ops::Index<usize> for State {
    type Output = u8;
    fn index(&self, i: usize) -> &u8 {
        &[0, 1, 2, 3][(self.word(i / 32) >> (i % 32 * 2) & 3) as usize]
    }
}

/// Outgoing edges of a terminator, each with whether it's the unwind edge.
pub fn edges(t: &Terminator) -> Vec<(BlockId, bool)> {
    match t {
        Terminator::Call { target, unwind, .. } => target
            .iter()
            .map(|b| (*b, false))
            .chain(unwind.iter().map(|b| (*b, true)))
            .collect(),
        Terminator::Drop { target, unwind, .. } => std::iter::once((*target, false))
            .chain(unwind.iter().map(|b| (*b, true)))
            .collect(),
        Terminator::Panic { unwind, .. } => unwind.iter().map(|b| (*b, true)).collect(),
        t => t.successors().into_iter().map(|b| (b, false)).collect(),
    }
}

pub fn rvalue_operands(r: &Rvalue) -> Vec<&Operand> {
    match r {
        Rvalue::Use(o) | Rvalue::UnOp(_, o) | Rvalue::Cast(o, _) | Rvalue::MakeDyn(o, _) => {
            vec![o]
        }
        Rvalue::BinOp(_, a, b)
        | Rvalue::CheckedBinOp(_, a, b)
        | Rvalue::MakeFn(a, b, _)
        | Rvalue::BoxNew(a, b)
        | Rvalue::SharedNew(a, b) => {
            vec![a, b]
        }
        Rvalue::Aggregate(_, os) => os.iter().collect(),
        Rvalue::Retain(_)
        | Rvalue::Ref(..)
        | Rvalue::Discriminant(_)
        | Rvalue::Len(_)
        | Rvalue::DynIs(..)
        | Rvalue::DynData(..) => Vec::new(),
    }
}

/// Places that an rvalue reads directly, not through an operand.
pub fn rvalue_places(r: &Rvalue) -> Vec<&Place> {
    match r {
        Rvalue::Retain(p)
        | Rvalue::Ref(p, _)
        | Rvalue::Discriminant(p)
        | Rvalue::Len(p)
        | Rvalue::DynIs(p, _)
        | Rvalue::DynData(p, _) => vec![p],
        // Listed one by one so that a new variant with a place can't be forgotten.
        Rvalue::Use(_)
        | Rvalue::BinOp(..)
        | Rvalue::CheckedBinOp(..)
        | Rvalue::UnOp(..)
        | Rvalue::Cast(..)
        | Rvalue::Aggregate(..)
        | Rvalue::BoxNew(..)
        | Rvalue::MakeDyn(..)
        | Rvalue::MakeFn(..)
        | Rvalue::SharedNew(..) => Vec::new(),
    }
}

pub fn term_operands(t: &Terminator) -> Vec<&Operand> {
    match t {
        Terminator::Branch(o, ..) | Terminator::Switch(o, ..) => vec![o],
        Terminator::Call { args, .. } => args.iter().collect(),
        Terminator::Panic { msg, .. } => vec![msg],
        Terminator::Goto(_)
        | Terminator::Drop { .. }
        | Terminator::Return
        | Terminator::Resume
        | Terminator::Unreachable => Vec::new(),
    }
}

/// The place that a terminator fills or drops, which isn't an operand.
pub fn term_place(t: &Terminator) -> Option<&Place> {
    match t {
        Terminator::Call { dest, .. } => Some(dest),
        Terminator::Drop { place, .. } => Some(place),
        Terminator::Goto(_)
        | Terminator::Branch(..)
        | Terminator::Switch(..)
        | Terminator::Return
        | Terminator::Panic { .. }
        | Terminator::Resume
        | Terminator::Unreachable => None,
    }
}

/// The local emptied by a move out of it.
pub fn moved(o: &Operand) -> Option<LocalId> {
    match o {
        Operand::Move(p) => p.as_local(),
        _ => None,
    }
}

pub fn stmt_effect(s: &Stmt, st: &mut State) {
    match s {
        Stmt::Assign(p, r) => {
            for o in rvalue_operands(r) {
                if let Some(l) = moved(o) {
                    st.set(l.ix(), UNINIT);
                }
            }
            if let Some(l) = p.as_local() {
                st.set(l.ix(), INIT);
            }
        }
        Stmt::Forget(l) => st.set(l.ix(), UNINIT),
        Stmt::Init(l) => st.set(l.ix(), INIT),
        Stmt::Line(..) | Stmt::Tidy(_) => {}
    }
}

/// Effect of a statement on just the local `l`.
pub fn stmt_effect_on(s: &Stmt, l: LocalId) -> Option<u8> {
    match s {
        Stmt::Assign(p, _) if p.as_local() == Some(l) => Some(INIT),
        Stmt::Assign(_, r) => {
            let gone = rvalue_operands(r).into_iter().any(|o| moved(o) == Some(l));
            gone.then_some(UNINIT)
        }
        Stmt::Forget(x) => (*x == l).then_some(UNINIT),
        Stmt::Init(x) => (*x == l).then_some(INIT),
        Stmt::Line(..) | Stmt::Tidy(_) => None,
    }
}

/// Effect of a terminator before control leaves the block.
pub fn term_pre(t: &Terminator, st: &mut State) {
    for o in term_operands(t) {
        if let Some(l) = moved(o) {
            st.set(l.ix(), UNINIT);
        }
    }
}

/// Same for just the local `l`.
pub fn term_pre_on(t: &Terminator, l: LocalId) -> Option<u8> {
    let gone = term_operands(t).into_iter().any(|o| moved(o) == Some(l));
    gone.then_some(UNINIT)
}

/// Effect of taking one of the terminator's edges.
pub fn term_edge(t: &Terminator, unwind: bool, st: &mut State) {
    if let Some((l, v)) = edge_effect(t, unwind) {
        st.set(l.ix(), v);
    }
}

/// The local that changes on an edge of a terminator, and its new state.
pub fn edge_effect(t: &Terminator, unwind: bool) -> Option<(LocalId, u8)> {
    match t {
        Terminator::Call { dest, .. } if !unwind => Some((dest.as_local()?, INIT)),
        Terminator::Drop { place, .. } => Some((place.as_local()?, UNINIT)),
        _ => None,
    }
}

/// State at function entry, where only the parameters hold values.
pub fn entry(f: &Func) -> State {
    let mut st = State::new(f.locals.len());
    for i in 0..f.locals.len() {
        let there = i >= 1 && i <= f.params;
        st.set(i, if there { INIT } else { UNINIT });
    }
    st
}

/// State at the start of every block, or `None` if it's unreachable.
pub fn analyze(f: &Func) -> Vec<Option<State>> {
    analyze_some(f, &Slots::all(f.locals.len()))
}

/// Which locals an analysis tracks, and their positions in its states. Locals don't
/// affect each other's state, so an analysis that only needs a few of them doesn't
/// have to carry all of them through every block.
pub struct Slots {
    of: Vec<u32>,
    len: usize,
}

impl Slots {
    const NONE: u32 = u32::MAX;

    pub fn all(n: usize) -> Slots {
        Slots {
            of: (0..n as u32).collect(),
            len: n,
        }
    }

    /// The locals for which `want` returns true.
    pub fn some(n: usize, want: impl Fn(LocalId) -> bool) -> Slots {
        let mut len = 0;
        let of = (0..n as u32)
            .map(|i| match want(LocalId(i)) {
                true => {
                    len += 1;
                    len as u32 - 1
                }
                false => Self::NONE,
            })
            .collect();
        Slots { of, len }
    }

    /// Position of local `l` in a state, if it's tracked.
    pub fn of(&self, l: LocalId) -> Option<usize> {
        self.of
            .get(l.ix())
            .filter(|s| **s != Self::NONE)
            .map(|s| *s as usize)
    }

    /// Number of tracked locals.
    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Tracks another local, appended to the states. It was created after the analysis
    /// and holds nothing at function entry.
    pub fn push(&mut self, l: LocalId) {
        if self.of.len() <= l.ix() {
            self.of.resize(l.ix() + 1, Self::NONE);
        }
        if self.of[l.ix()] == Self::NONE {
            self.of[l.ix()] = self.len as u32;
            self.len += 1;
        }
    }

    pub fn set(&self, st: &mut State, l: LocalId, v: u8) {
        if let Some(i) = self.of(l) {
            st.set(i, v);
        }
    }
}

/// Like `analyze`, but only for the locals in `slots`. In the states, local `l`
/// is at `slots.of(l)`.
pub fn analyze_some(f: &Func, slots: &Slots) -> Vec<Option<State>> {
    let n = f.blocks.len();
    let mut ins: Vec<Option<State>> = vec![None; n];
    if n == 0 {
        return ins;
    }
    let mut first = State::new(slots.len);
    let size = first.size();
    for i in 0..f.locals.len() {
        let there = i >= 1 && i <= f.params;
        slots.set(
            &mut first,
            LocalId(i as u32),
            if there { INIT } else { UNINIT },
        );
    }
    ins[0] = Some(first);
    let order = crate::range::order(n, |b| edges(&f.blocks[b].term));
    let mut at = vec![0; n];
    for (i, b) in order.iter().enumerate() {
        at[*b] = i;
    }
    let mut work = std::collections::BTreeSet::from([0usize]);
    let mut queued = vec![false; n];
    queued[0] = true;
    while let Some(i) = work.pop_first() {
        let b = order[i];
        queued[b] = false;
        let Some(mut st) = ins[b].clone() else {
            continue;
        };
        let blk = &f.blocks[b];
        pay(1 + blk.stmts.len() / 4 + size / 8);
        for s in &blk.stmts {
            stmt_effect_in(s, &mut st, slots);
        }
        term_pre_in(&blk.term, &mut st, slots);
        for (to, unwind) in edges(&blk.term) {
            pay(1 + size / 8);
            let mut out = st.clone();
            if let Some((l, v)) = edge_effect(&blk.term, unwind) {
                slots.set(&mut out, l, v);
            }
            let changed = match &mut ins[to.ix()] {
                Some(cur) => cur.join(&out),
                slot @ None => {
                    pay(1);
                    *slot = Some(out);
                    true
                }
            };
            if changed && !queued[to.ix()] {
                queued[to.ix()] = true;
                work.insert(at[to.ix()]);
            }
        }
    }
    ins
}

/// `stmt_effect` for states from `analyze_some`.
pub fn stmt_effect_in(s: &Stmt, st: &mut State, slots: &Slots) {
    match s {
        Stmt::Assign(p, r) => {
            for o in rvalue_operands(r) {
                if let Some(l) = moved(o) {
                    slots.set(st, l, UNINIT);
                }
            }
            if let Some(l) = p.as_local() {
                slots.set(st, l, INIT);
            }
        }
        Stmt::Forget(l) => slots.set(st, *l, UNINIT),
        Stmt::Init(l) => slots.set(st, *l, INIT),
        Stmt::Line(..) | Stmt::Tidy(_) => {}
    }
}

/// `term_pre` for states from `analyze_some`.
pub fn term_pre_in(t: &Terminator, st: &mut State, slots: &Slots) {
    for o in term_operands(t) {
        if let Some(l) = moved(o) {
            slots.set(st, l, UNINIT);
        }
    }
}

/// State right before the terminator of block `b`, given the block's entry state
/// from `analyze_some`.
pub fn before_term_some(f: &Func, b: usize, entry: &State, slots: &Slots) -> State {
    pay(1 + f.blocks[b].stmts.len() / 4 + slots.len() / 1024);
    let mut st = entry.clone();
    for s in &f.blocks[b].stmts {
        stmt_effect_in(s, &mut st, slots);
    }
    term_pre_in(&f.blocks[b].term, &mut st, slots);
    st
}

/// `term_edge` for states from `analyze_some`.
pub fn term_edge_in(t: &Terminator, unwind: bool, st: &mut State, slots: &Slots) {
    if let Some((l, v)) = edge_effect(t, unwind) {
        slots.set(st, l, v);
    }
}

/// State of just the local `l` at that point.
pub fn before_term_on(f: &Func, b: usize, entry: &State, l: LocalId) -> u8 {
    before_term_in(f, b, entry, l, l.ix())
}

/// Same with an `entry` from `analyze_some`, where `l` is at position `at`.
pub fn before_term_in(f: &Func, b: usize, entry: &State, l: LocalId, at: usize) -> u8 {
    let blk = &f.blocks[b];
    pay(1 + blk.stmts.len() / 8);
    term_pre_on(&blk.term, l)
        .or_else(|| blk.stmts.iter().rev().find_map(|s| stmt_effect_on(s, l)))
        .unwrap_or(entry[at])
}
