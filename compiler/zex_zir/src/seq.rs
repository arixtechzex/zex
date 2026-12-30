//! Sequences (spec §18.2). In ZIR, a chain like `fib().filter(f).take(5)` isn't a
//! chain of calls. Its source runs the steps in place for each item, so `SeqP`
//! describes the chain and `run_seq` emits the loop. Only a sequence that's passed
//! to a function becomes a value (`{code, env}`).

use zex_check::program::CallKind;
use zex_check::types::{Ty as CT, TyId as CTy, BOOL, INT};
use zex_syntax::ast as a;
use zex_syntax::ast::ExprKind as E;
use zex_syntax::ast::Mode;
use zex_syntax::span::Span;

use crate::expr::V;
use crate::fx::*;
use crate::ir::*;
use crate::lw::Gen;
use crate::region::{Pending, RegionK};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Items,
    Indexed,
    Keys,
    Values,
    Pairs,
}

/// A function value used by a step, with its type.
pub type FnV = (Place, CTy);

/// A sequence that hasn't started yet. Everything it needs is in locals.
#[derive(Clone, Debug)]
pub enum SeqP {
    /// A generator call. `held` lists the arguments, by position, that are kept in an
    /// optional until the call.
    Call(Pending, Vec<(usize, LocalId)>),
    /// A `Seq` value
    Value(Place, Gen),
    /// The integers from `cur` to `last`, inclusive. `empty` if there are none.
    Ints {
        cur: LocalId,
        last: LocalId,
        empty: LocalId,
        step: LocalId,
        down: bool,
        ty: CTy,
    },
    /// A collection traversed by index
    Coll {
        base: Place,
        t: CTy,
        part: Part,
    },
    /// The characters of a string (`s.chars()`), traversed
    /// by byte position
    Text(Place),
    Map(Box<SeqP>, FnV),
    Filter(Box<SeqP>, FnV),
    TakeWhile(Box<SeqP>, FnV),
    SkipWhile(Box<SeqP>, FnV),
    Take(Box<SeqP>, LocalId),
    Skip(Box<SeqP>, LocalId),
    Enumerate(Box<SeqP>, CTy),
    FlatMap(Box<SeqP>, FnV),
    Chunks(Box<SeqP>, LocalId, CTy),
}

type Sink<'s, 'a, 'p> = &'s mut dyn FnMut(&mut Fx<'a, 'p>, V);

impl<'a, 'p> Fx<'a, 'p> {
    fn int_c(&mut self, n: i128) -> Operand {
        let it = self.l.int_t();
        Operand::Const(Const::Int(n, IntK::Int), it)
    }

    /// Creates an `int` local with the value `n`.
    fn int_local(&mut self, n: i128) -> LocalId {
        let it = self.l.int_t();
        let l = self.plain(it);
        let c = self.int_c(n);
        self.assign(Place::local(l), Rvalue::Use(c));
        l
    }

    fn incr(&mut self, l: LocalId, op: BinOp) {
        let one = self.int_c(1);
        self.assign(
            Place::local(l),
            Rvalue::BinOp(op, Operand::Copy(Place::local(l)), one),
        );
    }

    /// Pushes a loop context without a label, just to be able to `break` to `brk`.
    fn stop_at(&mut self, brk: BlockId) -> Exit {
        let uid = self.next_loop;
        self.next_loop += 1;
        let j = self.jump_here(brk);
        self.loops.push(LoopCx {
            label: None,
            brk: j,
            cont: j,
            uid,
        });
        Exit::Break(uid)
    }

    // ---- plans

    /// The sequence described by an expression of type `Seq`. Evaluates the parts of
    /// the chain in order. `None` if one of them never completes.
    pub fn seq_plan(&mut self, e: &'p a::Expr) -> Option<SeqP> {
        // Already evaluated, before the parts that follow it.
        if let Some(v) = self.cache.get(&e.id).cloned() {
            let g = self.l.gen_of(v.cty)?;
            return Some(SeqP::Value(self.to_place(v), g));
        }
        let kept = self.run_early(e.id)?;
        let s = self.seq_source(e);
        self.drop_early(kept);
        s
    }

    fn seq_source(&mut self, e: &'p a::Expr) -> Option<SeqP> {
        let p = self.l.p;
        match &e.kind {
            E::Name(_) => {
                let id = self.local_of(e)?;
                if let Some(s) = self.seqs.get(&id) {
                    return Some(s.clone());
                }
                let Some(pl) = self.vars.get(&id).cloned() else {
                    self.unsupported("a sequence defined elsewhere", e);
                    return None;
                };
                let t = self.ety(e);
                let g = self.l.gen_of(t)?;
                Some(SeqP::Value(pl, g))
            }
            E::Call { callee, args } => {
                // Builtin methods have no function to call.
                if let Some(CallKind::Dyn(_)) = p.calls.get(&e.id).map(|c| &c.kind) {
                    if let Some((base, name)) = crate::method::method_parts(callee) {
                        let bt = self.ety(base);
                        let (dt, proj) = self.index_base(bt);
                        let builtin = matches!(
                            self.l.ct(dt),
                            CT::Seq(..)
                                | CT::Range(_)
                                | CT::List(_)
                                | CT::Array(..)
                                | CT::Map(..)
                                | CT::Set(_)
                        ) || matches!((self.l.ct(dt), name), (CT::Str, "chars"));
                        if builtin {
                            return self.builtin_seq(e, base, dt, proj, name, args);
                        }
                    }
                }
                match self.gen_call(e) {
                    Ok(pd) => Some(SeqP::Call(pd, Vec::new())),
                    Err(v) => {
                        if !v.is_never() {
                            self.unsupported("a sequence of this form", e);
                        }
                        None
                    }
                }
            }
            _ => {
                self.unsupported("a sequence of this form", e);
                None
            }
        }
    }

    /// A builtin method that returns a sequence.
    fn builtin_seq(
        &mut self,
        e: &'p a::Expr,
        base: &'p a::Expr,
        dt: CTy,
        proj: Vec<Proj>,
        name: &str,
        args: &'p [a::Arg],
    ) -> Option<SeqP> {
        let rt = self.ety(e);
        let ct = self.l.ct(dt).clone();
        if let CT::Seq(..) = ct {
            let src = Box::new(self.seq_plan(base)?);
            let el = match self.l.ct(rt) {
                CT::Seq(x, _) => *x,
                _ => INT,
            };
            return Some(match name {
                "map" => SeqP::Map(src, self.fn_arg(args)?),
                "filter" => SeqP::Filter(src, self.fn_arg(args)?),
                "take_while" => SeqP::TakeWhile(src, self.fn_arg(args)?),
                "skip_while" => SeqP::SkipWhile(src, self.fn_arg(args)?),
                "flat_map" => SeqP::FlatMap(src, self.fn_arg(args)?),
                "take" => SeqP::Take(src, self.int_arg(args)?),
                "skip" => SeqP::Skip(src, self.int_arg(args)?),
                "enumerate" => SeqP::Enumerate(src, el),
                "chunks" => {
                    let n = self.int_arg(args)?;
                    self.positive(n, "chunk size must be positive, found ", e.span);
                    SeqP::Chunks(src, n, el)
                }
                _ => {
                    self.unsupported("a method of `Seq`", e);
                    return None;
                }
            });
        }
        let v = self.expr(base);
        if v.is_never() {
            return None;
        }
        let pl = self.to_place(v);
        let pl = Place {
            proj: pl.proj.iter().cloned().chain(proj).collect(),
            ..pl
        };
        let coll = |part| {
            Some(SeqP::Coll {
                base: pl.clone(),
                t: dt,
                part,
            })
        };
        match (&ct, name) {
            (CT::List(_), "enumerate") => coll(Part::Indexed),
            (CT::Map(..), "keys") => coll(Part::Keys),
            (CT::Map(..), "values") => coll(Part::Values),
            (CT::Str, "chars") => Some(SeqP::Text(pl)),
            (CT::Range(et), "rev" | "step") => {
                let step = if name == "step" {
                    let n = self.int_arg(args)?;
                    self.positive(n, "step must be positive, found ", e.span);
                    Some(n)
                } else {
                    None
                };
                Some(self.range_seq(pl, *et, step, name == "rev"))
            }
            _ => {
                self.unsupported("a builtin method that gives a sequence", e);
                None
            }
        }
    }

