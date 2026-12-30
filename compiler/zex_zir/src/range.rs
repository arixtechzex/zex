//! Removes overflow checks that can never fail.
//!
//! Every `+ - *` on integers is checked. In `loop i in 0..xs.len() { a[i + 1] }`
//! the addition can't overflow, because `i` is less than a length. This pass tracks
//! the range of values each local can have at each point, and removes the check if
//! the result is certain to fit into its type.
//!
//! Only locals with a number that can't be written through a pointer are tracked.
//! Anything else may have any value of its type. We learn from constants, lengths,
//! operations on known numbers, branches, and, for functions that are only ever
//! called by name, the arguments of all their calls.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use crate::elab;
use crate::flow::{edges, rvalue_operands, term_operands};
use crate::inline::callees_first;
use crate::ir::*;
use crate::pay;

/// Leave functions alone that would need more facts than this.
const MOST: usize = 2_000_000;

/// The numbers from `lo` to `hi`, inclusive.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Span {
    lo: i128,
    hi: i128,
}

impl Span {
    fn new(lo: i128, hi: i128) -> Span {
        Span { lo, hi }
    }
    fn one(n: i128) -> Span {
        Span { lo: n, hi: n }
    }
    fn has(self, n: i128) -> bool {
        self.lo <= n && n <= self.hi
    }
    fn within(self, o: Span) -> bool {
        o.lo <= self.lo && self.hi <= o.hi
    }
    fn both(self, o: Span) -> Option<Span> {
        let s = Span::new(self.lo.max(o.lo), self.hi.min(o.hi));
        (s.lo <= s.hi).then_some(s)
    }
    fn either(self, o: Span) -> Span {
        Span::new(self.lo.min(o.lo), self.hi.max(o.hi))
    }
    /// Range of the results of applying `op` to the ends of both spans.
    fn corners(self, o: Span, op: impl Fn(i128, i128) -> i128) -> Span {
        let x = [
            op(self.lo, o.lo),
            op(self.lo, o.hi),
            op(self.hi, o.lo),
            op(self.hi, o.hi),
        ];
        x.iter()
            .fold(Span::one(x[0]), |s, n| s.either(Span::one(*n)))
    }
}

/// All numbers of a type. `None` if it isn't an integer type.
fn limits(m: &Module, t: TyId) -> Option<Span> {
    match m.ty(t) {
        Ty::Int(k) => Some(Span::new(k.min(), k.max())),
        Ty::Duration | Ty::Size => Some(Span::new(i64::MIN.into(), i64::MAX.into())),
        Ty::Char => Some(Span::new(0, u32::MAX.into())),
        _ => None,
    }
}

pub fn range(m: &mut Module) {
    let refs: Vec<Vec<FuncId>> = m.funcs.iter().map(called).collect();
    let (order, cyclic) = callees_first(&refs, |_| false);
    let mut known = Known {
        rets: vec![None; m.funcs.len()],
        args: vec![None; m.funcs.len()],
        open: open(m),
    };
    for (o, c) in known.open.iter_mut().zip(cyclic) {
        *o |= c;
    }
    // First the results of each function, for arbitrary arguments.
    for &g in &order {
        let f = m.func(g);
        m.at(g.ix());
        if !f.blocks.is_empty() && limits(m, f.ret_ty()).is_some() {
            known.rets[g.ix()] = Cx::new(m, f, None, &known).and_then(|c| c.gives_back());
        }
    }
    // Callers come before the functions they call.
    for &g in order.iter().rev() {
        let f = m.func(g);
        m.at(g.ix());
        if f.blocks.is_empty() {
            continue;
        }
        let numbers = |h: &FuncId| {
            let h = m.func(*h);
            (1..=h.params).any(|i| limits(m, h.locals[i].ty).is_some())
        };
        let tested = f.blocks.iter().any(overflows);
        if !tested && !refs[g.ix()].iter().any(numbers) {
            continue;
        }
        let args = if known.open[g.ix()] {
            None
        } else {
            known.args[g.ix()].take()
        };
        let proofs = match Cx::new(m, f, args.as_deref(), &known) {
            Some(c) => {
                let (proofs, calls) = c.proofs();
                for (h, args) in calls {
                    known.call(h, args);
                }
                proofs
            }
            None => {
                for h in &refs[g.ix()] {
                    known.open[h.ix()] = true;
                }
                Vec::new()
            }
        };
        if !proofs.is_empty() {
            pay(m.func(g).weight());
            let mut f = m.func(g).clone();
            leave_out(&mut f, &proofs);
            m.funcs[g.ix()] = f;
        }
    }
}

/// What functions know about each other
struct Known {
    rets: Vec<Option<Span>>,
    /// Ranges of the arguments in all calls seen so far. `None` if there
    /// haven't been any.
    args: Vec<Option<Vec<Option<Span>>>>,
    /// Functions that may be called with any arguments.
    open: Vec<bool>,
}

impl Known {
    fn call(&mut self, g: FuncId, args: Vec<Option<Span>>) {
        match &mut self.args[g.ix()] {
            Some(old) => {
                for (x, y) in old.iter_mut().zip(args) {
                    *x = x.zip(y).map(|(x, y)| x.either(y));
                }
            }
            slot => *slot = Some(args),
        }
    }
}

