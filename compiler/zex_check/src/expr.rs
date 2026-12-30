//! Checks expressions (spec §4, §5, §8, §9).

use std::collections::HashMap;

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::token::FmtKind;
use zex_syntax::Span;

use crate::checker::*;
use crate::collect::ids;
use crate::consteval::CVal;
use crate::program::*;
use crate::types::*;

/// What a path-like expression refers to if it isn't a value.
#[derive(Clone, Debug)]
pub enum Static {
    Module(ModRef),
    Type(DefId, Option<Vec<TyId>>),
    BuiltinType(&'static str, Vec<TyId>),
    /// A type parameter.
    Param(NodeId),
    Error,
}

impl<'a> Checker<'a> {
    /// Checks an expression and records its type.
    pub fn check_expr(&mut self, e: &'a Expr, want: Want) -> TyId {
        let outer = limits::at(e.span);
        work(4, &limits::CODE);
        let allow_seq = std::mem::replace(&mut self.allow_seq, false);
        let (mut t, handled) = self.expr_inner(e, want);
        limits::at(outer);
        if matches!(self.ty(t), Ty::Seq(..)) && !allow_seq {
            let wanted_seq = matches!(want, Want::As(w, _) if matches!(self.ty(w), Ty::Seq(..)));
            if !wanted_seq {
                self.err(
                    "E0422",
                    e.span,
                    "a `Seq` can only be iterated, passed to a `Seq` parameter, or used as a method receiver",
                );
                t = ERROR;
            }
        }
        if !handled {
            match want {
                Want::As(target, lift) => {
                    if !self.is_never(t) {
                        let raw = t;
                        t = self.coerce_at(e, t, target, lift);
                        if t != raw {
                            self.raw_tys.insert(e.id, raw);
                        }
                    }
                }
                Want::Discard => {
                    if self.spawn_fails.contains(&e.id) && !self.loose_spawn(e) {
                        let of = match &e.kind {
                            ExprKind::Call { callee, .. } => self.res.get(&callee.id).cloned(),
                            _ => None,
                        };
                        let to = self.lang_fn("thread.spawn_fallible").map(Res::Def);
                        let thread = of.is_some() && of == to;
                        let (msg, help) = match thread {
                            true => (
                                "this thread can end with an error, and nobody will hear of it",
                                "keep the thread and `join` it, or write `fix _ = thread.spawn(...)`",
                            ),
                            false => (
                                "this task can end with an error, and nobody will hear of it",
                                "keep the task and `wait` for it, or write `fix _ = spawn ...`",
                            ),
                        };
                        self.err_help("E0853", e.span, msg, help);
                    }
                    if matches!(self.ty(t), Ty::Res(..)) {
                        self.err_help(
                            "E0410",
                            e.span,
                            format!(
                                "this value of type {} may be an error, and it is ignored",
                                self.tn(t)
                            ),
                            "handle it with `try` or `else`",
                        );
                    }
                }
                Want::Hint(_) => {}
            }
        }
        if let Some(v) = self.view_inside(t) {
            self.err_help(
                "E0727",
                e.span,
                format!(
                    "this value is {}, and an ordinary type cannot hold a view ({})",
                    self.tn(t),
                    self.tn(v)
                ),
                "keep owned values, or the start and end positions",
            );
            t = ERROR;
        }
        self.expr_ty.insert(e.id, t);
        self.note_ty(t, e.span);
        if self.cx.in_where {
            self.where_reads(e, t);
        }
        self.tier_expr(e, t);
        t
    }

    fn expr_inner(&mut self, e: &'a Expr, want: Want) -> (TyId, bool) {
        let hint = want.hint();
        let t = match &e.kind {
            ExprKind::Int(v) => self.int_lit(e, *v as i128, *v > i128::MAX as u128, hint),
            ExprKind::Float(_) => match hint.map(|h| self.strip_hint(h)) {
                Some(F32) => F32,
                _ => F64,
            },
            ExprKind::Duration(_) => DURATION,
            ExprKind::Size(_) => SIZE,
            ExprKind::Char(_) => CHAR,
            ExprKind::Bool(_) => BOOL,
            ExprKind::None => match hint {
                Some(h) if self.types.is_error(h) => ERROR,
                Some(h) if matches!(self.ty(h), Ty::Opt(_)) => h,
                Some(h) if matches!(self.ty(h), Ty::Res(a, _) if matches!(self.ty(a), Ty::Opt(_))) => {
                    match self.ty(h) {
                        Ty::Res(a, _) => a,
                        _ => h,
                    }
                }
                Some(h) if !matches!(self.ty(h), Ty::Res(..) | Ty::Void | Ty::Never) => self.opt(h),
                _ => {
                    self.err_help(
                        "E0405",
                        e.span,
                        "cannot infer the type of `none`",
                        "give the variable a type, such as `fix x: int? = none`",
                    );
                    ERROR
                }
            },
            ExprKind::Str(parts) => {
                for p in parts {
                    if let StrPart::Interp { expr, format, .. } = p {
                        self.check_interp(expr, format.as_ref());
                    }
                }
                STR
            }
            ExprKind::Name(id) => self.check_name(e, id, hint),
            ExprKind::SelfValue => match self.lookup_local("self") {
                Some(id) => {
                    self.use_local(id);
                    self.res.insert(e.id, Res::Local(id));
                    self.local_ty(id)
                }
                None => {
                    self.err("E0424", e.span, "`self` can only be used inside a method");
                    ERROR
                }
            },
            ExprKind::Tuple(vs) => {
                let hs: Option<Vec<TyId>> =
                    match hint.map(|h| self.strip_hint(h)).map(|h| self.ty(h)) {
                        Some(Ty::Tuple(ts)) if ts.len() == vs.len() => Some(ts),
                        _ => None,
                    };
                let mut ts = Vec::new();
                for (i, v) in vs.iter().enumerate() {
                    // Each element gets its slot's type (spec §15), so it lifts to `T?` / `T!` like
                    // a list element does.
                    let w = match &hs {
                        Some(h) => Want::As(h[i], true),
                        None => Want::Hint(None),
                    };
                    ts.push(self.check_value(v, w, true, true));
                }
                self.types.tuple(ts)
            }
            ExprKind::List(vs) => self.check_list(e, vs, hint),
            ExprKind::Map(ps) => self.check_map(e, ps, hint),
            ExprKind::Unary { op, expr } => self.check_unary(e, *op, expr, hint),
            ExprKind::Binary { op, lhs, rhs } => self.check_binary(e, *op, lhs, rhs, hint),
            ExprKind::Range { lo, hi, .. } if lo.is_none() || hi.is_none() => {
                let (lo, hi) = (lo.as_deref(), hi.as_deref());
                if self.open_range.take() == Some(e.id) {
                    // A missing start means `0`, a missing end `xs.len()` (spec §4).
                    for x in [lo, hi].into_iter().flatten() {
                        self.check_expr(x, Want::As(INT, false));
                    }
                    self.types.intern(Ty::Range(INT))
                } else {
                    for x in [lo, hi].into_iter().flatten() {
                        self.check_expr(x, Want::Hint(None));
                    }
                    self.err_help(
                        "E0214",
                        e.span,
                        "a range without a start or an end is only allowed inside index brackets",
                        "write both ends, such as `0..3`; `xs[..3]` and `xs[1..]` work inside `[ ]`",
                    );
                    ERROR
                }
            }
            ExprKind::Range { lo, hi, .. } => {
                let (Some(lo), Some(hi)) = (lo.as_deref(), hi.as_deref()) else {
                    unreachable!("handled above")
                };
                let eh = match hint.map(|h| self.strip_hint(h)).map(|h| self.ty(h)) {
                    Some(Ty::Range(t)) => Some(t),
                    _ => None,
                };
                // `0..n`: a literal bound takes the type of the other one (spec §2.1).
                let (lt, ht) = if eh.is_none() && Self::is_literal(lo) && !Self::is_literal(hi) {
                    let ht = self.check_expr(hi, Want::Hint(None));
                    (self.check_expr(lo, Want::Hint(Some(ht))), ht)
                } else {
                    let lt = self.check_expr(lo, Want::Hint(eh));
                    (lt, self.check_expr(hi, Want::Hint(Some(lt))))
                };
                let (a, b) = (self.decay(lt), self.decay(ht));
                if self.is_err(a) || self.is_err(b) {
                    ERROR
                } else if a != b || !(self.types.is_int(a).is_some() || a == CHAR) {
                    let [l, h] = self.tn2(lt, ht);
                    self.err(
                        "E0406",
                        e.span,
                        format!("a range needs two integers or two chars of the same type, found {l} and {h}"),
                    );
                    ERROR
                } else {
                    self.types.intern(Ty::Range(a))
                }
            }
            ExprKind::Else { lhs, rhs } => return (self.check_else(e, lhs, rhs, want), true),
            ExprKind::Try(inner) => self.check_try(e, inner, hint),
            ExprKind::Generic { .. } => self.generic_value(e),
            ExprKind::Call { callee, args } => self.check_call(e, callee, args, hint),
            ExprKind::Index { base, index } => self.check_index(e, base, index),
            ExprKind::Field { base, name } => self.check_field(e, base, name, hint),
            ExprKind::SafeField { base, name } => {
                let bt = self.check_expr(base, Want::Hint(None));
                match self.ty(bt) {
                    Ty::Error => ERROR,
                    Ty::Opt(inner) => {
                        let ft = self.field_of(e, inner, name, base.span);
                        if self.is_err(ft) {
                            ERROR
                        } else {
                            self.opt(ft)
                        }
                    }
                    _ => {
                        self.err_help(
                            "E0401",
                            base.span,
                            format!("`?.` needs an optional value, found {}", self.tn(bt)),
                            "use `.` on a value that cannot be `none`",
                        );
                        ERROR
                    }
                }
            }
            ExprKind::As { expr, ty } => self.check_as(e, expr, ty),
            ExprKind::If { cond, then, els } => {
                return (self.check_if(e, cond, then, els.as_deref(), want), true)
            }
            ExprKind::Match {
                mode,
                scrutinee,
                arms,
            } => return (self.check_match(e, *mode, scrutinee, arms, want), true),
            ExprKind::Block(b) => return (self.check_block(b, want), true),
            ExprKind::Closure {
                is_own,
                params,
                ret,
                body,
            } => self.check_closure(e, *is_own, params, ret.as_ref(), body, hint),
            ExprKind::Return(v) => {
                self.check_return(e, v.as_deref());
                NEVER
            }
            ExprKind::Fail(v) => {
                self.check_fail(e, v);
                NEVER
            }
            ExprKind::With { name, expr, body } => {
                self.check_with(e, name.as_ref(), expr, body, want)
            }
            ExprKind::Break(label) => {
                self.check_jump(e, label.as_ref(), true);
                NEVER
            }
            ExprKind::Continue(label) => {
                self.check_jump(e, label.as_ref(), false);
                NEVER
            }
            ExprKind::Unsafe(b) => {
                let was = std::mem::replace(&mut self.cx.in_unsafe, true);
                let t = self.check_block(b, want);
                self.cx.in_unsafe = was;
                return (t, true);
            }
            // The address of zero-terminated bytes (spec §23).
            ExprKind::CStr(s) => {
                if s.contains('\0') {
                    self.err(
                        "E0743",
                        e.span,
                        "a C string ends at its first zero byte; remove `\\0`",
                    );
                }
                self.c_char_ptr()
            }
            // Unsupported forms, already reported by the parser (E09xx).
            ExprKind::DotIndex { .. }
            | ExprKind::Spawn(_)
            | ExprKind::Select(_)
            | ExprKind::Error => ERROR,
            ExprKind::Group(b) => self.check_group(e, b, want),
            // The parser couldn't evaluate the condition and reported E0437.
            ExprKind::ConstIf { .. } => ERROR,
            ExprKind::RepeatList { elem, count } => self.check_repeat(e, elem, count, hint),
            ExprKind::Shared { own, expr: x } => self.check_shared(e, *own, x, hint),
        };
        (t, false)
    }

