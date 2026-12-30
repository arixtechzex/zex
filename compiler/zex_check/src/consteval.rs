//! Constant expressions (a subset of spec §24): which expressions are constant,
//! their compile-time value, and checking constants against `where`.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::Span;

use crate::checker::*;
use crate::collect::lang_name;
use crate::program::*;
use crate::types::*;

/// Strings, tuples and lists are refcounted, because constants can nest and use
/// each other many times over.
#[derive(Clone, Debug)]
pub enum CVal {
    Int(i128),
    Float(f64),
    Bool(bool),
    Char(char),
    Str(Rc<str>),
    Dur(i128),
    Size(i128),
    None,
    Tuple(Rc<[CVal]>),
    List(Rc<[CVal]>),
    Range(i128, i128, bool),
    /// Something the compile-time evaluator doesn't model (records, maps, ...).
    Other,
}

impl PartialEq for CVal {
    fn eq(&self, other: &CVal) -> bool {
        use CVal::*;
        work(1, &limits::CONSTS);
        match (self, other) {
            (Int(a), Int(b)) | (Dur(a), Dur(b)) | (Size(a), Size(b)) => a == b,
            (Float(a), Float(b)) => a == b,
            (Bool(a), Bool(b)) => a == b,
            (Char(a), Char(b)) => a == b,
            (Str(a), Str(b)) => {
                work(a.len() / TEXT_PER_STEP, &limits::CONSTS);
                a == b
            }
            (Tuple(a), Tuple(b)) | (List(a), List(b)) => a == b,
            (Range(a, b, c), Range(x, y, z)) => a == x && b == y && c == z,
            (None, None) | (Other, Other) => true,
            _ => false,
        }
    }
}

impl CVal {
    /// Whether the value is fully known. One that the evaluator doesn't model can't be
    /// compared with anything.
    fn sure(&self) -> bool {
        match self {
            CVal::Other => false,
            CVal::Tuple(vs) | CVal::List(vs) => vs.iter().all(CVal::sure),
            CVal::Int(_)
            | CVal::Float(_)
            | CVal::Bool(_)
            | CVal::Char(_)
            | CVal::Str(_)
            | CVal::Dur(_)
            | CVal::Size(_)
            | CVal::None
            | CVal::Range(..) => true,
        }
    }
}

/// Maximum nesting of constants and the expressions in them. Anything deeper has no
/// value as far as the compiler is concerned.
const DEPTH: usize = 64;

/// Bytes of text per step of work.
const TEXT_PER_STEP: usize = 8;

/// Values of the constants evaluated so far, each with its nesting depth.
#[derive(Default)]
pub struct ConstVals {
    of: RefCell<HashMap<ConstId, (CVal, usize)>>,
    /// Deepest point reached by the current evaluation.
    deepest: Cell<usize>,
    /// Set while collecting values for the lowering (`known_consts`). A known value
    /// is then used no matter how deep it was found. A constant that failed isn't
    /// retried in the same pass at the same depth or deeper, but it is closer to the
    /// top, where it may fit within `DEPTH`. That way, what we know doesn't depend
    /// on declaration order.
    handing: Cell<bool>,
    failed: RefCell<HashMap<ConstId, usize>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum ConstId {
    Global(DefId),
    Local(NodeId),
}

#[derive(Clone, Debug)]
pub enum CErr {
    DivZero(Span),
    Overflow(Span, String),
    /// Needs something the evaluator doesn't model. Not an error.
    Unknown,
}

impl<'a> Checker<'a> {
    /// The number given to a variant, as in `Low = 1` or `Neg = -1`.
    pub fn const_int(&mut self, e: &'a Expr) -> Option<i128> {
        match &e.kind {
            // Too big for any integer type anyway.
            ExprKind::Int(v) => Some(i128::try_from(*v).unwrap_or(i128::MAX)),
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } => match expr.kind {
                ExprKind::Int(v) => Some(-i128::try_from(v).unwrap_or(i128::MAX)),
                _ => {
                    self.err(
                        "E0430",
                        e.span,
                        "a variant number must be an integer literal",
                    );
                    None
                }
            },
            _ => {
                self.err(
                    "E0430",
                    e.span,
                    "a variant number must be an integer literal",
                );
                None
            }
        }
    }

