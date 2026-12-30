//! Regions: code that a lending or generating call runs for each item. It's lowered
//! in place, as part of the function around it, and outlined into a function of its
//! own once that whole function is lowered.
//!
//! Lowering a body in place means that it sees the variables, scopes and loops
//! around it as usual. When the function is done, each region becomes a function
//! `fn(&Env, item) -> i32`, innermost first. Locals that it shares with the code
//! around it are reached through pointers in the environment, its other locals move
//! into the new function, and every exit from the region returns a code. The call
//! site switches on that code, and uses `init` to record which of the shared locals
//! the body gave a value.

use std::collections::{BTreeMap, HashMap};

use crate::flow::{self, State, INIT};
use crate::fx::*;
use crate::ir::*;
use crate::lw::Gen;
use crate::pay;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionK {
    /// The body of a `Lend` call, which runs once. Code 0 continues after it.
    Lend,
    /// The body of a loop over a `Seq`. Code 0 asks for the next item, any other
    /// code stops the sequence.
    Seq,
    /// The code of a `Seq` value created here. Its parameter is the function
    /// that receives the items. It isn't called here, but by whoever iterates
    /// over the sequence.
    Value,
}

/// A lending call found while lowering a holder: what to call.
#[derive(Clone, Debug)]
pub struct Pending {
    pub callee: Callee,
    pub args: Vec<Operand>,
    pub gen: Gen,
}

#[cfg(feature = "internal-switches")]
thread_local! {
    /// Only for tests, see `crate::late_arguments`.
    static LATE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "internal-switches")]
pub(crate) fn set_late(on: bool) {
    LATE.with(|c| c.set(on));
}

#[cfg(feature = "internal-switches")]
fn late() -> bool {
    LATE.with(|c| c.get())
}

/// Released builds of `zex` don't have this switch.
#[cfg(not(feature = "internal-switches"))]
fn late() -> bool {
    false
}

impl<'a, 'p> Fx<'a, 'p> {
    /// A call that runs later than where it's written: around the body of a loop or a
    /// `with`, or where the `s` of `fix s = gen(own xs)` is used. Anything it moves out
    /// of a variable is moved now. After that the variable is empty, and the code
    /// before the call, or the body itself, may give it a new value, which must not
    /// become the argument.
    pub fn pending(&mut self, callee: Callee, mut args: Vec<Operand>, gen: Gen) -> Pending {
        for o in &mut args {
            let Operand::Move(p) = o else { continue };
            let temp = (p.as_local()).is_some_and(|l| self.locals[l.ix()].name.is_none());
            if temp || late() {
                continue;
            }
            let p = p.clone();
            let ty = self.place_ty(&p);
            let t = self.temp(ty);
            self.assign(Place::local(t), Rvalue::Use(Operand::Move(p)));
            *o = Operand::Move(Place::local(t));
        }
        Pending { callee, args, gen }
    }
}

#[derive(Clone, Debug)]
pub struct Region {
    pub kind: RegionK,
    pub parent: Option<usize>,
    /// Number of scopes outside the region.
    pub base: usize,
    /// Number of items in each of those scopes. The region mustn't change them.
    pub snapshot: Vec<usize>,
    /// The block that makes the call.
    pub pred: BlockId,
    pub entry: BlockId,
    /// Where execution continues for code `i`, for the codes that every region of this kind has.
    pub outs: Vec<BlockId>,
    /// The other exits. Their codes come after those of `outs`.
    pub exits: Vec<(Exit, BlockId)>,
    pub item: LocalId,
    pub item_ty: TyId,
    pub callee: Callee,
    pub args: Vec<Operand>,
    /// The result of the call: `i32`, or `Res(i32, E)` if the call can fail.
    pub code: LocalId,
    pub ret_b: BlockId,
    /// Where execution continues if the call failed. The error is in `code`.
    pub err_b: Option<BlockId>,
    pub base_unwind: Option<BlockId>,
    /// For `RegionK::Value`: the local that gets the sequence.
    pub dest: Option<LocalId>,
}