    /// The integers in the range value at `r`.
    fn range_seq(&mut self, r: Place, et: CTy, step: Option<LocalId>, down: bool) -> SeqP {
        let (zt, k) = self.counter(et);
        let (lo, hi) = (self.plain(zt), self.plain(zt));
        self.count_from(lo, Operand::Copy(r.field(0)), et);
        self.count_from(hi, Operand::Copy(r.field(1)), et);
        let lo = Operand::Copy(Place::local(lo));
        let hi = Operand::Copy(Place::local(hi));
        let (cur, last) = (self.plain(zt), self.plain(zt));
        let bt = self.l.bool_t();
        let empty = self.plain(bt);
        let (inc, exc, done) = (self.new_block(), self.new_block(), self.new_block());
        self.term(Terminator::Branch(Operand::Copy(r.field(2)), inc, exc));
        let end = LocalId(last.0);
        self.switch_to(inc);
        self.assign(Place::local(end), Rvalue::Use(hi.clone()));
        self.assign(
            Place::local(empty),
            Rvalue::BinOp(BinOp::Gt, lo.clone(), hi.clone()),
        );
        self.goto(done);
        self.switch_to(exc);
        self.assign(
            Place::local(empty),
            Rvalue::BinOp(BinOp::Ge, lo.clone(), hi.clone()),
        );
        let (nonempty, none) = (self.new_block(), self.new_block());
        self.term(Terminator::Branch(
            Operand::Copy(Place::local(empty)),
            none,
            nonempty,
        ));
        self.switch_to(none);
        self.assign(Place::local(end), Rvalue::Use(hi.clone()));
        self.goto(done);
        self.switch_to(nonempty);
        let one = Operand::Const(Const::Int(1, k), zt);
        self.assign(Place::local(end), Rvalue::BinOp(BinOp::Sub, hi, one));
        self.goto(done);
        self.switch_to(done);
        self.assign(Place::local(cur), Rvalue::Use(lo));
        let step = match step {
            Some(s) => s,
            None => self.int_local(1),
        };
        if down {
            return SeqP::Ints {
                cur: last,
                last: cur,
                empty,
                step,
                down,
                ty: et,
            };
        }
        SeqP::Ints {
            cur,
            last,
            empty,
            step,
            down,
            ty: et,
        }
    }

    fn positive(&mut self, n: LocalId, msg: &str, sp: Span) {
        let z = self.int_c(0);
        let ok = self.bin(BinOp::Gt, Operand::Copy(Place::local(n)), z);
        let (okb, bad) = (self.new_block(), self.new_block());
        self.term(Terminator::Branch(ok, okb, bad));
        self.bad_path(bad);
        let v = self.v_place(Place::local(n), false, INT);
        let shown = self.display(v, false);
        let st = self.l.str_t();
        let so = self.read(&shown);
        let pre = Operand::Const(Const::Str(msg.into()), st);
        let m = self.intr("str.concat", vec![], vec![pre, so], st);
        let loc = self.loc(sp);
        self.bad_end(Operand::Move(Place::local(m)), loc, okb);
    }

    fn fn_arg(&mut self, args: &'p [a::Arg]) -> Option<FnV> {
        self.fn_arg_at(args, 0)
    }

    fn fn_arg_at(&mut self, args: &'p [a::Arg], i: usize) -> Option<FnV> {
        let v = self.expr(&args.get(i)?.value.expr);
        if v.is_never() {
            return None;
        }
        let t = v.cty;
        Some((self.to_place(v), t))
    }

    fn int_arg(&mut self, args: &'p [a::Arg]) -> Option<LocalId> {
        let v = self.expr(&args.first()?.value.expr);
        if v.is_never() {
            return None;
        }
        let v = self.coerce(v, INT);
        let it = self.l.int_t();
        let l = self.plain(it);
        self.store(Place::local(l), v);
        Some(l)
    }

    // ---- running

    /// Calls the function value `f`.
    pub fn call_fn_value(&mut self, f: &FnV, args: Vec<V>) -> V {
        let CT::Fn(ps, r) = self.l.ct(f.1).clone() else {
            self.l.err("a step of a sequence that is not a function");
            return self.v_never(INT);
        };
        let fz = self.zty(f.1);
        let mut ops = vec![self.ref_of(f.0.clone(), fz, false)];
        for (v, &(m, t)) in args.into_iter().zip(ps.iter()) {
            let zt = self.zty(t);
            let v = self.coerce(v, t);
            ops.push(match m {
                Mode::Own => {
                    let v = self.own_value(v);
                    self.take(v)
                }
                Mode::Mut => {
                    let pl = self.to_place(v);
                    self.ref_of(pl, zt, true)
                }
                _ if self.l.pass_ty(m, t) == zt => self.read(&v),
                _ => self.borrow(v, false),
            });
        }
        let zr = self.zty(r);
        let never = matches!(self.l.m.ty(zr), Ty::Never);
        let d = self.temp(zr);
        self.call(Callee::Value, ops, Place::local(d), never);
        if never {
            return self.v_never(r);
        }
        self.v_place(Place::local(d), true, r)
    }

    /// Branches on `f(x)`. Continues if it's true,
    /// otherwise goes to `no`.
    fn when(&mut self, f: &FnV, x: &V, no: BlockId) {
        let bt = self.l.bool_t();
        let c = self.plain(bt);
        self.push_scope(ScopeK::Temps);
        let v = self.call_fn_value(f, vec![x.clone()]);
        let v = self.coerce(v, BOOL);
        self.store(Place::local(c), v);
        self.pop_scope();
        let yes = self.new_block();
        self.term(Terminator::Branch(Operand::Copy(Place::local(c)), yes, no));
        self.switch_to(yes);
    }

