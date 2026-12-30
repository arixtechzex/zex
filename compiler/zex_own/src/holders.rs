//! Decides where the loan of a lending call ends when it's used directly in an
//! expression (spec §18.1).
//!
//! Such a loan lasts until the lent value has been used: a copying read ends it
//! immediately, a receiver or borrowed argument at the end of that call, an
//! assignment target after the assignment, and the value of a `match` or `loop ...
//! in` at the end of the construct. The node where a loan ends is called its
//! *holder*. The interpreter runs a holder's lending calls up to their `yield`,
//! evaluates the holder, then lets the calls finish in reverse order.

use super::order::{base_of, Item};
use super::*;

/// An expression's parent, as far as a loan can extend through it.
#[derive(Clone, Copy)]
enum Up<'a> {
    E(&'a Expr),
    S(&'a Stmt),
    /// A boundary: block, lazily evaluated operand or closure body.
    Top,
}

/// One lending call of a holder; these are in evaluation order.
#[derive(Clone, Debug)]
pub struct LendStep {
    /// The lending call
    pub call: NodeId,
    /// Expressions to evaluate and keep before the call starts: the parts of the holder
    /// that precede it in the source.
    pub pre: Vec<NodeId>,
}

/// Maps every expression of the program to its parent.
#[derive(Default)]
pub(crate) struct Walk<'a> {
    up: HashMap<NodeId, Up<'a>>,
    pub(crate) all: Vec<&'a Expr>,
    pub(crate) stmts: Vec<&'a Stmt>,
}

