//! `Send`: what can be moved to another task or thread (spec §31.1).
//!
//! This is decided by the structure of a type, and every kind of type is listed here
//! explicitly. A type that holds a raw pointer but is safe anyway is declared as `type
//! T: unsafe Send`, in `lib/` or in a program. Its type arguments must still be `Send`.

use crate::loader::STARTERS;
use crate::program::SIDE_BY_SIDE;
use std::collections::HashSet;

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::Span;

use crate::checker::*;
use crate::program::*;
use crate::types::*;

impl<'a> Checker<'a> {
    /// Finds a part of `t` that isn't `Send`.
    pub fn not_send(&self, t: TyId) -> Option<TyId> {
        self.not_send_in(t, &HashSet::new(), &mut HashSet::new())
    }

    /// Whether all values of the interface are `Send` because it requires that of its
    /// types. That's true for every error, since a task can return one; see `implements`.
    fn send_iface(&self, d: DefId) -> bool {
        let wk = self.wk();
        [wk.send, wk.error]
            .iter()
            .any(|&w| d == w || self.iface_extends(d, w))
    }

    /// `own` has the type parameters that are checked elsewhere, through the arguments.
    fn not_send_in(
        &self,
        t: TyId,
        own: &HashSet<NodeId>,
        seen: &mut HashSet<DefId>,
    ) -> Option<TyId> {
        work(1, &limits::TYPES);
        let parts: Vec<TyId> = match self.ty(t) {
            Ty::Cell(_) | Ty::Raw(_) => return Some(t),
            // The type of a function doesn't tell what it captures. A closure passed to
            // `spawn` gets its own check (`send_closure`).
            Ty::Fn(..) => return Some(t),
            Ty::Iface(d, args) => {
                if !self.send_iface(d) {
                    return Some(t);
                }
                args
            }
            Ty::Param(p) => {
                return (!own.contains(&p) && !self.implements(t, self.wk().send)).then_some(t)
            }
            Ty::SelfTy => return (!self.implements(t, self.wk().send)).then_some(t),
            Ty::List(a)
            | Ty::Set(a)
            | Ty::Range(a)
            | Ty::Opt(a)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Seq(a, _)
            | Ty::Lend(a, _)
            | Ty::Array(a, _) => vec![a],
            Ty::Map(a, b) | Ty::Res(a, b) => vec![a, b],
            Ty::Tuple(ts) => ts,
            Ty::Adt(d, args) => {
                // Arguments first, in terms of the caller's type parameters.
                for &a in &args {
                    if let Some(bad) = self.not_send_in(a, own, seen) {
                        return Some(bad);
                    }
                }
                // If an argument doesn't meet a bound, we know nothing about the type.
                let gs = self.type_info.get(&d).map(|i| i.generics.clone());
                for (g, &a) in gs.unwrap_or_default().iter().zip(&args) {
                    // `Send` was already checked above, keeping track of the types being visited,
                    // because an argument can contain `t` itself.
                    let send = self.wk().send;
                    let refused = |b: &DefId| *b != send && !self.implements(a, *b);
                    if self
                        .param_bounds
                        .get(g)
                        .is_some_and(|bs| bs.iter().any(refused))
                    {
                        return Some(t);
                    }
                }
                return self.adt_not_send(t, d, seen);
            }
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
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => Vec::new(),
        };
        parts
            .into_iter()
            .find_map(|p| self.not_send_in(p, own, seen))
    }

    /// Same for what the type `d` declares. `t` is the type as we encountered it.
    fn adt_not_send(&self, t: TyId, d: DefId, seen: &mut HashSet<DefId>) -> Option<TyId> {
        let Some(info) = self.type_info.get(&d) else {
            return Some(t);
        };
        if info.is_view {
            return Some(t);
        }
        if info.impls.contains(&self.wk().send) || !seen.insert(d) {
            return None;
        }
        let parts: Vec<TyId> = match &info.shape {
            Shape::Record(fs) => fs.iter().map(|f| f.ty).collect(),
            Shape::Choice(vs) => vs
                .iter()
                .flat_map(|v| v.fields.iter().flatten().map(|f| f.ty))
                .collect(),
            Shape::Refined(b) => vec![*b],
            // We know nothing about it.
            Shape::Opaque => return Some(t),
            // Already has an error.
            Shape::Pending => return None,
        };
        let own: HashSet<NodeId> = info.generics.iter().copied().collect();
        parts
            .into_iter()
            .find_map(|p| self.not_send_in(p, &own, seen))
    }

    /// Same for what a task in a `group` borrows. This can include views, as long as
    /// everything they borrow is `Send`. A closure doesn't tell what it borrows.
    fn not_send_to_group(&self, t: TyId, seen: &mut HashSet<DefId>) -> Option<TyId> {
        let Ty::Adt(d, args) = self.ty(t) else {
            return self.not_send_in(t, &HashSet::new(), seen);
        };
        let Some(info) = self.type_info.get(&d).filter(|i| i.is_view) else {
            return self.not_send_in(t, &HashSet::new(), seen);
        };
        if let Some(bad) = args.iter().find_map(|&a| self.not_send(a)) {
            return Some(bad);
        }
        if !seen.insert(d) {
            return None;
        }
        let Shape::Record(fs) = &info.shape else {
            return Some(t);
        };
        let own: HashSet<NodeId> = info.generics.iter().copied().collect();
        fs.iter().find_map(|f| {
            let of_view = match self.ty(f.ty) {
                Ty::Adt(v, _) => self.type_info.get(&v).is_some_and(|i| i.is_view),
                _ => false,
            };
            match of_view {
                true => self.not_send_to_group(f.ty, seen),
                false => self.not_send_in(f.ty, &own, &mut HashSet::new()),
            }
        })
    }