impl<'a, 'p> Fx<'a, 'p> {
    /// Starts a region: the code lowered from here on is the body that
    /// `callee(args…, k)` runs for each item. Returns the region and the local
    /// that holds the item.
    pub fn open_region(
        &mut self,
        kind: RegionK,
        callee: Callee,
        args: Vec<Operand>,
        item_ty: TyId,
        own_item: bool,
        err: Option<TyId>,
    ) -> (usize, LocalId) {
        let base_unwind = self.unwind();
        // The code of a sequence has a second way to end: it was stopped, and
        // `code` holds the code.
        let n = if kind == RegionK::Value { 2 } else { 1 };
        let outs: Vec<BlockId> = (0..n).map(|_| self.new_block()).collect();
        let i32t = self.l.i32_t();
        let code_ty = match err {
            Some(e) => self.l.m.intern(Ty::Res(i32t, e)),
            None => i32t,
        };
        let code = self.temp(code_ty);
        // Everything that unwinds with the same owners shares one cleanup path. Create the
        // one that includes `code` now, so that it belongs to the code around the region.
        self.unwind();
        let err_b = err.map(|_| self.new_block());
        let ret_b = self.new_block();
        if self.done[self.cur.ix()] {
            let b = self.new_block();
            self.cur = b;
        }
        let pred = self.cur;
        let r = self.regions.len();
        let parent = self.cur_region;
        self.cur_region = Some(r);
        let entry = self.new_block();
        // Stands in for the call until the region is outlined. It leads to the body, to
        // the error path, and to the code after the call if the body may never run.
        let mut ways = vec![(0, entry)];
        if kind != RegionK::Lend {
            ways.push((1, outs[0]));
        }
        self.blocks[pred.ix()].term = match err_b {
            None if ways.len() == 1 => Terminator::Goto(entry),
            _ => {
                let other = err_b.unwrap_or(entry);
                Terminator::Switch(Operand::Const(Const::Int(0, IntK::I32), i32t), ways, other)
            }
        };
        self.done[pred.ix()] = true;
        self.cur = entry;
        let base = self.scopes.len();
        let snapshot = self.scopes.iter().map(|s| s.items.len()).collect();
        self.push_scope(ScopeK::Block);
        let item = if own_item && self.l.m.needs_drop(item_ty) {
            let l = self.new_local(item_ty, LocalKind::Owner, None);
            self.add_owner(l);
            l
        } else {
            self.plain(item_ty)
        };
        // The parameter of the body, which holds the item on entry.
        self.push(Stmt::Init(item));
        self.regions.push(Region {
            kind,
            parent,
            base,
            snapshot,
            pred,
            entry,
            outs,
            exits: Vec::new(),
            item,
            item_ty,
            callee,
            args,
            code,
            ret_b,
            err_b,
            base_unwind,
            dest: None,
        });
        (r, item)
    }

    /// Ends region `r` at the end of its body (code 0) and continues after it. The
    /// error path of a call that can fail is left to the caller.
    pub fn close_region(&mut self, r: usize) {
        self.pop_scope();
        let rg = self.regions[r].clone();
        self.goto(rg.outs[0]);
        let same = self.scopes.len() == rg.base
            && self
                .scopes
                .iter()
                .map(|s| s.items.len())
                .eq(rg.snapshot.iter().copied());
        if !same {
            self.l
                .err("internal: a lending body changed the scopes around it");
        }
        self.cur_region = rg.parent;
        let mut i = 0;
        while i < self.regions[r].exits.len() {
            let (x, b) = self.regions[r].exits[i];
            self.switch_to(b);
            self.do_exit(x);
            i += 1;
        }
        self.switch_to(rg.outs[0]);
    }

    /// The block outside of region `r` where execution continues after exit `x` of its body.
    pub fn region_exit(&mut self, r: usize, x: Exit) -> BlockId {
        pay(1 + self.regions[r].exits.len() / 4);
        if let Some(&(_, b)) = self.regions[r].exits.iter().find(|e| e.0 == x) {
            return b;
        }
        let saved = self.cur_region;
        self.cur_region = self.regions[r].parent;
        let b = self.new_block();
        self.cur_region = saved;
        self.regions[r].exits.push((x, b));
        b
    }

    pub(crate) fn add_block(
        &mut self,
        stmts: Vec<Stmt>,
        term: Terminator,
        cleanup: bool,
        tag: Option<usize>,
    ) -> BlockId {
        let id = BlockId(self.blocks.len() as u32);
        self.blocks.push(Block {
            stmts,
            term,
            cleanup,
        });
        self.done.push(true);
        self.block_tag.push(tag);
        id
    }

    /// Outlines all regions, innermost first, then removes locals that
    /// aren't used any more.
    pub fn outline_all(&mut self) {
        if self.regions.is_empty() {
            return;
        }
        self.carry_owners();
        let mut o = self.outlining();
        for r in (0..self.regions.len()).rev() {
            self.outline(r, &mut o);
        }
        let params = self.l.m.funcs[self.fid.ix()].params;
        compact(&mut self.locals, &mut self.blocks, params);
    }

