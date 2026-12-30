//! Initial values of `static`s (spec §25.2) as data in the program file. Any that
//! can't be data are stored by `static$init` before `main`. That happens once, on
//! the first thread, so a `@thread_local static` with such a value is rejected
//! (E0751): all other threads would see zeros.

use zex_check::consteval::CVal;
use zex_check::program::{ArgSrc, CallKind, DefKind, Res, Shape};
use zex_syntax::ast::{Expr, ExprKind, StrPart, UnOp};
use zex_syntax::{Diagnostic, Span};

use crate::ir::*;
use crate::lw::L;

impl<'p> L<'p> {
    /// The value of `e` as a `t`, if it can be data. Returning `None` is always
    /// correct, since code will create the value then.
    pub fn data(&self, e: &'p Expr, t: TyId) -> Option<Data> {
        crate::pay(1);
        let p = self.p;
        if let Some(v) = p.const_vals.nodes.get(&e.id) {
            return self.known_data(v, t);
        }
        // Handle names before `T?`, because a named constant may be `none`.
        if let (ExprKind::Name(_) | ExprKind::Field { .. }, Some(Res::Def(d))) =
            (&e.kind, p.res.get(&e.id))
        {
            match p.def(*d).kind {
                DefKind::Const { .. } => {
                    return match p.const_vals.globals.get(d) {
                        Some(v) => self.known_data(v, t),
                        None => self.data(&p.const_decl(*d).value, t),
                    }
                }
                DefKind::Variant { .. } => {}
                _ => return None,
            }
        }
        if let Ty::Opt(a) = self.m.ty(t) {
            return Some(match e.kind {
                ExprKind::None => Data::Opt(None),
                _ => Data::Opt(Some(Box::new(self.data(e, *a)?))),
            });
        }
        let (neg, x) = match &e.kind {
            ExprKind::Unary {
                op: UnOp::Neg,
                expr,
            } => (true, &**expr),
            _ => (false, e),
        };
        let one = match (self.m.ty(t), &x.kind) {
            (Ty::Int(k), ExprKind::Int(n)) => {
                let n = if neg { -(*n as i128) } else { *n as i128 };
                Const::Int(n, *k)
            }
            (Ty::F64 | Ty::F32, ExprKind::Int(_) | ExprKind::Float(_)) => {
                let single = matches!(self.m.ty(t), Ty::F32);
                let f = match &x.kind {
                    ExprKind::Float(f) => *f,
                    ExprKind::Int(n) => *n as f64,
                    _ => return None,
                };
                let f = if single { f as f32 as f64 } else { f };
                Const::Float(if neg { -f } else { f }, single)
            }
            _ if neg => return None,
            (Ty::Array(el, _), ExprKind::List(vs)) => {
                let vs = vs.iter().map(|v| self.data(&v.expr, *el));
                return Some(Data::Many(vs.collect::<Option<_>>()?));
            }
            (Ty::Array(el, _), ExprKind::RepeatList { elem, .. }) => {
                return Some(Data::Repeat(Box::new(self.data(elem, *el)?)));
            }
            (Ty::Tuple(ts), ExprKind::Tuple(vs)) if ts.len() == vs.len() => {
                let vs = vs.iter().zip(ts).map(|(v, t)| self.data(&v.expr, *t));
                return Some(Data::Fields(vs.collect::<Option<_>>()?));
            }
            (Ty::List(_), ExprKind::List(vs)) if vs.is_empty() => return self.no_items(t),
            (Ty::Map(..) | Ty::Set(_), ExprKind::Map(es)) if es.is_empty() => {
                return self.no_items(t)
            }
            (Ty::Adt(_), ExprKind::Name(_) | ExprKind::Field { .. }) => {
                let Some(Res::Def(v)) = p.res.get(&x.id) else {
                    return None;
                };
                return self.made(t, *v, &[], &[]);
            }
            (_, ExprKind::Call { args, .. }) => return self.call_data(x, args, t),
            (Ty::Bool, ExprKind::Bool(b)) => Const::Bool(*b),
            (Ty::Char, ExprKind::Char(c)) => Const::Char(*c),
            (Ty::Duration, ExprKind::Duration(n)) => Const::Duration(*n),
            (Ty::Size, ExprKind::Size(n)) => Const::Size(*n),
            (Ty::Str, ExprKind::Str(ps)) => match ps.as_slice() {
                [] => Const::Str(String::new()),
                [StrPart::Text(s)] => {
                    crate::pay(s.len() / 8);
                    Const::Str(s.clone())
                }
                _ => return None,
            },
            _ => return None,
        };
        Some(Data::One(one))
    }

    fn call_data(&self, e: &'p Expr, args: &'p [zex_syntax::ast::Arg], t: TyId) -> Option<Data> {
        let p = self.p;
        let info = p.calls.get(&e.id)?;
        match &info.kind {
            CallKind::Ctor(d) | CallKind::VariantCtor(d) => self.made(t, *d, &info.args, args),
            CallKind::CollectionNew if args.is_empty() => self.no_items(t),
            CallKind::Fn(d) if matches!(self.m.ty(t), Ty::Raw(_)) => {
                let lib = p.modules[p.def(*d).module].is_lib;
                let n = zex_check::collect::lang_name(&p.fn_decl(*d).annotations, lib);
                (n.as_deref() == Some("ptr.null")).then_some(Data::Addr(0))
            }
            _ => None,
        }
    }

