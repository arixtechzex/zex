//! Operators on user types: calls to `core.ops` methods (spec §26).

use zex_syntax::ast::*;

use crate::checker::*;
use crate::program::*;
use crate::types::*;

/// `core.ops` interface and method for a binary operator.
pub fn bin_names(op: BinOp) -> Option<(&'static str, &'static str)> {
    Some(match op {
        BinOp::Add => ("Add", "add"),
        BinOp::Sub => ("Sub", "sub"),
        BinOp::Mul => ("Mul", "mul"),
        BinOp::Div => ("Div", "div"),
        BinOp::Rem => ("Rem", "rem"),
        BinOp::BitAnd => ("BitAnd", "bit_and"),
        BinOp::BitOr => ("BitOr", "bit_or"),
        BinOp::BitXor => ("BitXor", "bit_xor"),
        BinOp::Shl => ("Shl", "shl"),
        BinOp::Shr => ("Shr", "shr"),
        _ => return None,
    })
}

/// `core.ops` interface and method for a compound assignment.
pub fn assign_names(op: BinOp) -> Option<(&'static str, &'static str)> {
    Some(match op {
        BinOp::Add => ("AddAssign", "add_assign"),
        BinOp::Sub => ("SubAssign", "sub_assign"),
        BinOp::Mul => ("MulAssign", "mul_assign"),
        BinOp::Div => ("DivAssign", "div_assign"),
        BinOp::Rem => ("RemAssign", "rem_assign"),
        BinOp::BitAnd => ("BitAndAssign", "bit_and_assign"),
        BinOp::BitOr => ("BitOrAssign", "bit_or_assign"),
        BinOp::BitXor => ("BitXorAssign", "bit_xor_assign"),
        BinOp::Shl => ("ShlAssign", "shl_assign"),
        BinOp::Shr => ("ShrAssign", "shr_assign"),
        _ => return None,
    })
}

/// The method an operator calls, with the types of its argument (if
/// any) and its result.
pub struct OpSig {
    pub method: DefId,
    pub arg: Option<TyId>,
    pub ret: TyId,
}

impl<'a> Checker<'a> {
    /// An interface of `core.ops`, provided that some module imports it.
    pub fn core_ops_iface(&self, name: &str) -> Option<DefId> {
        let m = self.mods.iter().position(|m| m.lib_named("core.ops"))?;
        self.mod_defs[m].get(name).copied()
    }

    /// A left operand of this type is a user type: its operators are calls
    /// of `core.ops` methods.
    pub fn user_operand(&self, t: TyId) -> bool {
        matches!(
            self.ty(self.decay(t)),
            Ty::Adt(..) | Ty::Param(_) | Ty::SelfTy
        )
    }

    /// The method of `iface` for a value of type `t`, or `None` if `t` doesn't
    /// implement the interface.
    pub fn op_sig(&mut self, t: TyId, iface: &str, method: &str) -> Option<OpSig> {
        let i = self.core_ops_iface(iface)?;
        let t = self.decay(t);
        let (m, sub) = match self.ty(t) {
            Ty::Adt(d, targs) => {
                let ti = self.type_info.get(&d)?;
                if !ti.impls.contains(&i) {
                    return None;
                }
                let m = *ti.methods.get(method)?;
                let mut sub = self.adt_subst(d, &targs);
                // The type inherits this body from an interface.
                if let DefKind::IfaceMethod { owner, .. } = self.def(m).kind {
                    sub.extend(self.iface_subst(t, owner));
                }
                (m, sub)
            }
            Ty::Param(_) | Ty::SelfTy => {
                if !self.implements(t, i) {
                    return None;
                }
                let info = self.iface_info.get(&i)?;
                let m = info.methods.iter().find(|(n, _)| n == method)?.1;
                (m, self.iface_subst(t, i))
            }
            _ => return None,
        };
        let sig = self.fn_sigs.get(&m)?.clone();
        let arg = sig
            .params
            .first()
            .map(|p| self.types.subst(p.ty, &sub, Some(t)));
        let ret = self.types.subst(sig.ret, &sub, Some(t));
        Some(OpSig {
            method: m,
            arg,
            ret,
        })
    }

    fn op_unsupported(&mut self, e: &Expr, label: String, iface: &str, t: TyId) {
        let help = if self.core_ops_iface(iface).is_some() {
            format!("implement `{iface}` for {}", self.tn(t))
        } else {
            format!(
                "implement `{iface}` for {} (`import core.ops.{{{iface}}}`)",
                self.tn(t)
            )
        };
        self.err_help("E0406", e.span, label, help);
    }

