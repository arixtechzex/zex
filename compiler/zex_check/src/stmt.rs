//! Statements: `fix`/`var`, local `const`, assignment, `loop`, `defer`
//! (spec §3, §5.3, §5.5).

use std::collections::HashMap;

use zex_syntax::ast::*;

use crate::call::WhereOwner;
use crate::checker::*;
use crate::consteval::cval_str;
use crate::program::*;
use crate::types::*;

impl<'a> Checker<'a> {
    /// Checks one statement. Returns `NEVER` if it never finishes normally.
    pub fn check_stmt(&mut self, s: &'a Stmt) -> TyId {
        match &s.kind {
            StmtKind::Let {
                is_var,
                pat,
                ty,
                value,
            } => self.check_let(*is_var, pat, ty.as_ref(), value),
            StmtKind::Const(c) => {
                self.check_local_const(c);
                VOID
            }
            StmtKind::Assign { op, place, value } => self.check_assign(*op, place, value),
            StmtKind::Loop { label, kind, body } => self.check_loop(label.as_ref(), kind, body),
            StmtKind::Defer(x) => {
                self.cx.defer_depth += 1;
                self.check_expr(x, Want::Discard);
                self.cx.defer_depth -= 1;
                VOID
            }
            StmtKind::Expr(x) => self.check_expr(x, Want::Discard),
            StmtKind::Yield(v) => self.check_yield(s, v.as_ref()),
            StmtKind::ConstAssert(..) | StmtKind::ConstLoop { .. } | StmtKind::Error => VOID,
        }
    }

    fn check_let(
        &mut self,
        is_var: bool,
        pat: &'a Pattern,
        ann: Option<&'a TypeExpr>,
        value: &'a Value,
    ) -> TyId {
        let ann_ty = ann.map(|t| self.resolve_ty(t, false));
        let want = match ann_ty {
            Some(t) => Want::As(t, true),
            None => Want::Hint(None),
        };
        let let_mut = !is_var && value.mode == UseMode::Mut;
        let vt = if let_mut {
            self.check_let_mut(pat, value, want)
        } else {
            // `fix s = <Seq>` names a sequence, to be used once later (spec §18.2).
            self.allow_seq = matches!(pat.kind, PatKind::Name(_)) && ann.is_none();
            let vt = self.check_value(value, want, is_var, is_var);
            self.allow_seq = false;
            if is_var && matches!(self.ty(vt), Ty::Seq(..)) {
                self.err_help(
                    "E0422",
                    value.expr.span,
                    "a `var` cannot hold a `Seq`",
                    "write `fix`: a sequence is used once, so it never gets a new value",
                );
            }
            vt
        };
        let mut t = ann_ty.unwrap_or(vt);
        let diverges = self.is_never(vt);
        if diverges {
            t = ann_ty.unwrap_or(ERROR);
        } else if t == VOID {
            self.err(
                "E0401",
                value.expr.span,
                "this expression gives no value (`void`), so it cannot be bound",
            );
            t = ERROR;
        }
        match &pat.kind {
            PatKind::Name(id) => {
                self.declare(pat.id, &id.name, id.span, t, is_var || let_mut, true);
                self.res.insert(pat.id, Res::Local(pat.id));
                if !is_var && self.is_borrow_closure(&value.expr) {
                    if let Some(l) = self.locals.get_mut(&pat.id) {
                        l.borrow_closure = true;
                    }
                }
            }
            PatKind::Wild => {
                if matches!(self.ty(t), Ty::Res(..)) {
                    self.err_help(
                        "E0410",
                        value.expr.span,
                        format!(
                            "this value of type {} may be an error, and it is ignored",
                            self.tn(t)
                        ),
                        "handle it with `try` or `else`",
                    );
                }
            }
            _ => {
                self.cx.own_pat = value.mode == UseMode::Own;
                self.bind_let_pattern(pat, t, is_var);
                self.cx.own_pat = false;
            }
        }
        if diverges {
            NEVER
        } else {
            VOID
        }
    }