    pub fn local_ty(&self, id: NodeId) -> TyId {
        let t = self.locals.get(&id).map(|l| l.ty).unwrap_or(ERROR);
        limits::scan(self.cx.narrowed.len());
        if self.cx.narrowed.contains(&id) {
            if let Ty::Opt(inner) = self.ty(t) {
                return inner;
            }
        }
        t
    }

    // ------------------------------------------------------------ literals

    fn int_lit(&mut self, e: &Expr, v: i128, too_big: bool, hint: Option<TyId>) -> TyId {
        // An integer literal becomes a float if the context needs one (spec §2.1).
        if let Some(f) = hint
            .map(|h| self.strip_hint(h))
            .filter(|h| self.types.is_float(*h))
        {
            let exact = !too_big
                && if f == F32 {
                    (v as f32) as i128 == v
                } else {
                    (v as f64) as i128 == v
                };
            if !exact {
                self.err_help(
                    "E0802",
                    e.span,
                    format!(
                        "the literal {} cannot be represented exactly as {}",
                        self.sm.snippet(e.span),
                        self.tn(f)
                    ),
                    "write it as a float literal if rounding is intended",
                );
            }
            return f;
        }
        let t = match hint.map(|h| self.strip_hint(h)) {
            Some(h) if self.types.is_int(h).is_some() => h,
            _ => INT,
        };
        let k = self.types.is_int(t).unwrap_or(IntK::Int);
        if too_big || !k.fits(v) {
            self.err(
                "E0802",
                e.span,
                format!(
                    "the literal {} does not fit in {}",
                    self.sm.snippet(e.span),
                    k.name()
                ),
            );
        }
        t
    }

    fn check_interp(&mut self, expr: &'a Expr, format: Option<&zex_syntax::token::FormatSpec>) {
        let t = self.check_expr(expr, Want::Hint(None));
        if self.is_err(t) {
            return;
        }
        if let Ty::Opt(_) = self.ty(t) {
            self.err_help(
                "E0409",
                expr.span,
                format!("`{}` may be `none`", self.sm.snippet(expr.span)),
                "handle it first with `else`, or check `!= none`",
            );
            return;
        }
        let display = self.wk().display;
        if !self.implements(t, display) {
            self.err(
                "E0417",
                expr.span,
                format!(
                    "{} does not implement `Display`, so it cannot be interpolated",
                    self.tn(t)
                ),
            );
            return;
        }
        self.may_copy_self("to_str", t, expr.span);
        if let Some(f) = format {
            let b = self.decay(t);
            let is_int = self.types.is_int(b).is_some();
            let is_float = self.types.is_float(b);
            let bad = match f.kind {
                Some(FmtKind::Exp) => !is_float,
                Some(_) => !is_int,
                None => false,
            } || (f.precision.is_some() && !is_float)
                || ((f.plus || f.zero) && !(is_int || is_float));
            if bad {
                self.err(
                    "E0406",
                    f.span,
                    format!(
                        "this format does not apply to a value of type {}",
                        self.tn(t)
                    ),
                );
            }
        }
    }

    /// Element type expected in an array literal: the `T` of an expected `[T; N]`,
    /// unless it still mentions a type we're inferring.
    fn array_hint(&self, hint: Option<TyId>) -> (bool, Option<TyId>) {
        match hint.map(|h| self.strip_hint(h)).map(|h| self.ty(h)) {
            Some(Ty::Array(t, _)) => {
                let open = self.types.mentions_param(t, &self.infer_vars);
                (true, (!open).then_some(t))
            }
            _ => (false, None),
        }
    }

    fn check_list(&mut self, e: &'a Expr, vs: &'a [Value], hint: Option<TyId>) -> TyId {
        let (is_arr, ah) = self.array_hint(hint);
        let eh = match hint.map(|h| self.strip_hint(h)).map(|h| self.ty(h)) {
            Some(Ty::List(t)) => Some(t),
            _ => ah,
        };
        let done = |c: &mut Self, et: TyId| {
            if is_arr {
                let n = c.types.val_int(vs.len() as i128);
                c.types.intern(Ty::Array(et, n))
            } else {
                c.types.list(et)
            }
        };
        if vs.is_empty() {
            return match eh {
                Some(t) => done(self, t),
                // The declared type is wrong, and that's been reported.
                None if hint.is_some_and(|h| self.is_err(self.strip_hint(h))) => ERROR,
                None => {
                    self.err_help(
                        "E0405",
                        e.span,
                        "cannot infer the element type of an empty list",
                        "give the variable a type, such as `fix xs: [int] = []`",
                    );
                    ERROR
                }
            };
        }
        let et = match eh {
            Some(t) => {
                for v in vs {
                    self.check_value(v, Want::As(t, true), true, true);
                }
                t
            }
            None => {
                let first = self.check_value(&vs[0], Want::Hint(None), true, true);
                let mut et = first;
                let never = self.is_never(et);
                if never {
                    et = ERROR;
                }
                for v in &vs[1..] {
                    let t = self.check_value(v, Want::Hint(Some(et)), true, true);
                    if !self.can_coerce(t, et, true) {
                        if matches!(self.ty(t), Ty::Opt(_)) && self.can_coerce(et, t, true) {
                            et = t;
                        } else {
                            self.coerce_at(&v.expr, t, et, true);
                        }
                    }
                    if never && self.is_err(et) && !self.is_never(t) {
                        et = t;
                    }
                }
                if never && self.is_err(et) {
                    self.no_element_type(e.span);
                }
                et
            }
        };
        if self.has_view(et) {
            self.err_help(
                "E0726",
                e.span,
                format!("a list cannot hold views ({})", self.tn(et)),
                "keep the start and end positions instead, or a list of copies",
            );
            return ERROR;
        }
        done(self, et)
    }

    /// `[panic("...")]`: there's no value to infer the element type from.
    fn no_element_type(&mut self, span: Span) {
        self.err_help(
            "E0405",
            span,
            "cannot infer the element type of this list",
            "give the variable a type, such as `fix xs: [int] = ...`",
        );
    }

    /// `[v; n]` (spec §24.1): a fixed array with `n` copies of a copyable value.
    fn check_repeat(
        &mut self,
        e: &'a Expr,
        elem: &'a Expr,
        count: &'a Expr,
        hint: Option<TyId>,
    ) -> TyId {
        let (_, ah) = self.array_hint(hint);
        let mut et = match ah {
            Some(t) => self.check_expr(elem, Want::As(t, true)),
            None => self.check_expr(elem, Want::Hint(None)),
        };
        if self.is_never(et) {
            self.no_element_type(e.span);
            et = ERROR;
        }
        let n = self.value_arg(count);
        if !self.array_len_ok(n, count.span) {
            return ERROR;
        }
        // Total number of elements, including nested arrays. Reject sizes that no machine
        // can hold, just as `zex build` does.
        let mut all = Some(1u128);
        let (mut len, mut inner) = (n, et);
        loop {
            if let Ty::Val(CV::Int(v)) = self.ty(len) {
                all = all.and_then(|a| a.checked_mul(u128::try_from(v).unwrap_or(0)));
            }
            match self.ty(inner) {
                Ty::Array(a, l) => (inner, len) = (a, l),
                _ => break,
            }
        }
        if all.is_none_or(|a| a >= u128::from(limits::VALUE_BYTES)) {
            self.err_help(
                "E0439",
                e.span,
                "this array is too large to be a value",
                "use a `List`, which can grow while the program runs",
            );
            return ERROR;
        }
        if self.is_err(et) {
            return ERROR;
        }
        if self.has_view(et) {
            self.err_help(
                "E0726",
                e.span,
                format!("a fixed array cannot hold views ({})", self.tn(et)),
                "store owned values",
            );
            return ERROR;
        }
        if !self.is_copy(et) {
            self.err_help(
                "E0417",
                elem.span,
                format!(
                    "`[v; n]` repeats a copy of `v`, and {} does not implement `Copy`",
                    self.tn(et)
                ),
                "write the elements out: `[a, b, c]`",
            );
            return ERROR;
        }
        self.types.intern(Ty::Array(et, n))
    }

    /// `shared x` (spec §20.2) moves the value into a reference-counted cell.
    fn check_shared(
        &mut self,
        e: &'a Expr,
        own: Option<Span>,
        x: &'a Expr,
        hint: Option<TyId>,
    ) -> TyId {
        let ih = match hint.map(|h| self.strip_hint(h)).map(|h| self.ty(h)) {
            Some(Ty::Shared(t)) => Some(t),
            _ => None,
        };
        let t = match ih {
            Some(t) => self.check_expr(x, Want::As(t, true)),
            None => self.check_expr(x, Want::Hint(None)),
        };
        if self.is_never(t) || self.is_err(t) {
            return t;
        }
        if self.has_view(t) || matches!(self.ty(t), Ty::Lend(..)) {
            self.err_help(
                "E0726",
                e.span,
                format!("a `shared` cell cannot hold views ({})", self.tn(t)),
                "share an owned value",
            );
            return ERROR;
        }
        // The cell can outlive the block, so no borrowing closures (E0510).
        self.escape_check(x);
        // The value moves into the cell. A named variable needs an explicit `own` (spec
        // §12, §16.2), and nothing can move out of a `static` or a part.
        if own.is_some() {
            self.check_own_operand(x);
        } else if !self.is_copy(t) && !self.static_move_check(x, true) {
            match &x.kind {
                ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::SafeField { .. }
                    if !self.pat_variant.contains_key(&x.id) =>
                {
                    self.err_help(
                        "E0509",
                        x.span,
                        "`shared` cannot move a field or an element out of its owner",
                        format!("use `shared {}.clone()`", self.sm.snippet(x.span)),
                    );
                }
                ExprKind::Name(_) | ExprKind::SelfValue
                    if matches!(self.res.get(&x.id), Some(Res::Local(_))) =>
                {
                    let s = self.sm.snippet(x.span).to_string();
                    self.err_help(
                        "E0507",
                        x.span,
                        format!(
                            "`shared` takes ownership, and `{s}` has type {}, which moves",
                            self.tn(t)
                        ),
                        format!(
                            "write `shared own {s}` to move it, or `shared {s}.clone()` to copy it"
                        ),
                    );
                }
                _ => {}
            }
        }
        self.types.intern(Ty::Shared(t))
    }

    fn check_map(&mut self, e: &'a Expr, ps: &'a [(Expr, Value)], hint: Option<TyId>) -> TyId {
        let kh = match hint.map(|h| self.strip_hint(h)).map(|h| self.ty(h)) {
            Some(Ty::Map(k, v)) => Some((k, v)),
            _ => None,
        };
        if ps.is_empty() {
            return match kh {
                Some((k, v)) => self.types.intern(Ty::Map(k, v)),
                None => {
                    self.err_help(
                        "E0405",
                        e.span,
                        "cannot infer the types of an empty map",
                        "give the variable a type, such as `fix m: {str: int} = {}`",
                    );
                    ERROR
                }
            };
        }
        let (kt, vt) = match kh {
            Some((k, v)) => {
                for (ke, ve) in ps {
                    self.check_expr(ke, Want::As(k, true));
                    self.check_value(ve, Want::As(v, true), true, true);
                }
                (k, v)
            }
            None => {
                let k = self.check_expr(&ps[0].0, Want::Hint(None));
                let v = self.check_value(&ps[0].1, Want::Hint(None), true, true);
                for (ke, ve) in &ps[1..] {
                    self.check_expr(ke, Want::As(k, true));
                    self.check_value(ve, Want::As(v, true), true, true);
                }
                self.require_key(k, ps[0].0.span);
                (k, v)
            }
        };
        self.types.intern(Ty::Map(kt, vt))
    }