/// The functions that `f` calls by name.
fn called(f: &Func) -> Vec<FuncId> {
    f.blocks
        .iter()
        .filter_map(|b| match &b.term {
            Terminator::Call {
                callee: Callee::Func(g),
                ..
            } => Some(*g),
            _ => None,
        })
        .collect()
}

/// Functions that aren't only called by name: those the module refers to, those
/// reachable from C, and those used as a value somewhere.
fn open(m: &mut Module) -> Vec<bool> {
    let mut open = vec![false; m.funcs.len()];
    crate::inline::each_root(m, &mut |g| open[g.ix()] = true);
    for f in &m.funcs {
        let mut op = |o: &Operand| {
            if let Operand::Const(Const::Func(g), _) = o {
                open[g.ix()] = true;
            }
        };
        for b in &f.blocks {
            for s in &b.stmts {
                if let Stmt::Assign(_, r) = s {
                    rvalue_operands(r).into_iter().for_each(&mut op);
                }
            }
            term_operands(&b.term).into_iter().for_each(&mut op);
        }
    }
    for f in &m.funcs {
        for b in &f.blocks {
            if let Terminator::Call {
                callee: Callee::Known(g),
                ..
            } = &b.term
            {
                open[g.ix()] = true;
            }
        }
    }
    open
}

/// Whether the block reports an integer overflow.
fn overflows(b: &Block) -> bool {
    let Terminator::Panic { msg, .. } = &b.term else {
        return false;
    };
    let text = matches!(msg, Operand::Const(Const::Str(s), _) if s == "integer overflow");
    text && b.stmts.iter().all(|s| matches!(s, Stmt::Line(..)))
}

// ---------------------------------------------------------------- operations

/// The result of an operation on two numbers of a type, ignoring the limits of the
/// type. `None` if unknown.
fn arith(op: BinOp, a: Span, b: Span, all: Span) -> Option<Span> {
    let bits = 128 - (all.hi - all.lo).leading_zeros();
    Some(match op {
        BinOp::Add => Span::new(a.lo + b.lo, a.hi + b.hi),
        BinOp::Sub => Span::new(a.lo - b.hi, a.hi - b.lo),
        BinOp::Mul => a.corners(b, i128::saturating_mul),
        BinOp::Div => {
            // Rounds towards zero, so for each sign of the divisor the extremes are at the
            // corners. The divisor isn't 0, which was checked before.
            let most = Span::new(1, i128::MAX);
            let least = Span::new(i128::MIN, -1);
            let part = |s: Option<Span>| s.map(|s| a.corners(s, |x, y| x / y));
            match (part(b.both(most)), part(b.both(least))) {
                (Some(x), Some(y)) => x.either(y),
                (x, y) => x.or(y)?,
            }
        }
        BinOp::Rem => {
            // The result has the sign of `a`.
            let most = b.lo.abs().max(b.hi.abs()) - 1;
            if most < 0 {
                return None;
            }
            Span::new(a.lo.clamp(-most, 0), a.hi.clamp(0, most))
        }
        BinOp::Shl => {
            let by = b.both(Span::new(0, i128::from(bits) - 1))?;
            a.corners(by, |x, n| x << n)
        }
        BinOp::Shr => {
            let by = b.both(Span::new(0, i128::from(bits) - 1))?;
            a.corners(by, |x, n| x >> n)
        }
        BinOp::BitAnd => match (a.lo >= 0, b.lo >= 0) {
            (true, true) => Span::new(0, a.hi.min(b.hi)),
            (true, false) => Span::new(0, a.hi),
            (false, true) => Span::new(0, b.hi),
            (false, false) => return None,
        },
        BinOp::BitOr | BinOp::BitXor if a.lo >= 0 && b.lo >= 0 => {
            let bits = 128 - (a.hi | b.hi).leading_zeros();
            Span::new(0, (1 << bits) - 1)
        }
        _ => return None,
    })
}

/// Whether the result is certain to fit into the type.
fn fits(op: BinOp, a: Span, b: Span, all: Span) -> bool {
    match op {
        BinOp::Div | BinOp::Rem => all.lo == 0 || a.lo > all.lo || !b.has(-1),
        _ => arith(op, a, b, all).is_some_and(|s| s.within(all)),
    }
}

/// The result of a runtime operation.
fn intrinsic(name: &str, args: &[Option<Span>], all: Span) -> Span {
    let (a, b) = (
        args.first().copied().flatten().unwrap_or(all),
        args.get(1).copied().flatten().unwrap_or(all),
    );
    let s = match name {
        "int.min" => Span::new(a.lo.min(b.lo), a.hi.min(b.hi)),
        "int.max" => Span::new(a.lo.max(b.lo), a.hi.max(b.hi)),
        // The minimum has been ruled out by a check.
        "int.abs" => Span::new(
            if a.has(0) {
                0
            } else {
                a.lo.abs().min(a.hi.abs())
            },
            a.lo.abs().max(a.hi.abs()).min(all.hi),
        ),
        "str.len" | "bytes.len" => Span::new(0, 1 << 60),
        _ => all,
    };
    s.both(all).unwrap_or(all)
}