    /// `fix b = mut place` (spec §16.3): `b` borrows a mutable place in order to modify it.
    fn check_let_mut(&mut self, pat: &'a Pattern, value: &'a Value, want: Want) -> TyId {
        let x = &value.expr;
        if matches!(x.kind, ExprKind::Index { .. }) {
            self.mut_view = Some(x.id);
        }
        let t = self.check_expr(x, want);
        if let Want::As(w, _) = want {
            self.same_mut_type(x, w);
        }
        let msp = value.mode_span.unwrap_or(x.span);
        if !matches!(pat.kind, PatKind::Name(_)) {
            self.err(
                "E0506",
                msp,
                "`fix ... = mut ...` binds a single name, not a pattern",
            );
        } else if !matches!(
            x.kind,
            ExprKind::Name(_)
                | ExprKind::SelfValue
                | ExprKind::Field { .. }
                | ExprKind::Index { .. }
        ) {
            self.err_help(
                "E0506",
                msp,
                "`mut` borrows a variable, a field or an element, not a value",
                "store the value in a `var` first",
            );
        } else if !self.is_mut_place(x) {
            let s = self.sm.snippet(x.span).to_string();
            if self.fixed_err("E0504", x, &format!("`mut {s}` is not possible")) {
                return t;
            }
            self.err_help(
                "E0504",
                x.span,
                format!("`mut {s}` needs a variable declared with `var`"),
                "declare it with `var`",
            );
        } else {
            self.mut_borrow_check(x, false);
        }
        t
    }

    fn check_local_const(&mut self, c: &'a ConstDecl) {
        let t = match &c.ty {
            Some(te) => {
                let t = self.resolve_ty(te, false);
                self.check_expr(&c.value, Want::As(t, true));
                t
            }
            None => self.check_expr(&c.value, Want::Hint(None)),
        };
        let ok = self.is_const_expr(&c.value);
        if !ok {
            self.err_help(
                "E0420",
                c.value.span,
                "the value of a `const` must be a constant expression",
                "use `fix` for values computed at run time",
            );
        } else if let Err(r) = self.const_eval(&c.value, &HashMap::new(), 0) {
            self.report_cerr(r);
        }
        self.declare(c.id, &c.name.name, c.name.span, t, false, true);
        if ok {
            self.local_consts.insert(c.id, &c.value);
        }
    }

    // ------------------------------------------------------------ assignment

    fn check_assign(&mut self, op: AssignOp, place: &'a Expr, value: &'a Value) -> TyId {
        let pt = match &place.kind {
            ExprKind::Name(_)
            | ExprKind::SelfValue
            | ExprKind::Field { .. }
            | ExprKind::Index { .. } => self.check_expr(place, Want::Hint(None)),
            _ => {
                self.check_expr(place, Want::Hint(None));
                self.err(
                    "E0501",
                    place.span,
                    "only a variable, a field or an element can be assigned",
                );
                ERROR
            }
        };
        self.check_place_mut(place);
        let bin = match op {
            AssignOp::Assign => None,
            AssignOp::Add => Some(BinOp::Add),
            AssignOp::Sub => Some(BinOp::Sub),
            AssignOp::Mul => Some(BinOp::Mul),
            AssignOp::Div => Some(BinOp::Div),
            AssignOp::Rem => Some(BinOp::Rem),
            AssignOp::BitAnd => Some(BinOp::BitAnd),
            AssignOp::BitOr => Some(BinOp::BitOr),
            AssignOp::BitXor => Some(BinOp::BitXor),
            AssignOp::Shl => Some(BinOp::Shl),
            AssignOp::Shr => Some(BinOp::Shr),
        };
        match bin {
            None => {
                let vt = self.check_value(value, Want::As(pt, true), true, true);
                self.key_kept(place);
                if !self.is_err(pt) && !self.is_err(vt) {
                    self.field_where_const(place, &value.expr);
                }
                if self.is_never(vt) {
                    return NEVER;
                }
            }
            Some(b) if self.user_operand(pt) => self.user_assign(place, b, pt, value),
            Some(b) => {
                let hint = self.decay(pt);
                let vt = self.check_value(value, Want::Hint(Some(hint)), false, false);
                let r = self.arith(place, b, pt, vt);
                self.op_result(&value.expr, r, pt);
            }
        }
        VOID
    }

    /// In `m[k] = v`, the map stores a copy of a key that stays where it is.
    fn key_kept(&mut self, place: &'a Expr) {
        let ExprKind::Index { base, index } = &place.kind else {
            return;
        };
        let t = self.expr_ty.get(&base.id).map(|&t| self.decay(t));
        let Some(Ty::Map(k, _)) = t.map(|t| self.ty(t)) else {
            return;
        };
        if self.auto_clone_ok(k) || self.is_new(&index.expr) {
            return;
        }
        if self.mods[self.cur_mod].is_lib || self.is_err(k) {
            return;
        }
        let tn = self.tn(k);
        self.err_help(
            "E0417",
            index.expr.span,
            format!("the map keeps a copy of this key, and {tn} does not implement `Clone`"),
            "make the key inside the brackets: what is made there moves into the map",
        );
    }

