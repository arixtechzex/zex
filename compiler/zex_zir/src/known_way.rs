//! Copies a function without the paths that are known never to be taken, for the
//! second borrow check.
//!
//! `a && b` is lowered to a `bool`: one block stores the value of `b`, another stores `false`,
//! and both continue in a block that branches on it. That graph contains the path "`a` was false,
//! but the branch goes to where `a && b` holds", which is never taken. So for `if k && x != none
//! { … x … }`, there was a path to the use of `x` that never tested `x`, and the check rejected
//! it. In the copy, the block that stores the constant jumps straight to the right target.
//!
//! **The check reads the copy, but code is generated from the original function.** This
//! is sound because we only remove edges that no execution takes: a block that has just
//! stored `r = false` and jumps to `branch r [t, f]` never continues in `t`. So every
//! execution of the original corresponds step by step to a path through the copy, with
//! the same statements except for the test of the `bool`, and whatever the check proves
//! for all paths through the copy holds for every execution. What must never happen is
//! the opposite: if the copy lacked an edge that some execution takes, the check would
//! have a hole, and no miscompiled code would reveal it. That's what the tests below
//! are for, as well as `joined_wrongly_is_seen` in `zex_cli/tests/zir_borrow.rs`.
//!
//! We don't generate code from the copy because the C compiler then produces
//! different machine code, which is sometimes slower (by a fifth for `mandelbrot`).
//!
//! Only the following forms are changed, and only if `r` has no name, i.e. doesn't
//! come from the source:
//! which no program wrote:
//!
//! ```text
//! P:  …  r = true|false          goto J
//! J:  (nothing)                  branch r [t, f]
//! J:  n = not r                  branch n [t, f]     `n` is read there only
//! J:  n = copy r                 branch n [t, f]     the guard of a `match`
//! ```

use crate::elab;
use crate::ir::*;
use crate::pay;
use crate::region::{each_place, place_locals, term_places};

#[cfg(feature = "internal-switches")]
thread_local! {
    /// For tests only (`crate::join_wrongly`)
    static WRONGLY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(feature = "internal-switches")]
pub(crate) fn set_wrongly(on: bool) {
    WRONGLY.with(|c| c.set(on));
}

#[cfg(feature = "internal-switches")]
fn wrongly() -> bool {
    WRONGLY.with(|c| c.get())
}

/// A released `zex` doesn't have this switch.
#[cfg(not(feature = "internal-switches"))]
fn wrongly() -> bool {
    false
}

/// The original functions, for `put_back`.
pub struct Before(Vec<(usize, Func)>);

/// Replaces each function that has paths to leave out by its copy.
pub fn leave_out(m: &mut Module) -> Before {
    let mut before = Vec::new();
    for i in 0..m.funcs.len() {
        m.at(i);
        pay(1 + m.funcs[i].blocks.len() / 2);
        if let Some(f) = joined(&m.funcs[i], wrongly()) {
            before.push((i, std::mem::replace(&mut m.funcs[i], f)));
        }
    }
    Before(before)
}

/// Restores the original functions, from which code is generated.
pub fn put_back(m: &mut Module, before: Before) {
    for (i, f) in before.0 {
        m.funcs[i] = f;
    }
}

/// The copy, or `None` if there's no path to leave out. With `wrongly`, jumps to
/// the wrong side of the branch, for tests.
fn joined(f: &Func, wrongly: bool) -> Option<Func> {
    // How often each local is mentioned. Counted when first needed.
    let mut named = None;
    // Most functions have no such place, so don't copy them.
    (0..f.blocks.len()).find(|&b| way(f, b, &mut named, wrongly).is_some())?;
    pay(2 * f.weight());
    let mut f = f.clone();
    for b in 0..f.blocks.len() {
        // In `!(a && b)` within `&&`, one step leads to the next. The bound is for jumps
        // that go in a circle.
        for _ in 0..f.blocks.len() {
            let Some((to, line)) = way(&f, b, &mut named, wrongly) else {
                break;
            };
            pay(1);
            let blk = &mut f.blocks[b];
            blk.stmts.extend(line);
            blk.term = Terminator::Goto(to);
        }
    }
    // The branch may now have only one predecessor, or none.
    elab::simplify(&mut f);
    Some(f)
}