impl<'a> Walk<'a> {
    pub(crate) fn program(p: &'a Program) -> Walk<'a> {
        let mut w = Walk::default();
        for m in &p.modules {
            for item in &m.ast.items {
                match &item.kind {
                    ItemKind::Fn(f) => w.fn_decl(f),
                    ItemKind::Type(t) => {
                        if let TypeBody::Members(ms) = &t.body {
                            for mem in ms {
                                if let Member::Method(f) = mem {
                                    w.fn_decl(f);
                                }
                            }
                        }
                    }
                    ItemKind::Interface(i) => {
                        for f in &i.methods {
                            w.fn_decl(f);
                        }
                    }
                    ItemKind::Test(t) => w.block(&t.body),
                    _ => {}
                }
            }
        }
        w
    }

    fn fn_decl(&mut self, f: &'a FnDecl) {
        if let Some(b) = &f.body {
            self.block(b);
        }
    }

    fn block(&mut self, b: &'a Block) {
        work(1, &limits::OWN);
        for s in &b.stmts {
            self.stmt(s);
        }
    }

    fn child(&mut self, e: &'a Expr, up: Up<'a>) {
        self.up.insert(e.id, up);
        self.expr(e);
    }

    fn stmt(&mut self, s: &'a Stmt) {
        let u = Up::S(s);
        self.stmts.push(s);
        match &s.kind {
            StmtKind::Let { value, .. } => self.child(&value.expr, u),
            StmtKind::Assign { place, value, .. } => {
                self.child(place, u);
                self.child(&value.expr, u);
            }
            StmtKind::Loop { kind, body, .. } => {
                match kind {
                    LoopKind::While(c) => self.child(c, Up::Top),
                    LoopKind::For { iter, .. } => self.child(iter, u),
                    LoopKind::Infinite => {}
                }
                self.block(body);
            }
            StmtKind::ConstLoop { iter, body, .. } => {
                self.child(iter, u);
                self.block(body);
            }
            StmtKind::Defer(e) => self.child(e, Up::Top),
            StmtKind::Yield(Some(v)) => self.child(&v.expr, u),
            StmtKind::Expr(e) => self.child(e, u),
            StmtKind::Yield(None)
            | StmtKind::Const(..)
            | StmtKind::ConstAssert(..)
            | StmtKind::Error => {}
        }
    }

    fn expr(&mut self, e: &'a Expr) {
        work(1, &limits::OWN);
        self.all.push(e);
        let u = Up::E(e);
        match &e.kind {
            ExprKind::If { cond, then, els } | ExprKind::ConstIf { cond, then, els } => {
                self.child(cond, u);
                self.block(then);
                if let Some(x) = els {
                    self.child(x, Up::Top);
                }
            }
            ExprKind::Match {
                scrutinee, arms, ..
            } => {
                self.child(scrutinee, u);
                for a in arms {
                    if let Some(g) = &a.guard {
                        self.child(g, Up::Top);
                    }
                    self.child(&a.body, Up::Top);
                }
            }
            ExprKind::Block(b) | ExprKind::Group(b) | ExprKind::Unsafe(b) => self.block(b),
            ExprKind::Closure { body, .. } => self.block(body),
            ExprKind::With { expr, body, .. } => {
                self.child(expr, u);
                self.block(body);
            }
            ExprKind::Binary {
                op: BinOp::And | BinOp::Or,
                lhs,
                rhs,
            }
            | ExprKind::Else { lhs, rhs } => {
                self.child(lhs, u);
                self.child(rhs, Up::Top);
            }
            ExprKind::Select(arms) => {
                for a in arms {
                    match &a.kind {
                        SelectArmKind::Recv { expr, .. } | SelectArmKind::After(expr) => {
                            self.child(expr, Up::Top)
                        }
                        SelectArmKind::Else => {}
                    }
                    self.child(&a.body, Up::Top);
                }
            }
            ExprKind::Int(..)
            | ExprKind::Float(..)
            | ExprKind::Duration(..)
            | ExprKind::Size(..)
            | ExprKind::Char(..)
            | ExprKind::Bool(..)
            | ExprKind::None
            | ExprKind::Str(..)
            | ExprKind::CStr(..)
            | ExprKind::Name(..)
            | ExprKind::SelfValue
            | ExprKind::Tuple(..)
            | ExprKind::List(..)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(..)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Try(..)
            | ExprKind::Generic { .. }
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::Field { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::As { .. }
            | ExprKind::Return(..)
            | ExprKind::Fail(..)
            | ExprKind::Break(..)
            | ExprKind::Continue(..)
            | ExprKind::Spawn(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => {
                for c in e.eager_children() {
                    self.child(c, u);
                }
            }
        }
    }

    fn up(&self, id: NodeId) -> Up<'a> {
        self.up.get(&id).copied().unwrap_or(Up::Top)
    }
}

/// Finds the expressions with the given ids, for the interpreter.
pub fn exprs_by_id<'a>(p: &'a Program, want: &HashSet<NodeId>) -> HashMap<NodeId, &'a Expr> {
    let w = Walk::program(p);
    w.all
        .into_iter()
        .filter(|e| want.contains(&e.id))
        .map(|e| (e.id, e))
        .collect()
}

/// Where a lending call's loan ends.
#[derive(Clone, Copy)]
enum Holder<'a> {
    E(&'a Expr),
    S(&'a Stmt),
}

impl Holder<'_> {
    fn id(&self) -> NodeId {
        match self {
            Holder::E(e) => e.id,
            Holder::S(s) => s.id,
        }
    }
}

