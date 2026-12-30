//! Lending and sequence functions, `with`, and views (spec §18, §19).

use zex_syntax::ast::*;
use zex_syntax::limits;
use zex_syntax::Span;

use crate::checker::*;
use crate::program::*;
use crate::types::*;

/// Minimum and maximum number of yields on the paths to a point (spec §18.1).
/// `None` if it's unreachable.
type YieldCount = Option<(u8, u8)>;

fn join(a: YieldCount, b: YieldCount) -> YieldCount {
    match (a, b) {
        (None, x) | (x, None) => x,
        (Some((a0, a1)), Some((b0, b1))) => Some((a0.min(b0), a1.max(b1))),
    }
}

impl<'a> Checker<'a> {
    /// The type a function body returns and what it may `yield`, from the
    /// declared return type: a lending or sequence function returns nothing
    /// itself (`void`, or `void!` for `Lend<T>!`).
    pub fn gen_ret(&mut self, ret: TyId) -> (TyId, Option<GenCx>) {
        let gen = |elem, mode, lend| GenCx {
            elem,
            mode,
            lend,
            loops: 0,
        };
        match self.ty(ret) {
            Ty::Seq(el, m) => (VOID, Some(gen(el, m, false))),
            Ty::Lend(el, m) => (VOID, Some(gen(el, m, true))),
            Ty::Res(o, e) => match self.ty(o) {
                Ty::Lend(el, m) => (self.types.res(VOID, e), Some(gen(el, m, true))),
                _ => (ret, None),
            },
            _ => (ret, None),
        }
    }

    /// The type of a call to a function that returns `ret`. Calling a lending function
    /// yields the type of the lent value (spec §18.1).
    pub fn lend_result(&mut self, call: NodeId, ret: TyId) -> TyId {
        match self.ty(ret) {
            Ty::Lend(el, m) => {
                self.lend.lend_calls.insert(call, m);
                if matches!(self.ty(el), Ty::Res(..)) {
                    self.lend.lent_errors.insert(call);
                }
                el
            }
            Ty::Res(o, e) => match self.ty(o) {
                Ty::Lend(el, m) => {
                    self.lend.lend_calls.insert(call, m);
                    self.types.res(el, e)
                }
                _ => ret,
            },
            _ => ret,
        }
    }

    /// Strips `Lend` from a return type so that it can be matched against a hint.
    pub fn strip_lend(&mut self, ret: TyId) -> TyId {
        match self.ty(ret) {
            Ty::Lend(el, _) => el,
            Ty::Res(o, e) => match self.ty(o) {
                Ty::Lend(el, _) => self.types.res(el, e),
                _ => ret,
            },
            _ => ret,
        }
    }

    // ------------------------------------------------------------ yield