    /// Collects what `outline` needs to know about the function, once for all regions.
    fn outlining(&self) -> Outlining {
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
        pay(2 * f.weight());
        let mut o = Outlining {
            ins: Vec::new(),
            slots: flow::Slots::some(0, |_| false),
            known: self.locals.len(),
            uses: Vec::new(),
            count: Vec::new(),
            by_tag: HashMap::new(),
        };
        for b in 0..self.blocks.len() {
            o.uses.push(Vec::new());
            o.set_uses(b, &self.blocks[b], self.block_tag[b], self.locals.len());
        }
        // We only need the state of locals that a region shares with the code around it:
        // those named in a region, and those named by its call. The analysis tracks only
        // these and the locals created by outlining.
        let mut asked = vec![false; self.locals.len()];
        asked.iter_mut().take(params + 1).for_each(|x| *x = true);
        let mut mark = |ls: &[LocalId]| ls.iter().for_each(|l| asked[l.ix()] = true);
        for (b, ls) in o.uses.iter().enumerate() {
            if self.block_tag[b].is_some() {
                mark(ls);
            }
        }
        for rg in &self.regions {
            pay(1 + rg.args.len() + rg.outs.len() + rg.exits.len());
            let mut around = vec![rg.pred, rg.entry, rg.ret_b];
            around.extend(rg.err_b);
            around.extend(rg.outs.iter().copied());
            around.extend(rg.exits.iter().map(|e| e.1));
            for b in around {
                mark(&o.uses[b.ix()]);
            }
            mark(&[rg.item, rg.code]);
            mark(rg.dest.as_slice());
            let mut named = Vec::new();
            for a in &rg.args {
                if let Operand::Copy(p) | Operand::Move(p) = a {
                    place_locals(&mut p.clone(), &mut |l| named.push(*l));
                }
            }
            mark(&named);
        }
        o.slots = flow::Slots::some(self.locals.len(), |l| asked[l.ix()]);
        o.ins = flow::analyze_some(&f, &o.slots);
        o
    }

    /// The state before the terminator of block `b`, if known.
    fn before_term(&self, o: &mut Outlining, b: usize) -> Option<State> {
        o.follow_new(self.locals.len());
        pay(1 + o.slots.len() / 64 + self.blocks[b].stmts.len());
        let mut st = grown(o.ins.get(b)?.as_ref()?, o.slots.len());
        for s in &self.blocks[b].stmts {
            flow::stmt_effect_in(s, &mut st, &o.slots);
        }
        flow::term_pre_in(&self.blocks[b].term, &mut st, &o.slots);
        Some(st)
    }

