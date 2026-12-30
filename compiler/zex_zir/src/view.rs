//! Builtin views (spec §19), shared values and cells (spec §20).

use zex_check::types::{DefId, Ty as CT, TyId as CTy, CV, INT};
use zex_syntax::ast as a;
use zex_syntax::ast::ExprKind as E;

use crate::expr::V;
use crate::fx::*;
use crate::ir::*;

impl<'a, 'p> Fx<'a, 'p> {
    // ---- views

    /// `xs[a..b]`: a view of part of a list or array, after
    /// checking the bounds.
    pub fn slice_view(
        &mut self,
        e: &'p a::Expr,
        d: DefId,
        base: &'p a::Expr,
        index: &'p a::Expr,
    ) -> V {
        let vt = self.view_ty(e, d);
        let mt = d == self.l.p.wk.slice_mut;
        let bt = self.ety(base);
        let bp = if mt {
            match self.place_expr(base) {
                Some(pl) => pl,
                None => return self.v_never(vt),
            }
        } else {
            let v = self.expr(base);
            if v.is_never() {
                return self.v_never(vt);
            }
            self.to_place(v)
        };
        let (t, proj) = self.index_base(bt);
        let bp = Place {
            proj: bp.proj.iter().cloned().chain(proj).collect(),
            ..bp
        };
        let it = self.l.int_t();
        let (lo, hi) = (self.plain(it), self.plain(it));
        let len = self.plain(it);
        let zero = Operand::Const(Const::Int(0, IntK::Int), it);
        let mut have_len = false;
        match &index.kind {
            E::Range {
                lo: l,
                hi: h,
                inclusive,
            } if !self.cache.contains_key(&index.id) => {
                match l {
                    Some(x) => {
                        let v = self.expr(x);
                        if v.is_never() {
                            return self.v_never(vt);
                        }
                        let o = self.index_int(v);
                        self.assign(Place::local(lo), Rvalue::Use(o));
                    }
                    None => self.assign(Place::local(lo), Rvalue::Use(zero.clone())),
                }
                match h {
                    Some(x) => {
                        let v = self.expr(x);
                        if v.is_never() {
                            return self.v_never(vt);
                        }
                        let o = self.index_int(v);
                        match inclusive {
                            true => self.after(hi, o),
                            false => self.assign(Place::local(hi), Rvalue::Use(o)),
                        }
                    }
                    None => {
                        self.assign(Place::local(len), Rvalue::Len(bp.clone()));
                        have_len = true;
                        self.assign(
                            Place::local(hi),
                            Rvalue::Use(Operand::Copy(Place::local(len))),
                        );
                    }
                }
            }
            _ => {
                let v = self.expr(index);
                if v.is_never() {
                    return self.v_never(vt);
                }
                let rp = self.to_place(v);
                self.assign(Place::local(lo), Rvalue::Use(Operand::Copy(rp.field(0))));
                let (inc, exc, on) = (self.new_block(), self.new_block(), self.new_block());
                self.term(Terminator::Branch(Operand::Copy(rp.field(2)), inc, exc));
                self.switch_to(inc);
                self.after(hi, Operand::Copy(rp.field(1)));
                self.goto(on);
                self.switch_to(exc);
                self.assign(Place::local(hi), Rvalue::Use(Operand::Copy(rp.field(1))));
                self.goto(on);
                self.switch_to(on);
            }
        }
        if !have_len {
            self.assign(Place::local(len), Rvalue::Len(bp.clone()));
        }
        // 0 <= lo <= hi <= len
        let (lo_o, hi_o) = (
            Operand::Copy(Place::local(lo)),
            Operand::Copy(Place::local(hi)),
        );
        let len_o = Operand::Copy(Place::local(len));
        let a1 = self.bin(BinOp::Lt, lo_o.clone(), zero);
        let a2 = self.bin(BinOp::Lt, hi_o.clone(), lo_o.clone());
        let a3 = self.bin(BinOp::Gt, hi_o.clone(), len_o.clone());
        let b1 = self.bool_or(a1, a2);
        let bad = self.bool_or(b1, a3);
        let (ok, badb) = (self.new_block(), self.new_block());
        self.term(Terminator::Branch(bad, badb, ok));
        self.switch_to(badb);
        let loc = self.loc(e.span);
        self.panic_intr("panic.slice", vec![lo_o.clone(), hi_o.clone(), len_o], loc);
        self.switch_to(ok);
        let items = self.list_ref(bp, t, mt);
        self.view(vt, vec![items, lo_o, hi_o])
    }