    /// `yield [mut|own] e` (spec §18.1, §18.2).
    pub fn check_yield(&mut self, s: &'a Stmt, v: Option<&'a Value>) -> TyId {
        let Some(v) = v else {
            match self.cx.gen {
                None => self.err(
                    "E0720",
                    s.span,
                    "`yield` is only allowed in a function that returns `Lend<T>` or `Seq<T>`",
                ),
                Some(g) if g.lend && g.elem == VOID => {
                    if self.cx.defer_depth > 0 {
                        self.err("E0720", s.span, "`yield` cannot be inside a `defer`");
                    }
                    if self.cx.loops.len() > g.loops {
                        self.err_help(
                            "E0722",
                            s.span,
                            "a lending function yields exactly once, so its `yield` cannot be inside a loop",
                            "`yield` after the loop",
                        );
                    }
                }
                Some(g) => {
                    let what = if g.lend { "Lend" } else { "Seq" };
                    let el = self.tn(g.elem);
                    self.err_help(
                        "E0724",
                        s.span,
                        format!("a bare `yield` is only allowed in a function that returns `Lend<void>`; this one returns `{what}<{el}>`"),
                        format!("give a value of type `{el}`: `yield v`"),
                    );
                }
            }
            return VOID;
        };
        let x = &v.expr;
        let Some(g) = self.cx.gen else {
            let msg = if self.cx.closure_depth > 0 {
                "`yield` cannot be inside an anonymous function"
            } else {
                "`yield` is only allowed in a function that returns `Lend<T>` or `Seq<T>`"
            };
            self.err("E0720", s.span, msg);
            self.check_expr(x, Want::Hint(None));
            return VOID;
        };
        if self.cx.defer_depth > 0 {
            self.err("E0720", s.span, "`yield` cannot be inside a `defer`");
        }
        if g.lend && self.cx.loops.len() > g.loops {
            self.err_help(
                "E0722",
                s.span,
                "a lending function yields exactly once, so its `yield` cannot be inside a loop",
                "find the value in the loop, then `yield` after it; or return `Seq<T>` to yield many values",
            );
        }
        let msp = v.mode_span.unwrap_or(x.span);
        let what = if g.lend { "Lend" } else { "Seq" };
        match (g.mode, v.mode) {
            (Mode::Mut, UseMode::Mut) => {
                self.check_expr(x, Want::As(g.elem, false));
                self.same_mut_type(x, g.elem);
                let sn = self.snip(x.span);
                if self.is_mut_place(x) {
                    self.mut_borrow_check(x, false);
                } else if !self.fixed_err("E0504", x, &format!("cannot `yield mut {sn}`")) {
                    self.err_help(
                        "E0504",
                        x.span,
                        format!("`yield mut {sn}` needs a place that may be changed"),
                        "lend a field or an element of `mut self`, a `mut` parameter, or a `var`",
                    );
                }
            }
            (Mode::Mut, _) => {
                self.check_expr(x, Want::As(g.elem, false));
                let sn = self.snip(x.span);
                self.err_help(
                    "E0724",
                    s.span,
                    format!("this function returns `{what}<mut T>`: it lends places for changing"),
                    format!("write `yield mut {sn}`"),
                );
            }
            (_, UseMode::Mut) => {
                self.check_expr(x, Want::As(g.elem, true));
                self.err_help(
                    "E0724",
                    msp,
                    format!("`yield mut` needs a function that returns `{what}<mut T>`"),
                    "remove `mut`, or change the return type",
                );
            }
            (Mode::Own, UseMode::Own) => {
                self.check_expr(x, Want::As(g.elem, true));
                self.check_own_operand(x);
                self.escape_check(x);
            }
            (Mode::Own, UseMode::Plain) => {
                let t = self.check_expr(x, Want::As(g.elem, true));
                let place = matches!(
                    x.kind,
                    ExprKind::Name(_)
                        | ExprKind::SelfValue
                        | ExprKind::Field { .. }
                        | ExprKind::Index { .. }
                ) && !self.pat_variant.contains_key(&x.id);
                if place && !self.is_copy(t) && !self.is_err(t) {
                    let sn = self.snip(x.span);
                    self.err_help(
                        "E0724",
                        x.span,
                        "this function returns `Seq<own T>`: it gives its elements away",
                        format!("write `yield own {sn}` to move it, or `yield {sn}.clone()`"),
                    );
                }
                self.escape_check(x);
            }
            (_, UseMode::Own) => {
                self.check_expr(x, Want::As(g.elem, true));
                self.err_help(
                    "E0724",
                    msp,
                    "`yield own` needs a function that returns `Seq<own T>`".to_string(),
                    "remove `own`, or change the return type",
                );
            }
            (_, UseMode::Plain) => {
                self.check_expr(x, Want::As(g.elem, true));
            }
        }
        VOID
    }

    /// Every path through a lending function must yield exactly once and must not fail
    /// after that (spec §18.1, E0721, E0723).
    pub fn check_yield_count(&mut self, name_span: Span, body: &'a Block) {
        let mut st: YieldCount = Some((0, 0));
        self.yc_block(body, &mut st);
        if let Some((lo, _)) = st {
            if lo == 0 {
                self.err_help(
                    "E0721",
                    name_span,
                    "a path through this lending function reaches its end without `yield`",
                    "every path must `yield` exactly once, or `fail` before it",
                );
            }
        }
    }

