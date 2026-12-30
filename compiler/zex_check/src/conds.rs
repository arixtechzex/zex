//! Keeps `where` conditions true for as long as a value lives (spec §10). They're
//! only tested when a value goes in, so nothing may get in untested. A place that a
//! condition mentions can be assigned a whole new value, but can't be modified
//! through a `mut` borrow of it or of any part of it.

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};

use crate::call::WhereOwner;
use crate::checker::*;
use crate::collect::mentions_self_syntax;
use crate::program::*;
use crate::types::*;

/// Why a place can't be modified in part.
pub enum Held {
    /// This type has a condition.
    Type(TyId),
    /// A condition mentions this field of the type.
    Field(TyId, String),
}

impl<'a> Checker<'a> {
    /// Whether a condition in type `d` involves field `f`: its own, or that of a later
    /// field that mentions `f`.
    fn field_held(&mut self, d: DefId, f: &FieldInfo) -> bool {
        self.ensure_wheres(WhereOwner::Type(d));
        f.has_where || self.named_in_where.contains(&f.id)
    }

    /// The condition that covers the place `e`, or something `e` is a part of. `inside`
    /// means that `e` is modified in part rather than given a new value of its type.
    pub fn held(&mut self, e: &Expr, mut inside: bool) -> Option<Held> {
        let mut x = e;
        loop {
            let t = self.raw_tys.get(&x.id).or(self.expr_ty.get(&x.id));
            let mut t = self.strip_lend(*t?);
            if inside {
                // Only `?.` can modify part of an `x?`, so treat that as part of `x`.
                if let Ty::Opt(a) = self.ty(t) {
                    t = a;
                }
            }
            if inside && self.is_refined(t).is_some() {
                return Some(Held::Type(t));
            }
            match &x.kind {
                // `at_mut` borrows the base, so the check happens there.
                ExprKind::Index { .. } if self.lend.index_calls.contains_key(&x.id) => return None,
                ExprKind::Index { base, .. } => x = base,
                ExprKind::Field { base, name } | ExprKind::SafeField { base, name } => {
                    let bt = *self.expr_ty.get(&base.id)?;
                    let mut bt = self.strip_lend(bt);
                    if let Ty::Opt(a) = self.ty(bt) {
                        bt = a;
                    }
                    let rt = self.full_decay(bt);
                    if let Ty::Adt(d, _) = self.ty(rt) {
                        let field = match self.type_info.get(&d).map(|i| &i.shape) {
                            Some(Shape::Record(fs)) => fs.iter().find(|f| f.name == name.name),
                            _ => None,
                        };
                        if let Some(f) = field.cloned() {
                            if self.field_held(d, &f) {
                                return Some(Held::Field(rt, f.name));
                            }
                        }
                    }
                    x = base;
                }
                _ => return None,
            }
            inside = true;
        }
    }

    pub fn held_err(&mut self, e: &Expr, held: Held, what: &str) {
        let s = self.snip(e.span);
        let (why, help) = match held {
            Held::Type(t) => {
                let t = self.tn(t);
                (
                    format!("`{t}` has a condition"),
                    format!("make a new `{t}` and assign that, so that the condition is tested"),
                )
            }
            Held::Field(t, f) => {
                let t = self.tn(t);
                (
                    format!("a condition of `{t}` speaks of `{f}`"),
                    format!("assign a whole new value to `{f}`, so that the condition is tested"),
                )
            }
        };
        self.err_help("E0440", e.span, format!("cannot {what} `{s}`: {why}"), help);
    }

    /// Checks for borrowing a place as `mut`. `inside` means it's borrowed as a value
    /// of its base type, by a method, a loop or a pattern.
    pub fn mut_borrow_check(&mut self, e: &Expr, inside: bool) {
        if matches!(e.kind, ExprKind::SelfValue) {
            self.self_lent_mut(e.span);
        }
        match self.held(e, inside) {
            Some(h) => self.held_err(e, h, "borrow `mut`"),
            None => self.packed_check(e),
        }
    }