    /// Turns region `r` into a function and a call. The flow analysis isn't repeated
    /// after that: a body mustn't change the owners around it, so the code there finds
    /// them as before. If a body does change one, that's an internal error.
    fn outline(&mut self, r: usize, o: &mut Outlining) {
        let rg = self.regions[r].clone();
        let params = self.l.m.funcs[self.fid.ix()].params;
        // Accounts for the passes over all blocks and locals below.
        pay(1 + (self.blocks.len() + self.locals.len()) / 64);
        let inr: Vec<bool> = self.block_tag.iter().map(|t| *t == Some(r)).collect();
        o.follow_new(self.locals.len());
        let entry_st = o.ins[rg.entry.ix()]
            .as_ref()
            .map(|s| grown(s, o.slots.len()));
        let Some(entry_st) = entry_st else {
            // Unreachable, so there's nothing to outline.
            for (b, &x) in inr.iter().enumerate() {
                if x {
                    self.blocks[b].stmts.clear();
                    self.blocks[b].term = Terminator::Unreachable;
                }
            }
            self.blocks[rg.pred.ix()].term = Terminator::Unreachable;
            return;
        };
        let nl = self.locals.len();
        let mut used_in = vec![false; nl];
        let mut used_out = vec![false; nl];
        let mut times = vec![0u32; nl];
        let mine = o.by_tag.get(&r).cloned().unwrap_or_default();
        for b in &mine {
            pay(1 + o.uses[*b].len() / 8);
            for l in &o.uses[*b] {
                used_in[l.ix()] = true;
                times[l.ix()] += 1;
            }
        }
        for (l, u) in used_out.iter_mut().enumerate() {
            *u = o.count.get(l).is_some_and(|n| *n > times[l]);
        }
        let mut caps = Vec::new();
        let mut moved = Vec::new();
        for i in 0..nl {
            if !used_in[i] || i == rg.item.ix() {
                continue;
            }
            if used_out[i] || i <= params {
                caps.push(LocalId(i as u32));
            } else {
                moved.push(LocalId(i as u32));
            }
        }
        // In a closure, we borrow the captured variables one by one, not the whole environment.
        let split = match caps.contains(&ENV) {
            true => self.captured_in(&mine),
            false => None,
        };
        if split.is_some() {
            caps.retain(|c| *c != ENV);
        }
        let cap_tys: Vec<TyId> = caps.iter().map(|c| self.locals[c.ix()].ty).collect();
        let mut env_tys: Vec<TyId> = cap_tys
            .iter()
            .map(|&t| self.l.m.intern(Ty::Ptr(t, true)))
            .collect();
        let split = split.unwrap_or_default();
        env_tys.extend(split.values());
        let env_ty = self.l.m.intern(Ty::Tuple(env_tys.clone()));
        let env_ptr = self.l.m.intern(Ty::Ptr(env_ty, false));
        let i32t = self.l.i32_t();
        let fname = format!("{}$body", self.l.m.funcs[self.fid.ix()].name);
        let loc = self.l.m.funcs[self.fid.ix()].loc.clone();
        let body = self
            .l
            .new_func(fname, FuncKind::Body, &[env_ptr, rg.item_ty], i32t, loc);
        self.l.m.funcs[body.ix()].lib = self.l.m.funcs[self.fid.ix()].lib;
        // If the body exceeds a limit, the error points to the function that contains it.
        self.l.m.spans[body.ix()] = self.l.m.spans[self.fid.ix()];
        let mut rw = Rw {
            locals: self.l.m.funcs[body.ix()].locals.clone(),
            lmap: HashMap::new(),
            caps: caps
                .iter()
                .enumerate()
                .map(|(i, c)| (*c, i as u32))
                .collect(),
            cap_tys: cap_tys.clone(),
            split: split.keys().copied().zip(caps.len() as u32..).collect(),
            pre: Vec::new(),
            bad: None,
        };
        rw.locals[2].kind = self.locals[rg.item.ix()].kind;
        rw.locals[2].name = self.locals[rg.item.ix()].name.clone();
        rw.lmap.insert(rg.item, LocalId(2));
        for &m in &moved {
            rw.lmap.insert(m, LocalId(rw.locals.len() as u32));
            rw.locals.push(self.locals[m.ix()].clone());
        }

        let mut order = vec![rg.entry.ix()];
        order.extend(
            mine.iter()
                .copied()
                .filter(|&b| inr[b] && b != rg.entry.ix()),
        );
        let bmap: HashMap<usize, BlockId> = order
            .iter()
            .enumerate()
            .map(|(i, b)| (*b, BlockId(i as u32)))
            .collect();
        let n_outs = rg.outs.len();
        let ncodes = n_outs + rg.exits.len();
        let code_of = |t: BlockId| -> Option<usize> {
            pay(1 + ncodes / 8);
            rg.outs
                .iter()
                .position(|&o| o == t)
                .or_else(|| rg.exits.iter().position(|e| e.1 == t).map(|i| i + n_outs))
        };

        // The state on every edge that leaves the region.
        let mut at_code: Vec<Option<State>> = vec![None; ncodes];
        for &b in &order {
            let Some(st) = self.before_term(o, b) else {
                continue;
            };
            for (to, unw) in flow::edges(&self.blocks[b].term) {
                if inr[to.ix()] {
                    continue;
                }
                let Some(c) = code_of(to) else {
                    continue;
                };
                pay(1 + o.slots.len() / 256);
                let mut out = st.clone();
                flow::term_edge_in(&self.blocks[b].term, unw, &mut out, &o.slots);
                match &mut at_code[c] {
                    Some(s) => {
                        s.join(&out);
                    }
                    slot @ None => *slot = Some(out),
                }
            }
        }
        let owner = |l: LocalId| self.locals[l.ix()].kind == LocalKind::Owner;
        let mut deltas: Vec<Vec<Stmt>> = vec![Vec::new(); ncodes];
        for (c, s) in at_code.iter().enumerate() {
            let Some(s) = s else {
                continue;
            };
            let seq0 = rg.kind == RegionK::Value || (rg.kind == RegionK::Seq && c == 0);
            for &l in &caps {
                let at = o.at(l);
                if entry_st[at] == s[at] {
                    continue;
                }
                if owner(l) {
                    self.l.err("internal: a body changed an owner around it");
                } else if !seq0 && s[at] == INIT {
                    deltas[c].push(Stmt::Init(l));
                }
            }
        }

        // The blocks of the body.
        let mut nb: Vec<Block> = vec![
            Block {
                stmts: Vec::new(),
                term: Terminator::Unreachable,
                cleanup: false,
            };
            order.len()
        ];
        let mut ret_blocks: HashMap<usize, BlockId> = HashMap::new();
        for (ni, &b) in order.iter().enumerate() {
            // A body called during cleanup is ordinary code in its own function.
            nb[ni].cleanup = self.blocks[b].cleanup && !self.blocks[rg.pred.ix()].cleanup;
            let Some(st) = self.before_term(o, b) else {
                continue;
            };
            let mut stmts = Vec::new();
            for s in &self.blocks[b].stmts {
                match s {
                    Stmt::Assign(p, rv) => {
                        let mut p = p.clone();
                        let mut rv = rv.clone();
                        stmt_places(&mut p, &mut rv, &mut |q| rw.place(q));
                        stmts.append(&mut rw.pre);
                        stmts.push(Stmt::Assign(p, rv));
                    }
                    Stmt::Forget(l) if !rw.caps.contains_key(l) => {
                        stmts.push(Stmt::Forget(rw.local(*l)));
                    }
                    Stmt::Init(l) if !rw.caps.contains_key(l) && *l != rg.item => {
                        stmts.push(Stmt::Init(rw.local(*l)));
                    }
                    Stmt::Forget(_) | Stmt::Init(_) => {}
                    Stmt::Line(..) | Stmt::Tidy(_) => stmts.push(s.clone()),
                }
            }
            let mut t = self.blocks[b].term.clone();
            let mut done = false;
            if let Terminator::Drop {
                place,
                target,
                unwind,
                ..
            } = &t
            {
                if let Some(l) = place.as_local().filter(|l| rw.caps.contains_key(l)) {
                    done = true;
                    if st[o.at(l)] != INIT {
                        self.l
                            .err("internal: a body drops an owner that may be gone");
                    }
                    let tl = rw.new_local(rw.cap_tys[rw.caps[&l] as usize], LocalKind::Owner);
                    stmts.push(Stmt::Assign(
                        Place::local(tl),
                        Rvalue::Use(Operand::Move(rw.cap_place(l))),
                    ));
                    t = Terminator::Drop {
                        place: Place::local(tl),
                        flag: None,
                        target: *target,
                        unwind: *unwind,
                    };
                }
            }
            if !done {
                term_places(&mut t, &mut |q| rw.place(q));
            }
            stmts.append(&mut rw.pre);
            let es: Vec<BlockId> = flow::edges(&t).into_iter().map(|e| e.0).collect();
            let mut targets = Vec::new();
            for to in es {
                let nt = if inr[to.ix()] {
                    bmap[&to.ix()]
                } else if let Some(c) = code_of(to) {
                    *ret_blocks.entry(c).or_insert_with(|| {
                        let id = BlockId(nb.len() as u32);
                        let code = if rg.kind == RegionK::Value && c == 1 {
                            Operand::Copy(Place::local(rw.local(rg.code)))
                        } else {
                            Operand::Const(Const::Int(c as i128, IntK::I32), i32t)
                        };
                        nb.push(Block {
                            stmts: vec![Stmt::Assign(Place::local(LocalId(0)), Rvalue::Use(code))],
                            term: Terminator::Return,
                            cleanup: false,
                        });
                        id
                    })
                } else if self.blocks[to.ix()].cleanup {
                    let first = BlockId(nb.len() as u32);
                    nb.push(Block {
                        stmts: Vec::new(),
                        term: Terminator::Resume,
                        cleanup: true,
                    });
                    first
                } else {
                    self.l.err("internal: a jump out of a lending body");
                    to
                };
                targets.push(nt);
            }
            for (s, nt) in t.successors_mut().into_iter().zip(targets) {
                *s = nt;
            }
            nb[ni].stmts = stmts;
            nb[ni].term = t;
        }
        if let Some(e) = rw.bad.take() {
            self.l.err(e);
        }
        {
            let f = &mut self.l.m.funcs[body.ix()];
            f.locals = rw.locals;
            f.blocks = nb;
            f.cleaning = self.blocks[rg.pred.ix()].cleanup;
        }

        // The call site.
        let tag = rg.parent;
        let mut pre = std::mem::take(&mut self.blocks[rg.pred.ix()].stmts);
        let mut ptrs = Vec::new();
        let whole = caps.iter().map(|&c| (Place::local(c), true));
        let parts = split.iter().map(|(&i, &t)| {
            let by_mut = matches!(self.l.m.ty(t), Ty::Ptr(_, true));
            (Place::local(ENV).deref().field(i).deref(), by_mut)
        });
        let parts: Vec<_> = parts.collect();
        for ((place, by_mut), &t) in whole.chain(parts).zip(&env_tys) {
            let p = self.plain(t);
            pre.push(Stmt::Assign(Place::local(p), Rvalue::Ref(place, by_mut)));
            ptrs.push(Operand::Copy(Place::local(p)));
        }
        let env = self.plain(env_ty);
        pre.push(Stmt::Assign(
            Place::local(env),
            Rvalue::Aggregate(AggKind::Tuple, ptrs),
        ));
        let er = self.plain(env_ptr);
        pre.push(Stmt::Assign(
            Place::local(er),
            Rvalue::Ref(Place::local(env), false),
        ));
        let fpt = self.l.m.intern(Ty::FnPtr(vec![env_ptr, rg.item_ty], i32t));
        let kty = self.l.m.intern(Ty::Fn(vec![rg.item_ty], i32t));
        let kf = match rg.dest {
            Some(d) => d,
            None => self.plain(kty),
        };
        pre.push(Stmt::Assign(
            Place::local(kf),
            Rvalue::MakeFn(
                Operand::Const(Const::Func(body), fpt),
                Operand::Copy(Place::local(er)),
                false,
            ),
        ));
        self.blocks[rg.pred.ix()].stmts = pre;
        let first = self.blocks.len();
        if rg.kind == RegionK::Value {
            self.blocks[rg.pred.ix()].term = Terminator::Goto(rg.outs[0]);
            self.clear_region(&inr);
            self.outlined(o, &inr, rg.pred.ix(), first);
            return;
        }
        let cu = if self.blocks[rg.pred.ix()].cleanup {
            None
        } else {
            rg.base_unwind
        };
        let mut args = rg.args.clone();
        args.push(Operand::Copy(Place::local(kf)));
        self.blocks[rg.pred.ix()].term = Terminator::Call {
            callee: rg.callee.clone(),
            args,
            dest: Place::local(rg.code),
            target: Some(rg.ret_b),
            unwind: cu,
        };

        // After the call: continue depending on the code.
        let cl = self.blocks[rg.pred.ix()].cleanup;
        let unr = self.add_block(Vec::new(), Terminator::Unreachable, cl, tag);
        let (at, c_op) = match rg.err_b {
            Some(eb) => {
                let it = self.l.int_t();
                let d = self.plain(it);
                let okb = self.add_block(Vec::new(), Terminator::Unreachable, cl, tag);
                self.blocks[rg.ret_b.ix()].stmts.push(Stmt::Assign(
                    Place::local(d),
                    Rvalue::Discriminant(Place::local(rg.code)),
                ));
                self.blocks[rg.ret_b.ix()].term = Terminator::Switch(
                    Operand::Copy(Place::local(d)),
                    vec![(0, okb), (1, eb)],
                    unr,
                );
                let c = self.plain(i32t);
                self.blocks[okb.ix()].stmts.push(Stmt::Assign(
                    Place::local(c),
                    Rvalue::Use(Operand::Copy(Place {
                        root: Root::Local(rg.code),
                        proj: vec![Proj::Variant(0), Proj::Field(0)],
                    })),
                ));
                (okb, Operand::Copy(Place::local(c)))
            }
            None => (rg.ret_b, Operand::Copy(Place::local(rg.code))),
        };
        let mut cases = Vec::new();
        for c in 0..ncodes {
            let always = rg.kind == RegionK::Seq && c == 0;
            if at_code[c].is_none() && !always {
                continue;
            }
            let to = if c < n_outs {
                rg.outs[c]
            } else {
                rg.exits[c - n_outs].1
            };
            let d = self.add_block(
                std::mem::take(&mut deltas[c]),
                Terminator::Goto(to),
                cl,
                tag,
            );
            cases.push((c as i128, d));
        }
        self.blocks[at.ix()].term = Terminator::Switch(c_op, cases, unr);

        self.clear_region(&inr);
        self.outlined(o, &inr, rg.pred.ix(), first);
    }