    fn yc_block(&mut self, b: &'a Block, st: &mut YieldCount) {
        for s in &b.stmts {
            if st.is_none() {
                return;
            }
            self.yc_stmt(s, st);
        }
    }

    fn yc_stmt(&mut self, s: &'a Stmt, st: &mut YieldCount) {
        let never = |c: &Self, e: &Expr| c.expr_ty.get(&e.id).is_some_and(|t| c.is_never(*t));
        match &s.kind {
            StmtKind::Let { value, .. } => {
                self.yc_expr(&value.expr, st);
                if never(self, &value.expr) {
                    *st = None;
                }
            }
            StmtKind::Assign { place, value, .. } => {
                self.yc_expr(&value.expr, st);
                self.yc_expr(place, st);
            }
            StmtKind::Loop { kind, body, .. } => {
                match kind {
                    LoopKind::While(c) => self.yc_expr(c, st),
                    LoopKind::For { iter, .. } => self.yc_expr(iter, st),
                    LoopKind::Infinite => {}
                }
                let mut inner = *st;
                self.yc_block(body, &mut inner);
                if matches!(kind, LoopKind::Infinite) && !has_break(body) {
                    *st = None;
                }
            }
            StmtKind::Yield(v) => {
                if let Some(v) = v {
                    self.yc_expr(&v.expr, st);
                }
                if let Some((lo, hi)) = *st {
                    if hi >= 1 {
                        self.err_help(
                            "E0721",
                            s.span,
                            "a lending function yields exactly once, and a path reaching this `yield` has yielded already",
                            "return `Seq<T>` to yield many values",
                        );
                    }
                    *st = Some((lo.saturating_add(1).min(2), hi.saturating_add(1).min(2)));
                }
            }
            StmtKind::Expr(e) => {
                self.yc_expr(e, st);
                if never(self, e) {
                    *st = None;
                }
            }
            _ => {}
        }
    }

    fn yc_expr(&mut self, e: &'a Expr, st: &mut YieldCount) {
        if st.is_none() {
            return;
        }
        match &e.kind {
            ExprKind::If { cond, then, els } => {
                self.yc_expr(cond, st);
                let mut a = *st;
                self.yc_block(then, &mut a);
                let mut b = *st;
                if let Some(x) = els {
                    self.yc_expr(x, &mut b);
                }
                *st = join(a, b);
            }
            ExprKind::Match {
                scrutinee, arms, ..
            } => {
                self.yc_expr(scrutinee, st);
                if arms.is_empty() {
                    return;
                }
                let base = *st;
                let mut acc: YieldCount = None;
                for arm in arms {
                    let mut a = base;
                    if let Some(g) = &arm.guard {
                        self.yc_expr(g, &mut a);
                    }
                    self.yc_expr(&arm.body, &mut a);
                    acc = join(acc, a);
                }
                *st = acc;
            }
            ExprKind::Block(b) | ExprKind::Unsafe(b) => self.yc_block(b, st),
            ExprKind::With { expr, body, .. } => {
                self.yc_expr(expr, st);
                self.yc_block(body, st);
            }
            ExprKind::Binary {
                op: BinOp::And | BinOp::Or,
                lhs,
                rhs,
            }
            | ExprKind::Else { lhs, rhs } => {
                self.yc_expr(lhs, st);
                let mut b = *st;
                self.yc_expr(rhs, &mut b);
                *st = join(*st, b);
            }
            ExprKind::Return(x) => {
                if let Some(x) = x {
                    self.yc_expr(x, st);
                }
                if let Some((lo, _)) = *st {
                    if lo == 0 {
                        self.err_help(
                            "E0721",
                            e.span,
                            "this `return` leaves the lending function on a path without `yield`",
                            "every path must `yield` exactly once, or `fail` before it",
                        );
                    }
                }
                *st = None;
            }
            ExprKind::Fail(x) => {
                self.yc_expr(x, st);
                self.after_yield_fail(e.span, *st, "`fail`");
                *st = None;
            }
            ExprKind::Try(x) => {
                self.yc_expr(x, st);
                self.after_yield_fail(e.span, *st, "`try`");
            }
            ExprKind::Break(_) | ExprKind::Continue(_) => *st = None,
            ExprKind::Closure { .. } => {}
            _ => {
                for c in e.eager_children() {
                    self.yc_expr(c, st);
                }
            }
        }
    }