    /// Emits the loop that passes each item of `s` to `k`. An item that isn't owned is
    /// only valid during that iteration.
    pub fn run_seq(&mut self, s: &SeqP, k: Sink<'_, 'a, 'p>) {
        match s {
            SeqP::Call(pd, held) => {
                self.push_scope(ScopeK::Temps);
                let mut args = pd.args.clone();
                for &(i, o) in held {
                    args[i] = self.unhold(o);
                }
                self.gen_region(pd.callee.clone(), args, pd.gen, k);
                self.pop_scope();
            }
            SeqP::Value(pl, g) => {
                let zt = self.place_ty(pl);
                let r = self.ref_of(pl.clone(), zt, false);
                self.gen_region(Callee::Value, vec![r], *g, k);
            }
            SeqP::Ints {
                cur,
                last,
                empty,
                step,
                down,
                ty,
            } => self.run_ints(*cur, *last, *empty, *step, *down, *ty, k),
            SeqP::Coll { base, t, part } => self.run_coll(base, *t, *part, k),
            SeqP::Text(s) => self.run_text(s, k),
            SeqP::Map(src, f) => self.run_seq(src, &mut |me, x| {
                me.push_scope(ScopeK::Temps);
                let y = me.call_fn_value(f, vec![x]);
                k(me, y);
                me.pop_scope();
            }),
            SeqP::Filter(src, f) => self.run_seq(src, &mut |me, x| {
                let no = me.new_block();
                me.when(f, &x, no);
                k(me, x);
                me.goto(no);
                me.switch_to(no);
            }),
            SeqP::TakeWhile(src, f) => {
                let end = self.new_block();
                let stop = self.stop_at(end);
                self.run_seq(src, &mut |me, x| {
                    let no = me.new_block();
                    let on = me.new_block();
                    me.when(f, &x, no);
                    k(me, x);
                    me.goto(on);
                    me.switch_to(no);
                    me.do_exit(stop);
                    me.switch_to(on);
                });
                self.loops.pop();
                self.goto(end);
                self.switch_to(end);
            }
            SeqP::SkipWhile(src, f) => {
                let bt = self.l.bool_t();
                let skip = self.plain(bt);
                self.set_bool(skip, true);
                self.run_seq(src, &mut |me, x| {
                    let (test, use_, on) = (me.new_block(), me.new_block(), me.new_block());
                    me.term(Terminator::Branch(
                        Operand::Copy(Place::local(skip)),
                        test,
                        use_,
                    ));
                    me.switch_to(test);
                    let first = me.new_block();
                    me.when(f, &x, first);
                    me.goto(on);
                    me.switch_to(first);
                    me.set_bool(skip, false);
                    me.goto(use_);
                    me.switch_to(use_);
                    k(me, x);
                    me.goto(on);
                    me.switch_to(on);
                });
            }
            SeqP::Take(src, n) => {
                let end = self.new_block();
                let go = self.new_block();
                let it = self.l.int_t();
                let left = self.plain(it);
                let n = Operand::Copy(Place::local(*n));
                self.assign(Place::local(left), Rvalue::Use(n.clone()));
                let z = self.int_c(0);
                let some = self.bin(BinOp::Gt, n, z.clone());
                self.term(Terminator::Branch(some, go, end));
                self.switch_to(go);
                let stop = self.stop_at(end);
                self.run_seq(src, &mut |me, x| {
                    me.incr(left, BinOp::Sub);
                    k(me, x);
                    let more = me.bin(BinOp::Gt, Operand::Copy(Place::local(left)), z.clone());
                    let (on, out) = (me.new_block(), me.new_block());
                    me.term(Terminator::Branch(more, on, out));
                    me.switch_to(out);
                    me.do_exit(stop);
                    me.switch_to(on);
                });
                self.loops.pop();
                self.goto(end);
                self.switch_to(end);
            }
            SeqP::Skip(src, n) => {
                let it = self.l.int_t();
                let left = self.plain(it);
                self.assign(
                    Place::local(left),
                    Rvalue::Use(Operand::Copy(Place::local(*n))),
                );
                self.run_seq(src, &mut |me, x| {
                    let (skip, use_, on) = (me.new_block(), me.new_block(), me.new_block());
                    let z = me.int_c(0);
                    let c = me.bin(BinOp::Gt, Operand::Copy(Place::local(left)), z);
                    me.term(Terminator::Branch(c, skip, use_));
                    me.switch_to(skip);
                    me.incr(left, BinOp::Sub);
                    me.goto(on);
                    me.switch_to(use_);
                    k(me, x);
                    me.goto(on);
                    me.switch_to(on);
                });
            }
            SeqP::Enumerate(src, pt) => {
                let i = self.int_local(0);
                self.run_seq(src, &mut |me, x| {
                    me.push_scope(ScopeK::Temps);
                    let n = Operand::Copy(Place::local(i));
                    let p = me.pair(n, x, *pt);
                    // Increment before the step, which may skip to the next item.
                    me.incr(i, BinOp::Add);
                    k(me, p);
                    me.pop_scope();
                });
            }
            SeqP::FlatMap(src, f) => self.run_seq(src, &mut |me, x| {
                me.push_scope(ScopeK::Temps);
                let l = me.call_fn_value(f, vec![x]);
                if !l.is_never() {
                    let t = l.cty;
                    let base = me.to_place(l);
                    me.run_coll(&base, t, Part::Items, &mut *k);
                }
                me.pop_scope();
            }),
            SeqP::Chunks(src, n, lt) => {
                let (n, lt) = (*n, *lt);
                let lz = self.zty(lt);
                let CT::List(et) = self.l.ct(lt).clone() else {
                    self.l.err("`chunks` that does not give lists");
                    return;
                };
                self.push_scope(ScopeK::Temps);
                let buf = self.empty_coll(lz);
                let bp = Place::local(buf);
                self.run_seq(src, &mut |me, x| {
                    me.list_push(bp.clone(), lz, x, et);
                    let it = me.l.int_t();
                    let len = me.plain(it);
                    me.assign(Place::local(len), Rvalue::Len(bp.clone()));
                    let full = me.bin(
                        BinOp::Ge,
                        Operand::Copy(Place::local(len)),
                        Operand::Copy(Place::local(n)),
                    );
                    let (yes, on) = (me.new_block(), me.new_block());
                    me.term(Terminator::Branch(full, yes, on));
                    me.switch_to(yes);
                    me.push_scope(ScopeK::Temps);
                    let c = me.swap_empty(bp.clone(), lz);
                    let cv = me.v_place(Place::local(c), true, lt);
                    k(me, cv);
                    me.pop_scope();
                    me.goto(on);
                    me.switch_to(on);
                });
                let it = self.l.int_t();
                let len = self.plain(it);
                self.assign(Place::local(len), Rvalue::Len(bp.clone()));
                let z = self.int_c(0);
                let some = self.bin(BinOp::Gt, Operand::Copy(Place::local(len)), z);
                let (yes, on) = (self.new_block(), self.new_block());
                self.term(Terminator::Branch(some, yes, on));
                self.switch_to(yes);
                let cv = self.v_place(bp, true, lt);
                k(self, cv);
                self.goto(on);
                self.switch_to(on);
                self.pop_scope();
            }
        }
    }

    fn set_bool(&mut self, l: LocalId, b: bool) {
        let bt = self.l.bool_t();
        let c = Operand::Const(Const::Bool(b), bt);
        self.assign(Place::local(l), Rvalue::Use(c));
    }