    // ------------------------------------------------------------ names

    fn check_name(&mut self, e: &'a Expr, id: &Ident, hint: Option<TyId>) -> TyId {
        let name = id.name.as_str();
        if let Some(lid) = self.lookup_local(name) {
            if self.local_consts.contains_key(&lid) {
                if let Some(l) = self.locals.get_mut(&lid) {
                    l.used = true;
                }
                self.res.insert(e.id, Res::LocalConst(lid));
                return self.local_ty(lid);
            }
            self.use_local(lid);
            self.res.insert(e.id, Res::Local(lid));
            return self.local_ty(lid);
        }
        // A value parameter (spec §24.2) is a constant of its declared type.
        limits::scan(self.gen_scope.len());
        if let Some(&(_, gid)) = self.gen_scope.iter().rev().find(|(n, _)| n == name) {
            if let Some(&t) = self.lend.value_params.get(&gid) {
                self.res.insert(e.id, Res::Local(gid));
                self.lend.value_param_uses.insert(e.id);
                return t;
            }
        }
        match self.lookup_global(name) {
            Some(Res::Def(d)) => {
                self.res.insert(e.id, Res::Def(d));
                self.def_value_ty(d, e.span, hint)
            }
            Some(Res::Builtin("<error>")) => ERROR,
            Some(Res::Builtin(b)) => {
                self.res.insert(e.id, Res::Builtin(b));
                self.std_value_ty(b, e.span)
            }
            Some(Res::Module(_)) => {
                self.err(
                    "E0311",
                    e.span,
                    format!("`{name}` is a module, not a value"),
                );
                ERROR
            }
            Some(Res::Local(_) | Res::LocalConst(_)) => ERROR,
            None => {
                if BUILTIN_FNS.contains(&name) {
                    self.err_help(
                        "E0311",
                        e.span,
                        format!("`{name}` is a built-in function and cannot be used as a value"),
                        format!("wrap it in a closure: `fc(x) {{ {name}(x) }}`"),
                    );
                } else if BUILTIN_TYPE_NAMES.contains(&name) {
                    self.err("E0311", e.span, format!("`{name}` is a type, not a value"));
                } else if name == "build" {
                    self.err_help(
                        "E0301",
                        e.span,
                        "unknown name `build`",
                        "the constants of `build` are usable only in `@if(...)` and `const if` conditions",
                    );
                } else {
                    self.err("E0301", e.span, format!("unknown name `{name}`"));
                }
                ERROR
            }
        }
    }

    /// Type of a definition when it's used as a value.
    pub fn def_value_ty(&mut self, d: DefId, span: Span, _hint: Option<TyId>) -> TyId {
        match self.def(d).kind {
            DefKind::Fn { .. } => {
                let sig = self.fn_sigs[&d].clone();
                if !sig.generics.is_empty() {
                    let name = self.def(d).name.clone();
                    self.err_help(
                        "E0405",
                        span,
                        format!("cannot infer the type arguments of `{name}`"),
                        format!("write them out: `{name}<...>`"),
                    );
                    return ERROR;
                }
                let f = self.fn_decl(d);
                if f.variadic {
                    self.err(
                        "E0741",
                        span,
                        format!(
                            "`{}` takes `...` and cannot be used as a value",
                            f.name.name
                        ),
                    );
                    return ERROR;
                }
                if f.is_extern {
                    let ps = sig.params.iter().map(|p| p.ty).collect();
                    return self.types.intern(Ty::CFn(ps, sig.ret));
                }
                if f.qual == FnQual::Unsafe || f.body.is_none() {
                    self.unsafe_value(d, span);
                    return ERROR;
                }
                let ps = sig.params.iter().map(|p| (p.mode, p.ty)).collect();
                self.fn_value_ty(ps, sig.ret, span)
            }
            DefKind::Const { .. } => self.const_type(d, span),
            DefKind::Static { .. } => {
                if self.static_decl(d).is_var {
                    let name = self.def(d).name.clone();
                    self.need_unsafe(span, &format!("using the `static var` `{name}`"));
                }
                self.static_type(d)
            }
            DefKind::Type { .. } | DefKind::Interface { .. } => {
                let name = self.def(d).name.clone();
                self.err("E0311", span, format!("`{name}` is a type, not a value"));
                ERROR
            }
            _ => {
                let name = self.def(d).name.clone();
                self.err("E0311", span, format!("`{name}` is not a value"));
                ERROR
            }
        }
    }

    pub fn std_value_ty(&mut self, b: &'static str, span: Span) -> TyId {
        match b {
            "math.pi" | "math.e" => F64,
            // These, like `panic` and generic functions, need a closure to pin down the type.
            _ if b.starts_with("mem.") || b.starts_with("test.") => {
                self.err_help(
                    "E0311",
                    span,
                    format!("`{b}` is a built-in function and cannot be used as a value"),
                    format!("call it in a closure: `fc(...) {{ {b}(...) }}`"),
                );
                ERROR
            }
            _ => match self.std_fn_sig(b) {
                Some(sig) => {
                    let ps = sig.params.iter().map(|p| (p.mode, p.ty)).collect();
                    self.types.intern(Ty::Fn(ps, sig.ret))
                }
                None => {
                    self.err("E0311", span, format!("`{b}` cannot be used as a value"));
                    ERROR
                }
            },
        }
    }

    /// Resolves `name` inside whatever `base` refers to.
    fn field_static(&mut self, e: &'a Expr, base: &'a Expr, name: &Ident) -> Option<Static> {
        match self.resolve_static(base)? {
            Static::Module(m) => match self.module_member(&m, &name.name, 0) {
                Some((Res::Def(d), true)) if matches!(self.def(d).kind, DefKind::Type { .. }) => {
                    self.res.insert(e.id, Res::Def(d));
                    Some(Static::Type(d, None))
                }
                Some((Res::Module(m2), true)) => {
                    self.res.insert(e.id, Res::Module(m2.clone()));
                    Some(Static::Module(m2))
                }
                _ => None,
            },
            Static::Error => Some(Static::Error),
            _ => None,
        }
    }

    /// The module or type that a path-like expression refers to, if any. An
    /// alias without `where` is the type it stands for, so `Alias.make()`
    /// is `Target.make()`.
    pub fn resolve_static(&mut self, e: &'a Expr) -> Option<Static> {
        let st = self.resolve_static_raw(e)?;
        Some(self.unalias(e, st))
    }

    /// Replaces an alias without `where` in a `Static::Type` by its target.
    fn unalias(&mut self, e: &'a Expr, st: Static) -> Static {
        let Static::Type(d, args) = st else {
            return st;
        };
        let DefKind::Type { .. } = self.def(d).kind else {
            return Static::Type(d, args);
        };
        let decl = self.type_decl(d);
        let TypeBody::Alias {
            where_clause: None, ..
        } = &decl.body
        else {
            return Static::Type(d, args);
        };
        let gs: Vec<NodeId> = decl.generics.iter().map(|g| g.id).collect();
        let target = self.resolve_alias(d);
        let Ty::Adt(td, ta) = self.ty(target) else {
            return Static::Type(d, args);
        };
        let targs = match args {
            Some(ts) => {
                let sub: HashMap<NodeId, TyId> = gs.iter().copied().zip(ts).collect();
                let ta = ta
                    .iter()
                    .map(|t| self.types.subst(*t, &sub, None))
                    .collect();
                Some(ta)
            }
            // `Alias.f()`, leaving the alias's parameters to inference. That only works if
            // they are exactly the target's parameters in the same order.
            None if !gs.is_empty() => {
                let same = ta.len() == gs.len()
                    && ta
                        .iter()
                        .zip(&gs)
                        .all(|(t, g)| matches!(self.ty(*t), Ty::Param(p) if p == *g));
                if !same {
                    return Static::Type(d, None);
                }
                None
            }
            None => Some(ta),
        };
        let targs = targs.filter(|ts: &Vec<TyId>| !ts.is_empty());
        self.res.insert(e.id, Res::Def(td));
        Static::Type(td, targs)
    }

    fn resolve_static_raw(&mut self, e: &'a Expr) -> Option<Static> {
        match &e.kind {
            ExprKind::Name(id) => {
                if self.lookup_local(&id.name).is_some() {
                    return None;
                }
                if id.name == "Self" {
                    let st = self.self_static(e.span);
                    if let Static::Type(d, _) = st {
                        self.res.insert(e.id, Res::Def(d));
                    }
                    return Some(st);
                }
                limits::scan(self.gen_scope.len());
                let param = self.gen_scope.iter().rev().find(|(n, _)| *n == id.name);
                if let Some((_, p)) = param {
                    let p = *p;
                    return (!self.is_value_param(p)).then_some(Static::Param(p));
                }
                match self.lookup_global(&id.name) {
                    Some(Res::Def(d)) if matches!(self.def(d).kind, DefKind::Type { .. }) => {
                        self.res.insert(e.id, Res::Def(d));
                        Some(Static::Type(d, None))
                    }
                    Some(Res::Module(m)) => {
                        self.res.insert(e.id, Res::Module(m.clone()));
                        Some(Static::Module(m))
                    }
                    Some(Res::Builtin("<error>")) => Some(Static::Error),
                    None => {
                        let n = BUILTIN_TYPE_NAMES.iter().copied().find(|n| *n == id.name)?;
                        Some(Static::BuiltinType(n, Vec::new()))
                    }
                    _ => None,
                }
            }
            ExprKind::Field { .. } if self.values.contains(&e.id) => None,
            ExprKind::Field { base, name } => {
                let st = self.field_static(e, base, name);
                if st.is_none() {
                    self.values.insert(e.id);
                }
                st
            }
            ExprKind::Generic { base, args } => {
                let st = self.resolve_static_raw(base)?;
                match st {
                    Static::Type(d, None) => {
                        let ts = self.type_arg_tys(args);
                        let n = self
                            .type_info
                            .get(&d)
                            .map(|t| t.generics.len())
                            .unwrap_or(0);
                        if n != ts.len() {
                            let name = self.def(d).name.clone();
                            self.err(
                                "E0418",
                                e.span,
                                format!("`{name}` takes {n} type argument(s), found {}", ts.len()),
                            );
                            return Some(Static::Error);
                        }
                        let gs = ids(&self.type_decl(d).generics);
                        self.check_bounds(gs, ts.clone(), e.span);
                        Some(Static::Type(d, Some(ts)))
                    }
                    Static::BuiltinType(n, _) => {
                        let ts = self.type_arg_tys(args);
                        Some(Static::BuiltinType(n, ts))
                    }
                    other => Some(other),
                }
            }
            _ => None,
        }
    }

    /// `Self` used like a type name in an expression inside a `type` body (spec §7.1):
    /// the type itself, applied to its own parameters if it's generic.
    pub fn self_static(&mut self, span: Span) -> Static {
        match self.cur_type {
            Some(d) if !self.in_iface => {
                let generic = !self.type_decl(d).generics.is_empty();
                let args = if generic {
                    let sa = self.self_adt(d);
                    match self.ty(sa) {
                        Ty::Adt(_, gs) => Some(gs),
                        _ => None,
                    }
                } else {
                    None
                };
                Static::Type(d, args)
            }
            _ => {
                self.err("E0424", span, "`Self` can only be used inside a type body");
                Static::Error
            }
        }
    }

    pub fn type_arg_tys(&mut self, args: &'a [TypeArg]) -> Vec<TyId> {
        args.iter()
            .map(|a| match a {
                TypeArg::Type(_, t) => match self.const_type_arg(t) {
                    Some(v) => v,
                    None => {
                        self.opaque_ok = true;
                        self.resolve_ty(t, false)
                    }
                },
                TypeArg::Expr(x) => self.value_arg(x),
            })
            .collect()
    }