    fn after_yield_fail(&mut self, span: Span, st: YieldCount, what: &str) {
        if let Some((_, hi)) = st {
            if hi >= 1 {
                self.err_help(
                    "E0723",
                    span,
                    match what {
                        "`fail`" => "a lending function cannot `fail` after its `yield`".to_string(),
                        _ => format!("a lending function cannot fail after its `yield`, and this {what} may fail"),
                    },
                    "fail before the `yield`, or handle the error here",
                );
            }
        }
    }

    // ------------------------------------------------------------ with

    /// `with [name =] call { body }` (spec §18.1). The id of the `with` expression
    /// serves as the binding id of the name.
    pub fn check_with(
        &mut self,
        e: &'a Expr,
        name: Option<&'a Ident>,
        x: &'a Expr,
        body: &'a Block,
        want: Want,
    ) -> TyId {
        let call = match &x.kind {
            ExprKind::Try(inner) => &**inner,
            _ => x,
        };
        let t = self.check_expr(x, Want::Hint(None));
        let mode = match &call.kind {
            ExprKind::Call { .. } => self.lend.lend_calls.get(&call.id).copied(),
            // `with b = a[i]` on a user type: `at` (spec §26).
            ExprKind::Index { .. } if self.lend.index_calls.contains_key(&call.id) => {
                self.lend.lend_calls.get(&call.id).copied()
            }
            _ => None,
        };
        let mut el = t;
        let mut mode_ok = Mode::Read;
        match mode {
            None => {
                if !self.is_err(t) {
                    self.err_help(
                        "E0725",
                        x.span,
                        "`with` needs a call of a lending function (one that returns `Lend<T>`)",
                        "bind an ordinary value with `fix`",
                    );
                }
                el = ERROR;
            }
            Some(m) => {
                mode_ok = m;
                if matches!(self.ty(t), Ty::Res(..)) {
                    self.err_help(
                        "E0725",
                        x.span,
                        "this lending function may fail before it lends",
                        "write `with ... = try ...`",
                    );
                    el = ERROR;
                }
            }
        }
        self.push_scope();
        match name {
            Some(n) => {
                if el == VOID {
                    self.err_help(
                        "E0725",
                        n.span,
                        "this function lends nothing (`Lend<void>`), so there is no value to name",
                        "write `with call { ... }` without a name",
                    );
                }
                self.declare(e.id, &n.name, n.span, el, mode_ok == Mode::Mut, true);
                self.res.insert(e.id, Res::Local(e.id));
            }
            None => {
                if el != VOID && !self.is_err(el) {
                    self.err_help(
                        "E0725",
                        x.span,
                        format!(
                            "this function lends a value of type {}, and `with` without a name ignores it",
                            self.tn(el)
                        ),
                        "name it: `with x = ...`",
                    );
                }
            }
        }
        let bt = self.check_block(body, want);
        self.pop_scope();
        bt
    }
}