    /// Creates `(i, x)`. If `x` is only borrowed, the pair is a bitwise copy that
    /// nobody drops. That doesn't work for an `x` containing a `Cell`: the copy would
    /// miss changes made to the original, and its contents would be freed twice. In
    /// that case, copy nothing and look up the parts by the local that stands for the
    /// pair. The ownership check doesn't let anyone use such a pair as a whole (E0735).
    fn pair(&mut self, i: Operand, x: V, pt: CTy) -> V {
        let xt = match self.l.ct(pt) {
            CT::Tuple(ts) if ts.len() == 2 => ts[1],
            _ => x.cty,
        };
        let x = self.coerce(x, xt);
        let owned = matches!(
            x.k,
            crate::expr::VK::Place(_, true) | crate::expr::VK::Const(_)
        );
        if owned || !self.l.m.needs_drop(x.ty) {
            let o = self.take(x);
            return self.v_rv(Rvalue::Aggregate(AggKind::Tuple, vec![i, o]), pt);
        }
        let zt = self.zty(pt);
        let t = self.plain(zt);
        if self.l.m.holds_cell(x.ty) {
            let it = self.l.int_t();
            let n = self.plain(it);
            self.assign(Place::local(n), Rvalue::Use(i));
            let n = self.v_place(Place::local(n), false, INT);
            self.pairs.insert(t, (n, x));
        } else {
            let o = self.read(&x);
            self.assign(
                Place::local(t),
                Rvalue::Aggregate(AggKind::Tuple, vec![i, o]),
            );
        }
        self.v_place(Place::local(t), false, pt)
    }

    /// The parts of a pair that `pair` didn't actually create.
    fn unmade(&self, v: &V) -> Option<(V, V)> {
        match &v.k {
            crate::expr::VK::Place(p, false) => self.pairs.get(&p.as_local()?).cloned(),
            _ => None,
        }
    }

    /// Turns the item `x` into a value we own.
    fn own_item(&mut self, x: V) -> V {
        let Some((i, el)) = self.unmade(&x) else {
            return self.own_value(x);
        };
        let el = self.own_item(el);
        let i = self.read(&i);
        self.pair(i, el, x.cty)
    }

    /// A call of a generator or a `Seq` value, with `k` as its body.
    fn gen_region(&mut self, callee: Callee, args: Vec<Operand>, g: Gen, k: Sink<'_, 'a, 'p>) {
        let it = self.l.item_ty(g);
        let own = g.mode == ItemMode::Own;
        let (r, item) = self.open_region(RegionK::Seq, callee, args, it, own, None);
        let zt = self.zty(g.item);
        let v = if it == zt {
            self.v_place(Place::local(item), own, g.item)
        } else {
            self.v_place(Place::local(item).deref(), false, g.item)
        };
        k(self, v);
        self.close_region(r);
    }

    #[allow(clippy::too_many_arguments)]
    fn run_ints(
        &mut self,
        cur: LocalId,
        last: LocalId,
        empty: LocalId,
        step: LocalId,
        down: bool,
        ty: CTy,
        k: Sink<'_, 'a, 'p>,
    ) {
        let (zt, _) = self.counter(ty);
        let (body, end) = (self.new_block(), self.new_block());
        self.term(Terminator::Branch(
            Operand::Copy(Place::local(empty)),
            end,
            body,
        ));
        self.switch_to(body);
        let xt = self.zty(ty);
        let x = self.plain(xt);
        let c = Operand::Copy(Place::local(cur));
        let step_b = self.new_block();
        self.count_item(x, c.clone(), ty, step_b);
        self.push_scope(ScopeK::Temps);
        let v = self.v_place(Place::local(x), false, ty);
        k(self, v);
        self.pop_scope();
        self.goto(step_b);
        self.switch_to(step_b);
        // Continue with the next one unless it's past the end or doesn't fit into the type.
        let bt = self.l.bool_t();
        let pair = self.l.m.intern(Ty::Tuple(vec![zt, bt]));
        let it = self.l.int_t();
        let so = Operand::Copy(Place::local(step));
        // Both bounds of a small type fit into an `int`, and so does
        // their difference.
        let small = matches!(self.l.m.ty(zt), Ty::Int(k) if k.max() <= i128::from(u32::MAX));
        let next = self.plain(zt);
        if !small {
            let so = match zt == it {
                true => so,
                false => self.cast(so, zt),
            };
            let t = self.plain(pair);
            let op = if down { BinOp::Sub } else { BinOp::Add };
            self.assign(Place::local(t), Rvalue::CheckedBinOp(op, c, so));
            let on = self.new_block();
            self.term(Terminator::Branch(
                Operand::Copy(Place::local(t).field(1)),
                end,
                on,
            ));
            self.switch_to(on);
            self.assign(
                Place::local(next),
                Rvalue::Use(Operand::Copy(Place::local(t).field(0))),
            );
        } else {
            let (hi, lo) = if down { (cur, last) } else { (last, cur) };
            let hi = self.cast(Operand::Copy(Place::local(hi)), it);
            let lo = self.cast(Operand::Copy(Place::local(lo)), it);
            let gap = self.plain(it);
            self.assign(Place::local(gap), Rvalue::BinOp(BinOp::Sub, hi, lo));
            let g = Operand::Copy(Place::local(gap));
            let far = self.bin(BinOp::Lt, g, so.clone());
            let on = self.new_block();
            self.term(Terminator::Branch(far, end, on));
            self.switch_to(on);
            let s = self.cast(so, zt);
            let op = if down { BinOp::Sub } else { BinOp::Add };
            self.assign(Place::local(next), Rvalue::BinOp(op, c, s));
        }
        let op = if down { BinOp::Lt } else { BinOp::Gt };
        let past = self.bin(
            op,
            Operand::Copy(Place::local(next)),
            Operand::Copy(Place::local(last)),
        );
        let on = self.new_block();
        self.term(Terminator::Branch(past, end, on));
        self.switch_to(on);
        self.assign(
            Place::local(cur),
            Rvalue::Use(Operand::Copy(Place::local(next))),
        );
        self.goto(body);
        self.switch_to(end);
    }

    /// Loops over the elements of a collection, or over its keys, values or
    /// `(index, element)` pairs.
    fn run_coll(&mut self, base: &Place, t: CTy, part: Part, k: Sink<'_, 'a, 'p>) {
        let walk = self.walk_start(base, t);
        let i = walk.i;
        let (head, body, end) = (self.new_block(), self.new_block(), self.new_block());
        self.goto(head);
        self.switch_to(head);
        let ci = Operand::Copy(Place::local(i));
        let go = self.walk_more(&walk);
        self.term(Terminator::Branch(go, body, end));
        self.switch_to(body);
        self.push_scope(ScopeK::Temps);
        let v = match self.l.ct(t).clone() {
            CT::List(et) | CT::Array(et, _) => {
                let x = self.v_place(base.with(Proj::Index(i)), false, et);
                if part == Part::Indexed {
                    let pt = self.l.tys.tuple(vec![INT, et]);
                    self.pair(ci, x, pt)
                } else {
                    x
                }
            }
            CT::Set(et) => {
                let p = self.walk_part(base, "set.at", &[et], ci, et);
                self.v_place(p, false, et)
            }
            CT::Map(kt, vt) => {
                let (want, name) = if part == Part::Keys {
                    (kt, "map.key")
                } else {
                    (vt, "map.val")
                };
                let p = self.walk_part(base, name, &[kt, vt], ci, want);
                self.v_place(p, false, want)
            }
            _ => {
                let n = self.l.said_name(t);
                self.l.err(format!("unsupported: a sequence over `{n}`"));
                self.v_never(t)
            }
        };
        k(self, v);
        self.pop_scope();
        self.walk_next(base, &walk);
        self.goto(head);
        self.switch_to(end);
    }

