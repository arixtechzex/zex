//! Values chosen between several: `if`, `match`, `else` and blocks (spec §16.2).
//!
//! If any branch ends in a variable, choosing a value of a type that moves is a
//! borrow: `fix x = if k { a } else { b }` doesn't take anything from `a` or `b`,
//! and the result is a pointer. A branch that creates a new value stores it in an
//! owner that the pointer leads to, which lives for as long as the pointer is used.

use zex_check::types::TyId as CTy;
use zex_syntax::ast::{Block, Expr, ExprKind as E, StmtKind as S};

use crate::expr::{V, VK};
use crate::fx::Fx;
use crate::ir::*;

/// A choice being lowered.
pub struct Sel {
    /// Where new values are stored.
    pub r: Option<LocalId>,
    rt: CTy,
    /// The scope that owns `r`.
    pub home: usize,
    /// The pointer, created by the first branch that ends in a borrow.
    ptr: Option<LocalId>,
    /// Where to point `ptr` to `r`, right after a new value is stored.
    made: Vec<(BlockId, usize)>,
}

impl Sel {
    /// Where the value is, provided it's always a new one.
    pub fn owned(&self) -> Option<LocalId> {
        self.r.filter(|_| self.ptr.is_none())
    }
}

/// The expressions nested in `e` that one gets chosen from.
fn inner<'p>(e: &'p Expr, out: &mut Vec<&'p Expr>) {
    match &e.kind {
        E::If { then, els, .. } | E::ConstIf { then, els, .. } => {
            last(then, out);
            out.extend(els.as_deref());
        }
        E::Match { arms, .. } => out.extend(arms.iter().map(|a| &a.body)),
        E::Block(b) | E::Group(b) | E::Unsafe(b) => last(b, out),
        E::Else { lhs, rhs } => out.extend([&**lhs, &**rhs]),
        _ => {}
    }
}

pub fn last<'p>(b: &'p Block, out: &mut Vec<&'p Expr>) {
    if let Some(S::Expr(e)) = b.stmts.last().map(|s| &s.kind) {
        out.push(e);
    }
}

impl<'a, 'p> Fx<'a, 'p> {
    /// Makes the scope at `depth`, rather than the one `e` is in, own whatever new
    /// values the choice `e` creates. The same goes for choices nested in it.
    pub fn sel_home(&mut self, e: &'p Expr, depth: usize) {
        let mut v = Vec::new();
        inner(e, &mut v);
        if !v.is_empty() {
            self.homes.insert(e.id, depth);
            for x in v {
                self.sel_home(x, depth);
            }
        }
    }

    /// Starts lowering the choice `e`, whose result has type `rt`.
    pub fn sel_start(&mut self, e: &'p Expr, rt: CTy) -> Sel {
        let here = self.scopes.len().saturating_sub(1);
        if !self.homes.contains_key(&e.id) {
            self.sel_home(e, here);
        }
        let home = self.homes.remove(&e.id).unwrap_or(here);
        self.sel_in(home, rt)
    }

    /// Starts a choice whose new values are owned by scope `home`.
    pub fn sel_in(&mut self, home: usize, rt: CTy) -> Sel {
        let zt = self.zty(rt);
        let has_value = !matches!(self.l.m.ty(zt), Ty::Void | Ty::Never);
        let mut s = Sel {
            r: None,
            rt,
            home,
            ptr: None,
            made: Vec::new(),
        };
        if !has_value {
            return s;
        }
        s.r = Some(if self.l.m.needs_drop(zt) {
            let r = self.new_local(zt, LocalKind::Owner, None);
            self.add_owner_in(r, home);
            r
        } else {
            self.plain(zt)
        });
        s
    }

    /// Stores the value of one branch.
    pub fn sel_put(&mut self, s: &mut Sel, v: V) {
        let Some(r) = s.r else {
            return self.discard(v);
        };
        let v = self.coerce(v, s.rt);
        if v.is_never() || self.is_dead() {
            return;
        }
        if !self.is_borrowed(&v) {
            self.store(Place::local(r), v);
            s.made
                .push((self.cur, self.blocks[self.cur.ix()].stmts.len()));
            return;
        }
        let VK::Place(p, _) = v.k else {
            return;
        };
        let pt = self.l.m.intern(Ty::Ptr(v.ty, false));
        let ptr = match s.ptr {
            Some(x) => x,
            None => {
                let x = self.plain(pt);
                s.ptr = Some(x);
                x
            }
        };
        self.assign(Place::local(ptr), Rvalue::Ref(p, false));
    }

    /// The chosen value, after all branches have joined.
    pub fn sel_end(&mut self, s: Sel) -> V {
        let Some(r) = s.r else {
            return self.v_const(Const::Void, s.rt);
        };
        let Some(ptr) = s.ptr else {
            return self.v_place(Place::local(r), true, s.rt);
        };
        for (b, at) in s.made {
            let set = Stmt::Assign(Place::local(ptr), Rvalue::Ref(Place::local(r), false));
            self.blocks[b.ix()].stmts.insert(at, set);
        }
        self.v_place(Place::local(ptr).deref(), false, s.rt)
    }
}