/// If `b` jumps to a branch on what it has just stored, returns where that branch
/// goes, plus the line mark of the branch.
fn way(
    f: &Func,
    b: usize,
    named: &mut Option<Vec<u32>>,
    wrongly: bool,
) -> Option<(BlockId, Option<Stmt>)> {
    let blk = &f.blocks[b];
    let Terminator::Goto(j) = blk.term else {
        return None;
    };
    let last = blk.stmts.iter().rev().find(|s| !is_line(s))?;
    let Stmt::Assign(p, Rvalue::Use(Operand::Const(Const::Bool(v), _))) = last else {
        return None;
    };
    let r = p.as_local()?;
    if f.locals[r.ix()].name.is_some() {
        return None;
    }
    let join = &f.blocks[j.ix()];
    let Terminator::Branch(Operand::Copy(on), yes, no) = &join.term else {
        return None;
    };
    let on = on.as_local()?;
    let mut code = join.stmts.iter().filter(|s| !is_line(s));
    let v = match (code.next(), code.next()) {
        (None, _) if on == r => *v,
        (Some(Stmt::Assign(n, r2)), None) => {
            let (of, v) = match r2 {
                Rvalue::UnOp(UnOp::Not, Operand::Copy(of)) => (of, !*v),
                Rvalue::Use(Operand::Copy(of)) => (of, *v),
                _ => return None,
            };
            if n.as_local() != Some(on) || of.as_local() != Some(r) || on == r {
                return None;
            }
            // It's set here and read by the branch, and nowhere else. `return` reads `_0`
            // without mentioning it.
            let named = named.get_or_insert_with(|| count(f));
            if on.ix() == 0 || named.get(on.ix()) != Some(&2) {
                return None;
            }
            v
        }
        _ => return None,
    };
    let line = join.stmts.iter().rev().find(|s| is_line(s)).cloned();
    Some((if v != wrongly { *yes } else { *no }, line))
}

fn is_line(s: &Stmt) -> bool {
    matches!(s, Stmt::Line(..))
}