    /// `lhs op rhs` where the left side has a user type (spec §26).
    pub fn user_binop(&mut self, e: &'a Expr, op: BinOp, lt: TyId, rhs: &'a Expr) -> TyId {
        let (iface, method) = bin_names(op).expect("arithmetic operator");
        match self.op_sig(lt, iface, method) {
            Some(sig) => {
                let want = sig.arg.unwrap_or(ERROR);
                self.check_expr(rhs, Want::As(want, false));
                self.note_inserted(method, lt, e.span);
                self.lend.ops.insert(
                    e.id,
                    OpCall {
                        method: method.to_string(),
                        in_place: false,
                        def: sig.method,
                    },
                );
                sig.ret
            }
            None => {
                let rt = self.check_expr(rhs, Want::Hint(None));
                if self.is_err(lt) || self.is_err(rt) {
                    return ERROR;
                }
                let label = format!(
                    "cannot apply `{}` to {} and {}",
                    op.as_str(),
                    self.tn(lt),
                    self.tn(rt)
                );
                self.op_unsupported(e, label, iface, lt);
                ERROR
            }
        }
    }

    /// `-a` and `~a` on a user type (spec §26).
    pub fn user_unop(&mut self, e: &'a Expr, op: UnOp, t: TyId) -> TyId {
        let (iface, method, s) = match op {
            UnOp::Neg => ("Neg", "neg", "-"),
            _ => ("BitNot", "bit_not", "~"),
        };
        match self.op_sig(t, iface, method) {
            Some(sig) => {
                self.note_inserted(method, t, e.span);
                self.lend.ops.insert(
                    e.id,
                    OpCall {
                        method: method.to_string(),
                        in_place: false,
                        def: sig.method,
                    },
                );
                sig.ret
            }
            None => {
                let label = format!("cannot apply `{s}` to {}", self.tn(t));
                self.op_unsupported(e, label, iface, t);
                ERROR
            }
        }
    }

    /// `x in c` where `c` has a user type: `c.contains(x)` (spec §26).
    pub fn user_contains(&mut self, e: &'a Expr, op: BinOp, ct: TyId, lhs: &'a Expr) {
        match self.op_sig(ct, "Contains", "contains") {
            Some(sig) => {
                let want = sig.arg.unwrap_or(ERROR);
                self.check_expr(lhs, Want::As(want, false));
                self.note_inserted("contains", ct, e.span);
                self.lend.ops.insert(
                    e.id,
                    OpCall {
                        method: "contains".into(),
                        in_place: false,
                        def: sig.method,
                    },
                );
            }
            None => {
                self.check_expr(lhs, Want::Hint(None));
                let label = format!(
                    "`{}` needs a type with `Contains`, found {}",
                    op.as_str(),
                    self.tn(ct)
                );
                self.op_unsupported(e, label, "Contains", ct);
            }
        }
    }

    /// `a op= v` where `a` has a user type: `AddAssign` when the type has
    /// it, otherwise `a = a op v` (spec §26).
    pub fn user_assign(&mut self, place: &'a Expr, op: BinOp, pt: TyId, value: &'a Value) {
        let (aiface, amethod) = assign_names(op).expect("compound assignment");
        if let Some(sig) = self.op_sig(pt, aiface, amethod) {
            let want = sig.arg.unwrap_or(ERROR);
            self.check_value(value, Want::As(want, false), false, false);
            self.mut_borrow_check(place, true);
            self.note_inserted(amethod, pt, place.span);
            self.lend.ops.insert(
                place.id,
                OpCall {
                    method: amethod.to_string(),
                    in_place: true,
                    def: sig.method,
                },
            );
            return;
        }
        let (iface, method) = bin_names(op).expect("compound assignment");
        match self.op_sig(pt, iface, method) {
            Some(sig) => {
                let want = sig.arg.unwrap_or(ERROR);
                self.check_value(value, Want::As(want, false), false, false);
                self.op_result(&value.expr, sig.ret, pt);
                self.note_inserted(method, pt, place.span);
                self.lend.ops.insert(
                    place.id,
                    OpCall {
                        method: method.to_string(),
                        in_place: false,
                        def: sig.method,
                    },
                );
            }
            None => {
                let vt = self.check_value(value, Want::Hint(None), false, false);
                if self.is_err(pt) || self.is_err(vt) {
                    return;
                }
                let label = format!(
                    "cannot apply `{}=` to {} and {}",
                    op.as_str(),
                    self.tn(pt),
                    self.tn(vt)
                );
                self.op_unsupported(place, label, iface, pt);
            }
        }
    }

    /// `place op= v` puts its result, of type `r`, into a place of type `pt`. The
    /// result isn't a constant, even if `v` is.
    pub fn op_result(&mut self, v: &'a Expr, r: TyId, pt: TyId) {
        if self.is_err(r) || self.is_err(pt) || self.can_coerce(r, pt, false) {
            return;
        }
        if self.is_refined(pt).is_none() {
            self.coerce_at(v, r, pt, false);
            return;
        }
        let [want, have] = self.tn2(pt, r);
        self.err_help(
            "E0432",
            v.span,
            format!("expected {want}, found {have}"),
            format!("write the assignment out: `x = {want}(x ...)`"),
        );
    }