    /// Creates a record or variant `d` of type `t` from its fields. If it has
    /// conditions, leave it to code, which tests them.
    fn made(
        &self,
        t: TyId,
        d: zex_check::types::DefId,
        srcs: &[ArgSrc],
        args: &'p [zex_syntax::ast::Arg],
    ) -> Option<Data> {
        let p = self.p;
        let Ty::Adt(id) = self.m.ty(t) else {
            return None;
        };
        let owner = self.adt_src.get(id.ix())?.0;
        let ti = p.type_info.get(&owner)?;
        if ti.has_where || ti.is_view {
            return None;
        }
        let (n, fields) = match (&self.m.adts[id.ix()].kind, &ti.shape) {
            (AdtKind::Record(fs), Shape::Record(_)) if d == owner => (None, fs),
            (AdtKind::Choice(vs), Shape::Choice(of)) => {
                let i = of.iter().position(|v| v.def == d)?;
                (Some(i as u32), &vs.get(i)?.fields)
            }
            _ => return None,
        };
        if fields.len() != srcs.len() {
            return None;
        }
        let mut out = Vec::new();
        for (f, src) in fields.iter().zip(srcs) {
            let x = match src {
                ArgSrc::Arg(k) => &args.get(*k)?.value.expr,
                ArgSrc::Default(id) => self.default_value(*id)?,
            };
            out.push(self.data(x, f.ty)?);
        }
        Some(match n {
            Some(n) => Data::Variant(n, out),
            None => Data::Fields(out),
        })
    }

    /// An empty collection, the same as `Fx::empty_coll` creates.
    fn no_items(&self, t: TyId) -> Option<Data> {
        let one = |f: &FieldDef| match self.m.ty(f.ty) {
            // A non-null address that no block can have.
            Ty::Raw(x) => Some(Data::Addr(self.m.layout(*x).1)),
            Ty::Int(k) => Some(Data::One(Const::Int(0, *k))),
            Ty::Map(..) => self.no_items(f.ty),
            _ => None,
        };
        let fs = self.m.colls.get(&t)?.iter().map(one);
        Some(Data::Fields(fs.collect::<Option<_>>()?))
    }

    /// A value computed by the checker.
    fn known_data(&self, v: &CVal, t: TyId) -> Option<Data> {
        crate::pay(1);
        let all = |vs: &[CVal], t: TyId| -> Option<Vec<Data>> {
            vs.iter().map(|v| self.known_data(v, t)).collect()
        };
        Some(Data::One(match (v, self.m.ty(t)) {
            (CVal::None, Ty::Opt(_)) => return Some(Data::Opt(None)),
            (_, Ty::Opt(a)) => return Some(Data::Opt(Some(Box::new(self.known_data(v, *a)?)))),
            (CVal::Tuple(vs), Ty::Tuple(ts)) if vs.len() == ts.len() => {
                let vs = vs.iter().zip(ts).map(|(v, t)| self.known_data(v, *t));
                return Some(Data::Fields(vs.collect::<Option<_>>()?));
            }
            (CVal::List(vs), Ty::Array(a, n)) if vs.len() as u64 == *n => {
                return Some(Data::Many(all(vs, *a)?))
            }
            (CVal::List(vs), Ty::List(_)) if vs.is_empty() => return self.no_items(t),
            (CVal::Range(lo, hi, incl), Ty::Range(a)) => {
                let Ty::Int(k) = self.m.ty(*a) else {
                    return None;
                };
                let end = |v: &i128| Data::One(Const::Int(*v, *k));
                let incl = Data::One(Const::Bool(*incl));
                return Some(Data::Fields(vec![end(lo), end(hi), incl]));
            }
            (CVal::Int(v), Ty::Int(k)) => Const::Int(*v, *k),
            (CVal::Float(v), Ty::F64) => Const::Float(*v, false),
            (CVal::Bool(v), Ty::Bool) => Const::Bool(*v),
            (CVal::Char(v), Ty::Char) => Const::Char(*v),
            (CVal::Dur(v), Ty::Duration) => Const::Duration(i64::try_from(*v).ok()?),
            (CVal::Size(v), Ty::Size) => Const::Size(i64::try_from(*v).ok()?),
            (CVal::Str(v), Ty::Str) => {
                crate::pay(v.len() / 8);
                Const::Str(v.to_string())
            }
            _ => return None,
        }))
    }
}

/// Reports E0751 for each `@thread_local static` whose value isn't data. `statics`
/// has the location of each declaration.
pub fn check(m: &Module, statics: &[Span]) -> Vec<Diagnostic> {
    let late = m
        .globals
        .iter()
        .enumerate()
        .filter(|(_, g)| g.per_thread && g.data.is_none());
    late.map(|(i, g)| {
        Diagnostic::error(
            "E0751",
            statics.get(i).copied().unwrap_or_default(),
            format!(
                "the first value of `{}` is made by code, which runs on the first thread only",
                g.name
            ),
        )
        .with_help("start with `none` or a plain value, and make the rest where a thread needs it")
    })
    .collect()
}
