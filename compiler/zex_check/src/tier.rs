//! The tier of a package (spec §27.1). It can't use anything from a higher tier.

use std::collections::{HashMap, HashSet};

use zex_syntax::ast::*;
use zex_syntax::build::Tier;
use zex_syntax::limits::{self, work};
use zex_syntax::{Diagnostic, Span};

use crate::checker::Checker;
use crate::program::{CallKind, FieldInfo, Res, Shape};
use crate::types::{DefId, Ty, TyId};

/// The lowest tier where the library module is available (spec §37.1).
pub fn of_module(name: &str) -> Tier {
    match name {
        "std.mem" | "std.math" | "std.hash" | "std.rand" | "std.c" => Tier::Core,
        "std.text"
        | "std.collections"
        | "std.path"
        | "std.base32"
        | "std.base58"
        | "std.base64"
        | "std.base85"
        | "std.breaker"
        | "std.cache"
        | "std.compress"
        | "std.cookie"
        | "std.db.sql"
        | "std.db.value"
        | "std.decimal"
        | "std.hex"
        | "std.html"
        | "std.http"
        | "std.http.conditional"
        | "std.http.date"
        | "std.http.form"
        | "std.http.jar"
        | "std.http.negotiate"
        | "std.http.range"
        | "std.http.redirect"
        | "std.http.router"
        | "std.json"
        | "std.metrics"
        | "std.multipart"
        | "std.punycode"
        | "std.quoted_printable"
        | "std.ratelimit"
        | "std.retry"
        | "std.steady"
        | "std.url"
        | "std.regex"
        | "std.toml" => Tier::Alloc,
        _ if name.starts_with("std.") => Tier::Std,
        _ if name.starts_with("alloc.") => Tier::Alloc,
        _ => Tier::Core,
    }
}

/// What modules of tier `core` can use from modules above it.
const IN_CORE: &[&str] = &["Allocator", "OutOfMemory", "FixedBuffer", "allocator"];

/// Methods of `str` and `bytes` that return a part of the receiver.
const PARTS: &[&str] = &[
    "slice",
    "trim",
    "trim_start",
    "trim_end",
    "strip_prefix",
    "strip_suffix",
    "clone",
];

/// The error, and the package tier it conflicts with.
pub fn too_high(span: Span, what: &str, need: Tier, have: Tier) -> Diagnostic {
    let (need, have) = (need.name(), have.name());
    Diagnostic::error("E0750", span, format!("{what} needs the tier `{need}`"))
        .with_note(format!("the package is of tier `{have}` (`zex.toml`)"))
}

impl<'a> Checker<'a> {
    /// The tier available to the code at `span`.
    fn tier_at(&self, span: Span) -> Tier {
        // File ids match module indices.
        let m = &self.mods[span.file.0 as usize];
        let free = || {
            m.only_tests
                .iter()
                .any(|s| s.lo <= span.lo && span.hi <= s.hi)
        };
        if m.tier == Tier::Std || free() {
            return Tier::Std;
        }
        m.tier
    }

    /// E0750 if `need` is above the tier of the package. At most one per line.
    fn tier_need(&mut self, span: Span, need: Tier, what: &str) {
        let have = self.tier_at(span);
        if need <= have {
            return;
        }
        work(self.diags.list().len(), &limits::TYPES);
        let line = |s: Span| self.sm.file(s.file).line_col(s.lo).0;
        let said =
            self.diags.list().iter().any(|d| {
                d.code == "E0750" && d.span.file == span.file && line(d.span) == line(span)
            });
        if !said {
            self.diags.push(too_high(span, what, need, have));
        }
    }

    fn lib_def_tier(&self, d: DefId) -> Tier {
        let def = self.def(d);
        let m = &self.mods[def.module];
        if !m.is_lib || IN_CORE.contains(&def.name.as_str()) {
            return Tier::Core;
        }
        of_module(&m.name)
    }