// ------------------------------------------------------------- one function

/// How this pass sees a local
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Other,
    /// A number
    Number,
    /// The result of a checked operation, with the number in field 0
    Pair,
}

type State = Vec<Span>;

struct Cx<'a> {
    m: &'a Module,
    f: &'a Func,
    known: &'a Known,
    /// Terminators replaced by `thread`.
    terms: Vec<Option<Terminator>>,
    /// Whether a local only changes where it's named.
    own: Vec<bool>,
    kind: Vec<Kind>,
    /// The numbers that the type of each local allows.
    all: Vec<Span>,
    /// The tracked locals that are live at the start of each block.
    live: Vec<Vec<LocalId>>,
    /// Their ranges there. `None` if the block isn't reached.
    ins: Vec<Option<State>>,
    /// The blocks in reverse postorder.
    order: Vec<usize>,
    /// The range of each local at the current point.
    now: Vec<Span>,
    /// For a pair, the range of the number if it did fit. `None` if it can't.
    fit: Vec<Option<Span>>,
    /// The block and statement that last assigned a local.
    def: Vec<(usize, usize)>,
    /// Values of `now` to restore after looking at a branch.
    old: Vec<(LocalId, Span)>,
}

const NO: usize = usize::MAX;

impl<'a> Cx<'a> {
    /// Computes the ranges at the start of each block. `None` if that would
    /// take too much work.
    fn new(
        m: &'a Module,
        f: &'a Func,
        args: Option<&[Option<Span>]>,
        known: &'a Known,
    ) -> Option<Cx<'a>> {
        pay(2 * f.weight() + f.locals.len());
        let own = own(f);
        let (kind, all) = followed(m, f, &own);
        let n = f.locals.len();
        let mut c = Cx {
            m,
            f,
            known,
            terms: thread(f, &own),
            own,
            kind,
            now: all.clone(),
            all,
            live: Vec::new(),
            ins: vec![None; f.blocks.len()],
            order: Vec::new(),
            fit: vec![None; n],
            def: vec![(NO, 0); n],
            old: Vec::new(),
        };
        c.live()?;
        let first = c.live[0].iter().map(|l| {
            let given = args.and_then(|a| *a.get(l.ix().wrapping_sub(1))?);
            let all = c.all[l.ix()];
            given.and_then(|s| s.both(all)).unwrap_or(all)
        });
        c.ins[0] = Some(first.collect());
        c.find()?;
        Some(c)
    }

    fn term(&self, b: usize) -> &Terminator {
        self.terms[b].as_ref().unwrap_or(&self.f.blocks[b].term)
    }

    /// The tracked local whose number is at `p`.
    fn number(&self, p: &Place) -> Option<LocalId> {
        let l = p.root_local()?;
        match (self.kind[l.ix()], &p.proj[..]) {
            (Kind::Number, []) | (Kind::Pair, [Proj::Field(0)]) => Some(l),
            _ => None,
        }
    }

    fn number_of(&self, o: &Operand) -> Option<LocalId> {
        match o {
            Operand::Copy(p) | Operand::Move(p) => self.number(p),
            Operand::Const(..) => None,
        }
    }

    /// Computes `live`, going backwards from each use to the assignments.
    fn live(&mut self) -> Option<()> {
        let f = self.f;
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); f.blocks.len()];
        for b in 0..f.blocks.len() {
            for (s, _) in edges(self.term(b)) {
                preds[s.ix()].push(b);
            }
        }
        // For each local, the blocks that read it before assigning it, and the
        // blocks that assign it.
        let mut reads: Vec<Vec<usize>> = vec![Vec::new(); f.locals.len()];
        let mut fills: Vec<Vec<usize>> = vec![Vec::new(); f.locals.len()];
        for (b, blk) in f.blocks.iter().enumerate() {
            let mut read = |os: Vec<&Operand>, fills: &[Vec<usize>]| {
                for l in os.into_iter().filter_map(|o| self.number_of(o)) {
                    let l = l.ix();
                    if fills[l].last() != Some(&b) && reads[l].last() != Some(&b) {
                        reads[l].push(b);
                    }
                }
            };
            for s in &blk.stmts {
                if let Stmt::Assign(p, r) = s {
                    read(rvalue_operands(r), &fills);
                    if let Some(l) = p.as_local() {
                        fills[l.ix()].push(b);
                    }
                }
            }
            let t = self.term(b);
            read(term_operands(t), &fills);
            if matches!(t, Terminator::Return) {
                read(vec![&Operand::Copy(Place::local(LocalId(0)))], &fills);
            }
        }
        self.live = vec![Vec::new(); f.blocks.len()];
        let mut total = 0;
        // The last local for which a block was visited, and the last one
        // that's assigned in it.
        let mut seen = vec![NO; f.blocks.len()];
        let mut made = vec![NO; f.blocks.len()];
        let mut work = Vec::new();
        for l in 0..f.locals.len() {
            if self.kind[l] == Kind::Other {
                continue;
            }
            for b in &fills[l] {
                made[*b] = l;
            }
            work.append(&mut reads[l]);
            while let Some(b) = work.pop() {
                if seen[b] == l {
                    continue;
                }
                seen[b] = l;
                pay(1);
                self.live[b].push(LocalId(l as u32));
                total += 1;
                work.extend(preds[b].iter().filter(|p| made[**p] != l));
            }
            if total > MOST {
                return None;
            }
        }
        Some(())
    }

    /// Propagates the ranges through the function until nothing changes.
    fn find(&mut self) -> Option<()> {
        let n = self.f.blocks.len();
        self.order = order(n, |b| edges(self.term(b)));
        let mut at = vec![NO; n];
        for (i, b) in self.order.iter().enumerate() {
            at[*b] = i;
        }
        let mut preds: Vec<Vec<usize>> = vec![Vec::new(); n];
        let mut head = vec![false; n];
        for &b in &self.order {
            for (s, _) in edges(self.term(b)) {
                head[s.ix()] |= at[s.ix()] <= at[b];
                if preds[s.ix()].last() != Some(&b) {
                    preds[s.ix()].push(b);
                }
            }
        }
        let steps = self.steps();
        let mut times = vec![0u32; n];
        let mut work = BinaryHeap::from([Reverse(0)]);
        let mut queued = vec![false; n];
        let mut left = 100 * n + 1000;
        while let Some(Reverse(i)) = work.pop() {
            let b = self.order[i];
            queued[b] = false;
            left = left.checked_sub(1)?;
            for (s, new) in self.leave(b, NO) {
                // Only count back edges. If a range grows on the way into this loop, that's
                // because of a loop around it.
                let round = at[s] <= i;
                let changed = match self.ins[s].take() {
                    None => {
                        self.ins[s] = Some(new);
                        true
                    }
                    Some(mut old) => {
                        times[s] += u32::from(round);
                        let mut changed = false;
                        for ((x, y), l) in old.iter_mut().zip(new).zip(&self.live[s]) {
                            let mut z = x.either(y);
                            if z != *x {
                                changed = true;
                                if round && times[s] > 4 {
                                    let all = self.all[l.ix()];
                                    z = widen(*x, z, all, &steps, times[s] < 40);
                                }
                                *x = z;
                            }
                        }
                        self.ins[s] = Some(old);
                        changed
                    }
                };
                if changed && !queued[s] {
                    queued[s] = true;
                    work.push(Reverse(at[s]));
                }
            }
        }
        // Widening may have gone too far at loop heads. Recompute the ranges there
        // from all incoming edges.
        let again = if head.contains(&true) { 2 } else { 0 };
        for _ in 0..again {
            for i in 1..self.order.len() {
                let b = self.order[i];
                let Some(old) = self.ins[b].take() else {
                    continue;
                };
                let mut sum: Option<State> = None;
                for &p in &preds[b] {
                    if p == b {
                        self.ins[b] = Some(old.clone());
                    }
                    for (_, new) in self.leave(p, b) {
                        sum = Some(match sum {
                            None => new,
                            Some(s) => s.iter().zip(&new).map(|(x, y)| x.either(*y)).collect(),
                        });
                    }
                }
                self.ins[b] = sum.map(|s| {
                    let both = |(x, y): (&Span, &Span)| x.both(*y).unwrap_or(*y);
                    s.iter().zip(&old).map(both).collect()
                });
            }
        }
        Some(())
    }

    /// The numbers used in comparisons and their neighbors, since a loop counter often
    /// ends at one of them.
    fn steps(&self) -> Vec<i128> {
        let mut v = vec![0];
        for b in &self.f.blocks {
            for s in &b.stmts {
                let Stmt::Assign(_, Rvalue::BinOp(op, x, y)) = s else {
                    continue;
                };
                for o in [x, y] {
                    if let (true, Some(n)) = (op.is_cmp(), constant(o)) {
                        v.extend([n - 1, n, n + 1]);
                    }
                }
            }
        }
        v.sort();
        v.dedup();
        v
    }

    // ------------------------------------------------------------ one block

    /// The exits of block `b` that can be taken, with the ranges there. Only those to
    /// `to`, unless that's `NO`.
    fn leave(&mut self, b: usize, to: usize) -> Vec<(usize, State)> {
        let mut out = Vec::new();
        pay(1 + self.f.blocks[b].stmts.len() / 2 + self.live[b].len() / 8);
        if !self.run(b) {
            return out;
        }
        let t = self.term(b).clone();
        let mut go = |c: &mut Self, s: BlockId, can: bool| {
            if can && (to == NO || to == s.ix()) {
                pay(1 + c.live[s.ix()].len() / 4);
                let st = c.live[s.ix()].iter().map(|l| c.now[l.ix()]).collect();
                out.push((s.ix(), st));
            }
            c.back();
        };
        match &t {
            Terminator::Branch(c, x, y) => {
                for (s, yes) in [(x, true), (y, false)] {
                    let can = self.assume(b, c, yes);
                    go(self, *s, can);
                }
            }
            Terminator::Switch(o, cases, other) => {
                let l = self.number_of(o);
                for (n, s) in cases {
                    let can = l.is_none_or(|l| self.narrow(b, l, Span::one(*n)));
                    go(self, *s, can);
                }
                let mut can = true;
                if let Some(l) = l.filter(|_| cases.len() < 100) {
                    let mut s = self.now[l.ix()];
                    while can && cases.iter().any(|c| c.0 == s.lo) {
                        s.lo += 1;
                        can = s.lo <= s.hi;
                    }
                    while can && cases.iter().any(|c| c.0 == s.hi) {
                        s.hi -= 1;
                        can = s.lo <= s.hi;
                    }
                    can = can && self.narrow(b, l, s);
                }
                go(self, *other, can);
            }
            _ => {
                for (s, unwind) in edges(&t) {
                    if unwind {
                        // The call may have done anything before it unwound.
                        for i in 0..self.live[s.ix()].len() {
                            let l = self.live[s.ix()][i];
                            self.set(l, self.all[l.ix()]);
                        }
                    } else if let Terminator::Call {
                        callee, args, dest, ..
                    } = &t
                    {
                        if let Some(l) = dest.as_local().filter(|l| self.follows(*l)) {
                            let s = self.gives(callee, args, self.all[l.ix()]);
                            self.set(l, s);
                        }
                    }
                    go(self, s, true);
                }
            }
        }
        out
    }

    fn follows(&self, l: LocalId) -> bool {
        self.kind[l.ix()] != Kind::Other
    }

    /// The range of a call's result.
    fn gives(&self, callee: &Callee, args: &[Operand], all: Span) -> Span {
        let s = match callee {
            Callee::Func(g) => self.known.rets[g.ix()].unwrap_or(all),
            Callee::Intrinsic(n, _) => {
                let args: Vec<_> = args.iter().map(|a| self.value(a)).collect();
                intrinsic(n, &args, all)
            }
            _ => all,
        };
        s.both(all).unwrap_or(all)
    }

    /// Changes `now` until the next call of `back`.
    fn set(&mut self, l: LocalId, s: Span) {
        self.old.push((l, self.now[l.ix()]));
        self.now[l.ix()] = s;
    }

    fn back(&mut self) {
        while let Some((l, s)) = self.old.pop() {
            self.now[l.ix()] = s;
        }
    }

    /// Applies the statements of a block. Returns false if it's never reached.
    fn run(&mut self, b: usize) -> bool {
        let Some(st) = &self.ins[b] else {
            return false;
        };
        for (l, s) in self.live[b].iter().zip(st) {
            self.now[l.ix()] = *s;
        }
        let f = self.f;
        for (i, s) in f.blocks[b].stmts.iter().enumerate() {
            let Stmt::Assign(p, r) = s else { continue };
            let Some(l) = p.as_local() else { continue };
            if self.follows(l) {
                let s = self.result(l, r);
                self.now[l.ix()] = s;
            }
            self.def[l.ix()] = (b, i);
        }
        true
    }

    /// The range of an operand. `None` if it isn't a number.
    fn value(&self, o: &Operand) -> Option<Span> {
        match o {
            Operand::Const(..) => constant(o).map(Span::one),
            Operand::Copy(p) | Operand::Move(p) => match self.number(p) {
                Some(l) => Some(self.now[l.ix()]),
                None => limits(self.m, self.m.place_ty(self.f, p).ok()?),
            },
        }
    }

    fn is_bool(&self, o: &Operand) -> bool {
        match o {
            Operand::Const(_, t) => matches!(self.m.ty(*t), Ty::Bool),
            Operand::Copy(p) | Operand::Move(p) => {
                let t = self.m.place_ty(self.f, p);
                t.is_ok_and(|t| matches!(self.m.ty(t), Ty::Bool))
            }
        }
    }

    /// The range of local `l` after assigning `r` to it.
    fn result(&mut self, l: LocalId, r: &Rvalue) -> Span {
        let all = self.all[l.ix()];
        let s = match r {
            Rvalue::CheckedBinOp(op, x, y) if self.kind[l.ix()] == Kind::Pair => {
                let (x, y) = (self.value(x).unwrap_or(all), self.value(y).unwrap_or(all));
                let s = arith(*op, x, y, all).unwrap_or(all);
                self.fit[l.ix()] = s.both(all);
                // Field 0 has the low bits if the number doesn't fit.
                Some(s).filter(|s| s.within(all))
            }
            _ if self.kind[l.ix()] == Kind::Pair => None,
            Rvalue::Use(o) => self.value(o),
            Rvalue::BinOp(op, x, y) => {
                let (a, b) = (self.value(x).unwrap_or(all), self.value(y).unwrap_or(all));
                let s = arith(*op, a, b, all).filter(|s| s.within(all));
                // Counters in ZIR never go past their limit.
                let counts = matches!(op, BinOp::Add | BinOp::Sub)
                    && self.number_of(x) == Some(l)
                    && constant(y) == Some(1);
                match s {
                    None if counts => arith(*op, a, b, all).and_then(|s| s.both(all)),
                    s => s,
                }
            }
            Rvalue::UnOp(UnOp::Neg, x) => self.value(x).map(|a| Span::new(-a.hi, -a.lo)),
            Rvalue::UnOp(UnOp::BitNot, x) => self
                .value(x)
                .map(|a| Span::new(all.lo + all.hi - a.hi, all.lo + all.hi - a.lo)),
            Rvalue::Cast(x, _) => match self.value(x) {
                None if self.is_bool(x) => Some(Span::new(0, 1)),
                s => s,
            },
            Rvalue::Len(p) => {
                let t = self.m.place_ty(self.f, p).ok();
                Some(match t.map(|t| self.m.ty(t)) {
                    Some(Ty::Array(_, n)) => Span::one(i128::from(*n)),
                    // The backend tells the C compiler the same.
                    Some(Ty::List(t)) => {
                        let one = self.m.layout(*t).0.max(1);
                        Span::new(0, i128::from(i64::MAX as u64 / one))
                    }
                    _ => Span::new(0, 1 << 60),
                })
            }
            _ => None,
        };
        s.filter(|s| s.within(all)).unwrap_or(all)
    }

    // ------------------------------------------------------------- branches

    /// Whether `l` still has the value that statement `i` of
    /// block `b` read.
    fn same(&self, b: usize, l: LocalId, i: usize) -> bool {
        let (at, k) = self.def[l.ix()];
        at != b || k < i
    }

    /// The statement in block `b` that assigned the current value of `l`.
    fn from(&self, b: usize, l: LocalId) -> Option<(usize, &'a Rvalue)> {
        let (at, i) = self.def[l.ix()];
        if at != b {
            return None;
        }
        match &self.f.blocks[b].stmts[i] {
            Stmt::Assign(_, r) => Some((i, r)),
            _ => None,
        }
    }

    /// Applies what we learn if `c` is `yes` at the end of block `b`. Returns false
    /// if that's impossible.
    fn assume(&mut self, b: usize, c: &Operand, yes: bool) -> bool {
        let p = match c {
            Operand::Const(Const::Bool(x), _) => return *x == yes,
            Operand::Copy(p) | Operand::Move(p) => p,
            Operand::Const(..) => return true,
        };
        let Some(l) = p.root_local() else {
            return true;
        };
        let Some((i, r)) = self.from(b, l).filter(|_| self.own[l.ix()]) else {
            return true;
        };
        if self.kind[l.ix()] == Kind::Pair {
            return match (r, &p.proj[..]) {
                (Rvalue::CheckedBinOp(..), [Proj::Field(1)]) if !yes => match self.fit[l.ix()] {
                    Some(s) => self.narrow(b, l, s),
                    None => false,
                },
                (Rvalue::CheckedBinOp(..), [Proj::Field(1)]) => {
                    self.fit[l.ix()] != Some(self.now[l.ix()])
                        || self.now[l.ix()] == self.all[l.ix()]
                }
                _ => true,
            };
        }
        if !p.proj.is_empty() {
            return true;
        }
        match r {
            Rvalue::Use(o) if self.kept(b, o, i) => self.assume(b, o, yes),
            Rvalue::UnOp(UnOp::Not, o) if self.kept(b, o, i) => self.assume(b, o, !yes),
            Rvalue::BinOp(op, x, y) if op.is_cmp() => self.compare(b, i, (*op, x, y), yes),
            _ => true,
        }
    }

    /// Whether an operand of statement `i` is a constant, or a local that
    /// hasn't changed since.
    fn kept(&self, b: usize, o: &Operand, i: usize) -> bool {
        match o {
            Operand::Const(..) => true,
            Operand::Copy(p) => p.root_local().is_none_or(|l| self.same(b, l, i)),
            Operand::Move(_) => false,
        }
    }

    /// Like `assume`, for the comparison in statement `i`.
    fn compare(&mut self, b: usize, i: usize, c: (BinOp, &Operand, &Operand), yes: bool) -> bool {
        let (op, x, y) = c;
        let side = |o: &Operand| {
            let l = self.number_of(o);
            match l {
                Some(l) if !self.same(b, l, i) => (None, Some(self.all[l.ix()])),
                l => (l, self.value(o)),
            }
        };
        let ((lx, sx), (ly, sy)) = (side(x), side(y));
        let (Some(sx), Some(sy)) = (sx, sy) else {
            return true;
        };
        let op = match (op, yes) {
            (op, true) => op,
            (BinOp::Lt, _) => BinOp::Ge,
            (BinOp::Le, _) => BinOp::Gt,
            (BinOp::Gt, _) => BinOp::Le,
            (BinOp::Ge, _) => BinOp::Lt,
            (BinOp::Eq, _) => BinOp::Ne,
            _ => BinOp::Eq,
        };
        let (nx, ny) = match op {
            BinOp::Lt => (below(sy.hi - 1), above(sx.lo + 1)),
            BinOp::Le => (below(sy.hi), above(sx.lo)),
            BinOp::Gt => (above(sy.lo + 1), below(sx.hi - 1)),
            BinOp::Ge => (above(sy.lo), below(sx.hi)),
            BinOp::Eq => (sy, sx),
            _ => {
                let (Some(nx), Some(ny)) = (without(sx, sy), without(sy, sx)) else {
                    return false;
                };
                (nx, ny)
            }
        };
        if sx.both(nx).is_none() || sy.both(ny).is_none() {
            return false;
        }
        lx.is_none_or(|l| self.narrow(b, l, nx)) && ly.is_none_or(|l| self.narrow(b, l, ny))
    }

    /// Narrows `l` to `to` at the end of block `b`, and also the locals in the block
    /// that its value was copied or cast from.
    fn narrow(&mut self, b: usize, mut l: LocalId, mut to: Span) -> bool {
        loop {
            let now = self.now[l.ix()];
            let Some(s) = now.both(to) else {
                return false;
            };
            if s == now {
                return true;
            }
            self.set(l, s);
            let Some((i, r)) = self.from(b, l) else {
                return true;
            };
            let (Rvalue::Use(o) | Rvalue::Cast(o, _)) = r else {
                return true;
            };
            let Some(x) = self.number_of(o).filter(|x| self.same(b, *x, i)) else {
                return true;
            };
            let (was, all, from) = (self.now[x.ix()], self.all[l.ix()], self.all[x.ix()]);
            to = if was.within(all) {
                s
            } else if from.hi - from.lo <= all.hi - all.lo {
                // The source type has at most as many values, so it's either the same number or
                // the one with the same bits.
                let size = all.hi - all.lo + 1;
                let sums = [-size, 0, size].map(|d| Span::new(s.lo + d, s.hi + d).both(was));
                match sums.into_iter().flatten().reduce(Span::either) {
                    Some(s) => s,
                    None => return false,
                }
            } else {
                return true;
            };
            l = x;
        }
    }

    // ------------------------------------------------------------ results

    /// The range of the function's result.
    fn gives_back(mut self) -> Option<Span> {
        let mut all: Option<Span> = None;
        for b in 0..self.f.blocks.len() {
            if matches!(self.term(b), Terminator::Return) && self.run(b) {
                let s = self.now[0];
                all = Some(all.map_or(s, |x| x.either(s)));
            }
        }
        all.filter(|_| self.kind[0] == Kind::Number)
    }

    /// The checks that can never fail, and the ranges of the arguments in calls
    /// of other functions.
    #[allow(clippy::type_complexity)]
    fn proofs(mut self) -> (Vec<(usize, BlockId)>, Vec<(FuncId, Vec<Option<Span>>)>) {
        let (mut proofs, mut calls) = (Vec::new(), Vec::new());
        for k in 0..self.order.len() {
            let b = self.order[k];
            if !self.run(b) {
                continue;
            }
            let f = self.f;
            match &f.blocks[b].term {
                Terminator::Call {
                    callee: Callee::Func(g),
                    args,
                    ..
                } => calls.push((*g, args.iter().map(|a| self.value(a)).collect())),
                Terminator::Branch(c, x, y) => {
                    let (bad, ok) = if overflows(&f.blocks[x.ix()]) {
                        (true, *y)
                    } else if overflows(&f.blocks[y.ix()]) {
                        (false, *x)
                    } else {
                        continue;
                    };
                    let pair = match c {
                        Operand::Copy(p) => p
                            .root_local()
                            .filter(|l| self.kind[l.ix()] == Kind::Pair)
                            .and_then(|l| Some((l, self.from(b, l)?))),
                        _ => None,
                    };
                    let Some((l, (i, r))) = pair else {
                        if !self.assume(b, c, bad) {
                            proofs.push((b, ok));
                        }
                        self.back();
                        continue;
                    };
                    let Rvalue::CheckedBinOp(op, x, y) = r else {
                        continue;
                    };
                    // The operands may have changed since.
                    let kept = self.kept(b, x, i) && self.kept(b, y, i);
                    let all = self.all[l.ix()];
                    let (Some(x), Some(y)) = (self.value(x), self.value(y)) else {
                        continue;
                    };
                    if kept && fits(*op, x, y, all) {
                        proofs.push((b, ok));
                    }
                }
                _ => {}
            }
        }
        (proofs, calls)
    }
}