    /// Whether an expression, already checked, is a constant expression.
    pub fn is_const_expr(&self, e: &Expr) -> bool {
        work(1, &limits::CONSTS);
        match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None => true,
            ExprKind::Str(parts) => parts.iter().all(|p| match p {
                StrPart::Text(_) => true,
                StrPart::Interp { expr, format, .. } => {
                    format.is_none() && self.is_const_expr(expr) && self.is_const_scalar(expr)
                }
            }),
            ExprKind::Name(_) | ExprKind::Field { .. } => match self.res.get(&e.id) {
                Some(Res::Def(d)) => match self.def(*d).kind {
                    DefKind::Const { .. } => true,
                    DefKind::Variant { .. } => self.variant_fields_of(*d).is_none(),
                    _ => false,
                },
                Some(Res::LocalConst(_)) => true,
                Some(Res::Builtin(b)) => matches!(*b, "math.pi" | "math.e"),
                _ => {
                    if let ExprKind::Field { base, name } = &e.kind {
                        // Field of a constant tuple.
                        name.name.parse::<usize>().is_ok() && self.is_const_expr(base)
                    } else {
                        false
                    }
                }
            },
            ExprKind::Unary { expr, .. } => self.is_const_expr(expr),
            ExprKind::Binary { lhs, rhs, .. } => self.is_const_expr(lhs) && self.is_const_expr(rhs),
            ExprKind::Range {
                lo: Some(lo),
                hi: Some(hi),
                ..
            } => self.is_const_expr(lo) && self.is_const_expr(hi),
            ExprKind::Tuple(vs) | ExprKind::List(vs) => vs
                .iter()
                .all(|v| v.mode == UseMode::Plain && self.is_const_expr(&v.expr)),
            ExprKind::Map(kvs) => kvs
                .iter()
                .all(|(k, v)| self.is_const_expr(k) && self.is_const_expr(&v.expr)),
            ExprKind::RepeatList { elem, .. } => self.is_const_expr(elem),
            ExprKind::Call { args, .. } => match self.calls.get(&e.id).map(|c| &c.kind) {
                Some(CallKind::Ctor(_))
                | Some(CallKind::VariantCtor(_))
                | Some(CallKind::RefinedNew(_)) => args
                    .iter()
                    .all(|a| a.value.mode == UseMode::Plain && self.is_const_expr(&a.value.expr)),
                Some(CallKind::Fn(d)) => {
                    let l = lang_name(&self.fn_decl(*d).annotations, self.is_lib(*d));
                    (matches!(
                        l.as_deref(),
                        Some("ptr.null" | "ptr.from_addr" | "mem.size_of" | "mem.align_of")
                    ) || (self.in_static && l.as_deref() == Some("init.const")))
                        && args.iter().all(|a| {
                            a.value.mode == UseMode::Plain && self.is_const_expr(&a.value.expr)
                        })
                }
                // `Mutex(Map())` (spec §25.2).
                Some(CallKind::CollectionNew) => self.in_static && args.is_empty(),
                _ => false,
            },
            _ => false,
        }
    }

    fn is_const_scalar(&self, e: &Expr) -> bool {
        match self.expr_ty.get(&e.id) {
            Some(t) => matches!(
                self.types.get(self.decay(*t)),
                Ty::Int(_) | Ty::Bool | Ty::Char | Ty::Str
            ),
            None => false,
        }
    }

    pub fn variant_fields_of(&self, v: DefId) -> Option<Vec<FieldInfo>> {
        if let DefKind::Variant { owner, index } = self.def(v).kind {
            if let Some(TypeInfo {
                shape: Shape::Choice(vs),
                ..
            }) = self.type_info.get(&owner)
            {
                return vs.get(index).and_then(|vi| vi.fields.clone());
            }
        }
        None
    }

    fn int_kind_of(&self, e: &Expr) -> IntK {
        self.expr_ty
            .get(&e.id)
            .and_then(|t| self.types.is_int(self.decay(*t)))
            .unwrap_or(IntK::Int)
    }

    fn check_int(&self, e: &Expr, v: i128) -> Result<CVal, CErr> {
        let k = self.int_kind_of(e);
        if k.fits(v) {
            Ok(CVal::Int(v))
        } else {
            Err(CErr::Overflow(
                e.span,
                format!("the value {v} does not fit in {}", k.name()),
            ))
        }
    }

    /// Evaluates a constant expression. `env` has the values of locals: `it`, and the
    /// fields seen so far in a `where` condition.
    pub fn const_eval(
        &self,
        e: &Expr,
        env: &HashMap<NodeId, CVal>,
        depth: usize,
    ) -> Result<CVal, CErr> {
        if depth > DEPTH {
            return Err(CErr::Unknown);
        }
        work(1, &limits::CONSTS);
        let deepest = &self.const_vals.deepest;
        deepest.set(deepest.get().max(depth));
        let ev = |x: &Expr| self.const_eval(x, env, depth + 1);
        match &e.kind {
            ExprKind::Int(v) => {
                if *v > i128::MAX as u128 {
                    return Err(CErr::Overflow(
                        e.span,
                        "integer literal is too large".into(),
                    ));
                }
                if self
                    .expr_ty
                    .get(&e.id)
                    .is_some_and(|t| self.types.is_float(*t))
                {
                    return Ok(CVal::Float(*v as f64));
                }
                self.check_int(e, *v as i128)
            }
            ExprKind::Float(f) => Ok(CVal::Float(*f)),
            ExprKind::Duration(d) => Ok(CVal::Dur(*d as i128)),
            ExprKind::Size(s) => Ok(CVal::Size(*s as i128)),
            ExprKind::Char(c) => Ok(CVal::Char(*c)),
            ExprKind::Bool(b) => Ok(CVal::Bool(*b)),
            ExprKind::None => Ok(CVal::None),
            ExprKind::Str(parts) => {
                let mut s = String::new();
                for p in parts {
                    match p {
                        StrPart::Text(t) => s.push_str(t),
                        StrPart::Interp { expr, .. } => match ev(expr)? {
                            CVal::Int(v) => s.push_str(&v.to_string()),
                            CVal::Bool(b) => s.push_str(if b { "true" } else { "false" }),
                            CVal::Char(c) => s.push(c),
                            CVal::Str(x) => s.push_str(&x),
                            _ => return Err(CErr::Unknown),
                        },
                    }
                }
                work(s.len() / TEXT_PER_STEP, &limits::CONSTS);
                Ok(CVal::Str(s.into()))
            }
            ExprKind::Name(_) | ExprKind::Field { .. } => match self.res.get(&e.id) {
                Some(Res::Def(d)) => match self.def(*d).kind {
                    DefKind::Const { .. } => {
                        let c = self.const_decl(*d);
                        // Not checked yet: its value can still change.
                        let done = self.const_tys.contains_key(d);
                        let id = done.then_some(ConstId::Global(*d));
                        self.const_val(id, &c.value, &HashMap::new(), depth + 1)
                    }
                    _ => Err(CErr::Unknown),
                },
                Some(Res::Local(id)) => match env.get(id) {
                    Some(v) => Ok(v.clone()),
                    None => Err(CErr::Unknown),
                },
                Some(Res::LocalConst(id)) => match self.local_consts.get(id) {
                    Some(x) => {
                        let id = env.is_empty().then_some(ConstId::Local(*id));
                        self.const_val(id, x, env, depth + 1)
                    }
                    None => Err(CErr::Unknown),
                },
                Some(Res::Builtin("math.pi")) => Ok(CVal::Float(std::f64::consts::PI)),
                Some(Res::Builtin("math.e")) => Ok(CVal::Float(std::f64::consts::E)),
                _ => {
                    if let ExprKind::Field { base, name } = &e.kind {
                        if let Ok(i) = name.name.parse::<usize>() {
                            if let CVal::Tuple(vs) = ev(base)? {
                                return vs.get(i).cloned().ok_or(CErr::Unknown);
                            }
                        }
                    }
                    Err(CErr::Unknown)
                }
            },
            ExprKind::Unary { op, expr } => {
                if let (UnOp::Neg, ExprKind::Int(v)) = (op, &expr.kind) {
                    if self
                        .expr_ty
                        .get(&e.id)
                        .is_some_and(|t| self.types.is_float(*t))
                    {
                        return Ok(CVal::Float(-(*v as f64)));
                    }
                    if *v > i128::MAX as u128 {
                        return Err(CErr::Overflow(
                            e.span,
                            "integer literal is too large".into(),
                        ));
                    }
                    return self.check_int(e, -(*v as i128));
                }
                match (op, ev(expr)?) {
                    (UnOp::Neg, CVal::Int(v)) => self.check_int(e, -v),
                    (UnOp::Neg, CVal::Float(v)) => Ok(CVal::Float(-v)),
                    (UnOp::Neg, CVal::Dur(v)) => Ok(CVal::Dur(v.wrapping_neg())),
                    (UnOp::Not, CVal::Bool(b)) => Ok(CVal::Bool(!b)),
                    (UnOp::BitNot, CVal::Int(v)) => {
                        let k = self.int_kind_of(e);
                        if k.signed() {
                            Ok(CVal::Int(!v))
                        } else {
                            Ok(CVal::Int(k.max() & !v))
                        }
                    }
                    _ => Err(CErr::Unknown),
                }
            }
            ExprKind::Binary { op, lhs, rhs } => {
                let a = ev(lhs)?;
                if matches!(op, BinOp::And | BinOp::Or) {
                    if let CVal::Bool(x) = a {
                        if (*op == BinOp::And && !x) || (*op == BinOp::Or && x) {
                            return Ok(CVal::Bool(x));
                        }
                        return ev(rhs);
                    }
                    return Err(CErr::Unknown);
                }
                let b = ev(rhs)?;
                self.const_binary(e, *op, a, b, rhs.span)
            }
            ExprKind::Range {
                lo: Some(lo),
                hi: Some(hi),
                inclusive,
            } => match (ev(lo)?, ev(hi)?) {
                (CVal::Int(a), CVal::Int(b)) => Ok(CVal::Range(a, b, *inclusive)),
                _ => Err(CErr::Unknown),
            },
            ExprKind::Tuple(vs) => Ok(CVal::Tuple(
                vs.iter().map(|v| ev(&v.expr)).collect::<Result<_, _>>()?,
            )),
            ExprKind::List(vs) => Ok(CVal::List(
                vs.iter().map(|v| ev(&v.expr)).collect::<Result<_, _>>()?,
            )),
            ExprKind::Map(kvs) => {
                for (k, v) in kvs {
                    ev(k)?;
                    ev(&v.expr)?;
                }
                Ok(CVal::Other)
            }
            ExprKind::Call { callee, args } => {
                if let (Called::Member { base, name }, Some(CallKind::Dyn(_))) =
                    (callee.called(), self.calls.get(&e.id).map(|c| &c.kind))
                {
                    let recv = ev(base)?;
                    let argv = args
                        .iter()
                        .map(|a| ev(&a.value.expr))
                        .collect::<Result<Vec<_>, _>>()?;
                    return const_method(recv, &name.name, &argv).ok_or(CErr::Unknown);
                }
                let mut last = CVal::Other;
                for a in args {
                    last = ev(&a.value.expr)?;
                }
                match self.calls.get(&e.id).map(|c| &c.kind) {
                    Some(CallKind::RefinedNew(_)) => Ok(last),
                    Some(CallKind::Fn(d)) => {
                        let l = lang_name(&self.fn_decl(*d).annotations, self.is_lib(*d));
                        let t = self.lend.call_subs.get(&e.id).and_then(|s| s.first());
                        let size = t.and_then(|t| self.fixed_layout(t.1));
                        match (l.as_deref(), size) {
                            (Some("mem.size_of"), Some(x)) => Ok(CVal::Int(x.0)),
                            (Some("mem.align_of"), Some(x)) => Ok(CVal::Int(x.1)),
                            (Some("mem.size_of" | "mem.align_of"), None) => Err(CErr::Unknown),
                            _ => Ok(CVal::Other),
                        }
                    }
                    _ => Ok(CVal::Other),
                }
            }
            ExprKind::Block(b) if b.stmts.len() == 1 => match &b.stmts[0].kind {
                StmtKind::Expr(x) => ev(x),
                _ => Err(CErr::Unknown),
            },
            _ => Err(CErr::Unknown),
        }
    }

    /// Evaluates the constant with expression `e`, at nesting level `depth`.
    fn const_val(
        &self,
        id: Option<ConstId>,
        e: &Expr,
        env: &HashMap<NodeId, CVal>,
        depth: usize,
    ) -> Result<CVal, CErr> {
        let Some(id) = id else {
            return self.const_eval(e, env, depth);
        };
        let deepest = &self.const_vals.deepest;
        let handing = self.const_vals.handing.get();
        if let Some((v, height)) = self.const_vals.of.borrow().get(&id) {
            if depth + height > DEPTH && !handing {
                return Err(CErr::Unknown);
            }
            deepest.set(deepest.get().max(depth + height));
            return Ok(v.clone());
        }
        if handing
            && self
                .const_vals
                .failed
                .borrow()
                .get(&id)
                .is_some_and(|d| *d <= depth)
        {
            return Err(CErr::Unknown);
        }
        let before = deepest.replace(depth);
        let v = self.const_eval(e, env, depth);
        let height = deepest.get() - depth.min(deepest.get());
        deepest.set(deepest.get().max(before));
        if handing && v.is_err() {
            let mut failed = self.const_vals.failed.borrow_mut();
            let d = failed.entry(id).or_insert(depth);
            *d = (*d).min(depth);
        }
        let v = v?;
        let mut vals = self.const_vals.of.borrow_mut();
        vals.insert(id, (v.clone(), height));
        Ok(v)
    }

    fn const_binary(
        &self,
        e: &Expr,
        op: BinOp,
        a: CVal,
        b: CVal,
        rspan: Span,
    ) -> Result<CVal, CErr> {
        use BinOp::*;
        use CVal as C;
        let large = || CErr::Overflow(e.span, "the result overflows".into());
        Ok(match (op, a, b) {
            (Eq | Ne | In | NotIn, x, y) if !x.sure() || !y.sure() => return Err(CErr::Unknown),
            (Eq, x, y) => C::Bool(x == y),
            (Ne, x, y) => C::Bool(x != y),
            (Add, C::Int(x), C::Int(y)) => return self.check_int(e, x + y),
            (Sub, C::Int(x), C::Int(y)) => return self.check_int(e, x - y),
            (Mul, C::Int(x), C::Int(y)) => match x.checked_mul(y) {
                Some(v) => return self.check_int(e, v),
                None => return Err(CErr::Overflow(e.span, "the result overflows".into())),
            },
            (Div | Rem, C::Int(_), C::Int(0)) => return Err(CErr::DivZero(rspan)),
            (Div, C::Int(x), C::Int(y)) => return self.check_int(e, x / y),
            (Rem, C::Int(x), C::Int(y)) => return self.check_int(e, x % y),
            (BitAnd, C::Int(x), C::Int(y)) => C::Int(x & y),
            (BitOr, C::Int(x), C::Int(y)) => C::Int(x | y),
            (BitXor, C::Int(x), C::Int(y)) => C::Int(x ^ y),
            (Shl, C::Int(x), C::Int(y)) => {
                let k = self.int_kind_of(e);
                if y < 0 || y >= k.bits() as i128 {
                    return Err(CErr::Overflow(
                        e.span,
                        format!("shift by {y} is out of range"),
                    ));
                }
                return self.check_int(e, x << y);
            }
            (Shr, C::Int(x), C::Int(y)) => {
                let k = self.int_kind_of(e);
                if y < 0 || y >= k.bits() as i128 {
                    return Err(CErr::Overflow(
                        e.span,
                        format!("shift by {y} is out of range"),
                    ));
                }
                C::Int(x >> y)
            }
            (Lt, C::Int(x), C::Int(y)) => C::Bool(x < y),
            (Le, C::Int(x), C::Int(y)) => C::Bool(x <= y),
            (Gt, C::Int(x), C::Int(y)) => C::Bool(x > y),
            (Ge, C::Int(x), C::Int(y)) => C::Bool(x >= y),
            (Add, C::Float(x), C::Float(y)) => C::Float(x + y),
            (Sub, C::Float(x), C::Float(y)) => C::Float(x - y),
            (Mul, C::Float(x), C::Float(y)) => C::Float(x * y),
            (Div, C::Float(x), C::Float(y)) => C::Float(x / y),
            (Rem, C::Float(x), C::Float(y)) => C::Float(x % y),
            (Lt, C::Float(x), C::Float(y)) => C::Bool(x < y),
            (Le, C::Float(x), C::Float(y)) => C::Bool(x <= y),
            (Gt, C::Float(x), C::Float(y)) => C::Bool(x > y),
            (Ge, C::Float(x), C::Float(y)) => C::Bool(x >= y),
            (Add, C::Str(x), C::Str(y)) => {
                work((x.len() + y.len()) / TEXT_PER_STEP, &limits::CONSTS);
                C::Str([&*x, &*y].concat().into())
            }
            (Lt, C::Str(x), C::Str(y)) => C::Bool(x < y),
            (Le, C::Str(x), C::Str(y)) => C::Bool(x <= y),
            (Gt, C::Str(x), C::Str(y)) => C::Bool(x > y),
            (Ge, C::Str(x), C::Str(y)) => C::Bool(x >= y),
            (Lt, C::Char(x), C::Char(y)) => C::Bool(x < y),
            (Le, C::Char(x), C::Char(y)) => C::Bool(x <= y),
            (Gt, C::Char(x), C::Char(y)) => C::Bool(x > y),
            (Ge, C::Char(x), C::Char(y)) => C::Bool(x >= y),
            (Add, C::Dur(x), C::Dur(y)) => C::Dur(
                x.checked_add(y)
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(large)?,
            ),
            (Sub, C::Dur(x), C::Dur(y)) => C::Dur(
                x.checked_sub(y)
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(large)?,
            ),
            (Mul, C::Dur(x), C::Int(y)) => C::Dur(
                x.checked_mul(y)
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(large)?,
            ),
            (Div, C::Dur(_), C::Int(0)) => return Err(CErr::DivZero(rspan)),
            (Div, C::Dur(x), C::Int(y)) => C::Dur(x / y),
            (Div, C::Dur(_), C::Dur(0)) => return Err(CErr::DivZero(rspan)),
            (Div, C::Dur(x), C::Dur(y)) => C::Int(x / y),
            (Add, C::Size(x), C::Size(y)) => C::Size(
                x.checked_add(y)
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(large)?,
            ),
            (Sub, C::Size(x), C::Size(y)) => C::Size(
                x.checked_sub(y)
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(large)?,
            ),
            (Mul, C::Size(x), C::Int(y)) => C::Size(
                x.checked_mul(y)
                    .filter(|v| i64::try_from(*v).is_ok())
                    .ok_or_else(large)?,
            ),
            (Div, C::Size(_), C::Int(0)) => return Err(CErr::DivZero(rspan)),
            (Div, C::Size(x), C::Int(y)) => C::Size(x / y),
            (Div, C::Size(_), C::Size(0)) => return Err(CErr::DivZero(rspan)),
            (Div, C::Size(x), C::Size(y)) => C::Int(x / y),
            (Lt, C::Dur(x), C::Dur(y)) | (Lt, C::Size(x), C::Size(y)) => C::Bool(x < y),
            (Le, C::Dur(x), C::Dur(y)) | (Le, C::Size(x), C::Size(y)) => C::Bool(x <= y),
            (Gt, C::Dur(x), C::Dur(y)) | (Gt, C::Size(x), C::Size(y)) => C::Bool(x > y),
            (Ge, C::Dur(x), C::Dur(y)) | (Ge, C::Size(x), C::Size(y)) => C::Bool(x >= y),
            (In, C::Int(x), C::Range(lo, hi, inc)) => {
                C::Bool(x >= lo && (if inc { x <= hi } else { x < hi }))
            }
            (NotIn, C::Int(x), C::Range(lo, hi, inc)) => {
                C::Bool(!(x >= lo && (if inc { x <= hi } else { x < hi })))
            }
            (In, x, C::List(vs)) => C::Bool(vs.contains(&x)),
            (NotIn, x, C::List(vs)) => C::Bool(!vs.contains(&x)),
            (In | NotIn, C::Str(x), C::Str(y)) => {
                work(y.len() / TEXT_PER_STEP, &limits::CONSTS);
                C::Bool(y.contains(&*x) == (op == In))
            }
            _ => return Err(CErr::Unknown),
        })
    }

    /// Reports an evaluation error (E0801, E0802).
    pub fn report_cerr(&mut self, r: CErr) {
        match r {
            CErr::DivZero(s) => self.err("E0801", s, "division by zero in a constant expression"),
            CErr::Overflow(s, m) => self.err("E0802", s, m),
            CErr::Unknown => {}
        }
    }

    /// Checks a constant converted to the refined type `rd` against its `where`
    /// (E0803). With `proved`, there's no runtime check to fall back on, so we also
    /// reject anything we can't decide here, including base types whose values the
    /// evaluator doesn't model exactly (`f32`, records, lists, ...).
    pub fn const_where_check(&mut self, e: &'a Expr, rd: DefId, proved: bool) {
        let decl = self.type_decl(rd);
        let TypeBody::Alias {
            where_clause: Some(w),
            ..
        } = &decl.body
        else {
            return;
        };
        let unknown = |me: &mut Self| {
            if proved {
                let name = me.def(rd).name.clone();
                me.err_help(
                    "E0803",
                    e.span,
                    format!("the condition of `{name}` cannot be checked for this constant when compiling"),
                    format!("convert with `{name}(...)`, which checks it when the program runs"),
                );
            }
        };
        // We compute `f32` as `f64`.
        let exact = self.refined_base(rd).is_some_and(|b| !self.has_f32(b));
        if !exact {
            unknown(self);
            return;
        }
        let v = match self.const_eval(e, &HashMap::new(), 0) {
            Ok(v) => v,
            Err(CErr::Unknown) => {
                unknown(self);
                return;
            }
            Err(r) => {
                self.report_cerr(r);
                return;
            }
        };
        if !self.where_ready.contains(&w.id) {
            self.check_type_where(rd);
        }
        let ok = self.eval_where(w, v.clone(), &HashMap::new());
        if ok.is_none() {
            unknown(self);
            return;
        }
        if ok == Some(false) {
            let name = self.def(rd).name.clone();
            let cond = self.sm.snippet(w.span).to_string();
            self.err(
                "E0803",
                e.span,
                format!("the constant {} violates `{name}`: {cond}", cval_str(&v)),
            );
        }
    }

    fn has_f32(&self, t: TyId) -> bool {
        work(1, &limits::CONSTS);
        match self.ty(self.decay(t)) {
            Ty::F32 => true,
            Ty::Tuple(ts) => ts.iter().any(|t| self.has_f32(*t)),
            Ty::List(a) | Ty::Opt(a) | Ty::Array(a, _) | Ty::Set(a) | Ty::Range(a) => {
                self.has_f32(a)
            }
            Ty::Map(a, b) | Ty::Res(a, b) => self.has_f32(a) || self.has_f32(b),
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
            | Ty::F64
            | Ty::Int(_)
            | Ty::Seq(..)
            | Ty::Lend(..)
            | Ty::Fn(..)
            | Ty::CFn(..)
            | Ty::Adt(..)
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Raw(_)
            | Ty::Val(_)
            | Ty::Poly(_) => false,
        }
    }

    /// Evaluates a `where` condition for the value `v` at compile time. Returns `None`
    /// if it can't be decided.
    pub fn eval_where(&self, w: &Expr, v: CVal, extra: &HashMap<NodeId, CVal>) -> Option<bool> {
        work(extra.len(), &limits::CONSTS);
        let mut env = extra.clone();
        env.insert(w.id, v.clone());
        let r = self.const_eval(w, &env, 0).ok()?;
        match r {
            CVal::Bool(b) => Some(b),
            CVal::Range(lo, hi, inc) => match v {
                CVal::Int(x) => Some(x >= lo && if inc { x <= hi } else { x < hi }),
                _ => None,
            },
            _ => None,
        }
    }

    // ------------------------------------------------------------ const items

    /// Type of a top-level constant. Checks it on first use (spec §24, E0804).
    pub fn const_type(&mut self, d: DefId, use_span: Span) -> TyId {
        if let Some(t) = self.const_tys.get(&d) {
            return *t;
        }
        let outer = limits::at(self.def(d).span);
        let t = self.find_const_type(d, use_span);
        limits::at(outer);
        t
    }

    fn find_const_type(&mut self, d: DefId, use_span: Span) -> TyId {
        if self.const_busy.contains(&d) {
            let name = self.def(d).name.clone();
            self.err(
                "E0804",
                use_span,
                format!("constant `{name}` depends on itself"),
            );
            self.const_tys.insert(d, ERROR);
            return ERROR;
        }
        self.const_busy.insert(d);
        let c = self.const_decl(d);
        let module = self.def(d).module;
        let t = self.with_fresh_cx(module, |s| {
            s.cur_type = None;
            s.in_iface = false;
            s.push_scope();
            let t = match &c.ty {
                Some(te) => {
                    let t = s.resolve_ty(te, false);
                    s.check_expr(&c.value, Want::As(t, true));
                    t
                }
                None => s.check_expr(&c.value, Want::Hint(None)),
            };
            s.pop_scope();
            t
        });
        self.const_busy.remove(&d);
        if self.const_tys.get(&d) == Some(&ERROR) {
            return ERROR;
        }
        self.const_tys.insert(d, t);
        if !self.is_const_expr(&c.value) {
            self.err_help(
                "E0420",
                c.value.span,
                "the value of a `const` must be a constant expression",
                "use `fix` for values computed at run time",
            );
        } else if let Err(r) = self.const_eval(&c.value, &HashMap::new(), 0) {
            self.report_cerr(r);
        }
        t
    }

    /// Declared type of a `static` (spec §25.2).
    pub fn static_type(&mut self, d: DefId) -> TyId {
        if let Some(t) = self.const_tys.get(&d) {
            return *t;
        }
        let c = self.static_decl(d);
        let module = self.def(d).module;
        let t = self.with_fresh_cx(module, |s| {
            s.cur_type = None;
            s.in_iface = false;
            s.resolve_ty(&c.ty, false)
        });
        self.const_tys.insert(d, t);
        t
    }

    /// Checks every `static` (spec §25.2): no views in its type (E0727, spec §19),
    /// `Send` unless it's a `static var` (E0436), and a constant value (E0420).
    pub fn check_statics(&mut self) {
        for i in 0..self.defs.len() {
            limits::at(self.defs[i].span);
            if !matches!(self.defs[i].kind, DefKind::Static { .. }) {
                continue;
            }
            let d = DefId(i as u32);
            let t = self.static_type(d);
            let c = self.static_decl(d);
            let module = self.def(d).module;
            self.with_fresh_cx(module, |s| {
                s.cur_type = None;
                s.in_iface = false;
                s.push_scope();
                s.check_expr(&c.value, Want::As(t, true));
                s.pop_scope();
            });
            if self.is_err(t) {
                continue;
            }
            // Views only exist in local values, whatever contains them (spec §19), but a
            // `static` lives as long as the program. ZIR repeats this check on the concrete
            // types (`zex_zir/src/views.rs`).
            if let Some(v) = self.view_part(t) {
                let name = self.def(d).name.clone();
                self.err_help(
                    "E0727",
                    c.ty.span,
                    format!(
                        "{} is a view type: the static `{name}` cannot hold it",
                        self.tn(v)
                    ),
                    "a view is only in a local value (§19); keep what it borrows from instead",
                );
                continue;
            }
            if let Some(bad) = self.not_send(t).filter(|_| !c.is_var) {
                let why = self.send_why(t, bad);
                self.err_help(
                    "E0436",
                    c.ty.span,
                    format!("a `static` must have a `Send` type: {why}"),
                    "a `static` can be reached from every task (§25.2, §31.1)",
                );
                continue;
            }
            self.in_static = true;
            let known = self.is_const_expr(&c.value);
            self.in_static = false;
            if !known {
                self.err_help(
                    "E0420",
                    c.value.span,
                    "the value of a `static` must be a constant expression",
                    "a `static` is set up before the program starts",
                );
            } else if let Err(r) = self.const_eval(&c.value, &HashMap::new(), 0) {
                self.report_cerr(r);
            }
        }
    }

    /// Checks every top-level constant.
    pub fn check_consts(&mut self) {
        for i in 0..self.defs.len() {
            if matches!(self.defs[i].kind, DefKind::Const { .. }) {
                let d = DefId(i as u32);
                let sp = self.def(d).span;
                self.const_type(d, sp);
            }
        }
    }
}