    /// Loops over `chars`. `next_char(s, &mut at)` returns the next one, or `none` at the end.
    fn run_text(&mut self, s: &Place, k: Sink<'_, 'a, 'p>) {
        let at = self.int_local(0);
        let it = self.l.int_t();
        let (et, name) = (zex_check::types::CHAR, "str.next_char");
        let ez = self.zty(et);
        let ot = self.l.m.intern(Ty::Opt(ez));
        // Read the string through one pointer for the entire loop. That way `s` stays borrowed
        // until the last iteration, and the body can't change it while `at` is a position in
        // it. The pointer has a name so that the borrow starts right here. Otherwise it would
        // only start at the first iteration, and another step of the loop may come before that.
        let sty = self.place_ty(s);
        let pt = self.l.m.intern(Ty::Ptr(sty, false));
        let sp = self.new_local(pt, LocalKind::Plain, Some("chars".into()));
        self.assign(Place::local(sp), Rvalue::Ref(s.clone(), false));
        let (head, body, end) = (self.new_block(), self.new_block(), self.new_block());
        self.goto(head);
        self.switch_to(head);
        self.push_scope(ScopeK::Temps);
        let ar = self.ref_of(Place::local(at), it, true);
        let text = Operand::Copy(Place::local(sp).deref());
        let r = self.intr(name, vec![], vec![text, ar], ot);
        let d = self.plain(it);
        self.assign(Place::local(d), Rvalue::Discriminant(Place::local(r)));
        let none = self.new_block();
        self.term(Terminator::Switch(
            Operand::Copy(Place::local(d)),
            vec![(1, body)],
            none,
        ));
        self.switch_to(none);
        let depth = self.scopes.len() - 1;
        self.exits_to(depth);
        self.goto(end);
        self.switch_to(body);
        let v = self.v_place(Place::local(r).with(Proj::Variant(1)).field(0), false, et);
        k(self, v);
        self.pop_scope();
        self.goto(head);
        self.switch_to(end);
    }

    /// `list.push(&mut list, own x)`
    fn list_push(&mut self, list: Place, lz: TyId, x: V, et: CTy) {
        let x = self.coerce(x, et);
        let x = self.own_item(x);
        let ez = x.ty;
        let o = self.take(x);
        let r = self.ref_of(list, lz, true);
        let void = self.l.void();
        self.intr("list.push", vec![ez], vec![r, o], void);
    }

    /// Takes the list at `p` and leaves an empty one there.
    fn swap_empty(&mut self, p: Place, lz: TyId) -> LocalId {
        let new = self.empty_coll(lz);
        let old = self.temp(lz);
        self.assign(Place::local(old), Rvalue::Use(Operand::Move(p.clone())));
        self.assign(p, Rvalue::Use(Operand::Move(Place::local(new))));
        old
    }

    // ---- values

    /// Puts an owned argument in an optional, for the code of a sequence
    /// value to take it from.
    fn hold(&mut self, o: Operand, t: TyId) -> LocalId {
        let ot = self.l.m.intern(Ty::Opt(t));
        let h = self.temp(ot);
        self.assign(Place::local(h), Rvalue::Aggregate(AggKind::Opt, vec![o]));
        h
    }

    fn unhold(&mut self, h: LocalId) -> Operand {
        let ot = self.local_ty(h);
        let Ty::Opt(t) = self.l.m.ty(ot).clone() else {
            self.l.err("internal: a held argument that is not optional");
            return Operand::Copy(Place::local(h));
        };
        let o = self.temp(ot);
        self.assign(Place::local(o), Rvalue::Use(Operand::Move(Place::local(h))));
        self.assign(Place::local(h), Rvalue::Aggregate(AggKind::Opt, vec![]));
        let x = self.temp(t);
        self.assign(
            Place::local(x),
            Rvalue::Use(Operand::Move(
                Place::local(o).with(Proj::Variant(1)).field(0),
            )),
        );
        self.push(Stmt::Forget(o));
        Operand::Move(Place::local(x))
    }

    fn hold_all(&mut self, s: SeqP) -> SeqP {
        let b = |me: &mut Self, s: Box<SeqP>| Box::new(me.hold_all(*s));
        match s {
            SeqP::Call(mut pd, mut held) => {
                for i in 0..pd.args.len() {
                    let Operand::Move(p) = pd.args[i].clone() else {
                        continue;
                    };
                    let t = self.place_ty(&p);
                    let h = self.hold(Operand::Move(p), t);
                    held.push((i, h));
                    pd.args[i] = Operand::Copy(Place::local(h));
                }
                SeqP::Call(pd, held)
            }
            SeqP::Map(s, f) => SeqP::Map(b(self, s), f),
            SeqP::Filter(s, f) => SeqP::Filter(b(self, s), f),
            SeqP::TakeWhile(s, f) => SeqP::TakeWhile(b(self, s), f),
            SeqP::SkipWhile(s, f) => SeqP::SkipWhile(b(self, s), f),
            SeqP::FlatMap(s, f) => SeqP::FlatMap(b(self, s), f),
            SeqP::Take(s, n) => SeqP::Take(b(self, s), n),
            SeqP::Skip(s, n) => SeqP::Skip(b(self, s), n),
            SeqP::Enumerate(s, t) => SeqP::Enumerate(b(self, s), t),
            SeqP::Chunks(s, n, t) => SeqP::Chunks(b(self, s), n, t),
            s => s,
        }
    }

    /// Turns a sequence into a value of type `t`: code that runs `s`, with an
    /// environment that borrows from this frame.
    pub fn seq_value(&mut self, s: SeqP, t: CTy) -> V {
        if let SeqP::Value(pl, _) = s {
            return self.v_place(pl, false, t);
        }
        let Some(g) = self.l.gen_of(t) else {
            self.l.err("a sequence value of a type that is not `Seq`");
            return self.v_never(t);
        };
        let s = self.hold_all(s);
        let zt = self.zty(t);
        let dest = self.plain(zt);
        let kt = self.l.k_ty(g);
        let never = Callee::Intrinsic("seq.value".into(), vec![]);
        let (r, k) = self.open_region(RegionK::Value, never, vec![], kt, false, None);
        self.regions[r].dest = Some(dest);
        let code = self.regions[r].code;
        let i32_t = self.l.i32_t();
        self.assign(
            Place::local(code),
            Rvalue::Use(Operand::Const(Const::Int(0, IntK::I32), i32_t)),
        );
        let stopped = self.new_block();
        let x = self.stop_at(stopped);
        self.run_seq(&s, &mut |me, v| {
            me.push_scope(ScopeK::Temps);
            let o = me.item_op(g, v);
            me.give(Place::local(k), g, o, code, x);
            me.pop_scope();
        });
        self.loops.pop();
        let done = self.new_block();
        self.goto(done);
        self.switch_to(stopped);
        let (base, out) = (self.regions[r].base, self.regions[r].outs[1]);
        self.exits_to(base);
        self.goto(out);
        self.switch_to(done);
        self.close_region(r);
        // The value only exists once the region has been turned into its code.
        self.push(Stmt::Init(dest));
        self.v_place(Place::local(dest), false, t)
    }