    /// Whether the value of `e` is created right here, by a call or a literal.
    fn is_new(&self, e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Call { .. } => !self
                .expr_ty
                .get(&e.id)
                .is_some_and(|&t| matches!(self.ty(t), Ty::Lend(..))),
            ExprKind::Tuple(_) | ExprKind::List(_) | ExprKind::Map(_) => true,
            _ => false,
        }
    }

    /// E0501 / E0502: the target of an assignment isn't mutable.
    fn check_place_mut(&mut self, place: &'a Expr) {
        self.self_in_drop(place);
        if let (ExprKind::SelfValue, Some(f)) = (&place.kind, self.cx.fn_def) {
            self.gives_self.insert(f);
        }
        if self.is_mut_place(place) {
            self.assign_held_check(place);
            return;
        }
        let s = self.snip(place.span);
        let code = match &place.kind {
            ExprKind::Name(_) => "E0501",
            _ => "E0502",
        };
        if self.fixed_err(code, place, &format!("cannot change `{s}`")) {
            return;
        }
        match &place.kind {
            ExprKind::Name(id) => {
                let (name, is_local) = match self.res.get(&place.id) {
                    Some(Res::Local(l)) => (
                        self.locals
                            .get(l)
                            .map(|l| l.name.clone())
                            .unwrap_or_default(),
                        true,
                    ),
                    _ => (id.name.clone(), false),
                };
                if name.is_empty() && is_local {
                    return;
                }
                if matches!(
                    self.res.get(&place.id),
                    None | Some(Res::Builtin("<error>"))
                ) && !is_local
                {
                    return;
                }
                if is_local {
                    self.err_help(
                        "E0501",
                        place.span,
                        format!("cannot assign to `{name}`: it was declared with `fix`"),
                        format!("declare it with `var {name}` to change it"),
                    );
                } else {
                    self.err(
                        "E0501",
                        place.span,
                        format!("cannot assign to `{name}`: it is not a variable"),
                    );
                }
            }
            ExprKind::SelfValue => {
                // `self = v` only replaces the value in a `mut self` method (spec §7.1).
                self.err_help(
                    "E0207",
                    place.span,
                    "`self` can only be given a new value in a `mut self` method",
                    "declare the method with `mut self`",
                );
            }
            ExprKind::Field { .. } | ExprKind::Index { .. }
                if self.shared_part(place).is_some() =>
            {
                let s = self.shared_part(place).unwrap();
                let p = self.snip(place.span);
                self.shared_ro_err(place.span, s, &format!("cannot change `{p}`"));
            }
            ExprKind::Field { .. } | ExprKind::Index { .. } => {
                let root = Self::place_root(place);
                let s = self.sm.snippet(place.span).to_string();
                let r = self.sm.snippet(root.span).to_string();
                let help = match &root.kind {
                    ExprKind::SelfValue => "declare the method with `mut self`".to_string(),
                    ExprKind::Name(_) => format!("declare `{r}` with `var`"),
                    _ => "store the value in a `var` first".to_string(),
                };
                if matches!(root.kind, ExprKind::Name(_) | ExprKind::SelfValue)
                    && matches!(self.res.get(&root.id), None | Some(Res::Builtin("<error>")))
                    && !matches!(root.kind, ExprKind::SelfValue)
                {
                    return;
                }
                self.err_help(
                    "E0502",
                    place.span,
                    format!("cannot change `{s}`: `{r}` is not mutable"),
                    help,
                );
            }
            _ => {}
        }
    }

    fn place_root(e: &'a Expr) -> &'a Expr {
        match &e.kind {
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => Self::place_root(base),
            _ => e,
        }
    }

    /// E0803: a constant assigned to a field violates the field's `where`.
    fn field_where_const(&mut self, place: &'a Expr, value: &'a Expr) {
        let ExprKind::Field { base, name } = &place.kind else {
            return;
        };
        if !self.is_const_expr(value) {
            return;
        }
        let Some(bt) = self.expr_ty.get(&base.id).copied() else {
            return;
        };
        let Ty::Adt(d, _) = self.ty(bt) else { return };
        let fields = match self.type_info.get(&d).map(|ti| &ti.shape) {
            Some(Shape::Record(_)) => self.record_fields(d),
            _ => return,
        };
        let Some(f) = fields.iter().find(|f| f.name.name == name.name) else {
            return;
        };
        let Some(w) = &f.where_clause else { return };
        self.ensure_wheres(WhereOwner::Type(d));
        if !self.where_ready.contains(&w.id) {
            return;
        }
        let Ok(v) = self.const_eval(value, &HashMap::new(), 0) else {
            return;
        };
        if self.eval_where(w, v.clone(), &HashMap::new()) == Some(false) {
            let cond = self.sm.snippet(w.span).to_string();
            self.err(
                "E0803",
                value.span,
                format!(
                    "the constant {} violates `{}`: {cond}",
                    cval_str(&v),
                    name.name
                ),
            );
        }
    }

    // ------------------------------------------------------------ loops

    fn check_loop(
        &mut self,
        label: Option<&'a Ident>,
        kind: &'a LoopKind,
        body: &'a Block,
    ) -> TyId {
        let lp = Loop {
            label: label.map(|l| l.name.clone()),
            closure_depth: self.cx.closure_depth,
            defer_depth: self.cx.defer_depth,
            has_break: false,
        };
        self.push_scope();
        match kind {
            LoopKind::Infinite => {}
            LoopKind::While(cond) => {
                self.check_expr(cond, Want::As(BOOL, false));
            }
            LoopKind::For {
                binding,
                tuple,
                iter,
                mode,
            } => {
                self.allow_seq = true;
                let it = self.check_expr(iter, Want::Hint(None));
                self.allow_seq = false;
                let (el, el_mut) = self.loop_elem(iter, *mode, it);
                if *tuple {
                    let parts = match self.ty(el) {
                        Ty::Tuple(ts) if ts.len() == binding.len() => Some(ts),
                        _ => None,
                    };
                    if parts.is_none() && !self.is_err(el) {
                        self.err(
                            "E0606",
                            iter.span,
                            format!(
                                "the elements have type {}, which cannot be split into {} names",
                                self.tn(el),
                                binding.len()
                            ),
                        );
                    }
                    // When a `Map` is lent with `mut`, only its values are mutable (spec §18.3).
                    let map_mut = el_mut && matches!(self.ty(self.decay(it)), Ty::Map(..));
                    for (i, b) in binding.iter().enumerate() {
                        let t = parts.as_ref().map(|p| p[i]).unwrap_or(ERROR);
                        let m = el_mut && !(map_mut && i == 0);
                        self.declare(b.id, &b.name.name, b.name.span, t, m, true);
                    }
                } else if let Some(b) = binding.first() {
                    let map_mut = el_mut && matches!(self.ty(self.decay(it)), Ty::Map(..));
                    if map_mut {
                        self.err_help(
                            "E0416",
                            b.name.span,
                            "`loop in mut` over a `Map` lends the keys for reading and the values for changing",
                            "name both parts: `loop (k, v) in mut m`",
                        );
                    }
                    self.declare(b.id, &b.name.name, b.name.span, el, el_mut, true);
                }
            }
        }
        self.cx.loops.push(lp);
        self.check_block(body, Want::Discard);
        let lp = self.cx.loops.pop().unwrap_or_default();
        self.pop_scope();
        if matches!(kind, LoopKind::Infinite) && !lp.has_break {
            NEVER
        } else {
            VOID
        }
    }

    /// The element type of an iterated value (E0416 if it can't be iterated).
    pub fn elem_type(&mut self, iter: &'a Expr, it: TyId) -> TyId {
        let t = self.decay(it);
        match self.ty(t) {
            Ty::Error => ERROR,
            Ty::Range(el) | Ty::List(el) | Ty::Set(el) | Ty::Seq(el, _) | Ty::Array(el, _) => el,
            Ty::Map(k, v) => self.types.tuple(vec![k, v]),
            Ty::Str => {
                self.err_help(
                    "E0416",
                    iter.span,
                    "a `str` cannot be iterated directly",
                    "iterate its characters with `.chars()`",
                );
                ERROR
            }
            Ty::Opt(_) => {
                self.err_help(
                    "E0416",
                    iter.span,
                    format!(
                        "a value of type {} cannot be iterated: it may be `none`",
                        self.tn(it)
                    ),
                    "handle the absent case with `else` first",
                );
                ERROR
            }
            _ => {
                self.err(
                    "E0416",
                    iter.span,
                    format!("a value of type {} cannot be iterated", self.tn(it)),
                );
                ERROR
            }
        }
    }
}