/// Formats a constant for a message, cutting it off if it's long.
pub fn cval_str(v: &CVal) -> String {
    let mut out = String::new();
    cval_to(v, &mut out);
    out
}

fn cval_to(v: &CVal, out: &mut String) {
    if out.len() > limits::SHOWN_TEXT {
        return;
    }
    let all = |vs: &[CVal], out: &mut String| {
        for (i, v) in vs.iter().enumerate() {
            if out.len() > limits::SHOWN_TEXT {
                break;
            }
            out.push_str(if i > 0 { ", " } else { "" });
            cval_to(v, out);
        }
    };
    match v {
        CVal::Int(i) => out.push_str(&i.to_string()),
        CVal::Float(f) => out.push_str(&f.to_string()),
        CVal::Bool(b) => out.push_str(&b.to_string()),
        CVal::Char(c) => out.push_str(&format!("'{c}'")),
        CVal::Str(s) => {
            let shown: String = s.chars().take(limits::SHOWN_TEXT).collect();
            out.push_str(&format!("{shown:?}"));
        }
        CVal::Dur(d) => out.push_str(&format!("{d}ns")),
        CVal::Size(s) => out.push_str(&format!("{s}b")),
        CVal::None => out.push_str("none"),
        CVal::Tuple(vs) => {
            out.push('(');
            all(vs, out);
            out.push(')');
        }
        CVal::List(vs) => {
            out.push('[');
            all(vs, out);
            out.push(']');
        }
        CVal::Range(a, b, inc) => {
            out.push_str(&format!("{a}{}{b}", if *inc { "..=" } else { ".." }));
        }
        CVal::Other => out.push_str("value"),
    }
}