    /// `fix s = <Seq>` (spec §18.2). What `s` needs is kept until the end of the block,
    /// but the sequence only runs where `s` is used.
    pub fn let_seq(&mut self, id: a::NodeId, value: &'p a::Expr) {
        let Some(s) = self.seq_plan(value) else {
            return;
        };
        let t = self.ety(value);
        let captured = self.l.p.captures.values().any(|c| c.contains(&id));
        if captured {
            let v = self.seq_value(s, t);
            let pl = self.to_place(v);
            self.vars.insert(id, pl);
            self.var_cty.insert(id, t);
        } else {
            self.seqs.insert(id, s);
        }
        self.keep_temps();
    }

    /// Moves everything owned by the current temporaries scope to the enclosing block.
    pub fn keep_temps(&mut self) {
        if self.scopes.len() > 1 && self.scopes.last().is_some_and(|s| s.kind == ScopeK::Temps) {
            let top = self.scopes.len() - 1;
            let items = std::mem::take(&mut *self.scopes[top].items);
            if items.is_empty() {
                return;
            }
            let to = self
                .scopes
                .iter()
                .rposition(|s| s.kind != ScopeK::Temps)
                .unwrap_or(0);
            let at = self.scopes[to]
                .items
                .iter()
                .position(|x| !matches!(x.k, ItemK::Owner(_)))
                .unwrap_or(self.scopes[to].items.len());
            self.scopes[to].items.insert_all(at, items);
        }
    }

    // ---- methods

    /// A method of `Seq` that returns a value.
    pub fn seq_method(
        &mut self,
        e: &'p a::Expr,
        base: &'p a::Expr,
        name: &str,
        args: &'p [a::Arg],
        rt: CTy,
    ) -> V {
        let bt = self.ety(base);
        let el = match self.l.ct(bt) {
            CT::Seq(x, _) => *x,
            _ => INT,
        };
        // The result outlives whatever the chain needs.
        let zt = self.zty(rt);
        let out = self.temp(zt);
        let op = Place::local(out);
        self.push_scope(ScopeK::Temps);
        let ok = self.seq_fold(e, base, name, args, rt, el, op.clone());
        // Whatever the chain needs lives until the end of the statement (spec §16.1), like
        // the temporaries of any other expression.
        let top = self.scopes.len() - 1;
        let up = self.scopes[top - 1].kind == ScopeK::Temps;
        let items = match up {
            true => std::mem::take(&mut *self.scopes[top].items),
            false => Vec::new(),
        };
        self.pop_scope();
        if up {
            let up = &mut self.scopes[top - 1].items;
            let at = up
                .iter()
                .position(|x| matches!(x.k, ItemK::Owner(l) if l == out))
                .unwrap_or(up.len());
            up.insert_all(at, items);
        }
        if ok.is_none() {
            return self.v_never(rt);
        }
        self.v_place(op, true, rt)
    }