    /// Whether the program can start tasks or threads. If it can't, errors stay where
    /// they are and don't have to be `Send`.
    pub fn has_tasks(&self) -> bool {
        self.mods
            .iter()
            .any(|m| m.is_lib && STARTERS.contains(&m.name.as_str()))
    }

    /// Explains why `t` isn't `Send`, for a message.
    pub fn send_why(&self, t: TyId, bad: TyId) -> String {
        if bad == t {
            format!("{} is not `Send`", self.tn(t))
        } else {
            format!("{} holds {}, which is not `Send`", self.tn(t), self.tn(bad))
        }
    }

    /// E0854: an `Error` type must be `Send`, as it can reach whoever waits for a task.
    pub fn error_types_are_send(&mut self) {
        if !self.has_tasks() {
            return;
        }
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            let DefKind::Type { .. } = self.def(d).kind else {
                continue;
            };
            limits::at(self.defs[i].span);
            let error = self.wk().error;
            // Views can't become interface values (E0726), so they stay in their task.
            let is_error = self.type_info.get(&d).is_some_and(|ti| {
                !ti.is_view
                    && ti
                        .impls
                        .iter()
                        .any(|&x| x == error || self.iface_extends(x, error))
            });
            if !is_error {
                continue;
            }
            let t = self.types.intern(Ty::Adt(d, Vec::new()));
            if let Some(bad) = self.adt_not_send(t, d, &mut HashSet::new()) {
                let (name, span) = (self.def(d).name.clone(), self.def(d).span);
                self.err_help(
                    "E0854",
                    span,
                    format!(
                        "`{name}` is an `Error` and holds {}, which is not `Send`",
                        self.tn(bad)
                    ),
                    "an error can leave the task it came from (§31.1): keep text or numbers in it",
                );
            }
        }
    }

    /// Checks the closure passed to `of` (`task.spawn`, `thread.spawn`, ...). Its
    /// captures go to the new task, and its result comes back.
    pub fn send_closure(&mut self, f: &'a Expr, of: &str) {
        let (code, what) = match of {
            "task.spawn" | "task.spawn_in" => ("E0850", "task"),
            "thread.spawn" | "thread.spawn_in" => ("E0850", "thread"),
            "rt.blocking" => ("E0850", "thread"),
            _ if SIDE_BY_SIDE.contains(&of) => ("E0850", "task"),
            _ => return,
        };
        self.sent.insert(f.id);
        let ret = match self.expr_ty.get(&f.id).map(|&t| self.ty(t)) {
            Some(Ty::Fn(_, r)) => r,
            _ => return,
        };
        let held: Option<Vec<(String, TyId)>> = match &f.kind {
            ExprKind::Closure { .. } => self.captures.get(&f.id).map(|ids| {
                ids.iter()
                    .filter_map(|id| self.locals.get(id))
                    .map(|l| (l.name.clone(), l.ty))
                    .collect()
            }),
            // A module's function captures nothing.
            ExprKind::Name(_) | ExprKind::Field { .. } => match self.res.get(&f.id) {
                Some(Res::Def(_)) => Some(Vec::new()),
                _ => None,
            },
            _ => None,
        };
        let Some(held) = held else {
            self.err_help(
                code,
                f.span,
                format!("what this function value holds is not known here, so it cannot go to another {what}"),
                match of {
                    "rt.blocking" => "write the closure in the call: `fc() { ... }`",
                    _ if SIDE_BY_SIDE.contains(&of) => {
                        "write the closure in the call: `fc(x) { ... }`"
                    }
                    _ => "write the closure in the call: `own fc() { ... }`",
                },
            );
            return;
        };
        for (name, t) in held {
            let bad = match of {
                "task.spawn" | "thread.spawn" => self.not_send(t),
                _ => self.not_send_to_group(t, &mut HashSet::new()),
            };
            if let Some(bad) = bad {
                self.send_err(code, f.span, &format!("the {what} uses `{name}`"), t, bad);
            }
        }
        if let Some(bad) = self.not_send(ret) {
            self.send_err(
                code,
                f.span,
                &format!("the {what} gives a result"),
                ret,
                bad,
            );
        }
    }

    fn send_err(&mut self, code: &'static str, at: Span, who: &str, t: TyId, bad: TyId) {
        let help = match self.ty(bad) {
            Ty::Cell(_) => "use a `Mutex` or an `Atomic` in place of the `Cell` (§31.2)",
            Ty::Fn(..) => "call the function before, or make the closure in the task",
            Ty::Param(_) => "ask for it: `T: Send`",
            _ => "make the value in the task, or send what it is made of",
        };
        let why = self.send_why(t, bad);
        self.err_help(code, at, format!("{who}, and {why}"), help);
    }
}