/// Read-only methods of built-in types that a `where` can call on constants.
fn const_method(recv: CVal, name: &str, args: &[CVal]) -> Option<CVal> {
    use CVal as C;
    Some(match (recv, name, args) {
        (C::Str(s), "len", []) => C::Int(s.len() as i128),
        (C::Str(s), "is_empty", []) => C::Bool(s.is_empty()),
        (C::Str(s), "contains", [C::Str(x)]) => {
            work(s.len() / TEXT_PER_STEP, &limits::CONSTS);
            C::Bool(s.contains(&**x))
        }
        (C::Str(s), "starts_with", [C::Str(x)]) => C::Bool(s.starts_with(&**x)),
        (C::Str(s), "ends_with", [C::Str(x)]) => C::Bool(s.ends_with(&**x)),
        (C::List(v), "len", []) => C::Int(v.len() as i128),
        (C::List(v), "is_empty", []) => C::Bool(v.is_empty()),
        (C::List(v), "contains", [x]) if x.sure() && v.iter().all(CVal::sure) => {
            C::Bool(v.contains(x))
        }
        // `abs` of the smallest integer depends on its type.
        (C::Int(x), "abs", []) if x > i64::MIN as i128 && x <= i64::MAX as i128 => C::Int(x.abs()),
        _ => return None,
    })
}