    /// What these blocks use of the variables captured by the closure they're in: the
    /// fields of its environment, each with the type of the pointer in it. The body gets
    /// its own borrow of each of these variables, made at the call site, and `&mut` if the
    /// closure may change the variable. It doesn't get the environment of the closure,
    /// because that's passed as a `&`, and any function other than the closure itself may
    /// only read what's behind it (`rights.rs`). A body inside this one borrows from here
    /// in the same way, because by then its call names the variable in these blocks.
    ///
    /// `None` outside of a closure, and if the environment is used in any other way. In
    /// that case the body gets a pointer to the environment, and `rights.rs` doesn't
    /// let it change anything there. An `own fc` keeps its variables in the environment
    /// itself and gets that as a `&mut`. A body shares that pointer like any other local.
    fn captured_in(&self, blocks: &[usize]) -> Option<BTreeMap<u32, TyId>> {
        let m = &self.l.m;
        if m.funcs[self.fid.ix()].kind != FuncKind::Closure {
            return None;
        }
        let Ty::Ptr(env, false) = m.ty(self.locals[ENV.ix()].ty) else {
            return None;
        };
        let Ty::Tuple(fields) = m.ty(*env) else {
            return None;
        };
        let mut out = BTreeMap::new();
        let mut all = true;
        let mut see = |p: &mut Place| {
            if p.root != Root::Local(ENV) {
                return;
            }
            let field = captured(&p.proj).and_then(|i| Some((i, *fields.get(i as usize)?)));
            match field.filter(|(_, t)| matches!(m.ty(*t), Ty::Ptr(..))) {
                Some((i, t)) => {
                    out.insert(i, t);
                }
                None => all = false,
            }
        };
        for b in blocks {
            let b = &self.blocks[*b];
            pay(2 + 2 * b.stmts.len());
            for s in &b.stmts {
                if let Stmt::Assign(p, r) = s {
                    stmt_places(&mut p.clone(), &mut r.clone(), &mut see);
                }
            }
            term_places(&mut b.term.clone(), &mut see);
        }
        all.then_some(out)
    }