fn below(n: i128) -> Span {
    Span::new(i128::MIN, n)
}

fn above(n: i128) -> Span {
    Span::new(n, i128::MAX)
}

/// `a` if it isn't equal to `b`. Can only cut off an end, if `b` is exactly that number.
fn without(a: Span, b: Span) -> Option<Span> {
    if b.lo != b.hi || !a.has(b.lo) {
        return Some(a);
    }
    match (a.lo == b.lo, a.hi == b.lo) {
        (true, true) => None,
        (true, false) => Some(Span::new(a.lo + 1, a.hi)),
        (false, true) => Some(Span::new(a.lo, a.hi - 1)),
        _ => Some(a),
    }
}

/// For a `new` that's wider than `old`, goes to the next of the `steps`, or else to
/// the limit of the type. That way we don't follow a loop through all its iterations.
fn widen(old: Span, new: Span, all: Span, steps: &[i128], try_steps: bool) -> Span {
    let steps = if try_steps { steps } else { &[] };
    let lo = match new.lo < old.lo {
        true => steps[..steps.partition_point(|n| *n <= new.lo)]
            .last()
            .copied(),
        false => Some(old.lo),
    };
    let hi = match new.hi > old.hi {
        true => steps.get(steps.partition_point(|n| *n < new.hi)).copied(),
        false => Some(old.hi),
    };
    Span::new(
        lo.unwrap_or(all.lo).max(all.lo),
        hi.unwrap_or(all.hi).min(all.hi),
    )
}