    /// `f<int>` used as a value.
    fn generic_value(&mut self, e: &'a Expr) -> TyId {
        let ExprKind::Generic { base, args } = &e.kind else {
            unreachable!()
        };
        if let ExprKind::Name(id) = &base.kind {
            if self.lookup_local(&id.name).is_none() {
                if let Some(Res::Def(d)) = self.lookup_global(&id.name) {
                    if matches!(self.def(d).kind, DefKind::Fn { .. }) {
                        self.res.insert(base.id, Res::Def(d));
                        self.res.insert(e.id, Res::Def(d));
                        let ts = self.type_arg_tys(args);
                        let sig = self.fn_sigs[&d].clone();
                        let f = self.fn_decl(d);
                        if f.qual == FnQual::Unsafe || f.body.is_none() {
                            self.unsafe_value(d, e.span);
                            return ERROR;
                        }
                        if sig.generics.len() != ts.len() {
                            self.err(
                                "E0418",
                                e.span,
                                format!(
                                    "`{}` takes {} type argument(s), found {}",
                                    id.name,
                                    sig.generics.len(),
                                    ts.len()
                                ),
                            );
                            return ERROR;
                        }
                        let gs: Vec<NodeId> = sig.generics.iter().map(|g| g.0).collect();
                        let map = gs.iter().copied().zip(ts.iter().copied()).collect();
                        self.check_bounds(gs, ts, e.span);
                        let ps = sig
                            .params
                            .iter()
                            .map(|p| (p.mode, self.types.subst(p.ty, &map, None)))
                            .collect();
                        let r = self.types.subst(sig.ret, &map, None);
                        return self.fn_value_ty(ps, r, e.span);
                    }
                }
            }
        }
        if let Some(Static::Error) = self.resolve_static(e) {
            return ERROR;
        }
        self.err("E0311", e.span, "a type is not a value");
        ERROR
    }

    // ------------------------------------------------------------ fields

    fn check_field(
        &mut self,
        e: &'a Expr,
        base: &'a Expr,
        name: &'a Ident,
        hint: Option<TyId>,
    ) -> TyId {
        if let Some(st) = self.resolve_static(base) {
            return self.static_member(e, st, name, hint);
        }
        let bt = self.check_expr(base, Want::Hint(None));
        self.field_of(e, bt, name, base.span)
    }

    fn static_member(
        &mut self,
        e: &'a Expr,
        st: Static,
        name: &'a Ident,
        hint: Option<TyId>,
    ) -> TyId {
        match st {
            Static::Error => ERROR,
            Static::Param(_) => {
                self.err(
                    "E0402",
                    name.span,
                    format!("`{}` of a type parameter can only be called", name.name),
                );
                ERROR
            }
            Static::Module(m) => match self.module_member(&m, &name.name, 0) {
                None => {
                    let md = self.mod_name(&m);
                    self.err(
                        "E0307",
                        name.span,
                        format!("module `{md}` has no item `{}`", name.name),
                    );
                    ERROR
                }
                Some((_, false)) => {
                    let md = self.mod_name(&m);
                    self.err(
                        "E0306",
                        name.span,
                        format!("`{}` is private to module `{md}`", name.name),
                    );
                    ERROR
                }
                Some((Res::Def(d), true)) => {
                    self.res.insert(e.id, Res::Def(d));
                    self.def_value_ty(d, e.span, hint)
                }
                Some((Res::Builtin(b), true)) => {
                    self.res.insert(e.id, Res::Builtin(b));
                    self.std_value_ty(b, e.span)
                }
                Some(_) => {
                    self.err(
                        "E0311",
                        e.span,
                        format!("`{}` is a module, not a value", name.name),
                    );
                    ERROR
                }
            },
            Static::Type(d, args) => {
                let tname = self.def(d).name.clone();
                if let Some(v) = self.find_variant(d, &name.name) {
                    if v.fields.is_some() {
                        self.err_help(
                            "E0419",
                            e.span,
                            format!("variant `{tname}.{}` has fields", name.name),
                            format!("construct it with `{tname}.{}(...)`", name.name),
                        );
                        return ERROR;
                    }
                    self.res.insert(e.id, Res::Def(v.def));
                    self.pat_variant.insert(e.id, v.def);
                    return self.adt_instance(d, args, hint, e.span);
                }
                if self
                    .type_info
                    .get(&d)
                    .is_some_and(|ti| ti.methods.contains_key(&name.name))
                {
                    self.err_help(
                        "E0402",
                        e.span,
                        format!("`{tname}.{}` is a method", name.name),
                        format!("call it: `{tname}.{}(...)`", name.name),
                    );
                    return ERROR;
                }
                self.err(
                    "E0402",
                    name.span,
                    format!("type `{tname}` has no variant `{}`", name.name),
                );
                ERROR
            }
            Static::BuiltinType(n, _) => {
                self.err(
                    "E0402",
                    name.span,
                    format!("type `{n}` has no member `{}`", name.name),
                );
                ERROR
            }
        }
    }

    pub fn mod_name(&self, m: &ModRef) -> String {
        match m {
            ModRef::Std(s) => format!("std.{s}"),
            ModRef::User(x) => self.mods[*x].shown.clone(),
        }
    }

    pub fn find_variant(&self, d: DefId, name: &str) -> Option<VariantInfo> {
        match &self.type_info.get(&d)?.shape {
            Shape::Choice(vs) => vs.iter().find(|v| v.name == name).cloned(),
            _ => None,
        }
    }

    /// Type `d` with explicit arguments, or with those from the hint, or with none
    /// if it isn't generic.
    pub fn adt_instance(
        &mut self,
        d: DefId,
        args: Option<Vec<TyId>>,
        hint: Option<TyId>,
        span: Span,
    ) -> TyId {
        let n = self
            .type_info
            .get(&d)
            .map(|t| t.generics.len())
            .unwrap_or(0);
        if let Some(a) = args {
            return self.types.intern(Ty::Adt(d, a));
        }
        if n == 0 {
            return self.types.intern(Ty::Adt(d, Vec::new()));
        }
        if let Some(h) = hint {
            let h = self.strip_hint(h);
            if let Ty::Adt(hd, ha) = self.ty(h) {
                if hd == d {
                    return h;
                }
                let _ = ha;
            }
        }
        let name = self.def(d).name.clone();
        self.err_help(
            "E0405",
            span,
            format!("cannot infer the type arguments of `{name}`"),
            format!("write them out: `{name}<...>`"),
        );
        ERROR
    }

    /// Type of the field `name` in a value of type `bt`.
    pub fn field_of(&mut self, e: &'a Expr, bt: TyId, name: &'a Ident, base_span: Span) -> TyId {
        // The owner of the field and its visibility are those of the base type
        // underneath all conditions.
        let t = self.full_decay(bt);
        // Fields of a built-in type are private to the module declaring it.
        let decl = self.types.decl_of(t).filter(|(d, _)| {
            matches!(self.ty(t), Ty::Adt(..)) || self.def(*d).module == self.cur_mod
        });
        match decl.map_or_else(|| self.ty(t), |(d, a)| Ty::Adt(d, a)) {
            Ty::Error => ERROR,
            // Field access sees through `shared` (spec §20.2).
            Ty::Shared(inner) => {
                self.opened.insert(e.id);
                self.field_of(e, inner, name, base_span)
            }
            Ty::Opt(_) => {
                self.err_help(
                    "E0409",
                    base_span,
                    format!("`{}` may be `none`", self.sm.snippet(base_span)),
                    "use `?.`, `else`, or check `!= none` first",
                );
                ERROR
            }
            Ty::Tuple(ts) => match name.name.parse::<usize>() {
                Ok(i) if i < ts.len() => ts[i],
                _ => {
                    self.err(
                        "E0402",
                        name.span,
                        format!("{} has no field `{}`", self.tn(bt), name.name),
                    );
                    ERROR
                }
            },
            Ty::Adt(d, args) => {
                let field = match self.type_info.get(&d).map(|ti| &ti.shape) {
                    Some(Shape::Record(fs)) => {
                        limits::scan(fs.len());
                        fs.iter().find(|f| f.name == name.name).cloned()
                    }
                    _ => None,
                };
                if let Some(f) = field {
                    if !f.is_pub && self.def(d).module != self.cur_mod {
                        let tname = self.def(d).name.clone();
                        self.err(
                            "E0306",
                            name.span,
                            format!("field `{}` of `{tname}` is private", name.name),
                        );
                    }
                    let sub = self.adt_subst(d, &args);
                    let _ = e;
                    return self.types.subst(f.ty, &sub, Some(t));
                }
                self.no_field(bt, name)
            }
            _ => self.no_field(bt, name),
        }
    }

    fn no_field(&mut self, bt: TyId, name: &Ident) -> TyId {
        if self.has_method(bt, &name.name) {
            self.err_help(
                "E0402",
                name.span,
                format!(
                    "`{}` is a method of {}, not a field",
                    name.name,
                    self.tn(bt)
                ),
                format!("call it: `.{}()`", name.name),
            );
        } else {
            self.err(
                "E0402",
                name.span,
                format!("{} has no field `{}`", self.tn(bt), name.name),
            );
        }
        ERROR
    }

    fn check_index(&mut self, e: &'a Expr, base: &'a Expr, index: &'a Value) -> TyId {
        let bt = self.check_expr(base, Want::Hint(None));
        if index.mode != UseMode::Plain {
            self.err(
                "E0506",
                index.mode_span.unwrap_or(index.expr.span),
                "`mut` and `own` are only allowed on arguments",
            );
        }
        // Indexing sees through `shared` to the value inside (spec §20.2).
        let mut t = self.decay(bt);
        let mut bt = bt;
        while let Ty::Shared(inner) = self.ty(t) {
            self.opened.insert(e.id);
            bt = inner;
            t = self.decay(inner);
        }
        match self.ty(t) {
            Ty::Error => {
                self.check_expr(&index.expr, Want::Hint(None));
                ERROR
            }
            Ty::List(el) => {
                if matches!(index.expr.kind, ExprKind::Range { .. }) {
                    // `xs[a..b]` is a `Slice`, `mut xs[a..b]` a `SliceMut` (spec §19).
                    let rt = self.types.intern(Ty::Range(INT));
                    self.open_range = Some(index.expr.id);
                    self.check_expr(&index.expr, Want::As(rt, false));
                    self.open_range = None;
                    let wk = self.wk();
                    let def = if self.mut_view == Some(e.id) {
                        wk.slice_mut
                    } else {
                        wk.slice
                    };
                    self.lend.views.insert(e.id, def);
                    return self.types.intern(Ty::Adt(def, vec![el]));
                }
                self.check_expr(&index.expr, Want::As(INT, false));
                el
            }
            Ty::Bytes => {
                self.check_expr(&index.expr, Want::As(INT, false));
                self.types.int(IntK::U8)
            }
            Ty::Array(el, n) => self.array_index(e, index, el, n),
            Ty::Map(k, v) => {
                self.check_expr(&index.expr, Want::As(k, false));
                v
            }
            Ty::Opt(_) => {
                self.check_expr(&index.expr, Want::Hint(None));
                self.err_help(
                    "E0409",
                    base.span,
                    format!("`{}` may be `none`", self.sm.snippet(base.span)),
                    "handle the absent case with `else` or check `!= none` first",
                );
                ERROR
            }
            Ty::Str => {
                self.check_expr(&index.expr, Want::Hint(None));
                self.err_help(
                    "E0406",
                    e.span,
                    "a `str` cannot be indexed",
                    "use `.chars()` or `.slice(a, b)`",
                );
                ERROR
            }
            Ty::Adt(..) | Ty::Param(_) | Ty::SelfTy => self.user_index(e, bt, index),
            _ => {
                self.check_expr(&index.expr, Want::Hint(None));
                self.err(
                    "E0406",
                    e.span,
                    format!("a value of type {} cannot be indexed", self.tn(bt)),
                );
                ERROR
            }
        }
    }