    /// Updates `o` after a region was outlined. The blocks added for the call are
    /// reachable if the call is.
    fn outlined(&mut self, o: &mut Outlining, inr: &[bool], pred: usize, first: usize) {
        let nl = self.locals.len();
        for (b, x) in inr.iter().enumerate() {
            if *x {
                o.set_uses(b, &self.blocks[b], None, nl);
            }
        }
        let after = self.before_term(o, pred);
        o.set_uses(pred, &self.blocks[pred], None, nl);
        if let Terminator::Call {
            target: Some(t), ..
        } = &self.blocks[pred].term
        {
            let t = t.ix();
            o.set_uses(t, &self.blocks[t], None, nl);
        }
        for b in first..self.blocks.len() {
            o.ins.push(None);
            o.uses.push(Vec::new());
            o.set_uses(b, &self.blocks[b], self.block_tag[b], nl);
        }
        // The blocks after the call. All that matters is whether they're reachable,
        // because none of the owners around the region change, and these blocks don't have
        // edges that leave the region around them.
        if let Some(mut st) = after {
            flow::term_edge_in(&self.blocks[pred].term, false, &mut st, &o.slots);
            for x in &mut o.ins[first..self.blocks.len()] {
                pay(1 + o.slots.len() / 64);
                *x = Some(st.clone());
            }
            let ret = self.blocks[pred].term.successors();
            for b in ret.into_iter().filter(|b| b.ix() < first) {
                if o.ins[b.ix()].is_none() {
                    o.ins[b.ix()] = Some(st.clone());
                }
            }
        }
    }