    /// Sets `hi` to the end of a slice with last index `last`. The largest `int` stays
    /// as it is. No list is that long, so the slice is out of range anyway.
    fn after(&mut self, hi: LocalId, last: Operand) {
        let it = self.l.int_t();
        let most = Operand::Const(Const::Int(IntK::Int.max(), IntK::Int), it);
        let more = self.bin(BinOp::Ne, last.clone(), most);
        let more = self.cast(more, it);
        self.assign(Place::local(hi), Rvalue::BinOp(BinOp::Add, last, more));
    }

    /// A pointer to the list that a view refers to. Arrays and `bytes` don't have a
    /// list header, so create one for their data in this frame. It's never dropped.
    fn list_ref(&mut self, bp: Place, t: CTy, mt: bool) -> Operand {
        let zt = self.zty(t);
        let it = self.l.int_t();
        let (x, data, count) = match *self.l.m.ty(zt) {
            Ty::Array(x, n) => {
                let n = Operand::Const(Const::Int(i128::from(n), IntK::Int), it);
                (x, self.elems(&bp, x, mt), n)
            }
            Ty::Bytes => {
                let x = self.l.m.intern(Ty::Int(IntK::U8));
                let rt = self.l.m.intern(Ty::Raw(x));
                let n = self.plain(it);
                self.assign(Place::local(n), Rvalue::Len(bp.clone()));
                let p = self.intr("bytes.ptr", vec![], vec![Operand::Copy(bp)], rt);
                (
                    x,
                    Operand::Copy(Place::local(p)),
                    Operand::Copy(Place::local(n)),
                )
            }
            _ => return self.ref_of(bp, zt, mt),
        };
        let lz = self.l.list_ty(x);
        let h = self.plain(lz);
        let room = Operand::Const(Const::Int(0, IntK::Int), it);
        self.assign(
            Place::local(h),
            Rvalue::Aggregate(AggKind::Coll, vec![data, count, room]),
        );
        self.ref_of(Place::local(h), lz, mt)
    }

    /// The view type of an expression, ignoring any coercion.
    fn view_ty(&mut self, e: &a::Expr, d: DefId) -> CTy {
        let mut t = self.raw_ety(e);
        loop {
            match self.l.ct(t).clone() {
                CT::Adt(x, _) if x == d => return t,
                CT::Opt(x) | CT::Res(x, _) | CT::Lend(x, _) => t = x,
                _ => {
                    let n = self.l.said_name(t);
                    self.l.err(format!("unsupported: a view of type `{n}`"));
                    return t;
                }
            }
        }
    }

    fn view(&mut self, t: CTy, ops: Vec<Operand>) -> V {
        let zt = self.zty(t);
        let Ty::Adt(id) = self.l.m.ty(zt).clone() else {
            self.l.err("a view that is not a record");
            return self.v_never(t);
        };
        self.v_rv(Rvalue::Aggregate(AggKind::Adt(id, None), ops), t)
    }

    /// `xs.view()`, `xs.cursor()` and `text.cursor()`
    pub fn view_method(&mut self, recv: V, name: &str, t: CTy) -> V {
        let it = self.l.int_t();
        let n = |v: i128| Operand::Const(Const::Int(v, IntK::Int), it);
        if matches!(self.l.ct(recv.cty), CT::Str) {
            let ch = self.zty(zex_check::types::CHAR);
            let lz = self.l.list_ty(ch);
            let so = self.read(&recv);
            let l = self.intr("str.to_chars", vec![], vec![so], lz);
            let s = self.take(recv);
            return self.view(t, vec![s, Operand::Move(Place::local(l)), n(0), n(0)]);
        }
        let ct = recv.cty;
        let pl = self.to_place(recv);
        if name == "cursor" {
            let items = self.list_ref(pl, ct, false);
            return self.view(t, vec![items, n(-1)]);
        }
        let len = self.plain(it);
        self.assign(Place::local(len), Rvalue::Len(pl.clone()));
        let items = self.list_ref(pl, ct, false);
        self.view(t, vec![items, n(0), Operand::Copy(Place::local(len))])
    }

    // ---- sharing