impl<'a> Checker<'a> {
    /// The element type of `loop x in [mut|own] iter`, and whether the loop variable
    /// can be modified (spec §18.2, §18.3).
    pub fn loop_elem(&mut self, iter: &'a Expr, mode: UseMode, it: TyId) -> (TyId, bool) {
        let t = self.decay(it);
        if self.is_err(t) {
            return (ERROR, mode == UseMode::Mut);
        }
        let mname = match mode {
            UseMode::Plain => "each",
            UseMode::Mut => "each_mut",
            UseMode::Own => "drain",
        };
        // A type parameter or `Self` bounded by `Iterable`, `IterableMut` or `Drain`. Use
        // the interface's method; the concrete one is looked up later.
        if matches!(self.ty(t), Ty::Param(_) | Ty::SelfTy) {
            let iname = match mode {
                UseMode::Plain => "Iterable",
                UseMode::Mut => "IterableMut",
                UseMode::Own => "Drain",
            };
            let i = self.mod_defs[0].get(iname).copied();
            let i = i.filter(|&i| self.implements(t, i));
            let m = i.and_then(|i| {
                self.iface_info
                    .get(&i)?
                    .methods
                    .iter()
                    .find(|x| x.0 == mname)
            });
            if let (Some(i), Some(&(_, m))) = (i, m) {
                let sig = self.fn_sigs[&m].clone();
                let sub = self.iface_subst(t, i);
                let ret = self.types.subst(sig.ret, &sub, Some(t));
                if let (Some(sm), Ty::Seq(el, em)) = (sig.self_mode, self.ty(ret)) {
                    match sm {
                        Mode::Mut => self.loop_mut_check(iter, mode),
                        Mode::Own => {
                            self.check_own_operand(iter);
                            self.escape_check(iter);
                        }
                        _ => {}
                    }
                    self.note_inserted(mname, t, iter.span);
                    self.lend.loop_methods.insert(iter.id, (m, sm));
                    return (el, em == Mode::Mut);
                }
            }
        }
        // User types iterate through `each`, `each_mut` or `drain`.
        if let Ty::Adt(d, targs) = self.ty(t) {
            let m = self
                .type_info
                .get(&d)
                .and_then(|ti| ti.methods.get(mname).copied());
            if let Some(m) = m {
                let sig = self.fn_sigs[&m].clone();
                let sub = self.adt_subst(d, &targs);
                let ret = self.types.subst(sig.ret, &sub, Some(t));
                if let (Some(sm), Ty::Seq(el, em)) = (sig.self_mode, self.ty(ret)) {
                    if self.is_hidden(d, m) {
                        let tname = self.def(d).name.clone();
                        let msg = format!("method `{mname}` of `{tname}` is private");
                        self.err("E0306", iter.span, msg);
                        return (ERROR, em == Mode::Mut);
                    }
                    match sm {
                        Mode::Mut => self.loop_mut_check(iter, mode),
                        Mode::Own => {
                            self.check_own_operand(iter);
                            self.escape_check(iter);
                        }
                        _ => {}
                    }
                    self.note_inserted(mname, t, iter.span);
                    self.lend.loop_methods.insert(iter.id, (m, sm));
                    return (el, em == Mode::Mut);
                }
            }
            let (iface, how) = match mode {
                UseMode::Plain => ("Iterable", "fc each(self): Seq<T>"),
                UseMode::Mut => ("IterableMut", "fc each_mut(mut self): Seq<mut T>"),
                UseMode::Own => ("Drain", "fc drain(own self): Seq<own T>"),
            };
            self.err_help(
                "E0416",
                iter.span,
                format!(
                    "a value of type {} cannot be iterated{}",
                    self.tn(it),
                    match mode {
                        UseMode::Plain => "",
                        UseMode::Mut => " with `mut`",
                        UseMode::Own => " with `own`",
                    }
                ),
                format!("implement `{iface}<T>` for it: `{how}`"),
            );
            return (ERROR, false);
        }
        match (mode, self.ty(t)) {
            (UseMode::Plain, Ty::Seq(el, m)) => (el, m == Mode::Mut),
            (UseMode::Plain, _) => (self.elem_type(iter, it), false),
            (_, Ty::Seq(el, m)) => {
                let want = if mode == UseMode::Mut {
                    Mode::Mut
                } else {
                    Mode::Own
                };
                if m != want {
                    let w = if mode == UseMode::Mut { "mut" } else { "own" };
                    self.err_help(
                        "E0416",
                        iter.span,
                        format!(
                            "this sequence has type {}, so it cannot be iterated with `{w}`",
                            self.tn(it)
                        ),
                        format!("remove `{w}`, or iterate a `Seq<{w} T>`"),
                    );
                }
                (el, m == Mode::Mut)
            }
            (UseMode::Own, Ty::Array(el, _)) => {
                self.err_help(
                    "E0416",
                    iter.span,
                    "a fixed array always holds all its elements: a loop cannot take them out",
                    "iterate without `own` and `clone()` what you keep, or use a `List`",
                );
                (el, false)
            }
            (_, Ty::List(el)) | (_, Ty::Array(el, _)) => {
                self.loop_mut_check(iter, mode);
                (el, mode == UseMode::Mut)
            }
            (_, Ty::Map(k, v)) => {
                self.loop_mut_check(iter, mode);
                (self.types.tuple(vec![k, v]), mode == UseMode::Mut)
            }
            (UseMode::Own, Ty::Set(el)) => {
                self.loop_mut_check(iter, mode);
                (el, false)
            }
            (UseMode::Mut, Ty::Set(_)) => {
                self.err_help(
                    "E0416",
                    iter.span,
                    "the elements of a `Set` cannot be changed in place",
                    "iterate without `mut`, or build a new set",
                );
                (ERROR, true)
            }
            (_, Ty::Range(_)) => {
                let w = if mode == UseMode::Mut { "mut" } else { "own" };
                self.err_help(
                    "E0416",
                    iter.span,
                    format!("a range makes new numbers: it cannot be iterated with `{w}`"),
                    format!("remove `{w}`"),
                );
                (ERROR, mode == UseMode::Mut)
            }
            _ => (self.elem_type(iter, it), mode == UseMode::Mut),
        }
    }
}