    /// `arr[i]` on a fixed array (spec §24.1). Any integer type works as index; a
    /// constant index out of range is E0434.
    fn array_index(&mut self, e: &'a Expr, index: &'a Value, el: TyId, n: TyId) -> TyId {
        if matches!(index.expr.kind, ExprKind::Range { .. }) {
            // `arr[a..b]` is a `Slice<T>`, `mut arr[a..b]` a `SliceMut<T>` (spec §19).
            let rt = self.types.intern(Ty::Range(INT));
            self.open_range = Some(index.expr.id);
            self.check_expr(&index.expr, Want::As(rt, false));
            self.open_range = None;
            // Not for `mut arr[a..b]`, which gets checked as a `mut` borrow.
            if let (ExprKind::Index { base, .. }, false) = (&e.kind, self.mut_view == Some(e.id)) {
                self.packed_view_check(base);
            }
            let wk = self.wk();
            let def = if self.mut_view == Some(e.id) {
                wk.slice_mut
            } else {
                wk.slice
            };
            self.lend.views.insert(e.id, def);
            return self.types.intern(Ty::Adt(def, vec![el]));
        }
        let it = self.check_expr(&index.expr, Want::Hint(Some(INT)));
        if self.is_err(it) {
            return el;
        }
        if self.types.is_int(self.decay(it)).is_none() {
            self.err(
                "E0401",
                index.expr.span,
                format!("an array index is an integer, found {}", self.tn(it)),
            );
            return el;
        }
        if let (Some(len), true) = (self.array_len(n), self.is_const_expr(&index.expr)) {
            if let Ok(CVal::Int(i)) = self.const_eval(&index.expr, &HashMap::new(), 0) {
                if i < 0 || i >= len {
                    self.err(
                        "E0434",
                        index.expr.span,
                        format!("index {i} is out of range for an array of length {len}"),
                    );
                }
            }
        }
        el
    }

    /// Checks the length of a fixed array: a non-negative integer (E0433), no more than
    /// `limits::ARRAY_LEN` (E0439).
    pub fn array_len_ok(&mut self, n: TyId, span: Span) -> bool {
        if self.is_err(n) {
            return false;
        }
        let ok = match self.ty(n) {
            Ty::Val(CV::Int(v)) if v > i128::from(limits::ARRAY_LEN) => {
                let n = self.tn(n);
                self.too_long(format!("an array of length {n}"), span);
                return false;
            }
            Ty::Val(CV::Int(v)) => v >= 0,
            Ty::Param(p) => self
                .lend
                .value_params
                .get(&p)
                .is_none_or(|&t| self.types.is_int(t).is_some() || self.is_err(t)),
            Ty::Poly(_) => true,
            _ => false,
        };
        if !ok {
            self.err(
                "E0433",
                span,
                format!(
                    "the length of a fixed array must be a non-negative integer, found {}",
                    self.tn(n)
                ),
            );
        }
        ok
    }

    fn check_as(&mut self, e: &'a Expr, expr: &'a Expr, ty: &'a TypeExpr) -> TyId {
        let st = self.check_expr(expr, Want::Hint(None));
        let target = self.resolve_ty(ty, false);
        if self.is_err(st) || self.is_err(target) {
            return ERROR;
        }
        let Ty::Iface(iface, _) = self.ty(st) else {
            self.err_help(
                "E0423",
                e.span,
                format!(
                    "`as` converts an interface value to a concrete type; found {}",
                    self.tn(st)
                ),
                "convert numbers with methods such as `.to_int()` or `.to_f64()`",
            );
            return ERROR;
        };
        let refined = match self.ty(target) {
            Ty::Adt(d, _) => self.type_info.get(&d).and_then(|ti| match ti.shape {
                Shape::Refined(b) => Some(b),
                _ => None,
            }),
            _ => None,
        };
        if let Some(b) = refined {
            // Refined values are converted to an interface as their base type.
            let (tname, bname) = (self.tn(target), self.tn(b));
            self.err_help(
                "E0423",
                ty.span,
                format!("an interface value never holds `{tname}`, only `{bname}`"),
                format!("write `x as {bname}`, then convert the result with `{tname}(...)`"),
            );
            return ERROR;
        }
        match self.ty(target) {
            Ty::Adt(..) if self.implements(target, iface) => {
                self.need_clone(e.span, "as", target);
                self.opt(target)
            }
            _ => {
                let iname = self.def(iface).name.clone();
                self.err(
                    "E0423",
                    ty.span,
                    format!(
                        "{} is not a concrete type that implements `{iname}`",
                        self.tn(target)
                    ),
                );
                ERROR
            }
        }
    }

    // ------------------------------------------------------------ operators

    pub fn facts_of(&self, e: &Expr) -> (Vec<NodeId>, Vec<NodeId>) {
        self.facts.get(&e.id).cloned().unwrap_or_default()
    }

