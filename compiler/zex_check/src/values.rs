//! Value parameters and fixed array lengths (spec §24): compile-time values as type
//! arguments, normalized to `Ty::Val`, `Ty::Param` or `Ty::Poly`.

use std::collections::{HashMap, HashSet};

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::Span;

use crate::checker::*;
use crate::consteval::CVal;
use crate::program::*;
use crate::types::*;

const VALUE_HELP: &str =
    "a value argument is a literal, a `const` name, a value parameter, or `+ - *` on them";

impl<'a> Checker<'a> {
    /// Whether `id` is a value parameter (`const N: T`).
    pub fn is_value_param(&self, id: NodeId) -> bool {
        self.lend.value_params.contains_key(&id)
    }

    /// Whether a type argument is a value, i.e. belongs to a value parameter.
    pub fn is_value_ty(&self, t: TyId) -> bool {
        match self.ty(t) {
            Ty::Val(_) | Ty::Poly(_) => true,
            Ty::Param(p) => self.is_value_param(p),
            _ => false,
        }
    }

    /// The declared type of a value parameter: an integer type, `bool`, `char`, or a
    /// fixed array of those (spec §24.2, E0433).
    pub fn value_param_ty(&mut self, g: &'a GenericParam) -> TyId {
        let Some(te) = &g.const_ty else {
            self.err_help(
                "E0433",
                g.name.span,
                format!("value parameter `{}` needs a type", g.name.name),
                "write `const N: usize`",
            );
            return ERROR;
        };
        let t = self.resolve_ty(te, false);
        if !self.value_kind_ok(t) {
            self.err(
                "E0433",
                te.span,
                format!(
                    "{} cannot be the type of a value parameter: use an integer type, `bool`, `char`, or a fixed array of those",
                    self.tn(t)
                ),
            );
            return ERROR;
        }
        t
    }

    fn value_kind_ok(&self, t: TyId) -> bool {
        match self.ty(t) {
            Ty::Int(_) | Ty::Bool | Ty::Char | Ty::Error => true,
            Ty::Array(a, _) => self.value_kind_ok(a),
            _ => false,
        }
    }

    /// A value argument written as an expression (`3`, `N + 1`, `SIZE`).
    pub fn value_arg(&mut self, e: &'a Expr) -> TyId {
        match self.value_of(e) {
            Some(t) => t,
            None => {
                self.err_help(
                    "E0433",
                    e.span,
                    format!(
                        "`{}` is not a constant value argument",
                        self.sm.snippet(e.span)
                    ),
                    VALUE_HELP,
                );
                ERROR
            }
        }
    }