/// Whether a `break` in `b` can leave the loop that `b` is the body of. Inside a
/// nested loop, only a labeled `break` counts.
fn has_break(b: &Block) -> bool {
    breaks_in(b, false)
}

fn breaks_in(b: &Block, labeled: bool) -> bool {
    fn in_expr(e: &Expr, labeled: bool) -> bool {
        match &e.kind {
            ExprKind::Break(l) => !labeled || l.is_some(),
            ExprKind::Closure { .. } => false,
            ExprKind::If { cond, then, els } => {
                in_expr(cond, labeled)
                    || breaks_in(then, labeled)
                    || els.as_deref().is_some_and(|x| in_expr(x, labeled))
            }
            ExprKind::Match {
                scrutinee, arms, ..
            } => in_expr(scrutinee, labeled) || arms.iter().any(|a| in_expr(&a.body, labeled)),
            ExprKind::Block(b) | ExprKind::Unsafe(b) => breaks_in(b, labeled),
            ExprKind::With { expr, body, .. } => in_expr(expr, labeled) || breaks_in(body, labeled),
            ExprKind::Binary { lhs, rhs, .. } | ExprKind::Else { lhs, rhs } => {
                in_expr(lhs, labeled) || in_expr(rhs, labeled)
            }
            _ => e.eager_children().into_iter().any(|x| in_expr(x, labeled)),
        }
    }
    limits::work(1 + b.stmts.len() / 2, &limits::CODE);
    b.stmts.iter().any(|s| match &s.kind {
        StmtKind::Let { value, .. } => in_expr(&value.expr, labeled),
        StmtKind::Assign { place, value, .. } => {
            in_expr(place, labeled) || in_expr(&value.expr, labeled)
        }
        StmtKind::Expr(e) => in_expr(e, labeled),
        StmtKind::Loop { body, .. } => breaks_in(body, true),
        _ => false,
    })
}