    /// `a[i]` where `a` has a user type: a lending call of `at` (spec §26). It
    /// becomes a call of `at_mut` if the element gets modified
    /// (see `index_mut`).
    pub fn user_index(&mut self, e: &'a Expr, bt: TyId, index: &'a Value) -> TyId {
        let Some(sig) = self.op_sig(bt, "Index", "at") else {
            self.check_expr(&index.expr, Want::Hint(None));
            let label = format!("a value of type {} cannot be indexed", self.tn(bt));
            self.op_unsupported(e, label, "Index", bt);
            return ERROR;
        };
        let want = sig.arg.unwrap_or(ERROR);
        let open = matches!(&index.expr.kind, ExprKind::Range { lo, hi, .. } if lo.is_none() || hi.is_none());
        if open {
            // A missing start means `0`, a missing end `a.len()` (spec §26).
            self.open_range = Some(index.expr.id);
        }
        self.check_expr(&index.expr, Want::As(want, false));
        self.open_range = None;
        let mut len = None;
        let rt = self.types.intern(Ty::Range(INT));
        if open && want == rt {
            let hi_open = matches!(&index.expr.kind, ExprKind::Range { hi: None, .. });
            if hi_open {
                len = self.len_method(bt);
                if len.is_none() {
                    self.err_help(
                        "E0406",
                        index.expr.span,
                        format!("{} has no `len` method to end the range", self.tn(bt)),
                        "add `fc len(self): int`, or write the end of the range",
                    );
                }
            }
        }
        let elem = self.strip_lend(sig.ret);
        self.note_inserted("at", bt, e.span);
        if len.is_some() {
            self.note_inserted("len", bt, e.span);
        }
        self.lend.lend_calls.insert(e.id, Mode::Read);
        self.lend.index_calls.insert(
            e.id,
            IndexCall {
                method: sig.method,
                len,
                base_ty: bt,
                elem,
            },
        );
        elem
    }

    /// A user type's `fc len(self): int`.
    fn len_method(&self, t: TyId) -> Option<DefId> {
        let Ty::Adt(d, _) = self.ty(self.decay(t)) else {
            return None;
        };
        let m = *self.type_info.get(&d)?.methods.get("len")?;
        let sig = self.fn_sigs.get(&m)?;
        let right = sig.params.is_empty() && sig.self_mode == Some(Mode::Read) && sig.ret == INT;
        (right && !self.is_hidden(d, m)).then_some(m)
    }

    /// `a[i]` on a user type where the element gets modified. The base must be a
    /// mutable place, and the call becomes `at_mut` (spec §26). Reports an error if the
    /// type doesn't implement `IndexMut`.
    pub fn index_mut(&mut self, e: &Expr, base: &Expr) -> bool {
        if self.lend.lend_calls.get(&e.id) == Some(&Mode::Mut) {
            return true;
        }
        if !self.is_mut_place(base) {
            return false;
        }
        let Some(ic) = self.lend.index_calls.get(&e.id).cloned() else {
            return false;
        };
        self.lend.lend_calls.insert(e.id, Mode::Mut);
        self.mut_borrow_check(base, true);
        match self.op_sig(ic.base_ty, "IndexMut", "at_mut") {
            Some(sig) => {
                // We checked the index against the key of `at`, so `at_mut` must take the same
                // one. Otherwise the condition of a refined key would never be tested, and a key
                // of a different type would be passed on unconverted.
                let at_key = self.op_sig(ic.base_ty, "Index", "at").and_then(|s| s.arg);
                if let (Some(k), Some(a)) = (sig.arg, at_key) {
                    if k != a && !self.is_err(k) && !self.is_err(a) {
                        self.err(
                            "E0406",
                            e.span,
                            format!(
                                "`at_mut` of {} takes {}, but `at` takes {}",
                                self.tn(ic.base_ty),
                                self.tn(k),
                                self.tn(a)
                            ),
                        );
                    }
                }
                let elem = self.strip_lend(sig.ret);
                if elem != ic.elem && !self.is_err(elem) && !self.is_err(ic.elem) {
                    self.err(
                        "E0406",
                        e.span,
                        format!(
                            "`at_mut` of {} lends {}, but `at` lends {}",
                            self.tn(ic.base_ty),
                            self.tn(elem),
                            self.tn(ic.elem)
                        ),
                    );
                }
                self.note_inserted("at_mut", ic.base_ty, e.span);
                if let Some(x) = self.lend.index_calls.get_mut(&e.id) {
                    x.method = sig.method;
                }
            }
            None => {
                let label = format!(
                    "cannot change `{}`: {} does not implement `IndexMut`",
                    self.snip(e.span),
                    self.tn(ic.base_ty)
                );
                self.op_unsupported(e, label, "IndexMut", ic.base_ty);
            }
        }
        true
    }
}
