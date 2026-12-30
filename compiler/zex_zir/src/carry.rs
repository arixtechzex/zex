//! Owners that a region may or may not take.
//!
//! When a region is outlined into a function, the code around it needs to know what
//! the region did to the owners they share. It needs that after the region, and
//! also if the function running the region panics, whether before, during or after
//! it. So any owner that a region changes is *carried*: the value lives in a plain
//! local that's reached through a pointer, and a `bool` alongside tells whether
//! it's there. Both are shared like any other local, so nothing remains unknown.

use std::collections::{BTreeMap, BTreeSet};

use zex_syntax::limits::{self, work};

use crate::flow::{self, INIT, UNINIT};
use crate::fx::*;
use crate::ir::*;
use crate::pay;
use crate::region::{block_locals, each_place};

const MAYBE: u8 = INIT | UNINIT;

struct Carried {
    of: LocalId,
    /// `&mut` to where the value is stored.
    ptr: LocalId,
    flag: LocalId,
}

impl<'a, 'p> Fx<'a, 'p> {
    /// Makes the owners that need it carried. Has to run before
    /// regions are outlined.
    pub(crate) fn carry_owners(&mut self) {
        let found = self.owners_to_carry();
        if found.is_empty() {
            return;
        }
        let params = self.l.m.funcs[self.fid.ix()].params;
        let stmts = self.blocks.iter().map(|b| 1 + b.stmts.len());
        work(self.locals.len() + stmts.sum::<usize>(), &limits::LOWER);
        let bt = self.l.bool_t();
        let mut start = Vec::new();
        let mut all = Vec::new();
        for l in found {
            let ty = self.locals[l.ix()].ty;
            let room = self.new_local(ty, LocalKind::Plain, self.locals[l.ix()].name.clone());
            let pt = self.l.m.intern(Ty::Ptr(ty, true));
            let (ptr, flag) = (self.plain(pt), self.plain(bt));
            start.push(Stmt::Assign(
                Place::local(ptr),
                Rvalue::Ref(Place::local(room), true),
            ));
            let there = l.ix() <= params && l.ix() > 0;
            if there {
                start.push(Stmt::Assign(
                    Place::local(ptr).deref(),
                    Rvalue::Use(Operand::Move(Place::local(l))),
                ));
            }
            start.push(self.bool_is(flag, there));
            all.push(Carried { of: l, ptr, flag });
        }
        for b in 0..self.blocks.len() {
            self.carry_in_block(b, &all);
        }
        for i in 0..self.regions.len() {
            let mut args = std::mem::take(&mut self.regions[i].args);
            let pred = self.regions[i].pred.ix();
            for a in &mut args {
                // Moved into the call that runs the region.
                if let Some(c) = flow::moved(a).and_then(|l| all.iter().find(|c| c.of == l)) {
                    let gone = self.bool_is(c.flag, false);
                    self.blocks[pred].stmts.push(gone);
                }
                if let Operand::Copy(p) | Operand::Move(p) = a {
                    carried_place(p, &all);
                }
            }
            self.regions[i].args = args;
        }
        self.blocks[0].stmts.splice(0..0, start);
    }

    fn bool_is(&mut self, l: LocalId, v: bool) -> Stmt {
        let bt = self.l.bool_t();
        Stmt::Assign(
            Place::local(l),
            Rvalue::Use(Operand::Const(Const::Bool(v), bt)),
        )
    }