fn constant(o: &Operand) -> Option<i128> {
    match o {
        Operand::Const(Const::Int(n, _), _) => Some(*n),
        Operand::Const(Const::Duration(n) | Const::Size(n), _) => Some(i128::from(*n)),
        Operand::Const(Const::Char(c), _) => Some(i128::from(u32::from(*c))),
        _ => None,
    }
}

/// Locals that only change where they are named, and only as a whole, rather than
/// through a pointer or in parts.
fn own(f: &Func) -> Vec<bool> {
    let mut own = vec![true; f.locals.len()];
    let mut other = |p: &Place| {
        if let Some(l) = p.root_local() {
            own[l.ix()] = false;
        }
    };
    for b in &f.blocks {
        for s in &b.stmts {
            match s {
                Stmt::Assign(p, r) => {
                    if !p.proj.is_empty() {
                        other(p);
                    }
                    if let Rvalue::Ref(q, true) = r {
                        other(q);
                    }
                }
                Stmt::Forget(l) | Stmt::Init(l) => other(&Place::local(*l)),
                Stmt::Line(..) | Stmt::Tidy(_) => {}
            }
        }
        if let Terminator::Call { dest, .. } = &b.term {
            if !dest.proj.is_empty() {
                other(dest);
            }
        }
    }
    own
}