/// Constants the compiler can substitute for their expressions, because the value
/// is fully known and exactly what the program would compute.
#[derive(Default)]
pub struct KnownConsts {
    pub globals: HashMap<DefId, CVal>,
    pub locals: HashMap<NodeId, CVal>,
    /// For expressions inside the values of `static`s.
    pub nodes: HashMap<NodeId, CVal>,
}

impl<'a> Checker<'a> {
    /// Constant values for the lowering. Without them, a constant's expression would be
    /// lowered again at every use, along with the constants inside it, and the code
    /// would grow exponentially.
    pub fn known_consts(&self, bytes: u64) -> KnownConsts {
        let none = HashMap::new();
        // In source order, so most constants find what they're made of
        // already evaluated.
        let mut ids: Vec<(ConstId, &Expr)> = Vec::new();
        for (i, def) in self.defs.iter().enumerate() {
            let d = DefId(i as u32);
            let checked = self.const_tys.get(&d).is_some_and(|t| !self.is_err(*t));
            if matches!(def.kind, DefKind::Const { .. }) && checked {
                ids.push((ConstId::Global(d), &self.const_decl(d).value));
            }
        }
        let mut locals: Vec<_> = self.local_consts.iter().map(|(i, e)| (*i, *e)).collect();
        locals.sort_by_key(|x| x.0 .0);
        ids.extend(locals.into_iter().map(|(i, e)| (ConstId::Local(i), e)));
        let mut vals: HashMap<ConstId, CVal> = HashMap::new();
        self.const_vals.handing.set(true);
        // Each pass finds constants at most `DEPTH` steps away from known ones. If finding
        // one is too much work, it stays unknown.
        let _ = limits::within(limits::CHECK, bytes, || loop {
            self.const_vals.failed.borrow_mut().clear();
            let before = vals.len();
            for (id, e) in &ids {
                if vals.contains_key(id) {
                    continue;
                }
                if let Ok(v) = self.const_val(Some(*id), e, &none, 0) {
                    vals.insert(*id, v);
                }
            }
            if vals.len() == before {
                break;
            }
        });
        self.const_vals.handing.set(false);
        let mut k = KnownConsts::default();
        let mut exact = HashMap::new();
        let _ = limits::within(limits::CHECK, bytes, || {
            let mut seen = HashSet::new();
            for (i, def) in self.defs.iter().enumerate() {
                let d = DefId(i as u32);
                if matches!(def.kind, DefKind::Static { .. }) {
                    let v = &self.static_decl(d).value;
                    self.known_parts(v, &mut exact, &mut seen, &mut k.nodes);
                }
            }
            for (id, e) in &ids {
                let Some(v) = vals.remove(id) else { continue };
                if !v.sure() || !self.as_at_run(e, &mut exact) {
                    continue;
                }
                match id {
                    ConstId::Global(d) => k.globals.insert(*d, v),
                    ConstId::Local(l) => k.locals.insert(*l, v),
                };
            }
        });
        k
    }