    /// The type of a value, ignoring `?` and `!`, if it's one that needs `alloc`.
    fn alloc_ty(&self, t: TyId) -> Option<&'static str> {
        Some(match self.ty(t) {
            Ty::List(_) => "a `List`",
            Ty::Map(..) => "a `Map`",
            Ty::Set(_) => "a `Set`",
            Ty::Shared(_) => "a `shared` value",
            Ty::Weak(_) => "a `weak` value",
            Ty::Opt(a) | Ty::Res(a, _) => return self.alloc_ty(a),
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
            | Ty::F32
            | Ty::F64
            | Ty::Int(_)
            | Ty::Range(_)
            | Ty::Seq(..)
            | Ty::Lend(..)
            | Ty::Tuple(_)
            | Ty::Fn(..)
            | Ty::Adt(..)
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Cell(_)
            | Ty::Array(..)
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => return None,
        })
    }

    /// Checks a type written in source.
    pub fn tier_ty(&mut self, span: Span, t: TyId) {
        if self.tier_at(span) == Tier::Std {
            return;
        }
        if let Some(w) = self.alloc_ty(t) {
            self.tier_need(span, Tier::Alloc, w);
        } else if let Ty::Adt(d, _) = self.ty(t) {
            let what = format!("`{}`", self.def(d).name);
            self.tier_need(span, self.lib_def_tier(d), &what);
        }
    }

    /// Checks an expression whose type is already known to be `t`.
    pub fn tier_expr(&mut self, e: &Expr, t: TyId) {
        if self.tier_at(e.span) == Tier::Std {
            return;
        }
        match &e.kind {
            ExprKind::Str(ps) if ps.iter().any(|p| matches!(p, StrPart::Interp { .. })) => {
                if !self.lend.format_puts.contains(&e.id) || !self.writes_alone(ps) {
                    self.tier_need(e.span, Tier::Alloc, "an interpolated string");
                }
            }
            ExprKind::Name(_) | ExprKind::Field { .. } => {
                if let Some(Res::Def(d)) = self.res.get(&e.id) {
                    let what = format!("`{}`", self.def(*d).name);
                    self.tier_need(e.span, self.lib_def_tier(*d), &what);
                }
            }
            ExprKind::Closure { is_own: true, .. }
                if self.captures.get(&e.id).is_some_and(|c| !c.is_empty()) =>
            {
                self.tier_need(e.span, Tier::Alloc, "a function that owns what it captures");
            }
            ExprKind::Call { .. } => self.tier_call(e, t),
            ExprKind::List(_) | ExprKind::Map(_) | ExprKind::Shared { .. } => {
                if let Some(w) = self.alloc_ty(t) {
                    self.tier_need(e.span, Tier::Alloc, w);
                }
            }
            _ => {}
        }
    }

    /// Whether every piece can be written without creating a string for it.
    fn writes_alone(&self, parts: &[StrPart]) -> bool {
        parts.iter().all(|p| {
            let StrPart::Interp { expr, .. } = p else {
                return true;
            };
            let t = self
                .expr_ty
                .get(&expr.id)
                .copied()
                .unwrap_or(crate::types::ERROR);
            matches!(
                self.ty(self.decay(t)),
                Ty::Int(_)
                    | Ty::F32
                    | Ty::F64
                    | Ty::Char
                    | Ty::Bool
                    | Ty::Str
                    | Ty::Duration
                    | Ty::Size
                    | Ty::Error
            )
        })
    }

    fn tier_call(&mut self, e: &Expr, t: TyId) {
        let Some(kind) = self.calls.get(&e.id).map(|c| c.kind.clone()) else {
            return;
        };
        let fails = matches!(self.ty(t), Ty::Res(..));
        let inner = match self.ty(t) {
            Ty::Opt(a) | Ty::Res(a, _) => a,
            _ => t,
        };
        let text = matches!(self.ty(inner), Ty::Str | Ty::Bytes);
        let (need, what) = match &kind {
            CallKind::BuiltinFn(f @ ("print" | "eprint")) => (Tier::Std, format!("`{f}`")),
            CallKind::BuiltinFn("assert_eq") => (Tier::Alloc, "`assert_eq`".into()),
            CallKind::BuiltinFn(f) if f.contains('.') => {
                let m = f.split('.').next().unwrap_or_default();
                (of_module(&format!("std.{m}")), format!("`{f}`"))
            }
            CallKind::Fn(d) if fails && self.mods[self.def(*d).module].is_lib => {
                let need = self.lib_def_tier(*d).max(Tier::Alloc);
                (need, format!("the error of `{}`", self.def(*d).name))
            }
            CallKind::Fn(d) | CallKind::Ctor(d) => {
                (self.lib_def_tier(*d), format!("`{}`", self.def(*d).name))
            }
            CallKind::Check(_) => (Tier::Alloc, "the error of a condition that fails".into()),
            CallKind::Dyn(m) if fails => (Tier::Alloc, format!("the error of `{m}`")),
            CallKind::Dyn(m) if text && !PARTS.contains(&m.as_str()) => {
                (Tier::Alloc, format!("the text that `{m}` makes"))
            }
            _ => (Tier::Core, String::new()),
        };
        self.tier_need(e.span, need, &what);
        if let Some(w) = self.alloc_ty(t) {
            self.tier_need(e.span, Tier::Alloc, w);
        }
    }

    /// `+` on strings.
    pub fn tier_concat(&mut self, span: Span) {
        self.tier_need(span, Tier::Alloc, "`+` on `str`");
    }

    /// A value of type `from` is converted to one of type `to` that owns it.
    pub fn tier_box(&mut self, span: Span, from: TyId, to: TyId) {
        if self.tier_at(span) == Tier::Std {
            return;
        }
        let makes = match (self.ty(from), self.ty(to)) {
            (Ty::Never | Ty::Error | Ty::Iface(..), _) => false,
            (_, Ty::Iface(..)) => true,
            (Ty::Opt(a), Ty::Opt(b)) => return self.tier_box(span, a, b),
            (Ty::Res(a, x), Ty::Res(b, y)) => {
                self.tier_box(span, a, b);
                return self.tier_box(span, x, y);
            }
            (_, Ty::Opt(b) | Ty::Res(b, _)) => return self.tier_box(span, from, b),
            _ => false,
        };
        if makes {
            let what = format!("a value of type {} that owns what is in it", self.tn(to));
            self.tier_need(span, Tier::Alloc, &what);
        }
    }

    /// Types that contain themselves. The contents live on the heap (spec §16.7).
    pub fn tier_types(&mut self) {
        let of = |s: &Shape| -> Vec<TyId> {
            let all = |fs: &[FieldInfo]| fs.iter().map(|f| f.ty).collect::<Vec<_>>();
            match s {
                Shape::Record(fs) => all(fs),
                Shape::Choice(vs) => vs
                    .iter()
                    .filter_map(|v| v.fields.as_deref())
                    .flat_map(all)
                    .collect(),
                _ => Vec::new(),
            }
        };
        let mut own: Vec<DefId> = self.type_info.keys().copied().collect();
        own.retain(|d| self.mods[self.def(*d).module].tier == Tier::Core);
        own.sort_by_key(|d| d.0);
        let fields: HashMap<DefId, Vec<TyId>> = own
            .iter()
            .map(|d| (*d, of(&self.type_info[d].shape)))
            .collect();
        for d in own {
            let mut seen = HashSet::new();
            let mut left = fields[&d].clone();
            while let Some(t) = left.pop() {
                work(1, &limits::TYPES);
                match self.ty(t) {
                    Ty::Adt(x, _) if x == d => {
                        let what = format!("`{}` holds itself, which", self.def(d).name);
                        self.tier_need(self.def(d).span, Tier::Alloc, &what);
                        break;
                    }
                    Ty::Adt(x, _) if seen.insert(x) => {
                        left.extend(fields.get(&x).into_iter().flatten());
                    }
                    Ty::Opt(a) | Ty::Array(a, _) | Ty::Cell(a) => left.push(a),
                    Ty::Tuple(ts) => left.extend(ts),
                    _ => {}
                }
            }
        }
    }
}