    /// Empties the blocks that were copied into a body.
    fn clear_region(&mut self, inr: &[bool]) {
        for (b, &x) in inr.iter().enumerate() {
            if x {
                self.blocks[b].stmts.clear();
                self.blocks[b].term = Terminator::Unreachable;
            }
        }
    }
}

/// The environment of a closure.
const ENV: LocalId = LocalId(1);

/// The field of the environment that a path from the closure's `_1` goes into, as in `.*.i`.
fn captured(path: &[Proj]) -> Option<u32> {
    match path {
        [Proj::Deref, Proj::Field(i), ..] => Some(*i),
        _ => None,
    }
}

/// What `outline` knows about the function, kept between regions.
struct Outlining {
    /// The state of the locals in `slots` at the start of each block, as computed
    /// before any region was outlined.
    ins: Vec<Option<State>>,
    slots: flow::Slots,
    /// How many locals there were when `slots` was last updated.
    known: usize,
    /// The locals named in each block.
    uses: Vec<Vec<LocalId>>,
    /// The number of blocks that name each local.
    count: Vec<u32>,
    /// The blocks of each region.
    by_tag: HashMap<usize, Vec<usize>>,
}

impl Outlining {
    /// Starts tracking the locals added since the last call. They're uninitialized at
    /// the start of every block.
    fn follow_new(&mut self, nl: usize) {
        for l in self.known..nl {
            self.slots.push(LocalId(l as u32));
        }
        self.known = self.known.max(nl);
    }

    /// The index of local `l` in a state.
    fn at(&self, l: LocalId) -> usize {
        self.slots
            .of(l)
            .expect("outlining follows what a region shares")
    }

    fn set_uses(&mut self, b: usize, blk: &Block, tag: Option<usize>, nl: usize) {
        self.count.resize(nl, 0);
        for l in std::mem::take(&mut self.uses[b]) {
            self.count[l.ix()] -= 1;
        }
        let mut all = block_locals(blk);
        pay(1 + blk.stmts.len() + all.len() / 8);
        all.sort_unstable();
        all.dedup();
        for l in &all {
            self.count[l.ix()] += 1;
        }
        self.uses[b] = all;
        if let Some(t) = tag {
            self.by_tag.entry(t).or_default().push(b);
        }
    }
}

/// Extends a state from the flow analysis to `len` locals. The
/// analysis ran before outlining added more of them, and the new ones
/// don't hold a value yet.
fn grown(s: &State, len: usize) -> State {
    pay(1 + len / 64);
    let mut out = s.clone();
    out.grow(len, flow::UNINIT);
    out
}

pub(crate) fn compact(locals: &mut Vec<LocalDecl>, blocks: &mut [Block], params: usize) {
    let nl = locals.len();
    let mut used = vec![false; nl];
    for u in used.iter_mut().take(params + 1) {
        *u = true;
    }
    for blk in blocks.iter() {
        for l in block_locals(blk) {
            used[l.ix()] = true;
        }
    }
    let mut map = vec![LocalId(0); nl];
    let mut left = Vec::new();
    for i in 0..nl {
        if used[i] {
            map[i] = LocalId(left.len() as u32);
            left.push(locals[i].clone());
        }
    }
    if left.len() == nl {
        return;
    }
    for blk in blocks {
        each_local(blk, &mut |l| *l = map[l.ix()]);
    }
    *locals = left;
}

/// Rewrites the places of a region for its body function.
struct Rw {
    locals: Vec<LocalDecl>,
    lmap: HashMap<LocalId, LocalId>,
    caps: HashMap<LocalId, u32>,
    cap_tys: Vec<TyId>,
    /// The captured variables of the closure around the body (`captured_in`): maps the
    /// field in the closure's environment to the field in the body's environment.
    split: HashMap<u32, u32>,
    /// Statements to insert before the one being rewritten.
    pre: Vec<Stmt>,
    bad: Option<String>,
}

impl Rw {
    fn new_local(&mut self, ty: TyId, kind: LocalKind) -> LocalId {
        let id = LocalId(self.locals.len() as u32);
        self.locals.push(LocalDecl {
            ty,
            kind,
            name: None,
        });
        id
    }

    fn local(&mut self, l: LocalId) -> LocalId {
        match self.lmap.get(&l) {
            Some(&n) => n,
            None => {
                self.bad = Some(format!("internal: {l} has no place in a body"));
                LocalId(0)
            }
        }
    }