    /// Collects the values of computed parts of `e`, which is the value of a `static`
    /// or a part of one, going down into the constants and field defaults it uses.
    /// Plain literals aren't recorded.
    fn known_parts(
        &self,
        e: &Expr,
        exact: &mut HashMap<ConstId, bool>,
        seen: &mut HashSet<NodeId>,
        out: &mut HashMap<NodeId, CVal>,
    ) {
        work(1, &limits::CONSTS);
        if !seen.insert(e.id) {
            return;
        }
        match &e.kind {
            ExprKind::Tuple(vs) | ExprKind::List(vs) => {
                for v in vs {
                    self.known_parts(&v.expr, exact, seen, out);
                }
            }
            ExprKind::RepeatList { elem, .. } => self.known_parts(elem, exact, seen, out),
            ExprKind::Call { args, .. } => {
                for a in args {
                    self.known_parts(&a.value.expr, exact, seen, out);
                }
                let Some(info) = self.calls.get(&e.id) else {
                    return;
                };
                let fields: Vec<&Field> = match info.kind {
                    CallKind::Ctor(d) => self.record_fields(d),
                    CallKind::VariantCtor(v) => {
                        self.variant_decl(v).fields.iter().flatten().collect()
                    }
                    _ => return,
                };
                for f in fields {
                    if info
                        .args
                        .iter()
                        .any(|a| matches!(a, ArgSrc::Default(id) if *id == f.id))
                    {
                        if let Some(x) = &f.default {
                            self.known_parts(x, exact, seen, out);
                        }
                    }
                }
            }
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } if matches!(expr.kind, ExprKind::Int(_) | ExprKind::Float(_)) => {}
            ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Block(_)
            | ExprKind::Str(_)
            | ExprKind::Name(_)
            | ExprKind::Field { .. } => {
                if let ExprKind::Str(ps) = &e.kind {
                    if ps.iter().all(|p| matches!(p, StrPart::Text(_))) {
                        return;
                    }
                }
                let v = self.const_eval(e, &HashMap::new(), 0);
                if let Some(v) = v.ok().filter(CVal::sure) {
                    if self.as_at_run(e, exact) {
                        out.insert(e.id, v);
                    }
                    return;
                }
                if let Some(Res::Def(d)) = self.res.get(&e.id) {
                    if matches!(self.def(*d).kind, DefKind::Const { .. }) {
                        self.known_parts(&self.const_decl(*d).value, exact, seen, out);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether we compute the same value as the program will at run time. That's not
    /// the case for `f32`, which we compute as `f64`, or for the size of a type, which
    /// is up to the C compiler.
    fn as_at_run(&self, e: &Expr, memo: &mut HashMap<ConstId, bool>) -> bool {
        work(1, &limits::CONSTS);
        let ty_ok = |id: NodeId| match self.expr_ty.get(&id) {
            Some(t) => !self.has_f32(*t),
            None => false,
        };
        if !ty_ok(e.id) || self.raw_tys.get(&e.id).is_some_and(|t| self.has_f32(*t)) {
            return false;
        }
        let mut go = |x: &Expr| self.as_at_run(x, memo);
        match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None => true,
            ExprKind::Str(parts) => parts.iter().all(|p| match p {
                StrPart::Text(_) => true,
                StrPart::Interp { expr, format, .. } => format.is_none() && go(expr),
            }),
            ExprKind::Name(_) | ExprKind::Field { .. } => {
                let (id, x) = match self.res.get(&e.id) {
                    Some(Res::Def(d)) if matches!(self.def(*d).kind, DefKind::Const { .. }) => {
                        (ConstId::Global(*d), &self.const_decl(*d).value)
                    }
                    Some(Res::LocalConst(l)) => match self.local_consts.get(l) {
                        Some(x) => (ConstId::Local(*l), *x),
                        None => return false,
                    },
                    Some(Res::Builtin("math.pi" | "math.e")) => return true,
                    _ => {
                        return match &e.kind {
                            ExprKind::Field { base, .. } => go(base),
                            _ => false,
                        };
                    }
                };
                if let Some(b) = memo.get(&id) {
                    return *b;
                }
                // Covers cycles: a constant that depends on itself has no value anyway.
                memo.insert(id, false);
                let b = self.as_at_run(x, memo);
                memo.insert(id, b);
                b
            }
            ExprKind::Unary { expr, .. } => go(expr),
            ExprKind::Binary { lhs, rhs, .. } => go(lhs) && go(rhs),
            ExprKind::Range {
                lo: Some(lo),
                hi: Some(hi),
                ..
            } => go(lo) && go(hi),
            ExprKind::Tuple(vs) | ExprKind::List(vs) => vs.iter().all(|v| go(&v.expr)),
            ExprKind::Block(b) if b.stmts.len() == 1 => match &b.stmts[0].kind {
                StmtKind::Expr(x) => go(x),
                _ => false,
            },
            _ => false,
        }
    }
}