    #[allow(clippy::too_many_arguments)]
    fn seq_fold(
        &mut self,
        e: &'p a::Expr,
        base: &'p a::Expr,
        name: &str,
        args: &'p [a::Arg],
        rt: CTy,
        el: CTy,
        out: Place,
    ) -> Option<()> {
        let s = self.seq_plan(base)?;
        let zt = self.zty(rt);
        let ez = self.zty(el);
        let bt = self.l.bool_t();
        let void = self.l.void();
        match name {
            "to_list" | "join" => {
                let sep = if name == "join" {
                    let v = self.expr(&args.first()?.value.expr);
                    if v.is_never() {
                        return None;
                    }
                    Some(self.own_temp(v))
                } else {
                    None
                };
                let lz = self.l.list_ty(ez);
                let l = self.empty_coll(lz);
                let lp = Place::local(l);
                self.run_seq(&s, &mut |me, x| {
                    me.push_scope(ScopeK::Temps);
                    me.list_push(lp.clone(), lz, x, el);
                    me.pop_scope();
                });
                match sep {
                    Some(v) => {
                        let so = self.read(&v);
                        let lr = self.ref_of(lp, lz, false);
                        let st = self.l.str_t();
                        let r = self.intr("list.join", vec![ez], vec![lr, so], st);
                        self.assign(out, Rvalue::Use(Operand::Move(Place::local(r))));
                    }
                    None => self.assign(out, Rvalue::Use(Operand::Move(lp))),
                }
            }
            "to_set" => {
                let n = self.empty_coll(zt);
                let np = Place::local(n);
                self.run_seq(&s, &mut |me, x| {
                    me.push_scope(ScopeK::Temps);
                    let x = me.coerce(x, el);
                    let x = me.own_item(x);
                    let o = me.take(x);
                    let r = me.ref_of(np.clone(), zt, true);
                    me.intr("set.add", vec![ez], vec![r, o], void);
                    me.pop_scope();
                });
                self.assign(out, Rvalue::Use(Operand::Move(np)));
            }
            "to_map" => {
                let CT::Map(kt, vt) = self.l.ct(rt).clone() else {
                    self.unsupported("`to_map` without a map type", e);
                    return None;
                };
                let (kz, vz) = (self.zty(kt), self.zty(vt));
                let n = self.empty_coll(zt);
                let np = Place::local(n);
                self.run_seq(&s, &mut |me, x| {
                    me.push_scope(ScopeK::Temps);
                    let parts = me.split(x, &[kt, vt]);
                    let mut ops = vec![me.ref_of(np.clone(), zt, true)];
                    for v in parts {
                        let v = me.own_item(v);
                        ops.push(me.take(v));
                    }
                    me.intr("map.insert", vec![kz, vz], ops, void);
                    me.pop_scope();
                });
                self.assign(out, Rvalue::Use(Operand::Move(np)));
            }
            "count" => {
                let n = self.int_local(0);
                self.run_seq(&s, &mut |me, _| me.incr(n, BinOp::Add));
                self.assign(out, Rvalue::Use(Operand::Copy(Place::local(n))));
            }
            "fold" => {
                let init = self.expr(&args.first()?.value.expr);
                if init.is_never() {
                    return None;
                }
                let f = self.fn_arg_at(args, 1)?;
                let init = self.coerce(init, rt);
                self.store(out.clone(), init);
                self.run_seq(&s, &mut |me, x| {
                    me.push_scope(ScopeK::Temps);
                    let acc = me.v_place(out.clone(), false, rt);
                    let n = me.call_fn_value(&f, vec![acc, x]);
                    let n = me.coerce(n, rt);
                    if !n.is_never() {
                        me.replace(out.clone(), n);
                    }
                    me.pop_scope();
                });
            }
            "sum" => {
                // A float sum starts with the first item, so that the sum of
                // `-0.0` remains `-0.0`.
                let float = matches!(self.l.m.ty(zt), Ty::F32 | Ty::F64);
                let zero = match self.l.m.ty(zt) {
                    Ty::Duration => Const::Duration(0),
                    Ty::Size => Const::Size(0),
                    _ => self.num_const(0, rt),
                };
                self.assign(out.clone(), Rvalue::Use(Operand::Const(zero, zt)));
                let have = self.plain(bt);
                if float {
                    self.set_bool(have, false);
                }
                let sp = e.span;
                self.run_seq(&s, &mut |me, x| {
                    let x = me.coerce(x, rt);
                    let (add, on) = (me.new_block(), me.new_block());
                    if float {
                        let first = me.new_block();
                        me.term(Terminator::Branch(
                            Operand::Copy(Place::local(have)),
                            add,
                            first,
                        ));
                        me.switch_to(first);
                        me.set_bool(have, true);
                        let o = me.read(&x);
                        me.assign(out.clone(), Rvalue::Use(o));
                        me.goto(on);
                    } else {
                        me.goto(add);
                    }
                    me.switch_to(add);
                    let acc = me.v_place(out.clone(), false, rt);
                    let r = me.arith(sp, BinOp::Add, acc, x, rt);
                    let o = me.read(&r);
                    me.assign(out.clone(), Rvalue::Use(o));
                    me.goto(on);
                    me.switch_to(on);
                });
            }
            "min" | "max" | "last" | "first" | "find" => {
                let f = if name == "find" {
                    Some(self.fn_arg(args)?)
                } else {
                    None
                };
                self.assign(out.clone(), Rvalue::Aggregate(AggKind::Opt, vec![]));
                let end = self.new_block();
                let stop = self.stop_at(end);
                let op = match name {
                    "min" => Some(BinOp::Lt),
                    "max" => Some(BinOp::Gt),
                    _ => None,
                };
                self.run_seq(&s, &mut |me, x| {
                    me.push_scope(ScopeK::Temps);
                    let on = me.new_block();
                    let x = me.coerce(x, el);
                    if let Some(f) = &f {
                        me.when(f, &x, on);
                    }
                    if let Some(op) = op {
                        let it = me.l.int_t();
                        let d = me.plain(it);
                        me.assign(Place::local(d), Rvalue::Discriminant(out.clone()));
                        let (test, use_) = (me.new_block(), me.new_block());
                        me.term(Terminator::Switch(
                            Operand::Copy(Place::local(d)),
                            vec![(1, test)],
                            use_,
                        ));
                        me.switch_to(test);
                        let cur = out.with(Proj::Variant(1)).field(0);
                        let cur = me.v_place(cur, false, el);
                        let float = matches!(me.l.m.ty(x.ty), Ty::F32 | Ty::F64);
                        let co = if float {
                            // Use the order of `compare` rather than `<`, so NaN comes last.
                            let (a, b) = (me.read(&x), me.read(&cur));
                            if op == BinOp::Lt {
                                me.float_before(a, b)
                            } else {
                                me.float_before(b, a)
                            }
                        } else {
                            let c = me.compare(e, op, x.clone(), cur, BOOL);
                            me.read(&c)
                        };
                        me.term(Terminator::Branch(co, use_, on));
                        me.switch_to(use_);
                    }
                    let x = me.own_item(x);
                    let o = me.take(x);
                    let v = me.v_rv(Rvalue::Aggregate(AggKind::Opt, vec![o]), rt);
                    me.replace(out.clone(), v);
                    if matches!(name, "first" | "find") {
                        me.do_exit(stop);
                    } else {
                        me.goto(on);
                    }
                    me.switch_to(on);
                    me.pop_scope();
                });
                self.loops.pop();
                self.goto(end);
                self.switch_to(end);
            }
            "any" | "all" => {
                let f = self.fn_arg(args)?;
                let any = name == "any";
                let r = self.plain(bt);
                self.set_bool(r, !any);
                let end = self.new_block();
                let stop = self.stop_at(end);
                self.run_seq(&s, &mut |me, x| {
                    let no = me.new_block();
                    let on = me.new_block();
                    me.when(&f, &x, no);
                    if !any {
                        me.goto(on);
                        me.switch_to(no);
                    }
                    me.set_bool(r, any);
                    me.do_exit(stop);
                    if any {
                        me.switch_to(no);
                        me.goto(on);
                    }
                    me.switch_to(on);
                });
                self.loops.pop();
                self.goto(end);
                self.switch_to(end);
                self.assign(out, Rvalue::Use(Operand::Copy(Place::local(r))));
            }
            "each" => {
                let f = self.fn_arg(args)?;
                self.run_seq(&s, &mut |me, x| {
                    me.push_scope(ScopeK::Temps);
                    let v = me.call_fn_value(&f, vec![x]);
                    me.discard(v);
                    me.pop_scope();
                });
                self.assign(out, Rvalue::Use(Operand::Const(Const::Void, void)));
            }
            _ => {
                self.unsupported("a method of `Seq`", e);
                return None;
            }
        }
        Some(())
    }

    /// The parts of a tuple value. We own them if we own the tuple.
    pub fn split(&mut self, v: V, ts: &[CTy]) -> Vec<V> {
        if let Some((i, x)) = self.unmade(&v) {
            return vec![i, x];
        }
        let owned = matches!(v.k, crate::expr::VK::Place(_, true));
        let drops = self.l.m.needs_drop(v.ty);
        let pl = self.to_place(v);
        let root = pl.as_local();
        let mut out = Vec::new();
        for (i, &t) in ts.iter().enumerate() {
            let f = pl.field(i as u32);
            let zt = self.zty(t);
            if owned && drops && root.is_some() {
                let nd = self.l.m.needs_drop(zt);
                let x = self.temp(zt);
                let o = if nd {
                    Operand::Move(f)
                } else {
                    Operand::Copy(f)
                };
                self.assign(Place::local(x), Rvalue::Use(o));
                out.push(self.v_place(Place::local(x), nd, t));
            } else {
                out.push(self.v_place(f, false, t));
            }
        }
        if let (true, true, Some(l)) = (owned, drops, root) {
            self.push(Stmt::Forget(l));
        }
        out
    }

    // ---- loops

    /// `loop x in s { body }` for a sequence `s`.
    pub fn seq_loop(
        &mut self,
        label: Option<String>,
        binding: &'p [a::BindName],
        tuple: bool,
        s: &SeqP,
        body: &'p a::Block,
    ) {
        let end = self.new_block();
        let lc = self.item_loop(label, end);
        // The code that finishes the sequence needs this too.
        self.loops.push(lc.clone());
        self.run_seq(s, &mut |me, v| {
            me.loop_pass(lc.clone(), binding, tuple, v, body)
        });
        self.loops.pop();
        self.goto(end);
        self.switch_to(end);
    }

    /// The context of a loop that ends at `end`. `cont` is set by each iteration.
    fn item_loop(&mut self, label: Option<String>, end: BlockId) -> LoopCx {
        let uid = self.next_loop;
        self.next_loop += 1;
        let brk = self.jump_here(end);
        LoopCx {
            label,
            brk,
            cont: brk,
            uid,
        }
    }