    fn value_of(&mut self, e: &'a Expr) -> Option<TyId> {
        match &e.kind {
            ExprKind::Int(v) => {
                let v = i128::try_from(*v).ok()?;
                Some(self.types.val_int(v))
            }
            ExprKind::Bool(b) => Some(self.types.intern(Ty::Val(CV::Bool(*b)))),
            ExprKind::Char(c) => Some(self.types.intern(Ty::Val(CV::Char(*c)))),
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } => {
                let t = self.value_of(expr)?;
                let p = self.types.as_poly(t)?;
                let m = poly_mul(&p, &PolyMap::from([(Vec::new(), -1)]));
                Some(self.types.poly(m))
            }
            ExprKind::Binary { op, lhs, rhs }
                if matches!(op, BinOp::Add | BinOp::Sub | BinOp::Mul) =>
            {
                let a = self.value_of(lhs)?;
                let b = self.value_of(rhs)?;
                let pa = self.types.as_poly(a)?;
                let pb = self.types.as_poly(b)?;
                let m = match op {
                    BinOp::Mul => poly_mul(&pa, &pb),
                    _ => {
                        let sign = if *op == BinOp::Sub { -1 } else { 1 };
                        let mut m = pa;
                        poly_add(&mut m, pb, sign);
                        m
                    }
                };
                Some(self.types.poly(m))
            }
            ExprKind::Name(id) => self.value_name(&id.name, e.span),
            ExprKind::List(vs) => {
                let mut out = Vec::new();
                for v in vs {
                    if v.mode != UseMode::Plain {
                        return None;
                    }
                    let t = self.value_of(&v.expr)?;
                    match self.ty(t) {
                        Ty::Val(c) => out.push(c),
                        _ => return None,
                    }
                }
                Some(self.types.intern(Ty::Val(CV::Arr(out))))
            }
            _ => None,
        }
    }

    /// A name used as a value argument: a value parameter or a global `const`.
    pub fn value_name(&mut self, name: &str, span: Span) -> Option<TyId> {
        limits::scan(self.gen_scope.len());
        if let Some((_, id)) = self.gen_scope.iter().rev().find(|(n, _)| n == name) {
            let id = *id;
            return self
                .is_value_param(id)
                .then(|| self.types.intern(Ty::Param(id)));
        }
        // A local name hides a global one, and types can't refer to locals.
        if self.lookup_local(name).is_some() {
            self.err_help(
                "E0433",
                span,
                format!("`{name}` is a name of this function, which a type cannot use"),
                "declare the constant outside of the function",
            );
            return Some(ERROR);
        }
        let Some(Res::Def(d)) = self.lookup_global(name) else {
            return None;
        };
        if !matches!(self.def(d).kind, DefKind::Const { .. }) {
            return None;
        }
        let c = self.const_decl(d);
        if !self.infos_ready && !self.only_literals(d) {
            self.err_help(
                "E0433",
                span,
                format!("`{name}` is not a constant that a declaration can use"),
                "in the declaration of a type, a value argument is made of literals, of \
                 constants made of literals, and of operators",
            );
            return Some(ERROR);
        }
        self.const_type(d, span);
        let v = self.const_eval(&c.value, &HashMap::new(), 0).ok()?;
        let cv = cval_to_cv(&v)?;
        Some(self.types.intern(Ty::Val(cv)))
    }

    /// Whether the constant `d` comes down to literals. Only then can we evaluate it
    /// before the types are known, no matter in which order things are declared.
    fn only_literals(&self, d: DefId) -> bool {
        let builtin = |t: &TypeExpr| match &t.kind {
            TypeExprKind::Path { segs, args } => {
                let name = segs[0].name.as_str();
                segs.len() == 1 && args.is_empty() && BUILTIN_TYPE_NAMES.contains(&name)
            }
            _ => false,
        };
        let (mut seen, mut consts) = (HashSet::new(), vec![d]);
        while let Some(d) = consts.pop() {
            work(4, &limits::CONSTS);
            if !seen.insert(d) {
                continue;
            }
            let (c, module) = (self.const_decl(d), self.def(d).module);
            let plain = c.ty.as_ref().is_none_or(|t| match &t.kind {
                TypeExprKind::Array { elem, len } => {
                    builtin(elem) && matches!(len.kind, ExprKind::Int(_))
                }
                _ => builtin(t),
            });
            if !plain {
                return false;
            }
            let mut todo = vec![&c.value];
            while let Some(e) = todo.pop() {
                work(1, &limits::CONSTS);
                match &e.kind {
                    ExprKind::Int(_) | ExprKind::Bool(_) | ExprKind::Char(_) => {}
                    ExprKind::Unary { expr, .. } => todo.push(expr),
                    ExprKind::Binary { lhs, rhs, .. } => todo.extend([&**lhs, &**rhs]),
                    ExprKind::List(vs) => todo.extend(vs.iter().map(|v| &v.expr)),
                    ExprKind::Name(n) => match self.mscope[module].get(&n.name) {
                        Some(Res::Def(d)) if matches!(self.def(*d).kind, DefKind::Const { .. }) => {
                            consts.push(*d)
                        }
                        _ => return false,
                    },
                    _ => return false,
                }
            }
        }
        true
    }

    /// Whether a single-segment type argument names a `const` (`Buf<SIZE>`).
    pub fn const_type_arg(&mut self, t: &'a TypeExpr) -> Option<TyId> {
        let TypeExprKind::Path { segs, args } = &t.kind else {
            return None;
        };
        if segs.len() != 1 || !args.is_empty() {
            return None;
        }
        let name = segs[0].name.as_str();
        // A value parameter passed on to another one. Type parameters aren't values.
        if let Some(&(_, id)) = self.gen_scope.iter().rev().find(|(n, _)| n == name) {
            return self
                .is_value_param(id)
                .then(|| self.types.intern(Ty::Param(id)));
        }
        match self.lookup_global(name) {
            Some(Res::Def(d)) if matches!(self.def(d).kind, DefKind::Const { .. }) => {
                Some(self.value_name(name, t.span).unwrap_or(ERROR))
            }
            _ => None,
        }
    }

    /// Checks an argument against a generic parameter. Values go to value parameters,
    /// types to type parameters, and a value has to fit the declared type.
    pub fn generic_arg_ok(&mut self, param: NodeId, is_const: bool, arg: TyId, span: Span) -> bool {
        if self.is_err(arg) {
            return true;
        }
        let pname = self
            .types
            .param_names
            .get(&param)
            .cloned()
            .unwrap_or_default();
        if is_const != self.is_value_ty(arg) {
            let msg = if is_const {
                format!(
                    "`{pname}` is a value parameter: it takes a constant value, found the type {}",
                    self.tn(arg)
                )
            } else {
                format!(
                    "`{pname}` is a type parameter: it takes a type, found the value {}",
                    self.tn(arg)
                )
            };
            self.err("E0433", span, msg);
            return false;
        }
        if !is_const {
            return true;
        }
        let Some(&pt) = self.lend.value_params.get(&param) else {
            return true;
        };
        if self.value_fits(arg, pt) {
            return true;
        }
        self.err(
            "E0433",
            span,
            format!(
                "the value {} does not fit `{pname}`: {}",
                self.tn(arg),
                self.tn(pt)
            ),
        );
        false
    }

    /// Whether a value argument fits the declared type of a value parameter.
    pub fn value_fits(&self, v: TyId, pt: TyId) -> bool {
        if self.is_err(pt) {
            return true;
        }
        match self.ty(v) {
            Ty::Val(c) => self.cv_fits(&c, pt),
            Ty::Param(p) => match self.lend.value_params.get(&p) {
                Some(&q) => q == pt || self.is_err(q),
                None => false,
            },
            // A polynomial is an integer and has the type of its parameters.
            Ty::Poly(_) => self.types.is_int(pt).is_some(),
            _ => false,
        }
    }

    fn cv_fits(&self, c: &CV, pt: TyId) -> bool {
        match (c, self.ty(pt)) {
            (CV::Int(v), Ty::Int(k)) => *v >= k.min() && *v <= k.max(),
            (CV::Bool(_), Ty::Bool) | (CV::Char(_), Ty::Char) => true,
            (CV::Arr(vs), Ty::Array(el, n)) => {
                matches!(self.ty(n), Ty::Val(CV::Int(len)) if len == vs.len() as i128)
                    && vs.iter().all(|x| self.cv_fits(x, el))
            }
            _ => false,
        }
    }

    /// The length of a fixed array, if known (`[T; 4]`).
    pub fn array_len(&self, n: TyId) -> Option<i128> {
        match self.ty(n) {
            Ty::Val(CV::Int(v)) => Some(v),
            _ => None,
        }
    }

    /// Resolves `[T; N]` (spec §24.1). The length is an integer value argument.
    pub fn resolve_array_ty(&mut self, elem: &'a TypeExpr, len: &'a Expr) -> TyId {
        let el = self.resolve_ty(elem, false);
        let n = self.value_arg(len);
        if !self.array_len_ok(n, len.span) {
            return ERROR;
        }
        if self.has_view(el) {
            self.err_help(
                "E0726",
                elem.span,
                format!("a fixed array cannot hold views ({})", self.tn(el)),
                "store owned values",
            );
            return ERROR;
        }
        self.types.intern(Ty::Array(el, n))
    }

    /// Records the value arguments of a call for the interpreter: every value parameter
    /// of the callee and of its owner type, with its argument.
    pub fn record_val_args(&mut self, call: NodeId, sub: &HashMap<NodeId, TyId>) {
        let mut v: Vec<(NodeId, TyId)> = sub
            .iter()
            .filter(|(p, _)| self.is_value_param(**p))
            .map(|(p, t)| (*p, *t))
            .collect();
        if v.is_empty() {
            return;
        }
        v.sort();
        self.lend.val_args.insert(call, v);
    }
}

fn cval_to_cv(v: &CVal) -> Option<CV> {
    limits::work(8, &limits::CONSTS);
    Some(match v {
        CVal::Int(i) => CV::Int(*i),
        CVal::Bool(b) => CV::Bool(*b),
        CVal::Char(c) => CV::Char(*c),
        CVal::List(vs) => CV::Arr(vs.iter().map(cval_to_cv).collect::<Option<_>>()?),
        _ => return None,
    })
}