    fn is_literal(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Int(_) | ExprKind::Float(_) => true,
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } => matches!(expr.kind, ExprKind::Int(_) | ExprKind::Float(_)),
            _ => false,
        }
    }

    fn is_float_literal(e: &Expr) -> bool {
        match &e.kind {
            ExprKind::Float(_) => true,
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } => matches!(expr.kind, ExprKind::Float(_)),
            _ => false,
        }
    }

    fn check_unary(&mut self, e: &'a Expr, op: UnOp, inner: &'a Expr, hint: Option<TyId>) -> TyId {
        match op {
            UnOp::Neg => {
                if let ExprKind::Int(v) = inner.kind {
                    let t = self.int_lit(
                        e,
                        -(v.min(i128::MAX as u128 + 1) as i128).max(i128::MIN + 1),
                        v > i128::MAX as u128,
                        hint,
                    );
                    self.expr_ty.insert(inner.id, t);
                    let k = self.types.is_int(t).unwrap_or(IntK::Int);
                    if !k.signed() && v != 0 {
                        // int_lit has already reported this as out of range.
                    }
                    return t;
                }
                let t = self.check_expr(inner, Want::Hint(hint));
                if self.user_operand(t) {
                    return self.user_unop(e, op, t);
                }
                let b = self.decay(t);
                let ok = match self.ty(b) {
                    Ty::Int(k) => k.signed(),
                    Ty::F32 | Ty::F64 | Ty::Duration | Ty::Error => true,
                    _ => false,
                };
                if !ok {
                    self.err(
                        "E0406",
                        e.span,
                        format!("cannot negate a value of type {}", self.tn(t)),
                    );
                    return ERROR;
                }
                b
            }
            UnOp::Not => {
                self.check_expr(inner, Want::As(BOOL, false));
                let (tf, ff) = self.facts_of(inner);
                self.facts.insert(e.id, (ff, tf));
                BOOL
            }
            UnOp::BitNot => {
                let t = self.check_expr(inner, Want::Hint(hint));
                if self.user_operand(t) {
                    return self.user_unop(e, op, t);
                }
                let b = self.decay(t);
                if self.types.is_int(b).is_none() && !self.is_err(b) {
                    self.err(
                        "E0406",
                        e.span,
                        format!("`~` needs an integer, found {}", self.tn(t)),
                    );
                    return ERROR;
                }
                b
            }
        }
    }

    /// Checks both operands. A literal goes last so that it takes the other one's type.
    fn operands(&mut self, lhs: &'a Expr, rhs: &'a Expr, hint: Option<TyId>) -> (TyId, TyId) {
        let rhs_first = if Self::is_literal(lhs) && Self::is_literal(rhs) {
            // `1 + 2.0`: the integer literal becomes a float (spec §2.1).
            Self::is_float_literal(rhs) && !Self::is_float_literal(lhs)
        } else {
            Self::is_literal(lhs)
        };
        if rhs_first {
            let rt = self.check_expr(rhs, Want::Hint(hint));
            let lt = self.check_expr(lhs, Want::Hint(Some(rt)));
            (lt, rt)
        } else {
            let lt = self.check_expr(lhs, Want::Hint(hint));
            let rt = self.check_expr(rhs, Want::Hint(Some(lt)));
            (lt, rt)
        }
    }

    fn check_binary(
        &mut self,
        e: &'a Expr,
        op: BinOp,
        lhs: &'a Expr,
        rhs: &'a Expr,
        hint: Option<TyId>,
    ) -> TyId {
        match op {
            BinOp::And | BinOp::Or => {
                self.check_expr(lhs, Want::As(BOOL, false));
                let (lt, lf) = self.facts_of(lhs);
                let mark = self.cx.narrowed.len();
                if op == BinOp::And {
                    self.cx.narrowed.extend(lt.iter().copied());
                } else {
                    self.cx.narrowed.extend(lf.iter().copied());
                }
                self.check_expr(rhs, Want::As(BOOL, false));
                self.cx.narrowed.truncate(mark);
                let (rt, rf) = self.facts_of(rhs);
                let f = if op == BinOp::And {
                    ([lt, rt].concat(), Vec::new())
                } else {
                    (Vec::new(), [lf, rf].concat())
                };
                self.facts.insert(e.id, f);
                BOOL
            }
            BinOp::Eq | BinOp::Ne
                if matches!(rhs.kind, ExprKind::None) || matches!(lhs.kind, ExprKind::None) =>
            {
                let (other, none_e) = if matches!(rhs.kind, ExprKind::None) {
                    (lhs, rhs)
                } else {
                    (rhs, lhs)
                };
                let t = self.check_expr(other, Want::Hint(None));
                if matches!(other.kind, ExprKind::None) {
                    self.err("E0406", e.span, "comparing `none` with `none`");
                    return BOOL;
                }
                self.expr_ty.insert(
                    none_e.id,
                    if matches!(self.ty(t), Ty::Opt(_)) {
                        t
                    } else {
                        ERROR
                    },
                );
                if !self.is_err(t) && !matches!(self.ty(t), Ty::Opt(_)) {
                    self.err(
                        "E0406",
                        e.span,
                        format!(
                            "`{}` has type {}, which cannot be `none`",
                            self.sm.snippet(other.span),
                            self.tn(t)
                        ),
                    );
                    return BOOL;
                }
                if let Some(Res::Local(id)) = self.res.get(&other.id).cloned() {
                    if matches!(other.kind, ExprKind::Name(_) | ExprKind::SelfValue)
                        && self
                            .locals
                            .get(&id)
                            .is_some_and(|l| l.narrowable && matches!(self.ty(l.ty), Ty::Opt(_)))
                    {
                        let f = if op == BinOp::Ne {
                            (vec![id], vec![])
                        } else {
                            (vec![], vec![id])
                        };
                        self.facts.insert(e.id, f);
                    }
                }
                BOOL
            }
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge => {
                let (lt, rt) = self.operands(lhs, rhs, None);
                let (a, b) = (self.decay(lt), self.decay(rt));
                if self.is_err(a) || self.is_err(b) {
                    return BOOL;
                }
                if a != b && !self.is_never(a) && !self.is_never(b) {
                    let [l, r] = self.tn2(lt, rt);
                    self.err("E0406", e.span, format!("cannot compare {l} with {r}"));
                    return BOOL;
                }
                let by_eq = matches!(op, BinOp::Eq | BinOp::Ne);
                self.may_copy_self(if by_eq { "eq" } else { "compare" }, a, e.span);
                if by_eq {
                    if !self.auto_eq(a) {
                        self.err(
                            "E0406",
                            e.span,
                            format!(
                                "values of type {} cannot be compared with `{}`",
                                self.tn(lt),
                                op.as_str()
                            ),
                        );
                    }
                } else {
                    let ord = self.wk().ord;
                    if !self.builtin_ord(a) && !self.implements(a, ord) {
                        self.err_help(
                            "E0406",
                            e.span,
                            format!(
                                "values of type {} cannot be ordered with `{}`",
                                self.tn(lt),
                                op.as_str()
                            ),
                            "implement the `Ord` interface",
                        );
                    }
                }
                BOOL
            }
            BinOp::In | BinOp::NotIn => {
                let ct = self.check_expr(rhs, Want::Hint(None));
                let c = self.decay(ct);
                let elem = match self.ty(c) {
                    Ty::Error => None,
                    Ty::Range(t) | Ty::List(t) | Ty::Set(t) => Some(t),
                    Ty::Map(k, _) => Some(k),
                    Ty::Str => Some(STR),
                    _ if self.user_operand(c) => {
                        self.user_contains(e, op, ct, lhs);
                        return BOOL;
                    }
                    _ => {
                        self.check_expr(lhs, Want::Hint(None));
                        self.err(
                            "E0406",
                            rhs.span,
                            format!(
                                "`{}` needs a Range, List, Set, Map or str, found {}",
                                op.as_str(),
                                self.tn(ct)
                            ),
                        );
                        return BOOL;
                    }
                };
                let lt = self.check_expr(lhs, Want::Hint(elem));
                if let Some(el) = elem {
                    let l = self.decay(lt);
                    if !self.is_err(l) && l != self.decay(el) {
                        let [l, c] = self.tn2(lt, ct);
                        self.err("E0406", e.span, format!("cannot look for {l} in {c}"));
                    } else if !self.auto_eq(el) {
                        self.err(
                            "E0406",
                            e.span,
                            format!("values of type {} cannot be compared", self.tn(el)),
                        );
                    }
                }
                BOOL
            }
            _ => {
                if !Self::is_literal(lhs) {
                    // The left operand decides (spec §26).
                    let lt = self.check_expr(lhs, Want::Hint(hint));
                    if self.user_operand(lt) {
                        return self.user_binop(e, op, lt, rhs);
                    }
                    let rt = self.check_expr(rhs, Want::Hint(Some(lt)));
                    return self.arith(e, op, lt, rt);
                }
                let (lt, rt) = self.operands(lhs, rhs, hint);
                self.arith(e, op, lt, rt)
            }
        }
    }

    /// Result type of an arithmetic or bit operator, or E0406.
    pub fn arith(&mut self, e: &Expr, op: BinOp, lt: TyId, rt: TyId) -> TyId {
        let (a, b) = (self.decay(lt), self.decay(rt));
        if self.is_err(a) || self.is_err(b) {
            return ERROR;
        }
        if self.is_never(a) {
            return b;
        }
        if self.is_never(b) {
            return a;
        }
        let bit = matches!(
            op,
            BinOp::BitAnd | BinOp::BitOr | BinOp::BitXor | BinOp::Shl | BinOp::Shr
        );
        if bit {
            if a == b && self.types.is_int(a).is_some() {
                return a;
            }
        } else {
            if a == b && self.types.is_numeric(a) {
                return a;
            }
            if a == STR && b == STR && op == BinOp::Add {
                self.tier_concat(e.span);
                return STR;
            }
            if a == DURATION || a == SIZE {
                match op {
                    BinOp::Add | BinOp::Sub if a == b => return a,
                    BinOp::Mul | BinOp::Div if b == INT => return a,
                    BinOp::Div if a == b => return INT,
                    _ => {}
                }
            }
        }
        if matches!(self.ty(a), Ty::Opt(_)) || matches!(self.ty(b), Ty::Opt(_)) {
            self.err_help(
                "E0409",
                e.span,
                format!(
                    "cannot apply `{}` to {} and {}: a value may be `none`",
                    op.as_str(),
                    self.tn(lt),
                    self.tn(rt)
                ),
                "handle the absent case first with `else`",
            );
            return ERROR;
        }
        let label = format!(
            "cannot apply `{}` to {} and {}",
            op.as_str(),
            self.tn(lt),
            self.tn(rt)
        );
        let help = match (self.ty(a), self.ty(b)) {
            (_, Ty::Adt(..)) if self.user_operand(b) => Some(format!(
                "the left operand decides the operator: put the {} on the left",
                self.tn(rt)
            )),
            (Ty::Int(_), Ty::F64) => Some("convert the integer with `.to_f64()`".to_string()),
            (Ty::F64, Ty::Int(_)) => Some("convert the integer with `.to_f64()`".to_string()),
            (Ty::Int(_), Ty::Int(k)) if !bit || a != b => Some(format!(
                "convert one side, for example with `.to_{}()`",
                k.name()
            )),
            (Ty::Str, _) | (_, Ty::Str) if op == BinOp::Add => {
                Some("convert with `.to_str()` or use interpolation `\"{x}\"`".into())
            }
            _ => None,
        };
        match help {
            Some(h) => self.err_help("E0406", e.span, label, h),
            None => self.err("E0406", e.span, label),
        }
        ERROR
    }

    // ------------------------------------------------------------ else, try, jumps

    fn check_else(&mut self, e: &'a Expr, lhs: &'a Expr, rhs: &'a Expr, want: Want) -> TyId {
        let lt = self.check_expr(lhs, Want::Hint(None));
        let t = match self.ty(lt) {
            Ty::Error => {
                self.push_scope();
                self.declare(e.id, "err", rhs.span, ERROR, false, false);
                self.check_expr(rhs, Want::Hint(None));
                self.pop_scope();
                return ERROR;
            }
            Ty::Opt(inner) => {
                let rt = self.check_expr(rhs, Want::Hint(Some(inner)));
                if self.is_never(rt) {
                    inner
                } else if let Ty::Opt(r) = self.ty(rt) {
                    if !self.can_coerce(r, inner, false) {
                        self.coerce_at(rhs, rt, lt, false);
                    }
                    lt
                } else {
                    self.coerce_at(rhs, rt, inner, false);
                    inner
                }
            }
            Ty::Res(ok, err) => {
                self.push_scope();
                self.declare(e.id, "err", rhs.span, err, false, false);
                let w = if ok == VOID {
                    Want::As(VOID, false)
                } else {
                    Want::As(ok, false)
                };
                self.check_expr(rhs, w);
                self.pop_scope();
                ok
            }
            _ => {
                self.check_expr(rhs, Want::Hint(Some(lt)));
                self.err_help(
                    "E0406",
                    lhs.span,
                    format!(
                        "`else` needs a value of type `T?` or `T!`, found {}",
                        self.tn(lt)
                    ),
                    "remove the `else`",
                );
                return ERROR;
            }
        };
        match want {
            Want::As(target, lift) if !self.is_never(t) => self.coerce_at(e, t, target, lift),
            Want::Discard => {
                if matches!(self.ty(t), Ty::Res(..)) {
                    self.err("E0410", e.span, "this error value is ignored");
                }
                t
            }
            _ => t,
        }
    }

    fn check_try(&mut self, e: &'a Expr, inner: &'a Expr, _hint: Option<TyId>) -> TyId {
        let t = self.check_expr(inner, Want::Hint(None));
        if self.cx.defer_depth > 0 {
            self.err("E0603", e.span, "`try` cannot leave a `defer`");
            return self.try_inner(t);
        }
        if self.cx.ret_unknown {
            self.err_help(
                "E0405",
                e.span,
                "`try` in a closure needs the closure's return type",
                "annotate the closure's return type, such as `fc(x: int): int! { ... }`",
            );
            return self.try_inner(t);
        }
        let Some(ret) = self.cx.ret else {
            self.err("E0411", e.span, "`try` can only be used inside a function");
            return self.try_inner(t);
        };
        match self.ty(t) {
            Ty::Error => ERROR,
            Ty::Opt(a) => {
                if !matches!(self.ty(ret), Ty::Opt(_) | Ty::Error) {
                    self.err_help(
                        "E0411",
                        e.span,
                        format!("`try` on an optional value needs a function returning `T?`, but this one returns {}", self.tn(ret)),
                        "handle the absent case with `else`",
                    );
                }
                a
            }
            Ty::Res(a, err) => {
                self.cx.spawn = self.cx.spawn.map(|_| true);
                match self.ty(ret) {
                    Ty::Error => {}
                    Ty::Res(_, e2) => {
                        let ei = self.error_iface();
                        if e2 == ei && err != ei && matches!(self.ty(err), Ty::Iface(..)) {
                            self.err_help(
                                "E0411",
                                e.span,
                                format!(
                                    "this function fails with `Error`, but `try` passes on {}",
                                    self.tn(err)
                                ),
                                "an interface value cannot become one of another interface",
                            );
                        } else if e2 == ei {
                            self.no_boxed_view(e.span, err, ei);
                            self.tier_box(e.span, err, ei);
                            if err != ei {
                                self.lend.into_error.insert(e.id, err);
                            }
                            // Any error type converts to `Error`.
                        } else if err != e2 && !self.is_err(err) && !self.is_err(e2) {
                            self.err(
                                "E0411",
                                e.span,
                                format!(
                                    "this function fails with {}, but `try` passes on {}",
                                    self.tn(e2),
                                    self.tn(err)
                                ),
                            );
                        }
                    }
                    _ => {
                        self.err_help(
                            "E0411",
                            e.span,
                            format!(
                                "`try` needs a function returning `!`, but this one returns {}",
                                self.tn(ret)
                            ),
                            "handle the error with `else`, or change the return type to `T!`",
                        );
                    }
                }
                a
            }
            _ => {
                self.err(
                    "E0411",
                    e.span,
                    format!(
                        "`try` needs a value of type `T?` or `T!`, found {}",
                        self.tn(t)
                    ),
                );
                ERROR
            }
        }
    }

    fn try_inner(&self, t: TyId) -> TyId {
        match self.ty(t) {
            Ty::Opt(a) | Ty::Res(a, _) => a,
            _ => ERROR,
        }
    }

    fn check_fail(&mut self, e: &'a Expr, v: &'a Expr) {
        self.cx.spawn = self.cx.spawn.map(|_| true);
        if self.cx.in_drop && self.cx.closure_depth == 0 {
            self.check_expr(v, Want::Hint(None));
            self.err_help(
                "E0732",
                e.span,
                "`drop` cannot `fail`: an error while cleaning up must be handled where it happens",
                "handle the error with `else`, or add a method such as `close(own self) !`",
            );
            return;
        }
        if self.cx.defer_depth > 0 {
            self.check_expr(v, Want::Hint(None));
            self.err("E0603", e.span, "`fail` cannot leave a `defer`");
            return;
        }
        if self.cx.ret_unknown {
            self.check_expr(v, Want::Hint(None));
            self.err_help(
                "E0405",
                e.span,
                "`fail` in a closure needs the closure's return type",
                "annotate the closure's return type, such as `fc() ! { ... }`",
            );
            return;
        }
        let ret = self.cx.ret.unwrap_or(VOID);
        match self.ty(ret) {
            Ty::Error => {
                self.check_expr(v, Want::Hint(None));
            }
            Ty::Res(_, e2) => {
                let ei = self.error_iface();
                if e2 == ei {
                    let t = self.check_expr(v, Want::Hint(None));
                    let err = self.wk().error;
                    if t != ei && matches!(self.ty(t), Ty::Iface(..)) {
                        self.err_help(
                            "E0412",
                            v.span,
                            format!("this function fails with `Error`, found {}", self.tn(t)),
                            "an interface value cannot become one of another interface",
                        );
                    } else if !self.is_err(t) && !self.implements(t, err) {
                        self.err(
                            "E0412",
                            v.span,
                            format!("{} does not implement `Error`", self.tn(t)),
                        );
                    }
                    self.no_boxed_view(v.span, t, ei);
                    self.tier_box(v.span, t, ei);
                    if t != ei {
                        self.lend.into_error.insert(e.id, t);
                    }
                } else {
                    self.check_expr(v, Want::As(e2, false));
                }
            }
            _ => {
                self.check_expr(v, Want::Hint(None));
                self.err_help(
                    "E0412",
                    e.span,
                    format!(
                        "`fail` needs a function returning `!`, but this one returns {}",
                        self.tn(ret)
                    ),
                    "change the return type to `T!`",
                );
            }
        }
    }

    fn check_return(&mut self, e: &'a Expr, v: Option<&'a Expr>) {
        if self.cx.spawn.is_some() {
            self.err_help(
                "E0852",
                e.span,
                "`return` cannot leave a `spawn` block",
                "the last value of the block is the result of the task; `fail` ends it with an error",
            );
            return;
        }
        if self.cx.defer_depth > 0 {
            if let Some(v) = v {
                self.check_expr(v, Want::Hint(None));
            }
            self.err("E0603", e.span, "`return` cannot leave a `defer`");
            return;
        }
        if let (true, Some(v)) = (self.cx.ret_unknown, v) {
            self.check_expr(v, Want::Hint(None));
            self.err_help(
                "E0405",
                e.span,
                "`return` with a value in a closure needs the closure's return type",
                "annotate the closure's return type, such as `fc(x: int): int { ... }`",
            );
            return;
        }
        let Some(ret) = self.cx.ret else {
            if let Some(v) = v {
                self.check_expr(v, Want::Hint(None));
            }
            self.err(
                "E0420",
                e.span,
                "`return` is not allowed in a constant expression",
            );
            return;
        };
        match v {
            Some(v) => {
                self.check_expr(v, Want::As(ret, true));
                self.escape_check(v);
            }
            None => {
                let ok = match self.ty(ret) {
                    Ty::Void | Ty::Error => true,
                    Ty::Res(a, _) => a == VOID,
                    _ => self.cx.ret_unknown,
                };
                if !ok {
                    self.err(
                        "E0413",
                        e.span,
                        format!("this function must return a value of type {}", self.tn(ret)),
                    );
                }
            }
        }
    }

    fn check_jump(&mut self, e: &'a Expr, label: Option<&'a Ident>, is_break: bool) {
        let word = if is_break { "break" } else { "continue" };
        let idx = match label {
            None => {
                if self.cx.loops.is_empty() {
                    self.err("E0602", e.span, format!("`{word}` outside a loop"));
                    return;
                }
                self.cx.loops.len() - 1
            }
            Some(l) => match self
                .cx
                .loops
                .iter()
                .rposition(|lp| lp.label.as_deref() == Some(l.name.as_str()))
            {
                Some(i) => i,
                None => {
                    self.err(
                        "E0310",
                        l.span,
                        format!("no enclosing loop is labeled `{}`", l.name),
                    );
                    return;
                }
            },
        };
        if self.cx.loops[idx].defer_depth < self.cx.defer_depth {
            self.err("E0603", e.span, format!("`{word}` cannot leave a `defer`"));
            return;
        }
        if is_break {
            self.cx.loops[idx].has_break = true;
        }
    }

    // ------------------------------------------------------------ if and blocks

    pub fn join(&mut self, a: TyId, b: TyId, b_expr: Span) -> TyId {
        if a == b || self.is_never(b) || self.is_err(b) {
            return a;
        }
        if self.is_never(a) || self.is_err(a) {
            return b;
        }
        if matches!(self.ty(a), Ty::Opt(_)) && self.can_coerce(b, a, true) {
            return a;
        }
        if matches!(self.ty(b), Ty::Opt(_)) && self.can_coerce(a, b, true) {
            return b;
        }
        if self.can_coerce(b, a, false) {
            return a;
        }
        let [one, two] = self.tn2(a, b);
        self.err(
            "E0401",
            b_expr,
            format!("the branches have different types: {one} and {two}"),
        );
        a
    }

    fn check_if(
        &mut self,
        e: &'a Expr,
        cond: &'a Expr,
        then: &'a Block,
        els: Option<&'a Expr>,
        want: Want,
    ) -> TyId {
        self.check_expr(cond, Want::As(BOOL, false));
        let (tf, ff) = self.facts_of(cond);
        let mark = self.cx.narrowed.len();
        let branch_want = want;
        self.cx.narrowed.extend(tf.iter().copied());
        let tt = self.check_block(then, branch_want);
        self.cx.narrowed.truncate(mark);
        let et = els.map(|x| {
            self.cx.narrowed.extend(ff.iter().copied());
            let w = match want {
                Want::Hint(h) => Want::Hint(if self.is_never(tt) || tt == VOID {
                    h
                } else {
                    Some(tt)
                }),
                w => w,
            };
            let t = self.check_expr(x, w);
            self.cx.narrowed.truncate(mark);
            t
        });
        if els.is_none() && self.is_never(tt) {
            self.if_false_facts.insert(e.id, ff);
        }
        match want {
            Want::Discard => match et {
                Some(et) if self.is_never(tt) && self.is_never(et) => NEVER,
                _ => VOID,
            },
            Want::As(t, _) => match et {
                Some(et) => {
                    if self.is_never(tt) && self.is_never(et) {
                        NEVER
                    } else {
                        t
                    }
                }
                None => {
                    if !self.void_like(t) && !self.is_err(t) {
                        if self.is_never(tt) {
                            self.err(
                                "E0413",
                                e.span,
                                format!("when the condition is false, this `if` gives no value of type {}", self.tn(t)),
                            );
                        } else {
                            self.err_help(
                                "E0408",
                                e.span,
                                "`if` without `else` used as a value",
                                "add an `else` branch",
                            );
                        }
                    }
                    t
                }
            },
            Want::Hint(_) => match et {
                Some(et) => {
                    let sp = els.map(|x| x.span).unwrap_or(e.span);
                    self.join(tt, et, sp)
                }
                None => {
                    if tt == VOID || self.is_never(tt) || self.is_err(tt) {
                        VOID
                    } else {
                        self.err_help(
                            "E0408",
                            e.span,
                            "`if` without `else` used as a value",
                            "add an `else` branch",
                        );
                        ERROR
                    }
                }
            },
        }
    }

    /// `void`, or `!` with a void success type.
    pub fn void_like(&self, t: TyId) -> bool {
        match self.ty(t) {
            Ty::Void => true,
            Ty::Res(a, _) => a == VOID,
            _ => false,
        }
    }

    pub fn check_block(&mut self, b: &'a Block, want: Want) -> TyId {
        let want = match want {
            Want::As(VOID, _) | Want::Hint(Some(VOID)) => Want::Discard,
            w => w,
        };
        let own_scope = self.body_block != Some(b.id);
        if !own_scope {
            self.body_block = None;
        } else {
            self.push_scope();
        }
        let mark = self.cx.narrowed.len();
        let tail = match (want, b.stmts.last()) {
            (Want::Discard, _) => None,
            (
                _,
                Some(Stmt {
                    kind: StmtKind::Expr(x),
                    ..
                }),
            ) => Some(x),
            _ => None,
        };
        let n = b.stmts.len();
        let mut diverged = false;
        let mut ty = VOID;
        for (i, s) in b.stmts.iter().enumerate() {
            if let (true, Some(x)) = (i + 1 == n, tail) {
                let t = self.check_tail(x, want);
                ty = if diverged { NEVER } else { t };
                break;
            }
            let t = self.check_stmt(s);
            if self.is_never(t) {
                diverged = true;
            }
            if let StmtKind::Expr(x) = &s.kind {
                if let Some(ff) = self.if_false_facts.get(&x.id).cloned() {
                    self.cx.narrowed.extend(ff);
                }
            }
        }
        if tail.is_none() {
            ty = if diverged { NEVER } else { VOID };
            if !diverged {
                if let Want::As(t, _) = want {
                    if !self.void_like(t) && !self.is_err(t) {
                        let end = Span::new(b.span.file, b.span.hi.saturating_sub(1), b.span.hi);
                        self.err(
                            "E0413",
                            end,
                            format!("this block must end with a value of type {}", self.tn(t)),
                        );
                        ty = t;
                    }
                }
            }
        }
        self.cx.narrowed.truncate(mark);
        if own_scope {
            self.pop_scope();
        }
        ty
    }

    fn check_tail(&mut self, x: &'a Expr, want: Want) -> TyId {
        match want {
            Want::As(t, _) if self.void_like(t) && t != VOID => {
                let got = self.check_expr(x, Want::Hint(Some(t)));
                if matches!(self.ty(got), Ty::Res(..)) {
                    self.coerce_at(x, got, t, true)
                } else if self.is_never(got) {
                    NEVER
                } else {
                    t
                }
            }
            w => self.check_expr(x, w),
        }
    }

    // ------------------------------------------------------------ closures

    #[allow(clippy::too_many_arguments)]
    fn check_closure(
        &mut self,
        e: &'a Expr,
        _is_own: bool,
        params: &'a [ClosureParam],
        ret: Option<&'a RetType>,
        body: &'a Block,
        hint: Option<TyId>,
    ) -> TyId {
        let hfn = match hint.map(|h| self.ty(h)) {
            Some(Ty::Fn(ps, r)) => Some((ps, r)),
            _ => None,
        };
        let vars = self.infer_vars.clone();
        let mut pts = Vec::new();
        for (i, p) in params.iter().enumerate() {
            let t = match &p.ty {
                Some(te) => self.resolve_ty(te, true),
                None => match &hfn {
                    Some((hps, _))
                        if i < hps.len() && !self.types.mentions_param(hps[i].1, &vars) =>
                    {
                        hps[i].1
                    }
                    _ => {
                        self.err_help(
                            "E0405",
                            p.name.span,
                            format!("cannot infer the type of parameter `{}`", p.name.name),
                            format!("annotate it: `{}: T`", p.name.name),
                        );
                        ERROR
                    }
                },
            };
            pts.push((p.mode, t));
        }
        if let Some((hps, _)) = &hfn {
            if hps.len() != params.len() {
                self.err(
                    "E0401",
                    e.span,
                    format!(
                        "expected a function with {} parameter(s), found {}",
                        hps.len(),
                        params.len()
                    ),
                );
            }
        }
        let known_ret = match ret {
            Some(r) => Some(self.resolve_ret_type(r)),
            None => match &hfn {
                Some((_, r)) if !self.types.mentions_param(*r, &vars) => Some(*r),
                _ => None,
            },
        };
        let spawned = self.spawn_body.take_if(|b| *b == e.id).is_some();
        let saved_groups = std::mem::take(&mut self.cx.groups);
        let saved_spawn = std::mem::replace(&mut self.cx.spawn, spawned.then_some(false));
        // A task returns `T!`, where `T` comes from its last value.
        let ei = self.error_iface();
        let open = self.types.intern(Ty::Res(ERROR, ei));
        // Enter the closure.
        let saved_ret = self.cx.ret;
        let saved_unknown = self.cx.ret_unknown;
        let saved_loops = std::mem::take(&mut self.cx.loops);
        let saved_defer = self.cx.defer_depth;
        let saved_body = self.body_block.take();
        let saved_gen = self.cx.gen.take();
        self.cx.ret = Some(known_ret.unwrap_or(ERROR));
        self.cx.ret_unknown = known_ret.is_none();
        if spawned {
            self.cx.ret = Some(open);
            self.cx.ret_unknown = false;
        }
        self.cx.defer_depth = 0;
        self.cx.closure_depth += 1;
        self.cx.closures.push((e.id, Vec::new()));
        self.push_scope();
        for (p, (m, t)) in params.iter().zip(&pts) {
            self.declare(p.id, &p.name.name, p.name.span, *t, *m == Mode::Mut, true);
        }
        self.body_block = Some(body.id);
        let rt = match known_ret.filter(|_| !spawned) {
            Some(r) if r == VOID => {
                self.check_block(body, Want::Discard);
                VOID
            }
            Some(r) => {
                self.check_block(body, Want::As(r, true));
                if let Some(Stmt {
                    kind: StmtKind::Expr(x),
                    ..
                }) = body.stmts.last()
                {
                    self.escape_check(x);
                }
                r
            }
            None if spawned => self.spawn_result(body, ei),
            None => {
                let t = self.check_block(body, Want::Hint(None));
                if self.is_never(t) {
                    VOID
                } else {
                    t
                }
            }
        };
        if self.cx.spawn == Some(true) {
            self.spawn_failed = true;
        }
        self.cx.spawn = saved_spawn;
        self.cx.groups = saved_groups;
        self.pop_scope();
        self.body_block = saved_body;
        let (_, caps) = self.cx.closures.pop().unwrap();
        self.cx.closure_depth -= 1;
        self.cx.ret = saved_ret;
        self.cx.ret_unknown = saved_unknown;
        self.cx.loops = saved_loops;
        self.cx.defer_depth = saved_defer;
        self.cx.gen = saved_gen;
        self.captures.insert(e.id, caps);
        self.fn_value_ty(pts, rt, e.span)
    }

    /// The result type `T!` of a `spawn` body. The last value can be a `T`, `T!` or `T
    /// ! E` and is converted to `T!`, like a function's result.
    fn spawn_result(&mut self, body: &'a Block, ei: TyId) -> TyId {
        let t = self.check_block(body, Want::Hint(None));
        let (ok, fails) = match self.ty(t) {
            Ty::Res(a, _) => (a, true),
            _ if self.is_never(t) => (VOID, false),
            _ => (t, false),
        };
        if fails {
            self.cx.spawn = Some(true);
        }
        let to = self.types.intern(Ty::Res(ok, ei));
        if let Some(Stmt {
            kind: StmtKind::Expr(x),
            ..
        }) = body.stmts.last()
        {
            self.escape_check(x);
            if t != to && !self.is_never(t) && t != VOID {
                if let Ty::Res(_, err) = self.ty(t) {
                    if matches!(self.ty(err), Ty::Iface(..)) {
                        self.err_help(
                            "E0411",
                            x.span,
                            format!("a task fails with `Error`, but this gives {}", self.tn(t)),
                            "an interface value cannot become one of another interface",
                        );
                    }
                    self.no_boxed_view(x.span, err, ei);
                    self.tier_box(x.span, err, ei);
                }
                self.raw_tys.insert(x.id, t);
                self.expr_ty.insert(x.id, to);
            }
        }
        to
    }

    // ------------------------------------------------------------ values

    /// Whether `e` might evaluate to a borrowing closure, i.e. a closure literal
    /// without `own` or a name holding one. Looks through every expression that passes
    /// on the value of one of its parts unchanged.
    pub fn is_borrow_closure(&self, e: &Expr) -> bool {
        self.borrow_closure(e).is_some()
    }

    /// The part of `e` that is a borrowing closure and might become the value of `e`.
    /// Errors get reported there. Parentheses don't exist in the tree.
    fn borrow_closure<'e>(&self, e: &'e Expr) -> Option<&'e Expr> {
        work(1, &limits::CODE);
        let block = |b: &'e Block| match b.stmts.last().map(|s| &s.kind) {
            Some(StmtKind::Expr(x)) => self.borrow_closure(x),
            _ => None,
        };
        match &e.kind {
            ExprKind::Closure { is_own, .. } => (!is_own).then_some(e),
            // On a refined type, `F(x)` and `F.check(x)` are just `x`.
            ExprKind::Call { args, .. } => {
                let same = match self.calls.get(&e.id).map(|c| &c.kind) {
                    Some(CallKind::RefinedNew(_)) => true,
                    Some(CallKind::Check(d)) => self.types.refined.contains_key(d),
                    _ => false,
                };
                let is = same && args.iter().any(|a| self.is_borrow_closure(&a.value.expr));
                is.then_some(e)
            }
            ExprKind::Else { lhs, rhs } => {
                (self.is_borrow_closure(lhs) || self.is_borrow_closure(rhs)).then_some(e)
            }
            ExprKind::Try(x) | ExprKind::As { expr: x, .. } | ExprKind::Generic { base: x, .. } => {
                self.is_borrow_closure(x).then_some(e)
            }
            ExprKind::If { then, els, .. } | ExprKind::ConstIf { then, els, .. } => {
                block(then).or_else(|| self.borrow_closure(els.as_deref()?))
            }
            ExprKind::Match { arms, .. } => arms.iter().find_map(|a| self.borrow_closure(&a.body)),
            ExprKind::Select(arms) => arms.iter().find_map(|a| self.borrow_closure(&a.body)),
            ExprKind::Block(b)
            | ExprKind::Unsafe(b)
            | ExprKind::Group(b)
            | ExprKind::With { body: b, .. } => block(b),
            ExprKind::Name(_) => match self.res.get(&e.id) {
                Some(Res::Local(id)) => {
                    let held = self.locals.get(id).is_some_and(|l| l.borrow_closure);
                    held.then_some(e)
                }
                _ => None,
            },
            // Some of these create a new value, and what goes into it is checked at
            // that point (`(f, 1)`, `[f]`, `R(f: f)`, `shared f`). Others yield a
            // part of a value, which `own` can't take (E0509). The rest never
            // evaluate to a function.
            ExprKind::Tuple(_)
            | ExprKind::List(_)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(_)
            | ExprKind::Shared { .. }
            | ExprKind::Spawn(_)
            | ExprKind::Field { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::Index { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::SelfValue
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Str(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::CStr(_)
            | ExprKind::Return(_)
            | ExprKind::Fail(_)
            | ExprKind::Break(_)
            | ExprKind::Continue(_)
            | ExprKind::Error => None,
        }
    }

    /// E0510: a borrowing closure is about to escape.
    pub fn escape_check(&mut self, e: &Expr) {
        if let Some(at) = self.borrow_closure(e).map(|x| x.span) {
            self.err_help(
                "E0510",
                at,
                "a borrowing closure cannot be returned, stored, or given away",
                "write `own fc(...) { ... }` so the closure owns what it captures",
            );
        }
    }

    /// Like `escape_check`, for an `own e` passed to something that keeps it. A name
    /// holding a borrowing closure doesn't own it (spec §16.5), even as one of several
    /// possible values of `e`. That's E0703, worded like in the ownership check.
    pub fn own_escape_check(&mut self, e: &Expr) {
        // A plain name is left to `zex_own` (`Cx::owns_fn`, E0703). If we reported it
        // here, such programs would never reach that check or its counterpart on ZIR (see
        // the test `h13k_own_names`).
        if matches!(e.kind, ExprKind::Name(_)) {
            return;
        }
        let Some(x) = self.borrow_closure(e) else {
            return;
        };
        if !matches!(x.kind, ExprKind::Name(_)) {
            return self.escape_check(e);
        }
        let (at, s) = (x.span, self.sm.snippet(x.span).to_string());
        self.err_help(
            "E0703",
            at,
            format!("cannot move `{s}`: it is a borrowing closure, not an owner"),
            "write `own fc` to make a closure that owns what it uses",
        );
    }

    /// Checks a value outside an argument list. With `needs_own`, a variable that moves
    /// must be written `own a` or `a.clone()` (E0508). With `escapes`, the value gets
    /// stored, so borrowing closures are rejected (E0510).
    pub fn check_value(
        &mut self,
        v: &'a Value,
        want: Want,
        needs_own: bool,
        escapes: bool,
    ) -> TyId {
        let t = self.check_expr(&v.expr, want);
        match v.mode {
            UseMode::Mut => {
                self.err(
                    "E0506",
                    v.mode_span.unwrap_or(v.expr.span),
                    "`mut` is only allowed on an argument",
                );
            }
            UseMode::Own => {
                self.check_own_operand(&v.expr);
            }
            UseMode::Plain => {
                if needs_own {
                    self.takes_new(&v.expr);
                    self.move_check(&v.expr);
                }
            }
        }
        if escapes {
            self.escape_check(&v.expr);
        }
        t
    }

    /// The `static` that `e` is, or is part of (spec §25.2).
    pub fn static_root(&self, e: &Expr) -> Option<DefId> {
        let mut root = e;
        while let ExprKind::Field { base, .. } | ExprKind::Index { base, .. } = &root.kind {
            if self.pat_variant.contains_key(&root.id) {
                return None;
            }
            root = base;
        }
        let d = match (&root.kind, self.res.get(&root.id)) {
            (ExprKind::Name(_) | ExprKind::Field { .. }, Some(Res::Def(d))) => *d,
            _ => return None,
        };
        matches!(self.def(d).kind, DefKind::Static { .. }).then_some(d)
    }

    /// E0438: moving a value out of a `static` (spec §25.2).
    pub fn static_move_check(&mut self, e: &Expr, own: bool) -> bool {
        let Some(d) = self.static_root(e) else {
            return false;
        };
        let t = self.expr_ty.get(&e.id).copied().unwrap_or(ERROR);
        if !own && (self.is_copy(t) || self.is_err(t)) {
            return true;
        }
        let name = self.def(d).name.clone();
        let s = self.sm.snippet(e.span).to_string();
        self.err_help(
            "E0438",
            e.span,
            format!("`{name}` is a `static`: `{s}` cannot be moved out of it"),
            format!("read it in place, or copy it: `{s}.clone()`"),
        );
        true
    }

    /// E0509 for `own a.field` / `own xs[i]`.
    pub fn check_own_operand(&mut self, e: &Expr) {
        if self.static_move_check(e, true) {
            return;
        }
        if matches!(
            e.kind,
            ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::SafeField { .. }
        ) && !self.pat_variant.contains_key(&e.id)
        {
            self.err_help(
                "E0509",
                e.span,
                "`own` cannot move a field or an element out of its owner",
                format!("use `{}.clone()`", self.sm.snippet(e.span)),
            );
        }
    }

    /// Records that `e` is used by value without `own`. For branching expressions and
    /// calls that lend, the check itself has to wait until we know what goes away at
    /// the end of each block.
    pub fn takes_new(&mut self, e: &Expr) {
        self.lend.takes.insert(e.id);
    }

    /// E0508: a variable that moves is used where it would have to be copied.
    pub fn move_check(&mut self, e: &Expr) {
        if self.static_move_check(e, false) {
            return;
        }
        if matches!(e.kind, ExprKind::Field { .. } | ExprKind::Index { .. }) {
            // Copying part of a local has to be explicit (spec §12).
            let mut root = e;
            while let ExprKind::Field { base, .. } | ExprKind::Index { base, .. } = &root.kind {
                root = base;
            }
            if !matches!(root.kind, ExprKind::Name(_) | ExprKind::SelfValue)
                || !matches!(self.res.get(&root.id), Some(Res::Local(_)))
            {
                return;
            }
            let t = self.expr_ty.get(&e.id).copied().unwrap_or(ERROR);
            if self.is_copy(t) || self.is_err(t) {
                return;
            }
            let s = self.sm.snippet(e.span).to_string();
            self.err_help(
                "E0508",
                e.span,
                format!(
                    "`{s}` has type {}, which moves; it cannot be copied implicitly",
                    self.tn(t)
                ),
                format!("write `{s}.clone()` to copy it; a part cannot be moved out with `own`"),
            );
            return;
        }
        if !matches!(e.kind, ExprKind::Name(_) | ExprKind::SelfValue) {
            return;
        }
        let Some(Res::Local(id)) = self.res.get(&e.id).cloned() else {
            return;
        };
        let Some(l) = self.locals.get(&id) else {
            return;
        };
        let t = l.ty;
        if self.is_copy(t) || self.is_err(t) {
            return;
        }
        let name = l.name.clone();
        self.err_help(
            "E0508",
            e.span,
            format!(
                "`{name}` has type {}, which moves; it cannot be copied implicitly",
                self.tn(t)
            ),
            format!("write `own {name}` to move it, or `{name}.clone()` to copy it"),
        );
    }
}