impl<'a> Cx<'a> {
    /// Fills in `facts.lend_holders` (spec §18.1).
    pub(crate) fn lend_holders(&mut self) {
        if self.p.lend.lend_calls.is_empty() {
            return;
        }
        let w = Walk::program(self.p);
        let mut groups: Vec<(Holder<'a>, Vec<NodeId>)> = Vec::new();
        let mut index: HashMap<NodeId, usize> = HashMap::new();
        for &e in &w.all {
            let user_index = matches!(e.kind, ExprKind::Index { .. })
                && self.p.lend.index_calls.contains_key(&e.id);
            if !(matches!(e.kind, ExprKind::Call { .. }) || user_index)
                || !self.p.lend.lend_calls.contains_key(&e.id)
                || self.is_with_call(&w, e)
            {
                continue;
            }
            let h = self.holder(&w, e);
            let i = *index.entry(h.id()).or_insert_with(|| {
                groups.push((h, Vec::new()));
                groups.len() - 1
            });
            groups[i].1.push(e.id);
        }
        for (h, calls) in groups {
            let mut calls: HashSet<NodeId> = calls.into_iter().collect();
            if let Some((callee, steps)) = self.safe_steps(h, &mut calls) {
                self.facts.lend_holders.insert(callee, steps);
            }
            if !calls.is_empty() {
                let steps = self.steps(h, &calls);
                self.facts.lend_holders.insert(h.id(), steps);
            }
        }
    }

    /// `a?.m(x, y)` as a holder. Lending calls in `x` and `y` only start if `a` is
    /// present (spec §8), so they get a list of their own, under the id of `a?.m`.
    /// Removes them from `calls`.
    fn safe_steps(
        &self,
        h: Holder<'a>,
        calls: &mut HashSet<NodeId>,
    ) -> Option<(NodeId, Vec<LendStep>)> {
        let Holder::E(e) = h else { return None };
        let ExprKind::Call { callee, args } = &e.kind else {
            return None;
        };
        if calls.contains(&e.id) || !self.p.calls.get(&e.id).is_some_and(|c| c.safe) {
            return None;
        }
        let mut t = Trav::new(calls.clone());
        for (i, a) in args.iter().enumerate() {
            let later: Vec<&'a Expr> = args[i + 1..].iter().map(|a| &a.value.expr).collect();
            let item = Item {
                e: &a.value.expr,
                mode: a.value.mode,
            };
            self.trav(&item, &later, &mut t);
            self.used(&item, &later, &mut t);
        }
        for st in &t.out {
            calls.remove(&st.call);
        }
        (!t.out.is_empty()).then_some((callee.id, t.out))
    }

    /// Whether `e` is the call of a `with`, which lends for its block.
    fn is_with_call(&self, w: &Walk<'a>, e: &Expr) -> bool {
        let mut id = e.id;
        loop {
            match w.up(id) {
                Up::E(p) => match &p.kind {
                    ExprKind::With { expr, .. } => return expr.id == id,
                    ExprKind::Try(_) => id = p.id,
                    ExprKind::Int(..)
                    | ExprKind::Float(..)
                    | ExprKind::Duration(..)
                    | ExprKind::Size(..)
                    | ExprKind::Char(..)
                    | ExprKind::Bool(..)
                    | ExprKind::None
                    | ExprKind::Str(..)
                    | ExprKind::CStr(..)
                    | ExprKind::Name(..)
                    | ExprKind::SelfValue
                    | ExprKind::Tuple(..)
                    | ExprKind::List(..)
                    | ExprKind::RepeatList { .. }
                    | ExprKind::Map(..)
                    | ExprKind::Unary { .. }
                    | ExprKind::Binary { .. }
                    | ExprKind::Range { .. }
                    | ExprKind::Else { .. }
                    | ExprKind::Generic { .. }
                    | ExprKind::Call { .. }
                    | ExprKind::Index { .. }
                    | ExprKind::Field { .. }
                    | ExprKind::SafeField { .. }
                    | ExprKind::DotIndex { .. }
                    | ExprKind::As { .. }
                    | ExprKind::If { .. }
                    | ExprKind::Match { .. }
                    | ExprKind::Block(..)
                    | ExprKind::Closure { .. }
                    | ExprKind::Return(..)
                    | ExprKind::Fail(..)
                    | ExprKind::Break(..)
                    | ExprKind::Continue(..)
                    | ExprKind::ConstIf { .. }
                    | ExprKind::Spawn(..)
                    | ExprKind::Select(..)
                    | ExprKind::Group(..)
                    | ExprKind::Unsafe(..)
                    | ExprKind::Shared { .. }
                    | ExprKind::Error => return false,
                },
                _ => return false,
            }
        }
    }

    /// Whether reading `e` copies its value, as opposed to a value that moves,
    /// a view or a `Seq`.
    pub(crate) fn copied(&self, e: &Expr) -> bool {
        !self.borrows_value(e) && !self.is_seq_ty(self.ty_of(e))
    }

    /// Finds the holder of the lending call `l`, following the table in spec §18.1.
    fn holder(&self, w: &Walk<'a>, l: &'a Expr) -> Holder<'a> {
        let mut cur: &'a Expr = l;
        loop {
            match w.up(cur.id) {
                Up::Top => return Holder::E(cur),
                Up::S(s) => {
                    return match &s.kind {
                        StmtKind::Assign { place, .. } if place.id == cur.id => Holder::S(s),
                        StmtKind::Loop {
                            kind: LoopKind::For { mode, .. },
                            ..
                        } if *mode != UseMode::Plain => Holder::S(s),
                        _ if self.copied(cur) => Holder::E(cur),
                        StmtKind::Let { .. }
                        | StmtKind::Yield(None)
                        | StmtKind::Const(..)
                        | StmtKind::ConstAssert(..)
                        | StmtKind::Assign { .. }
                        | StmtKind::Loop { .. }
                        | StmtKind::ConstLoop { .. }
                        | StmtKind::Defer(..)
                        | StmtKind::Yield(..)
                        | StmtKind::Expr(..)
                        | StmtKind::Error => Holder::S(s),
                    };
                }
                Up::E(p) => match &p.kind {
                    ExprKind::Field { base, .. } | ExprKind::SafeField { base, .. }
                        if base.id == cur.id =>
                    {
                        // A method call on the lent value; `cur` is the receiver.
                        let mut up = w.up(p.id);
                        // `a.m<T>(x)`
                        while let Up::E(Expr {
                            id,
                            kind: ExprKind::Generic { .. },
                            ..
                        }) = up
                        {
                            up = w.up(*id);
                        }
                        if let Up::E(g) = up {
                            if let ExprKind::Call { callee, .. } = &g.kind {
                                let method = matches!(
                                    self.p.calls.get(&g.id).map(|c| &c.kind),
                                    Some(CallKind::Method(_) | CallKind::Dyn(_))
                                );
                                if callee.called_base().is_some_and(|b| b.id == cur.id) && method {
                                    let mode = match self.p.recv_modes.get(&g.id) {
                                        Some(Mode::Mut) => UseMode::Mut,
                                        Some(Mode::Own) => UseMode::Own,
                                        _ => UseMode::Plain,
                                    };
                                    match self.used_by_call(w, cur, g, mode) {
                                        Ok(h) => return h,
                                        Err(next) => {
                                            cur = next;
                                            continue;
                                        }
                                    }
                                }
                            }
                        }
                        cur = p;
                    }
                    // `a[i][j]`, where `a[i]` lends a value and `[j]` lends from that
                    // in turn (spec §26).
                    ExprKind::Index { base, .. }
                        if base.id == cur.id && self.p.lend.index_calls.contains_key(&p.id) =>
                    {
                        let mode = match self.p.lend.lend_calls.get(&p.id) {
                            Some(Mode::Mut) => UseMode::Mut,
                            _ => UseMode::Plain,
                        };
                        match self.used_by_call(w, cur, p, mode) {
                            Ok(h) => return h,
                            Err(next) => cur = next,
                        }
                    }
                    ExprKind::Index { base, .. } if base.id == cur.id => cur = p,
                    // The key of a place that's being changed is pinned while the right side runs,
                    // so its loan lasts for the assignment.
                    ExprKind::Index { index, .. }
                        if index.expr.id == cur.id && !self.copied(cur) =>
                    {
                        if let Some(s) = target_of(w, p) {
                            return Holder::S(s);
                        }
                        // Or for the call that takes the place as `mut`: the place is only located
                        // when that call starts.
                        if let Some(g) = self.mut_user_of(w, p) {
                            return Holder::E(g);
                        }
                        // Reading `a[k]` on a user type calls `at` or `at_mut` with
                        // `k` as the argument. What `at` lends may come from the
                        // key, so the loan extends just like it would for an
                        // explicit `a.at(k)`.
                        if let Some(call) = self.p.lend.index_calls.get(&p.id) {
                            let mode = inserted(self.p, call.method).1.first().copied();
                            match self.used_by_call(w, cur, p, mode.unwrap_or(UseMode::Mut)) {
                                Ok(h) => return h,
                                Err(next) => {
                                    cur = next;
                                    continue;
                                }
                            }
                        }
                        return Holder::E(p);
                    }
                    // An operator on a user type is a method call. The lent value is
                    // its receiver or argument, taken the way the signature says, and
                    // if the method returns a view, that extends the loan just like in
                    // an explicit call.
                    ExprKind::Binary { lhs, rhs, .. } if self.p.lend.ops.contains_key(&p.id) => {
                        let modes = op_modes(self.p, p, 2);
                        let at = usize::from(lhs.id != cur.id && rhs.id == cur.id);
                        match self.used_by_call(w, cur, p, modes[at]) {
                            Ok(h) => return h,
                            Err(next) => cur = next,
                        }
                    }
                    ExprKind::Unary { .. } if self.p.lend.ops.contains_key(&p.id) => {
                        let modes = op_modes(self.p, p, 1);
                        match self.used_by_call(w, cur, p, modes[0]) {
                            Ok(h) => return h,
                            Err(next) => cur = next,
                        }
                    }
                    ExprKind::Try(_) => cur = p,
                    ExprKind::Call { callee, args } => {
                        let mode = if callee.id == cur.id {
                            UseMode::Plain
                        } else {
                            args.iter()
                                .find(|a| a.value.expr.id == cur.id)
                                .map_or(UseMode::Plain, |a| a.value.mode)
                        };
                        match self.used_by_call(w, cur, p, mode) {
                            Ok(h) => return h,
                            Err(next) => cur = next,
                        }
                    }
                    ExprKind::With { .. } => return Holder::E(p),
                    // The value of `p` is the lent value, or has views of it.
                    ExprKind::Else { .. } if !self.copied(p) => cur = p,
                    ExprKind::Tuple(_)
                    | ExprKind::List(_)
                    | ExprKind::RepeatList { .. }
                    | ExprKind::Map(_)
                    | ExprKind::Unary { .. }
                    | ExprKind::Range { .. }
                    | ExprKind::DotIndex { .. }
                    | ExprKind::As { .. }
                        if self.holds(self.ty_of(p)) =>
                    {
                        cur = p
                    }
                    ExprKind::Match { mode, .. } if *mode != UseMode::Plain => return Holder::E(p),
                    _ if self.copied(cur) => return Holder::E(cur),
                    ExprKind::Int(..)
                    | ExprKind::Float(..)
                    | ExprKind::Duration(..)
                    | ExprKind::Size(..)
                    | ExprKind::Char(..)
                    | ExprKind::Bool(..)
                    | ExprKind::None
                    | ExprKind::Str(..)
                    | ExprKind::CStr(..)
                    | ExprKind::Name(..)
                    | ExprKind::SelfValue
                    | ExprKind::Tuple(..)
                    | ExprKind::List(..)
                    | ExprKind::RepeatList { .. }
                    | ExprKind::Map(..)
                    | ExprKind::Unary { .. }
                    | ExprKind::Binary { .. }
                    | ExprKind::Range { .. }
                    | ExprKind::Else { .. }
                    | ExprKind::Generic { .. }
                    | ExprKind::Index { .. }
                    | ExprKind::Field { .. }
                    | ExprKind::SafeField { .. }
                    | ExprKind::DotIndex { .. }
                    | ExprKind::As { .. }
                    | ExprKind::If { .. }
                    | ExprKind::Match { .. }
                    | ExprKind::Block(..)
                    | ExprKind::Closure { .. }
                    | ExprKind::Return(..)
                    | ExprKind::Fail(..)
                    | ExprKind::Break(..)
                    | ExprKind::Continue(..)
                    | ExprKind::ConstIf { .. }
                    | ExprKind::Spawn(..)
                    | ExprKind::Select(..)
                    | ExprKind::Group(..)
                    | ExprKind::Unsafe(..)
                    | ExprKind::Shared { .. }
                    | ExprKind::Error => return Holder::E(p),
                },
            }
        }
    }