    fn owners_to_carry(&self) -> BTreeSet<LocalId> {
        let params = self.l.m.funcs[self.fid.ix()].params;
        let f = Func {
            name: String::new(),
            kind: FuncKind::User,
            params,
            locals: self.locals.clone(),
            blocks: self.blocks.clone(),
            loc: String::new(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        };
        let mut found = BTreeSet::new();
        // For each region its blocks, including those of nested regions. For each block
        // its locals, and for each local the number of blocks using it. That way a region
        // only looks at its own blocks. Walking all blocks for every region would be
        // quadratic for functions with many loops.
        let mut members: Vec<Vec<usize>> = vec![Vec::new(); self.regions.len()];
        let mut locals_of: Vec<Vec<LocalId>> = Vec::with_capacity(f.blocks.len());
        let mut uses = vec![0usize; f.locals.len()];
        pay(f.weight() + f.locals.len() / 4);
        for (b, blk) in f.blocks.iter().enumerate() {
            let mut t = self.block_tag[b];
            while let Some(x) = t {
                pay(1);
                members[x].push(b);
                t = self.regions[x].parent;
            }
            let mut ls = block_locals(blk);
            ls.sort_unstable();
            ls.dedup();
            ls.iter().for_each(|l| uses[l.ix()] += 1);
            locals_of.push(ls);
        }
        // The dataflow only needs to follow owners that are mentioned
        // in some region.
        let mut asked = vec![false; f.locals.len()];
        for (b, ls) in locals_of.iter().enumerate() {
            if self.block_tag[b].is_some() {
                for l in ls {
                    asked[l.ix()] |= f.locals[l.ix()].kind == LocalKind::Owner;
                }
            }
        }
        let slots = flow::Slots::some(f.locals.len(), |l| asked[l.ix()]);
        let ins = flow::analyze_some(&f, &slots);
        let at = |l: usize| {
            slots
                .of(LocalId(l as u32))
                .expect("an owner in a region is followed")
        };
        for (r, rg) in self.regions.iter().enumerate() {
            let Some(entry) = &ins[rg.entry.ix()] else {
                continue;
            };
            let mine = &members[r];
            pay(1 + mine.len());
            // Locals used in the region, with the number of its blocks that use them.
            let mut inside: BTreeMap<usize, usize> = BTreeMap::new();
            for b in mine {
                pay(1 + locals_of[*b].len() / 4);
                for l in &locals_of[*b] {
                    *inside.entry(l.ix()).or_insert(0) += 1;
                }
            }
            let shared: Vec<usize> = inside
                .iter()
                .filter(|&(&i, &n)| {
                    i > 0
                        && f.locals[i].kind == LocalKind::Owner
                        && i != rg.item.ix()
                        && (uses[i] > n || i <= params)
                })
                .map(|x| *x.0)
                .collect();
            let mut change = |l: usize| {
                found.insert(LocalId(l as u32));
            };
            // Owners that may already be gone on entry.
            shared
                .iter()
                .filter(|&&l| entry[at(l)] == MAYBE)
                .for_each(|&l| change(l));
            for &b in mine {
                let blk = &f.blocks[b];
                let Some(e) = ins[b].as_ref() else {
                    continue;
                };
                let st = flow::before_term_some(&f, b, e, &slots);
                pay(1 + shared.len() / 2);
                // An owner that the region fills and empties again may or may not be
                // there where paths join.
                if let Terminator::Drop { place, .. } = &blk.term {
                    place
                        .as_local()
                        .map(|l| l.ix())
                        .filter(|l| shared.contains(l) && st[at(*l)] != INIT)
                        .into_iter()
                        .for_each(&mut change);
                }
                for (to, unwind) in flow::edges(&blk.term) {
                    if self.within(self.block_tag[to.ix()], r) {
                        continue;
                    }
                    let mut out = st.clone();
                    flow::term_edge_in(&blk.term, unwind, &mut out, &slots);
                    shared
                        .iter()
                        .filter(|&&l| out[at(l)] != entry[at(l)])
                        .for_each(|&l| change(l));
                }
            }
        }
        found
    }

    /// Whether code tagged `t` is in region `r` or a region nested in it.
    fn within(&self, mut t: Option<usize>, r: usize) -> bool {
        while let Some(x) = t {
            pay(1);
            if x == r {
                return true;
            }
            t = self.regions[x].parent;
        }
        false
    }

    fn carry_in_block(&mut self, b: usize, all: &[Carried]) {
        let find = |l: LocalId| all.iter().find(|c| c.of == l);
        let tag = self.block_tag[b];
        let cleanup = self.blocks[b].cleanup;
        let mut stmts = Vec::new();
        for mut s in std::mem::take(&mut self.blocks[b].stmts) {
            let mut after = Vec::new();
            match &s {
                Stmt::Assign(p, r) => {
                    for o in flow::rvalue_operands(r) {
                        if let Some(c) = flow::moved(o).and_then(find) {
                            stmts.push(self.bool_is(c.flag, false));
                        }
                    }
                    if let Some(c) = p.as_local().and_then(find) {
                        after.push(self.bool_is(c.flag, true));
                    }
                }
                Stmt::Forget(l) => {
                    if let Some(c) = find(*l) {
                        s = self.bool_is(c.flag, false);
                    }
                }
                Stmt::Init(l) => {
                    if let Some(c) = find(*l) {
                        // A region's item that's shared with a nested region.
                        if self.regions.iter().any(|r| r.item == *l) {
                            stmts.push(s.clone());
                            stmts.push(Stmt::Assign(
                                Place::local(c.ptr).deref(),
                                Rvalue::Use(Operand::Move(Place::local(*l))),
                            ));
                        }
                        stmts.push(self.bool_is(c.flag, true));
                        continue;
                    }
                }
                Stmt::Line(..) | Stmt::Tidy(_) => {}
            }
            each_place(&mut s, &mut |p| carried_place(p, all));
            stmts.push(s);
            stmts.append(&mut after);
        }
        let mut t = self.blocks[b].term.clone();
        for o in flow::term_operands(&t) {
            if let Some(c) = flow::moved(o).and_then(find) {
                stmts.push(self.bool_is(c.flag, false));
            }
        }
        match &mut t {
            Terminator::Drop {
                place,
                target,
                unwind,
                ..
            } => {
                if let Some(c) = place.as_local().and_then(find) {
                    let ty = self.locals[c.of.ix()].ty;
                    let gone = self.new_local(ty, LocalKind::Owner, None);
                    let take = vec![
                        self.bool_is(c.flag, false),
                        Stmt::Assign(
                            Place::local(gone),
                            Rvalue::Use(Operand::Move(Place::local(c.ptr).deref())),
                        ),
                    ];
                    let drop = Terminator::Drop {
                        place: Place::local(gone),
                        flag: None,
                        target: *target,
                        unwind: *unwind,
                    };
                    let target = *target;
                    let there = self.add_block(take, drop, cleanup, tag);
                    t = Terminator::Branch(Operand::Copy(Place::local(c.flag)), there, target);
                }
            }
            Terminator::Call {
                dest,
                target: Some(to),
                ..
            } => {
                if let Some(c) = dest.as_local().and_then(find) {
                    // A call can only store its result in a local.
                    let given = self.new_local(self.locals[c.of.ix()].ty, LocalKind::Owner, None);
                    *dest = Place::local(given);
                    let set = vec![
                        Stmt::Assign(
                            Place::local(c.ptr).deref(),
                            Rvalue::Use(Operand::Move(Place::local(given))),
                        ),
                        self.bool_is(c.flag, true),
                    ];
                    *to = self.add_block(set, Terminator::Goto(*to), cleanup, tag);
                }
            }
            _ => {}
        }
        crate::region::term_places(&mut t, &mut |p| carried_place(p, all));
        self.blocks[b].stmts = stmts;
        self.blocks[b].term = t;
    }
}

fn carried_place(p: &mut Place, all: &[Carried]) {
    if let Root::Local(l) = p.root {
        if let Some(c) = all.iter().find(|c| c.of == l) {
            p.root = Root::Local(c.ptr);
            p.proj.insert(0, Proj::Deref);
        }
    }
}
