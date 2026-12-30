//! Checks function, method and test bodies, `where` conditions and default values
//! (spec §6, §10, §36).

use std::collections::HashMap;

use zex_syntax::ast::*;
use zex_syntax::limits;

use crate::call::WhereOwner;
use crate::checker::*;
use crate::consteval::cval_str;
use crate::program::*;
use crate::types::*;

impl<'a> Checker<'a> {
    /// Type-checks the `where` conditions of a type or of a function's parameters. Only
    /// the first call does any work.
    pub fn ensure_wheres(&mut self, o: WhereOwner) {
        match o {
            WhereOwner::Type(d) => self.type_wheres(d),
            WhereOwner::Fn(d) => self.fn_wheres(d),
        }
    }

    pub fn check_type_where(&mut self, rd: DefId) {
        self.ensure_wheres(WhereOwner::Type(rd));
    }

    fn type_wheres(&mut self, d: DefId) {
        if !matches!(self.def(d).kind, DefKind::Type { .. }) {
            return;
        }
        let decl = self.type_decl(d);
        let module = self.def(d).module;
        match &decl.body {
            TypeBody::Alias {
                where_clause: Some(w),
                ..
            } => {
                if self.where_ready.contains(&w.id) {
                    return;
                }
                self.where_ready.insert(w.id);
                let Some(base) = self.refined_base(d) else {
                    return;
                };
                self.with_fresh_cx(module, |c| {
                    c.cur_type = None;
                    c.scope_generics(&decl.generics);
                    c.cx.in_where = true;
                    c.push_scope();
                    c.declare(w.id, "it", w.span, base, false, false);
                    c.check_where_expr(w, base);
                    c.pop_scope();
                });
            }
            TypeBody::Alias { .. } | TypeBody::Opaque => {}
            TypeBody::Members(ms) => {
                // Field groups: one for a record, one per variant for a choice.
                let mut groups: Vec<(Vec<&'a Field>, Vec<FieldInfo>)> = Vec::new();
                match self.type_info.get(&d).map(|ti| ti.shape.clone()) {
                    Some(Shape::Record(infos)) => {
                        let fs: Vec<&'a Field> = ms
                            .iter()
                            .filter_map(|m| match m {
                                Member::Field(f) => Some(f),
                                _ => None,
                            })
                            .collect();
                        groups.push((fs, infos));
                    }
                    Some(Shape::Choice(vs)) => {
                        let decls: Vec<&'a Variant> = ms
                            .iter()
                            .filter_map(|m| match m {
                                Member::Variant(v) => Some(v),
                                _ => None,
                            })
                            .collect();
                        for (vd, vi) in decls.iter().zip(vs) {
                            if let (Some(fs), Some(infos)) = (&vd.fields, vi.fields) {
                                groups.push((fs.iter().collect(), infos));
                            }
                        }
                    }
                    _ => return,
                }
                let mut todo = Vec::new();
                for (fs, infos) in &groups {
                    for (i, f) in fs.iter().enumerate() {
                        if let Some(w) = &f.where_clause {
                            if !self.where_ready.contains(&w.id) {
                                todo.push((fs.clone(), infos.clone(), i));
                            }
                        }
                    }
                }
                if todo.is_empty() {
                    return;
                }
                for (fs, _, i) in &todo {
                    if let Some(w) = &fs[*i].where_clause {
                        self.where_ready.insert(w.id);
                    }
                }
                self.with_fresh_cx(module, |c| {
                    c.cur_type = Some(d);
                    c.scope_generics(&decl.generics);
                    c.cx.in_where = true;
                    for (fs, infos, i) in &todo {
                        let Some(w) = &fs[*i].where_clause else {
                            continue;
                        };
                        let Some(me) = infos.get(*i) else { continue };
                        c.push_scope();
                        for fi in infos.iter().take(*i) {
                            c.declare(fi.id, &fi.name, fs[0].span, fi.ty, false, false);
                        }
                        c.push_scope();
                        c.declare(w.id, "it", w.span, me.ty, false, false);
                        c.check_where_expr(w, me.ty);
                        for fi in infos.iter().take(*i) {
                            if c.locals.get(&fi.id).is_some_and(|l| l.used) {
                                c.named_in_where.insert(fi.id);
                            }
                        }
                        c.pop_scope();
                        c.pop_scope();
                    }
                });
            }
        }
    }

    fn fn_wheres(&mut self, d: DefId) {
        if !matches!(
            self.def(d).kind,
            DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::IfaceMethod { .. }
        ) {
            return;
        }
        let f = self.fn_decl(d);
        let pending: Vec<&'a Param> = f
            .params
            .iter()
            .filter(|p| {
                !p.is_self
                    && p.where_clause
                        .as_ref()
                        .is_some_and(|w| !self.where_ready.contains(&w.id))
            })
            .collect();
        if pending.is_empty() {
            return;
        }
        for p in &pending {
            if let Some(w) = &p.where_clause {
                self.where_ready.insert(w.id);
            }
        }
        let Some(sig) = self.fn_sigs.get(&d).cloned() else {
            return;
        };
        let module = self.def(d).module;
        let owner = match self.def(d).kind {
            DefKind::Method { owner, .. } => Some(owner),
            _ => None,
        };
        let is_iface = matches!(self.def(d).kind, DefKind::IfaceMethod { .. });
        self.with_fresh_cx(module, |c| {
            c.enter_fn_context(d);
            c.scope_generics(&f.generics);
            c.cx.in_where = true;
            for p in &pending {
                let Some(w) = &p.where_clause else { continue };
                c.push_scope();
                for q in &f.params {
                    if q.id == p.id {
                        break;
                    }
                    if q.is_self {
                        let st = match owner {
                            Some(o) => c.self_adt(o),
                            None if is_iface => c.types.intern(Ty::SelfTy),
                            None => ERROR,
                        };
                        c.declare(q.id, "self", q.name.span, st, false, false);
                        if let Some(l) = c.locals.get_mut(&q.id) {
                            l.is_self = true;
                        }
                        continue;
                    }
                    let t = sig
                        .params
                        .iter()
                        .find(|pi| pi.id == q.id)
                        .map(|pi| pi.ty)
                        .unwrap_or(ERROR);
                    c.declare(q.id, &q.name.name, q.name.span, t, false, false);
                }
                let me = sig
                    .params
                    .iter()
                    .find(|pi| pi.id == p.id)
                    .map(|pi| pi.ty)
                    .unwrap_or(ERROR);
                c.push_scope();
                c.declare(w.id, "it", w.span, me, false, false);
                c.check_where_expr(w, me);
                c.pop_scope();
                c.pop_scope();
            }
        });
    }

    /// A `where` condition is a `bool`, or a `Range` of the constrained type (spec §10).
    fn check_where_expr(&mut self, w: &'a Expr, it_ty: TyId) {
        let base = self.decay(it_ty);
        if matches!(w.kind, ExprKind::Range { .. }) {
            let hint = self.types.intern(Ty::Range(base));
            let t = self.check_expr(w, Want::Hint(Some(hint)));
            self.where_range(w, t, base);
            return;
        }
        let t = self.check_expr(w, Want::Hint(Some(BOOL)));
        if self.is_err(t) || t == BOOL {
            return;
        }
        if let Ty::Range(_) = self.ty(t) {
            self.where_range(w, t, base);
            return;
        }
        self.err(
            "E0421",
            w.span,
            format!(
                "a `where` condition must be a `bool` or a range, found {}",
                self.tn(t)
            ),
        );
    }

    fn where_range(&mut self, w: &'a Expr, t: TyId, base: TyId) {
        match self.ty(t) {
            Ty::Range(el) => {
                if !self.is_err(el) && !self.is_err(base) && !self.can_coerce(el, base, false) {
                    self.err(
                        "E0421",
                        w.span,
                        format!(
                            "this range has elements of type {}, but the value has type {}",
                            self.tn(el),
                            self.tn(base)
                        ),
                    );
                    return;
                }
                self.where_is_range.insert(w.id);
            }
            Ty::Error => {}
            _ => {
                self.err(
                    "E0421",
                    w.span,
                    format!(
                        "a `where` condition must be a `bool` or a range, found {}",
                        self.tn(t)
                    ),
                );
            }
        }
    }

    // ------------------------------------------------------------ defaults

    /// Checks a default value: it has to be a constant of the right type (E0420) that
    /// satisfies the `where` of its field or parameter (E0803).
    fn check_default(
        &mut self,
        name: &str,
        e: &'a Expr,
        ty: TyId,
        w: Option<&'a Expr>,
        owner: WhereOwner,
    ) {
        let t = self.check_expr(e, Want::As(ty, true));
        if self.is_err(t) {
            return;
        }
        if !self.is_const_expr(e) {
            self.err_help(
                "E0420",
                e.span,
                "a default value must be a constant expression",
                "compute the value inside the function instead",
            );
            return;
        }
        let v = match self.const_eval(e, &HashMap::new(), 0) {
            Ok(v) => v,
            Err(r) => {
                self.report_cerr(r);
                return;
            }
        };
        if let Some(rd) = self.is_refined(ty) {
            self.const_where_check(e, rd, false);
        }
        let Some(w) = w else { return };
        self.ensure_wheres(owner);
        if self.eval_where(w, v.clone(), &HashMap::new()) == Some(false) {
            let cond = self.sm.snippet(w.span).to_string();
            self.err(
                "E0803",
                e.span,
                format!("the constant {} violates `{name}`: {cond}", cval_str(&v)),
            );
        }
    }

    fn type_defaults(&mut self, d: DefId) {
        let decl = self.type_decl(d);
        let TypeBody::Members(ms) = &decl.body else {
            return;
        };
        let mut items: Vec<(&'a Field, TyId)> = Vec::new();
        match self.type_info.get(&d).map(|ti| ti.shape.clone()) {
            Some(Shape::Record(infos)) => {
                let fs = ms.iter().filter_map(|m| match m {
                    Member::Field(f) => Some(f),
                    _ => None,
                });
                for (f, fi) in fs.zip(infos) {
                    items.push((f, fi.ty));
                }
            }
            Some(Shape::Choice(vs)) => {
                let decls = ms.iter().filter_map(|m| match m {
                    Member::Variant(v) => Some(v),
                    _ => None,
                });
                for (vd, vi) in decls.zip(vs) {
                    if let (Some(fs), Some(infos)) = (&vd.fields, vi.fields) {
                        for (f, fi) in fs.iter().zip(infos) {
                            items.push((f, fi.ty));
                        }
                    }
                }
            }
            _ => return,
        }
        items.retain(|(f, _)| f.default.is_some());
        if items.is_empty() {
            return;
        }
        let module = self.def(d).module;
        self.with_fresh_cx(module, |c| {
            c.cur_type = Some(d);
            c.scope_generics(&decl.generics);
            for (f, t) in items {
                if let Some(e) = &f.default {
                    c.check_default(
                        &f.name.name,
                        e,
                        t,
                        f.where_clause.as_ref(),
                        WhereOwner::Type(d),
                    );
                }
            }
        });
    }

    fn fn_defaults(&mut self, d: DefId) {
        let f = self.fn_decl(d);
        if !f.params.iter().any(|p| p.default.is_some()) {
            return;
        }
        let Some(sig) = self.fn_sigs.get(&d).cloned() else {
            return;
        };
        let module = self.def(d).module;
        self.with_fresh_cx(module, |c| {
            c.enter_fn_context(d);
            c.scope_generics(&f.generics);
            for p in &f.params {
                let Some(e) = &p.default else { continue };
                let t = sig
                    .params
                    .iter()
                    .find(|pi| pi.id == p.id)
                    .map(|pi| pi.ty)
                    .unwrap_or(ERROR);
                c.check_default(
                    &p.name.name,
                    e,
                    t,
                    p.where_clause.as_ref(),
                    WhereOwner::Fn(d),
                );
            }
        });
    }

    // ------------------------------------------------------------ bodies

    /// Checks all bodies, `where` conditions and default values in the program.
    pub fn check_bodies(&mut self) {
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            limits::at(self.defs[i].span);
            match self.defs[i].kind {
                DefKind::Type { .. } => {
                    self.ensure_wheres(WhereOwner::Type(d));
                    self.type_defaults(d);
                }
                DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::IfaceMethod { .. } => {
                    self.ensure_wheres(WhereOwner::Fn(d));
                    self.fn_defaults(d);
                    self.check_fn_body(d);
                }
                _ => {}
            }
        }
        let mods = self.mods;
        for (m, mi) in mods.iter().enumerate() {
            if mi.is_prelude {
                continue;
            }
            for item in &mi.ast.items {
                if let ItemKind::Test(t) = &item.kind {
                    self.check_test_body(m, t);
                }
            }
        }
    }

    fn check_fn_body(&mut self, d: DefId) {
        let f = self.fn_decl(d);
        let Some(body) = &f.body else { return };
        let Some(sig) = self.fn_sigs.get(&d).cloned() else {
            return;
        };
        let module = self.def(d).module;
        let kind = self.def(d).kind.clone();
        self.with_fresh_cx(module, |c| {
            c.enter_fn_context(d);
            c.cx.fn_def = Some(d);
            c.scope_generics(&f.generics);
            let (ret, gen) = c.gen_ret(sig.ret);
            c.cx.ret = Some(ret);
            c.cx.gen = gen;
            c.cx.self_mode = sig.self_mode;
            c.cx.in_unsafe = f.qual == FnQual::Unsafe;
            let self_ty = match kind {
                DefKind::Method { owner, .. } => {
                    c.cx.in_drop = c.def(d).name == "drop" && c.has_drop(owner);
                    Some(c.self_adt(owner))
                }
                DefKind::IfaceMethod { owner, .. } => {
                    c.cx.iface = Some(owner);
                    c.cx.self_view = c.view_iface(owner);
                    Some(c.types.intern(Ty::SelfTy))
                }
                _ => None,
            };
            c.cx.self_ty = self_ty;
            c.push_scope();
            for p in &f.params {
                if p.is_self {
                    if let Some(st) = self_ty {
                        c.declare(p.id, "self", p.name.span, st, p.mode == Mode::Mut, false);
                        if let Some(l) = c.locals.get_mut(&p.id) {
                            l.is_self = true;
                        }
                    }
                    continue;
                }
                let t = sig
                    .params
                    .iter()
                    .find(|pi| pi.id == p.id)
                    .map(|pi| pi.ty)
                    .unwrap_or(ERROR);
                c.declare(
                    p.id,
                    &p.name.name,
                    p.name.span,
                    t,
                    p.mode == Mode::Mut,
                    false,
                );
            }
            c.body_block = Some(body.id);
            c.check_body_block(body, ret);
            if gen.is_some_and(|g| g.lend) {
                c.check_yield_count(f.name.span, body);
            }
            c.body_block = None;
            c.pop_scope();
        });
    }

    fn check_body_block(&mut self, body: &'a Block, ret: TyId) {
        if ret == VOID {
            self.check_block(body, Want::Discard);
            return;
        }
        self.check_block(body, Want::As(ret, true));
        if let Some(Stmt {
            kind: StmtKind::Expr(x),
            ..
        }) = body.stmts.last()
        {
            self.escape_check(x);
        }
    }

    fn check_test_body(&mut self, m: usize, t: &'a TestDecl) {
        let ret = self.types.res(VOID, self.error_ty);
        self.with_fresh_cx(m, |c| {
            c.cur_type = None;
            c.in_iface = false;
            c.cx.ret = Some(ret);
            c.push_scope();
            c.body_block = Some(t.body.id);
            c.check_body_block(&t.body, ret);
            c.body_block = None;
            c.pop_scope();
        });
    }
}