    /// `shared x` and `shared own x`
    pub fn shared_expr(&mut self, x: &'p a::Expr, rt: CTy) -> V {
        let v = self.expr(x);
        if v.is_never() {
            return self.v_never(rt);
        }
        let mut t = rt;
        let inner = loop {
            match self.l.ct(t).clone() {
                CT::Shared(i) => break i,
                CT::Opt(i) | CT::Res(i, _) => t = i,
                _ => return self.unsupported("`shared` of this type", x),
            }
        };
        let v = self.coerce(v, inner);
        let v = self.own_value(v);
        let mut o = self.take(v);
        let it = self.zty(inner);
        let size = self.l.m.shared_block(it);
        // Neither a `shared` value nor any of its parts may stay in a region.
        if self.l.regions && self.l.m.needs_drop(it) {
            let r = self.temp(it);
            self.assign(Place::local(r), Rvalue::Use(o));
            let bt = self.l.bool_t();
            let inside = self.intr("block.in_region", vec![], vec![], bt);
            let (yes, no) = (self.new_block(), self.new_block());
            self.term(Terminator::Branch(
                Operand::Copy(Place::local(inside)),
                yes,
                no,
            ));
            self.switch_to(yes);
            let rec = self.l.record_t();
            let to = self.intr("block.steady", vec![], vec![], rec);
            self.rehome(Place::local(r), Operand::Copy(Place::local(to)));
            self.goto(no);
            self.switch_to(no);
            o = Operand::Move(Place::local(r));
        }
        let block = self.new_memory(size, self.l.regions);
        self.v_rv(Rvalue::SharedNew(block, o), t)
    }

    /// Methods of `Cell` (spec §20.4). `get` and `set` only check for conflicting
    /// borrows. `read` and `edit` borrow the contents until the end of the innermost
    /// scope and return their place.
    pub fn cell_method(
        &mut self,
        e: &'p a::Expr,
        recv: V,
        name: &str,
        args: &[&'p a::Expr],
        inner: CTy,
    ) -> V {
        let ct = recv.ty;
        let iz = self.zty(inner);
        let cell = self.to_place(recv);
        let new = match args.first() {
            Some(x) => {
                let v = self.expr(x);
                if v.is_never() {
                    return v;
                }
                let v = self.coerce(v, inner);
                Some(self.own_temp(v))
            }
            None => None,
        };
        let op = match name {
            "get" => "cell.check_read",
            "set" => "cell.check_edit",
            "read" => "cell.begin_read",
            _ => "cell.begin_edit",
        };
        let loc = self.loc(e.span);
        let loc = self.l.at(loc);
        // A borrow has to end on the same cell that it started on. So keep a
        // pointer in a local of our own and never compute the cell's place
        // again, because by then the program may have put a different cell
        // there (`x = b` inside `with r = x.read()`). Keeping the pointer
        // live until the end also makes the second borrow check report such a
        // write as a conflict.
        let cell = match name {
            "read" | "edit" => {
                let pt = self.l.m.intern(Ty::Ptr(ct, false));
                let k = self.plain(pt);
                self.assign(Place::local(k), Rvalue::Ref(cell, false));
                Place::local(k).deref()
            }
            _ => cell,
        };
        let r = self.ref_of(cell.clone(), ct, false);
        let void = self.l.void();
        self.intr(op, vec![iz], vec![r, loc], void);
        let contents = cell.deref();
        match (name, new) {
            ("get", _) => {
                let v = self.v_place(contents, false, inner);
                self.own_temp(v)
            }
            ("set", Some(v)) => {
                self.replace(contents, v);
                self.v_void()
            }
            _ => {
                let end = if name == "read" {
                    "cell.end_read"
                } else {
                    "cell.end_edit"
                };
                self.add_intr(end, cell, ct, vec![iz]);
                self.v_place(contents, false, inner)
            }
        }
    }

    // ---- value parameters

    /// The constant that a value parameter stands for, as a value of type `t`.
    pub fn cv_value(&mut self, c: &CV, t: CTy) -> V {
        match c {
            CV::Int(n) => {
                let c = self.num_const(*n, t);
                self.v_const(c, t)
            }
            CV::Bool(b) => self.v_const(Const::Bool(*b), t),
            CV::Char(c) => self.v_const(Const::Char(*c), t),
            CV::Arr(vs) => {
                let et = match self.l.ct(t) {
                    CT::Array(x, _) => *x,
                    _ => INT,
                };
                let mut ops = Vec::new();
                for v in vs {
                    let x = self.cv_value(v, et);
                    ops.push(self.take(x));
                }
                self.v_rv(Rvalue::Aggregate(AggKind::Array, ops), t)
            }
        }
    }
}