    /// The call that takes the place `e`, or a place reached through `e`, as `mut` or
    /// `own`, either as an argument or as the receiver.
    fn mut_user_of(&self, w: &Walk<'a>, e: &'a Expr) -> Option<&'a Expr> {
        let mut cur = e;
        loop {
            work(1, &limits::OWN);
            let Up::E(p) = w.up(cur.id) else {
                return None;
            };
            if base_of(p).is_some_and(|b| b.id == cur.id) {
                cur = p;
                continue;
            }
            let ExprKind::Call { callee, args } = &p.kind else {
                return None;
            };
            if callee.id == cur.id {
                let recv = matches!(cur.kind, ExprKind::Field { .. });
                let mode = self.p.recv_modes.get(&p.id);
                return (recv && matches!(mode, Some(Mode::Mut | Mode::Own))).then_some(p);
            }
            let arg = args.iter().find(|a| a.value.expr.id == cur.id);
            return arg
                .is_some_and(|a| a.value.mode != UseMode::Plain)
                .then_some(p);
        }
    }

    /// `cur` is a lent value used by the call `c`, as receiver or argument, taken with
    /// `mode`. Returns the holder, or `Err` with the expression the loan extends to: a
    /// lending call, or a call returning a view or a `Seq`.
    fn used_by_call(
        &self,
        w: &Walk<'a>,
        cur: &'a Expr,
        c: &'a Expr,
        mode: UseMode,
    ) -> Result<Holder<'a>, &'a Expr> {
        if mode == UseMode::Plain && self.copied(cur) {
            return Ok(Holder::E(cur));
        }
        let t = self.ty_of(c);
        let extends =
            self.p.lend.lend_calls.contains_key(&c.id) || self.is_view_ty(t) || self.is_seq_ty(t);
        if extends {
            if self.p.lend.lend_calls.contains_key(&c.id) && self.is_with_call(w, c) {
                // The loan lasts for the `with` block.
                let mut id = c.id;
                while let Up::E(p) = w.up(id) {
                    if let ExprKind::With { .. } = &p.kind {
                        return Ok(Holder::E(p));
                    }
                    id = p.id;
                }
            }
            return Err(c);
        }
        Ok(Holder::E(c))
    }

    /// Whether `e` may be evaluated early and its value kept, i.e. it's
    /// copied or isn't a place.
    pub(crate) fn keepable(&self, e: &Expr) -> bool {
        self.syn_place(e).is_none() || self.copied(e)
    }

    fn contains_any(&self, e: &'a Expr, calls: &HashSet<NodeId>) -> bool {
        work(1, &limits::OWN);
        calls.contains(&e.id)
            || self
                .parts(e, false)
                .into_iter()
                .any(|i| self.contains_any(i.e, calls))
    }

    /// Collects, in source order, what has to run before each lending call in
    /// part `i` of a holder.
    fn trav(&self, i: &Item<'a>, later: &[&'a Expr], t: &mut Trav) {
        self.trav_at(i, later, false, t)
    }

    /// Like `trav`. `way` means the part only leads to a place (`a` in `a[i]`).
    fn trav_at(&self, i: &Item<'a>, later: &[&'a Expr], way: bool, t: &mut Trav) {
        work(1, &limits::OWN);
        let e = i.e;
        if !self.contains_any(e, &t.calls) {
            self.turn_at(i, later, true, way, &mut t.pending);
            return;
        }
        let kids = self.parts(e, i.mode == UseMode::Mut);
        // In `a[i..j]` the bounds are separate parts.
        let ends = match &e.kind {
            ExprKind::Index { index, .. } => {
                matches!(index.expr.kind, ExprKind::Range { .. })
                    && kids.iter().all(|k| k.e.id != index.expr.id)
            }
            _ => false,
        };
        for (k, kid) in kids.iter().enumerate() {
            let mut then: Vec<&'a Expr> = kids[k + 1..].iter().map(|k| k.e).collect();
            then.extend(later);
            match ends && k > 0 && !self.contains_any(kid.e, &t.calls) {
                true => self.turn(kid, &then, false, &mut t.pending),
                false => self.trav_at(kid, &then, way_of(e, kid.e), t),
            }
            // A part that uses the lent value has to run before the parts after it. In `a.b`
            // and `a[i]`, `a` merely leads to a place.
            let way =
                base_of(e).is_some_and(|b| b.id == kid.e.id) || matches!(e.kind, ExprKind::Try(_));
            if !way {
                self.used(kid, &then, t);
            }
        }
        if t.calls.contains(&e.id) {
            t.out.push(LendStep {
                call: e.id,
                pre: std::mem::take(&mut t.pending),
            });
        }
    }

    /// Call after `trav` for part `i` of a holder: if it uses the lent value, it has to
    /// run before the parts in `later`.
    fn used(&self, i: &Item<'a>, later: &[&'a Expr], t: &mut Trav) {
        work(1, &limits::OWN);
        if t.calls.contains(&i.e.id) || !self.contains_any(i.e, &t.calls) {
            return;
        }
        let from = t.pending.len();
        self.turn(i, later, false, &mut t.pending);
        // Indexes listed earlier don't depend on the lent value.
        let (old, new) = t.pending.split_at(from);
        let listed = |id: &&NodeId| old.contains(id) || t.out.iter().any(|st| st.pre.contains(id));
        t.uses.extend(new.iter().filter(|id| !listed(id)));
    }

    /// The lending calls of the holder `h` in evaluation order, each with the parts of
    /// `h` to evaluate before it. Whatever follows the last of them is in
    /// `facts.early`, as for any other expression.
    fn steps(&self, h: Holder<'a>, calls: &HashSet<NodeId>) -> Vec<LendStep> {
        let mut t = Trav::new(calls.clone());
        let item = |e: &'a Expr, mode| Item { e, mode };
        match h {
            Holder::E(e) => self.trav(&item(e, UseMode::Plain), &[], &mut t),
            Holder::S(s) => match &s.kind {
                StmtKind::Assign { place, value, .. } if self.contains_any(place, calls) => {
                    // Order: arguments and indexes of the target, the right side, the target's
                    // lending calls, the assignment, then the rest of the calls. The exception
                    // is a lending call in one of the target's keys: those go first and start
                    // before the right side.
                    self.trav(&item(place, UseMode::Mut), &[&value.expr], &mut t);
                    let mut keys = HashSet::new();
                    key_calls(place, calls, &mut keys);
                    // True even if one comes after a call on the way to the target
                    // (`w[0][c.read()[0]]`). What the earlier calls evaluate first still runs
                    // before it, left to right, but those calls themselves have to wait.
                    let mut keyed = Vec::new();
                    let mut ways: Vec<LendStep> = Vec::new();
                    for mut st in std::mem::take(&mut t.out) {
                        if !keys.contains(&st.call) {
                            ways.push(st);
                            continue;
                        }
                        let mut pre = Vec::new();
                        for w in &mut ways {
                            let (uses, rest) = w.pre.iter().partition(|id| t.uses.contains(id));
                            w.pre = uses;
                            pre.extend::<Vec<NodeId>>(rest);
                        }
                        pre.append(&mut st.pre);
                        st.pre = pre;
                        keyed.push(st);
                    }
                    let lead = keyed.len();
                    keyed.extend(ways);
                    t.out = keyed;
                    if lead == t.out.len() {
                        // The right side is evaluated as part of the assignment.
                        return t.out;
                    }
                    let mut first = Vec::new();
                    for pre in t.out[lead..]
                        .iter_mut()
                        .map(|st| &mut st.pre)
                        .chain([&mut t.pending])
                    {
                        let (uses, rest) = pre.iter().partition(|id| t.uses.contains(id));
                        *pre = uses;
                        first.extend::<Vec<NodeId>>(rest);
                    }
                    // A key that isn't copied (`w[k] = f(mut k)` with `IndexMut`) is
                    // taken before the right side and held. If it's lent by a call, that
                    // call's step starts it.
                    let mut held = Vec::new();
                    self.pinned_keys(place, &mut held);
                    for k in held {
                        let listed =
                            first.contains(&k.id) || t.out.iter().any(|st| st.pre.contains(&k.id));
                        if !self.lends_in(k) && !listed {
                            first.push(k.id);
                        }
                    }
                    if !self.facts.moves.contains(&value.expr.id) {
                        first.push(value.expr.id);
                    }
                    if let Some(st) = t.out.get_mut(lead) {
                        first.append(&mut st.pre);
                        st.pre = first;
                    }
                }
                StmtKind::Assign { place, value, .. } => {
                    self.trav(&item(place, UseMode::Mut), &[&value.expr], &mut t);
                    self.trav(&item(&value.expr, value.mode), &[], &mut t);
                }
                StmtKind::Let { value, .. } | StmtKind::Yield(Some(value)) => {
                    self.trav(&item(&value.expr, value.mode), &[], &mut t)
                }
                StmtKind::Loop {
                    kind: LoopKind::For { iter, mode, .. },
                    ..
                } => self.trav(&item(iter, *mode), &[], &mut t),
                StmtKind::Expr(e) => self.trav(&item(e, UseMode::Plain), &[], &mut t),
                StmtKind::Const(..)
                | StmtKind::Loop { .. }
                | StmtKind::Yield(None)
                | StmtKind::ConstAssert(..)
                | StmtKind::ConstLoop { .. }
                | StmtKind::Defer(..)
                | StmtKind::Error => {}
            },
        }
        t.out
    }
}