    /// `*(*_1).i`: a shared local, reached through the environment.
    fn cap_place(&self, l: LocalId) -> Place {
        Place {
            root: Root::Local(LocalId(1)),
            proj: vec![Proj::Deref, Proj::Field(self.caps[&l]), Proj::Deref],
        }
    }

    fn place(&mut self, p: &mut Place) {
        let mut proj = Vec::new();
        let part = match captured(&p.proj) {
            Some(i) if p.root == Root::Local(ENV) => self.split.get(&i).copied(),
            _ => None,
        };
        if let Some(i) = part {
            // `_1` is an environment here as well, but that of the body.
            p.proj.drain(..2);
            proj = vec![Proj::Deref, Proj::Field(i)];
        } else if let Root::Local(l) = p.root {
            if self.caps.contains_key(&l) {
                let c = self.cap_place(l);
                p.root = c.root;
                proj = c.proj;
            } else {
                p.root = Root::Local(self.local(l));
            }
        }
        for pr in &p.proj {
            match pr {
                Proj::Index(i) if self.caps.contains_key(i) => {
                    let ty = self.cap_tys[self.caps[i] as usize];
                    let t = self.new_local(ty, LocalKind::Plain);
                    let src = self.cap_place(*i);
                    self.pre.push(Stmt::Assign(
                        Place::local(t),
                        Rvalue::Use(Operand::Copy(src)),
                    ));
                    proj.push(Proj::Index(t));
                }
                Proj::Index(i) => {
                    let n = self.local(*i);
                    proj.push(Proj::Index(n));
                }
                x => proj.push(x.clone()),
            }
        }
        p.proj = proj;
    }
}

fn op_places(o: &mut Operand, f: &mut dyn FnMut(&mut Place)) {
    if let Operand::Copy(p) | Operand::Move(p) = o {
        f(p);
    }
}

fn rv_places(r: &mut Rvalue, f: &mut dyn FnMut(&mut Place)) {
    match r {
        Rvalue::Use(o) | Rvalue::UnOp(_, o) | Rvalue::Cast(o, _) | Rvalue::MakeDyn(o, _) => {
            op_places(o, f)
        }
        Rvalue::BinOp(_, a, b)
        | Rvalue::CheckedBinOp(_, a, b)
        | Rvalue::MakeFn(a, b, _)
        | Rvalue::BoxNew(a, b)
        | Rvalue::SharedNew(a, b) => {
            op_places(a, f);
            op_places(b, f);
        }
        Rvalue::Aggregate(_, os) => {
            for o in os {
                op_places(o, f);
            }
        }
        Rvalue::Retain(p)
        | Rvalue::Ref(p, _)
        | Rvalue::Discriminant(p)
        | Rvalue::Len(p)
        | Rvalue::DynIs(p, _)
        | Rvalue::DynData(p, _) => f(p),
    }
}

fn stmt_places(p: &mut Place, r: &mut Rvalue, f: &mut dyn FnMut(&mut Place)) {
    rv_places(r, f);
    f(p);
}

pub(crate) fn term_places(t: &mut Terminator, f: &mut dyn FnMut(&mut Place)) {
    match t {
        Terminator::Branch(o, ..) | Terminator::Switch(o, ..) => op_places(o, f),
        Terminator::Call { args, dest, .. } => {
            for a in args {
                op_places(a, f);
            }
            f(dest);
        }
        Terminator::Drop { place, .. } => f(place),
        Terminator::Panic { msg, .. } => op_places(msg, f),
        Terminator::Goto(_) | Terminator::Return | Terminator::Resume | Terminator::Unreachable => {
        }
    }
}

/// Calls `f` for each place in a statement.
pub(crate) fn each_place(s: &mut Stmt, f: &mut dyn FnMut(&mut Place)) {
    if let Stmt::Assign(p, r) = s {
        stmt_places(p, r, f);
    }
}

/// All locals that a block names, with duplicates.
pub(crate) fn block_locals(b: &Block) -> Vec<LocalId> {
    let mut b = b.clone();
    let mut out = Vec::new();
    each_local(&mut b, &mut |l| out.push(*l));
    out
}

fn each_local(b: &mut Block, f: &mut dyn FnMut(&mut LocalId)) {
    for s in &mut b.stmts {
        match s {
            Stmt::Assign(p, r) => stmt_places(p, r, &mut |q| place_locals(q, f)),
            Stmt::Forget(l) | Stmt::Init(l) => f(l),
            Stmt::Line(..) | Stmt::Tidy(_) => {}
        }
    }
    term_places(&mut b.term, &mut |q| place_locals(q, f));
    if let Terminator::Drop { flag: Some(l), .. } = &mut b.term {
        f(l);
    }
}

pub(crate) fn place_locals(p: &mut Place, f: &mut dyn FnMut(&mut LocalId)) {
    if let Root::Local(l) = &mut p.root {
        f(l);
    }
    for pr in &mut p.proj {
        if let Proj::Index(l) = pr {
            f(l);
        }
    }
}