/// How this pass sees each local, and the numbers its type allows.
fn followed(m: &Module, f: &Func, own: &[bool]) -> (Vec<Kind>, Vec<Span>) {
    let one = |(l, own): (&LocalDecl, &bool)| {
        let (k, s) = match (limits(m, l.ty), m.ty(l.ty)) {
            (Some(s), _) => (Kind::Number, Some(s)),
            (_, Ty::Tuple(ts)) if ts.len() == 2 && matches!(m.ty(ts[1]), Ty::Bool) => {
                (Kind::Pair, limits(m, ts[0]))
            }
            _ => (Kind::Other, None),
        };
        match s {
            Some(s) if *own => (k, s),
            _ => (Kind::Other, s.unwrap_or(Span::one(0))),
        }
    };
    f.locals.iter().zip(own).map(one).unzip()
}

/// An `if a && b` leads to a block that only branches on the result, a local that
/// each predecessor has just assigned. Here we pretend that the predecessors branch
/// themselves, so what we learn from `b` isn't lost in between. The program still
/// has the block, but we can't prove anything in it because it doesn't contain the
/// statement that assigns the local.
fn thread(f: &Func, own: &[bool]) -> Vec<Option<Terminator>> {
    let mut terms = vec![None; f.blocks.len()];
    for (b, blk) in f.blocks.iter().enumerate() {
        let Terminator::Goto(to) = &blk.term else {
            continue;
        };
        let next = &f.blocks[to.ix()];
        let Terminator::Branch(c, x, y) = &next.term else {
            continue;
        };
        if next.stmts.iter().any(|s| !matches!(s, Stmt::Line(..))) {
            continue;
        }
        let Operand::Copy(p) = c else { continue };
        if !p.as_local().is_some_and(|l| own[l.ix()]) {
            continue;
        }
        let fills = |s: &&Stmt| matches!(s, Stmt::Assign(q, _) if q == p);
        let Some(Stmt::Assign(_, r)) = blk.stmts.iter().rev().find(fills) else {
            continue;
        };
        terms[b] = Some(match r {
            Rvalue::Use(Operand::Const(Const::Bool(v), _)) => {
                Terminator::Goto(if *v { *x } else { *y })
            }
            _ => next.term.clone(),
        });
    }
    terms
}

/// The reachable blocks in reverse postorder: apart from loops, predecessors come first.
pub(crate) fn order(n: usize, next: impl Fn(usize) -> Vec<(BlockId, bool)>) -> Vec<usize> {
    let mut seen = vec![false; n];
    let mut out = Vec::with_capacity(n);
    let mut walk = vec![(0, next(0))];
    seen[0] = true;
    while let Some((b, left)) = walk.last_mut() {
        match left.pop() {
            Some((s, _)) if !seen[s.ix()] => {
                seen[s.ix()] = true;
                walk.push((s.ix(), next(s.ix())));
            }
            Some(_) => {}
            None => {
                out.push(*b);
                walk.pop();
            }
        }
    }
    out.reverse();
    out
}

// ---------------------------------------------------------------- the change

/// Removes the checks at the end of the given blocks, each listed with the block it
/// continues in if all is well. The operation itself stays the same. Without the
/// check it returns the low bits if the result doesn't fit, so we never tell the C
/// compiler what we've proved.
pub(crate) fn leave_out(f: &mut Func, tests: &[(usize, BlockId)]) {
    for (b, ok) in tests {
        f.blocks[*b].term = Terminator::Goto(*ok);
    }
    elab::simplify(f);
}