/// Whether `kid` leads to the place `e`, like `a` in `a[i]`.
fn way_of(e: &Expr, kid: &Expr) -> bool {
    matches!(e.kind, ExprKind::Index { .. }) && base_of(e).is_some_and(|b| b.id == kid.id)
}

/// The assignment whose target is `e` or a place reached through it,
/// like `e.f` or `e[i]`.
fn target_of<'a>(w: &Walk<'a>, e: &'a Expr) -> Option<&'a Stmt> {
    let mut cur = e;
    loop {
        match w.up(cur.id) {
            Up::S(s) => {
                return match &s.kind {
                    StmtKind::Assign { place, .. } if place.id == cur.id => Some(s),
                    _ => None,
                }
            }
            Up::E(p) if base_of(p).is_some_and(|b| b.id == cur.id) => cur = p,
            Up::E(_) | Up::Top => return None,
        }
    }
}

/// Finds the lending calls from `calls` in the keys of the place `e`.
fn key_calls(e: &Expr, calls: &HashSet<NodeId>, out: &mut HashSet<NodeId>) {
    work(1, &limits::OWN);
    if let ExprKind::Index { index, .. } = &e.kind {
        super::order::any_expr(&index.expr, &mut |x| {
            if calls.contains(&x.id) {
                out.insert(x.id);
            }
            false
        });
    }
    if let Some(b) = base_of(e) {
        key_calls(b, calls, out);
    }
}

/// State while collecting the lending calls of a holder.
struct Trav {
    calls: HashSet<NodeId>,
    /// What has to run before the next one
    pending: Vec<NodeId>,
    /// The parts that use the lent value
    uses: HashSet<NodeId>,
    out: Vec<LendStep>,
}

impl Trav {
    fn new(calls: HashSet<NodeId>) -> Trav {
        Trav {
            calls,
            pending: Vec::new(),
            uses: HashSet::new(),
            out: Vec::new(),
        }
    }
}