fn count(f: &Func) -> Vec<u32> {
    let mut n = vec![0u32; f.locals.len()];
    pay(f.weight());
    for b in &f.blocks {
        let mut b = b.clone();
        let mut one = |p: &mut Place| {
            place_locals(p, &mut |l| {
                if let Some(x) = n.get_mut(l.ix()) {
                    *x = x.saturating_add(1);
                }
            })
        };
        for s in &mut b.stmts {
            each_place(s, &mut one);
        }
        term_places(&mut b.term, &mut one);
        for s in &b.stmts {
            if let Stmt::Forget(l) | Stmt::Init(l) = s {
                n[l.ix()] = u32::MAX;
            }
        }
        if let Terminator::Drop { flag: Some(l), .. } = &b.term {
            n[l.ix()] = u32::MAX;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    const T: BlockId = BlockId(4);
    const F: BlockId = BlockId(5);

    fn l(i: u32) -> Place {
        Place::local(LocalId(i))
    }

    /// What's between the join and its branch.
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Form {
        Bare,
        Not,
        Copied,
    }

    /// `fn f(_1: bool, _2: bool)`: bb0 branches on `_1`, either to bb1, where `_3 =
    /// <v>`, or to bb2, where `_3 = _2`. Both go to bb3, which branches to bb4 or bb5.
    /// Those two leave different marks in `_5`.
    fn func(form: Form, v: bool) -> Func {
        let mut m = Module::default();
        let (void, bool_) = (m.intern(Ty::Void), m.intern(Ty::Bool));
        let int = m.intern(Ty::Int(IntK::Int));
        let local = |ty, kind, name: Option<&str>| LocalDecl {
            ty,
            kind,
            name: name.map(Into::into),
        };
        let block = |stmts, term| Block {
            stmts,
            term,
            cleanup: false,
        };
        let set = |v| Rvalue::Use(Operand::Const(Const::Bool(v), bool_));
        let mark = |v| {
            let c = Operand::Const(Const::Int(v, IntK::Int), int);
            vec![Stmt::Assign(l(5), Rvalue::Use(c))]
        };
        let (between, on) = match form {
            Form::Bare => (Vec::new(), 3),
            Form::Not => {
                let n = Rvalue::UnOp(UnOp::Not, Operand::Copy(l(3)));
                (vec![Stmt::Assign(l(4), n)], 4)
            }
            Form::Copied => {
                let n = Rvalue::Use(Operand::Copy(l(3)));
                (vec![Stmt::Assign(l(4), n)], 4)
            }
        };
        let j = BlockId(3);
        Func {
            name: "f".into(),
            kind: FuncKind::User,
            params: 2,
            locals: vec![
                local(void, LocalKind::Ret, None),
                local(bool_, LocalKind::Plain, Some("a")),
                local(bool_, LocalKind::Plain, Some("b")),
                local(bool_, LocalKind::Plain, None),
                local(bool_, LocalKind::Plain, None),
                local(int, LocalKind::Plain, Some("mark")),
            ],
            blocks: vec![
                block(
                    Vec::new(),
                    Terminator::Branch(Operand::Copy(l(1)), BlockId(1), BlockId(2)),
                ),
                block(vec![Stmt::Assign(l(3), set(v))], Terminator::Goto(j)),
                block(
                    vec![Stmt::Assign(l(3), Rvalue::Use(Operand::Copy(l(2))))],
                    Terminator::Goto(j),
                ),
                block(between, Terminator::Branch(Operand::Copy(l(on)), T, F)),
                block(mark(1), Terminator::Return),
                block(mark(2), Terminator::Return),
            ],
            loc: "f.zex:1".into(),
            lib: false,
            grouped: false,
            fresh: false,
            cleaning: false,
            pure: false,
            hint: Hint::None,
        }
    }

    /// The marks left on any path through the graph, given the value of `_1`. Like the
    /// check, ignores the values of all other `bool`s.
    fn ends(f: &Func, first: bool) -> BTreeSet<i128> {
        let mut out = BTreeSet::new();
        let mut todo = vec![0];
        let mut seen = BTreeSet::new();
        while let Some(b) = todo.pop() {
            if !seen.insert(b) {
                continue;
            }
            for s in &f.blocks[b].stmts {
                if let Stmt::Assign(p, Rvalue::Use(Operand::Const(Const::Int(v, _), _))) = s {
                    assert_eq!(p.as_local(), Some(LocalId(5)));
                    out.insert(*v);
                }
            }
            match &f.blocks[b].term {
                Terminator::Branch(Operand::Copy(p), yes, no)
                    if p.as_local() == Some(LocalId(1)) =>
                {
                    todo.push(if first { yes.ix() } else { no.ix() });
                }
                t => todo.extend(t.successors().into_iter().map(|b| b.ix())),
            }
        }
        out
    }

    /// The marks left by actual executions.
    fn runs(f: &Func, first: bool) -> BTreeSet<i128> {
        [false, true].iter().map(|&b| run(f, &[first, b])).collect()
    }

    /// Executes a function of `bool`s and returns the mark in its last local.
    fn run(f: &Func, params: &[bool]) -> i128 {
        let mut v = vec![None; f.locals.len()];
        let mut mark = 0;
        for (i, p) in params.iter().enumerate() {
            v[i + 1] = Some(*p);
        }
        let last = LocalId(f.locals.len() as u32 - 1);
        let mut at = 0;
        for _ in 0..1000 {
            let get = |o: &Operand, v: &[Option<bool>]| match o {
                Operand::Const(Const::Bool(b), _) => *b,
                Operand::Copy(p) => v[p.as_local().unwrap().ix()].expect("a value was stored"),
                o => panic!("{o:?}"),
            };
            for s in &f.blocks[at].stmts {
                match s {
                    Stmt::Line(..) => {}
                    Stmt::Assign(p, Rvalue::Use(Operand::Const(Const::Int(k, _), _))) => {
                        assert_eq!(p.as_local(), Some(last));
                        mark = mark * 31 % 1_000_003 + *k;
                    }
                    Stmt::Assign(p, Rvalue::Use(o)) => {
                        v[p.as_local().unwrap().ix()] = Some(get(o, &v))
                    }
                    Stmt::Assign(p, Rvalue::UnOp(UnOp::Not, o)) => {
                        v[p.as_local().unwrap().ix()] = Some(!get(o, &v))
                    }
                    s => panic!("{s:?}"),
                }
            }
            at = match &f.blocks[at].term {
                Terminator::Goto(t) => t.ix(),
                Terminator::Branch(o, yes, no) => {
                    if get(o, &v) {
                        yes.ix()
                    } else {
                        no.ix()
                    }
                }
                Terminator::Return => return mark,
                t => panic!("{t:?}"),
            };
        }
        // It's going in circles. How far it got tells us enough.
        -mark
    }

    /// For every form and constant: the path that stores the constant keeps only
    /// the end that executions reach and loses the other. The path that doesn't
    /// store it still has both.
    #[test]
    fn only_the_way_against_the_constant_is_left_out() {
        for form in [Form::Bare, Form::Not, Form::Copied] {
            for v in [false, true] {
                let f = func(form, v);
                let both: BTreeSet<i128> = [1, 2].into();
                assert_eq!(ends(&f, true), both, "{form:?} {v}: nothing to leave out");
                let g = joined(&f, false).expect("the form is one of those");
                let right = if v == (form != Form::Not) { 1 } else { 2 };
                assert_eq!(ends(&g, true), [right].into(), "{form:?} {v}");
                assert_eq!(ends(&g, true), runs(&f, true), "{form:?} {v}");
                assert_eq!(ends(&g, false), both, "{form:?} {v}");
                // Joined to the wrong side, which this very test notices.
                let g = joined(&f, true).unwrap();
                assert_ne!(ends(&g, true), runs(&f, true), "{form:?} {v}");
            }
        }
    }

    /// Code that merely resembles the forms isn't changed.
    #[test]
    fn nothing_like_it_is_changed() {
        let no = |f: &Func, why: &str| assert!(joined(f, false).is_none(), "{why}");
        for form in [Form::Bare, Form::Not, Form::Copied] {
            let mut f = func(form, false);
            f.locals[3].name = Some("ok".into());
            no(&f, "`r` is a variable of the program");
            let mut f = func(form, false);
            let again = f.blocks[2].stmts[0].clone();
            f.blocks[1].stmts.push(again);
            no(&f, "another value comes after the constant");
            let mut f = func(form, false);
            let more = f.blocks[4].stmts[0].clone();
            f.blocks[3].stmts.push(more);
            no(&f, "the join does something else");
            let mut f = func(form, false);
            let Terminator::Branch(on, ..) = &mut f.blocks[3].term else {
                panic!()
            };
            *on = Operand::Copy(l(2));
            no(&f, "the branch is on something else");
        }
        for form in [Form::Not, Form::Copied] {
            let mut f = func(form, false);
            let read = Stmt::Assign(l(3), Rvalue::Use(Operand::Copy(l(4))));
            f.blocks[4].stmts.push(read);
            no(&f, "`n` is read behind the branch");
        }
    }

    /// Random functions of `bool`s, many of which contain the forms. Every execution
    /// goes through the copy leaving the same marks in the same order.
    #[test]
    fn every_run_is_a_way_through_the_copy() {
        let mut s = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = |n: u64| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (s >> 11) % n
        };
        let (mut changed, mut seen) = (0, 0);
        for _ in 0..100_000 {
            let mut f = func(Form::Bare, false);
            let (bool_, int) = (f.locals[1].ty, f.locals[5].ty);
            // _1 and _2 are parameters, _3 to _7 have no name, _8 to _19 are the `n` of one
            // block each, and the last local is the mark.
            let plain = f.locals[3].clone();
            let mark = f.locals.pop().unwrap();
            f.locals.extend(std::iter::repeat_n(plain, 15));
            f.locals.push(mark);
            let last = l(20);
            let n = 4 + next(9);
            let blocks = (0..n).map(|b| {
                let mut stmts = Vec::new();
                if b == 0 {
                    for i in 3..8 {
                        let c = Operand::Const(Const::Bool(next(2) == 0), bool_);
                        stmts.push(Stmt::Assign(l(i), Rvalue::Use(c)));
                    }
                }
                for _ in 0..next(3) {
                    let to = l(3 + next(5) as u32);
                    let of = Operand::Copy(l(1 + next(7) as u32));
                    stmts.push(match next(6) {
                        0 => {
                            let c = Const::Int(1 + i128::from(b), IntK::Int);
                            Stmt::Assign(last.clone(), Rvalue::Use(Operand::Const(c, int)))
                        }
                        1 => Stmt::Assign(to, Rvalue::Use(of)),
                        2 => Stmt::Assign(to, Rvalue::UnOp(UnOp::Not, of)),
                        _ => {
                            let c = Operand::Const(Const::Bool(next(2) == 0), bool_);
                            Stmt::Assign(to, Rvalue::Use(c))
                        }
                    });
                }
                // A block that isn't a join leaves a mark when it runs.
                let kind = next(9);
                if kind < 5 {
                    let c = Operand::Const(Const::Int(1 + i128::from(b), IntK::Int), int);
                    stmts.insert(0, Stmt::Assign(last.clone(), Rvalue::Use(c)));
                }
                // Mostly go forward, or most would run in circles. The last block returns.
                let kind = if b + 1 == n { 0 } else { kind };
                let mut to = || match next(8) {
                    0 => BlockId(1 + next(n - 1) as u32),
                    _ => BlockId((b + 1 + next((n - b - 1).min(3))) as u32),
                };
                let term = match kind {
                    0 => Terminator::Return,
                    1..=4 => Terminator::Goto(to()),
                    _ => {
                        let (yes, no) = (to(), to());
                        let mut on = l(1 + next(7) as u32);
                        // Often do what `!(a && b)` and the guard of a `match` do.
                        let form = next(4);
                        if b > 0 && form < 2 {
                            let of = Operand::Copy(l(3 + next(5) as u32));
                            on = l(8 + b as u32);
                            let n = match form {
                                0 => Rvalue::UnOp(UnOp::Not, of),
                                _ => Rvalue::Use(of),
                            };
                            stmts = vec![Stmt::Assign(on.clone(), n)];
                        }
                        Terminator::Branch(Operand::Copy(on), yes, no)
                    }
                };
                Block {
                    stmts,
                    term,
                    cleanup: false,
                }
            });
            f.blocks = blocks.collect();
            let same = |g: &Func| {
                [[false, false], [false, true], [true, false], [true, true]]
                    .iter()
                    .all(|p| {
                        let (a, b) = (run(&f, p), run(g, p));
                        // A run in circles is cut off after a number of blocks, not of marks.
                        a == b || a < 0 && b < 0
                    })
            };
            if let Some(g) = joined(&f, false) {
                changed += 1;
                assert!(same(&g), "{f:?}\n{g:?}");
                seen += usize::from(!same(&joined(&f, true).unwrap()));
            }
        }
        println!("{changed} functions have a form, {seen} are other ones when joined wrongly");
        assert!(changed > 1000, "only {changed} functions have a form");
        assert!(seen > 300, "a wrong side is seen in {seen} only");
    }
}