    /// Emits one iteration of a loop body, with its names bound to the item.
    fn loop_pass(
        &mut self,
        lc: LoopCx,
        binding: &'p [a::BindName],
        tuple: bool,
        v: V,
        body: &'p a::Block,
    ) {
        self.push_scope(ScopeK::Temps);
        let parts = match self.l.ct(v.cty).clone() {
            CT::Tuple(ts) if tuple => self.split(v, &ts),
            _ => vec![v],
        };
        for (b, v) in binding.iter().zip(parts) {
            let ct = v.cty;
            let t = self.l.p.local_tys.get(&b.id).copied();
            let t = t.map(|t| self.subst(t)).unwrap_or(ct);
            let pl = self.to_place(v);
            let pl = self.narrow_place(pl, t);
            self.vars.insert(b.id, pl);
            self.var_cty.insert(b.id, t);
        }
        let next = self.new_block();
        let cont = self.jump_here(next);
        self.loops.push(LoopCx { cont, ..lc });
        let v = self.block_value(body, zex_check::types::VOID);
        self.discard(v);
        self.loops.pop();
        self.goto(next);
        self.switch_to(next);
        self.pop_scope();
    }

    /// The sequence for a loop over `iter`: a `Seq`, a range value, or
    /// the result of the type's `each`, `each_mut` or `drain`. `None` if
    /// it's something else.
    pub fn loop_seq(&mut self, iter: &'p a::Expr) -> Option<Option<SeqP>> {
        let p = self.l.p;
        if let Some(&(m, mode)) = p.lend.loop_methods.get(&iter.id) {
            let t = self.ety(iter);
            let v = if mode == Mode::Mut {
                let Some(pl) = self.place_expr(iter) else {
                    return Some(None);
                };
                self.v_place(pl, false, t)
            } else {
                self.expr(iter)
            };
            if v.is_never() {
                return Some(None);
            }
            let v = self.recv_decay(v, "each");
            let CT::Adt(d, targs) = self.l.ct(v.cty).clone() else {
                self.unsupported("a loop over a value of this type", iter);
                return Some(None);
            };
            // Through a bound, the checker only knows the interface's method.
            let own = p
                .type_info
                .get(&d)
                .and_then(|ti| ti.methods.get(&p.def(m).name));
            let m = own.copied().unwrap_or(m);
            let is_method = matches!(p.def(m).kind, zex_check::program::DefKind::Method { .. })
                && p.type_info
                    .get(&d)
                    .is_some_and(|ti| ti.methods.values().any(|x| *x == m));
            let subs = if is_method {
                self.l.subs_for(d, &targs)
            } else {
                Vec::new()
            };
            let st = if is_method { None } else { Some(v.cty) };
            let fr = crate::lw::Frame {
                subs: subs.iter().copied().collect(),
                self_ty: st,
            };
            let sig = self.l.sig(m, &fr);
            let (Some(gen), Some(&(smode, sty))) = (sig.gen, sig.params.first()) else {
                self.unsupported("a loop method of this form", iter);
                return Some(None);
            };
            let zt = self.zty(sty);
            let op = match smode {
                Mode::Mut => {
                    let pl = self.to_place(v);
                    self.ref_of(pl, zt, true)
                }
                Mode::Own => {
                    let v = self.coerce(v, sty);
                    self.take(v)
                }
                _ if self.l.pass_ty(Mode::Read, sty) == zt => self.read(&v),
                _ => self.borrow(V { cty: sty, ..v }, false),
            };
            let f = self.l.inst(m, subs, st);
            let pd = self.pending(Callee::Func(f), vec![op], gen);
            return Some(Some(SeqP::Call(pd, Vec::new())));
        }
        let t = self.ety(iter);
        let (dt, proj) = self.index_base(t);
        match self.l.ct(dt).clone() {
            CT::Seq(..) => Some(self.seq_plan(iter)),
            CT::Range(et) => {
                let v = self.expr(iter);
                if v.is_never() {
                    return Some(None);
                }
                let pl = self.to_place(v);
                let pl = Place {
                    proj: pl.proj.iter().cloned().chain(proj).collect(),
                    ..pl
                };
                Some(Some(self.range_seq(pl, et, None, false)))
            }
            _ => None,
        }
    }

    /// `loop x in own xs` (spec §18.3). Takes the entire collection and gives away
    /// its elements one by one. Any elements that aren't reached get dropped in
    /// order when the loop ends.
    pub fn own_loop(
        &mut self,
        label: Option<String>,
        binding: &'p [a::BindName],
        tuple: bool,
        iter: &'p a::Expr,
        body: &'p a::Block,
    ) -> bool {
        let t0 = self.ety(iter);
        let (t, proj) = self.index_base(t0);
        let tz = self.zty(t);
        let (kind, news, el) = match self.l.ct(t).clone() {
            CT::List(x) => ("list", vec![x], x),
            CT::Set(x) => ("set", vec![x], x),
            CT::Map(k, v) => {
                let p = self.l.tys.tuple(vec![k, v]);
                ("map", vec![k, v], p)
            }
            _ => return false,
        };
        self.push_scope(ScopeK::Temps);
        let from = if self.is_syn_place(iter) {
            let Some(pl) = self.place_expr(iter) else {
                self.pop_scope();
                return true;
            };
            let pl = Place {
                proj: pl.proj.iter().cloned().chain(proj).collect(),
                ..pl
            };
            // Leave an empty collection behind.
            let new = self.empty_coll(tz);
            let old = self.temp(tz);
            self.assign(Place::local(old), Rvalue::Use(Operand::Move(pl.clone())));
            self.assign(pl, Rvalue::Use(Operand::Move(Place::local(new))));
            Operand::Move(Place::local(old))
        } else {
            let v = self.expr(iter);
            if v.is_never() {
                self.pop_scope();
                return true;
            }
            let v = self.coerce(v, t);
            let v = self.own_value(v);
            self.take(v)
        };
        let tys: Vec<TyId> = news.iter().map(|&x| self.zty(x)).collect();
        let Some(dt) = self.l.lib_ret(&format!("{kind}.drain"), &tys) else {
            self.pop_scope();
            self.unsupported(&format!("`loop in own` over a {kind}"), iter);
            return true;
        };
        // The remaining elements belong to the drain, which is dropped at the end of the loop.
        let st = self.intr(&format!("{kind}.drain"), tys.clone(), vec![from], dt);
        let (head, bodyb, end) = (self.new_block(), self.new_block(), self.new_block());
        let lc = self.item_loop(label, end);
        self.goto(head);
        self.switch_to(head);
        let ez = self.zty(el);
        let bt = self.l.bool_t();
        let sr = self.ref_of(Place::local(st), dt, false);
        let more = self.intr(&format!("{kind}.drain_more"), tys.clone(), vec![sr], bt);
        self.term(Terminator::Branch(
            Operand::Copy(Place::local(more)),
            bodyb,
            end,
        ));
        self.switch_to(bodyb);
        self.push_scope(ScopeK::Temps);
        let sr = self.ref_of(Place::local(st), dt, true);
        let x = self.intr(&format!("{kind}.drain_next"), tys, vec![sr], ez);
        let v = self.v_place(Place::local(x), true, el);
        self.loop_pass(lc, binding, tuple, v, body);
        self.pop_scope();
        self.goto(head);
        self.switch_to(end);
        self.pop_scope();
        true
    }
}