    /// `place = v` only tests the conditions of the record that directly contains the field.
    pub fn assign_held_check(&mut self, place: &Expr) {
        if self.lend.index_calls.contains_key(&place.id) {
            return;
        }
        if let ExprKind::Field { base, .. } | ExprKind::Index { base, .. } = &place.kind {
            if let Some(h) = self.held(base, true) {
                self.held_err(place, h, "change");
            }
        }
    }

    /// `match mut` binds a name to field `f` of `d`, or to part of it.
    pub fn pat_held_check(&mut self, d: DefId, f: &FieldInfo, p: &Pattern) {
        if self.cx.mut_pat && self.type_info.get(&d).is_some_and(|i| i.layout.packed) {
            // The names refer to the parts in place, so for E0748 they count as parts of
            // a packed record too.
            self.pat_names(p);
        }
        if self.cx.mut_pat && self.names_a_part(p) && self.field_held(d, f) {
            let (n, f) = (self.def(d).name.clone(), &f.name);
            self.err_help(
                "E0440",
                p.span,
                format!("cannot borrow `{f}` `mut`: a condition of `{n}` speaks of it"),
                format!("write `_` here, and make a new `{n}` to change `{f}`"),
            );
        }
    }

    /// Whatever a condition reads must not change while the value is alive.
    pub fn where_reads(&mut self, e: &Expr, t: TyId) {
        let mut x = t;
        while let Ty::Opt(a) | Ty::Shared(a) | Ty::Lend(a, _) = self.ty(x) {
            x = a;
        }
        if matches!(self.ty(x), Ty::Cell(_) | Ty::Weak(_)) {
            let t = self.tn(t);
            self.err_help(
                "E0421",
                e.span,
                format!("a condition cannot look at a value of type {t}: others change it"),
                "put the condition on the type of what is inside",
            );
        }
    }

    /// Whether a refined type also has this interface of its base. Not if a method can
    /// modify the value or return another one of the same type, since the method
    /// doesn't know about the condition.
    pub fn keeps_conditions(&self, iface: DefId) -> bool {
        let wk = self.wk();
        let keeps = |m: &FnDecl| {
            let gives = matches!(&m.ret, Some(RetType::Type(t)) if mentions_self_syntax(t));
            !gives
                && m.params.iter().all(|p| match &p.ty {
                    Some(t) if mentions_self_syntax(t) => {
                        let plain =
                            matches!(&t.kind, TypeExprKind::Path { args, .. } if args.is_empty());
                        plain && p.mode != Mode::Mut
                    }
                    Some(_) => true,
                    None => p.mode != Mode::Mut,
                })
        };
        let all = crate::program::all_ifaces(&self.iface_info, iface);
        work(2 * all.len(), &limits::INTERFACES);
        for i in all {
            if [wk.display, wk.eq, wk.ord, wk.hash, wk.copy].contains(&i) {
                continue;
            }
            let decl = self.iface_decl(i);
            if !self.iface_info.contains_key(&i) {
                return false;
            }
            if !decl.generics.is_empty() || !decl.methods.iter().all(keeps) {
                return false;
            }
        }
        true
    }

    /// Records the names that the checked pattern `p` binds in `packed_binds`.
    fn pat_names(&mut self, p: &Pattern) {
        match &p.kind {
            PatKind::Name(_) if !self.pat_variant.contains_key(&p.id) => {
                self.packed_binds.insert(p.id);
            }
            PatKind::Tuple(ps) => ps.iter().for_each(|p| self.pat_names(p)),
            PatKind::Ctor { subs, .. } => subs.iter().for_each(|s| self.pat_names(&s.pat)),
            PatKind::Name(_)
            | PatKind::Wild
            | PatKind::Lit(_)
            | PatKind::Range { .. }
            | PatKind::None
            | PatKind::Error => {}
        }
    }

    fn names_a_part(&self, p: &Pattern) -> bool {
        match &p.kind {
            PatKind::Name(_) => !self.pat_variant.contains_key(&p.id),
            PatKind::Tuple(ps) => ps.iter().any(|p| self.names_a_part(p)),
            PatKind::Ctor { subs, .. } => subs.iter().any(|s| self.names_a_part(&s.pat)),
            PatKind::Wild
            | PatKind::Lit(_)
            | PatKind::Range { .. }
            | PatKind::None
            | PatKind::Error => false,
        }
    }
}
