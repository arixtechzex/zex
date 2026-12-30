//! Evaluation order of operands and arguments (spec §4, §16.3).
//!
//! An expression's receiver, arguments and operands are
//! evaluated left to right:
//!
//! - a copied value is read in its turn, including `shared` handles, strings
//!   and views;
//! - a moved value leaves its variable in its turn;
//! - borrowing a place happens once all parts are known: only then is the place
//!   located and are its indexes checked (index expressions themselves are
//!   evaluated in their turn);
//! - a lending call (spec §18.1) starts in its turn, after the parts before it
//!   have been evaluated (`holders.rs`);
//! - a sequence takes its arguments in its turn and runs later (spec §18.2);
//! - `place = value`: first the indexes of the place, then the value, then the
//!   place is located and written. For `x += e` the old value is read after `e`.
//!
//! Most expressions get this for free by evaluating their parts as they're used.
//! For the others, this pass lists the parts to evaluate (and keep) ahead of the
//! expression, and both the interpreter and native code follow the list. There
//! are three kinds of list, all built from the output of `parts`: one per
//! expression or assignment (`facts.early`), one for the arguments of `a?.m(x)`,
//! which run only if `a` is present (`facts.early_safe`), and one before each
//! lending call (`LendStep::pre`).
//!
//! When in doubt, list the part. `turn` only omits a part whose value is
//! known to be the same later: a literal, a temporary that no later part can
//! reach (`Kept::Made`), or a place that no later part changes (see
//! `changes`, which accounts for aliases, moves and calls to closures that
//! captured the place). Listing too much costs a temporary; listing too
//! little miscompiles the program.
//!

use super::holders::Walk;
use super::*;

/// An operand, argument or receiver of an expression.
#[derive(Clone, Copy)]
pub(crate) struct Item<'a> {
    pub(crate) e: &'a Expr,
    pub(crate) mode: UseMode,
}

/// Where a part's value lives while later parts run.
enum Kept {
    /// In the place the part names. The flag says if it has an index.
    Place(Root, bool),
    /// In a temporary no later part can reach.
    Made,
    /// Unknown. It may still be in a place that the part reads.
    Open,
}

impl<'a> Cx<'a> {
    /// Fills in `facts.early` and `facts.early_safe`.
    pub(crate) fn early(&mut self) {
        let w = Walk::program(self.p);
        let tops = self.changed_places(&w);
        let mut changed = HashSet::new();
        for mut e in tops.iter().copied() {
            while let Some(base) = base_of(e) {
                if matches!(e.kind, ExprKind::Index { .. }) {
                    changed.insert(e.id);
                }
                e = base;
            }
        }
        let mut out = HashMap::new();
        let mut safe = HashMap::new();
        for &e in &w.all {
            let Some((items, shuffled)) = self.items(e, changed.contains(&e.id)) else {
                continue;
            };
            // The base of `a[i]` only leads to a place; its value isn't read.
            let way = matches!(e.kind, ExprKind::Index { .. });
            let plan = self.plan(&items, shuffled, way);
            if !plan.is_empty() {
                match self.p.calls.get(&e.id) {
                    Some(c) if c.safe => safe.insert(e.id, plan),
                    _ => out.insert(e.id, plan),
                };
            }
        }
        self.stored_seqs(&w, &tops, &mut out);
        for s in &w.stmts {
            let StmtKind::Assign { place, value, .. } = &s.kind else {
                continue;
            };
            let plan = self.assign_plan(place, &value.expr);
            if !plan.is_empty() {
                out.insert(s.id, plan);
            }
        }
        // Which entries of a plan are kept as a borrow. Native code uses a reference for
        // those, and the place must not change until the part is used.
        let by_id: HashMap<NodeId, &'a Expr> = w.all.iter().map(|e| (e.id, *e)).collect();
        let steps = self.facts.lend_holders.values().flatten();
        let plans = out
            .values()
            .chain(safe.values())
            .chain(steps.map(|st| &st.pre));
        let held: HashSet<NodeId> = plans
            .flatten()
            .filter(|id| by_id.get(id).is_some_and(|e| self.kept_borrowed(e)))
            .copied()
            .collect();
        self.facts.early = out;
        self.facts.early_safe = safe;
        self.facts.held = held;
    }

    /// Whether the value of part `e` of a plan is kept as a borrow of its place
    /// instead of as a copy.
    pub(crate) fn kept_borrowed(&self, e: &'a Expr) -> bool {
        matches!(self.place_of(e), Some((Root::Local(_) | Root::Any, _)))
            && self.is_borrowed(&Item {
                e,
                mode: UseMode::Plain,
            })
    }

    /// A sequence that isn't consumed where it's created (`let s = sq(n)`,
    /// `f(sq(n))`, or one that's evaluated early) must see its arguments as they were
    /// at that point. So anything copied out of a place that gets changed somewhere
    /// goes into a temporary.
    fn stored_seqs(&self, w: &Walk<'a>, tops: &[&'a Expr], out: &mut HashMap<NodeId, Vec<NodeId>>) {
        let is_seq = |e: &Expr| self.is_seq_ty(self.ty_of(e));
        let mut todo: Vec<&'a Expr> = Vec::new();
        for s in &w.stmts {
            if let StmtKind::Let { value, .. } = &s.kind {
                todo.push(&value.expr);
            }
        }
        let steps = self.facts.lend_holders.values().flatten();
        let plans = out.values().chain(steps.map(|st| &st.pre));
        let early: HashSet<NodeId> = plans.flatten().copied().collect();
        for &e in &w.all {
            if early.contains(&e.id) {
                todo.push(e);
            }
            if let ExprKind::Call { args, .. } = &e.kind {
                todo.extend(args.iter().map(|a| &a.value.expr));
            }
        }
        todo.retain(|e| is_seq(e));
        if todo.is_empty() {
            return;
        }
        let mut written: HashSet<NodeId> =
            tops.iter().filter_map(|e| place_root(self.p, e)).collect();
        // Aliases of something that gets changed.
        let names = |of: &HashSet<NodeId>, w: &HashSet<NodeId>| !of.is_disjoint(w);
        let more: Vec<NodeId> = written
            .iter()
            .filter_map(|c| self.stands.get(c))
            .flatten()
            .copied()
            .collect();
        written.extend(more);
        let more = self.stands.iter().filter(|(_, of)| names(of, &written));
        let more: Vec<NodeId> = more.map(|(n, _)| *n).collect();
        written.extend(more);
        while let Some(e) = todo.pop() {
            if !matches!(e.kind, ExprKind::Call { .. }) {
                continue;
            }
            let parts = self.parts(e, false);
            // In `sq(n).map(f)` the first sequence is kept as well.
            todo.extend(parts.iter().map(|i| i.e).filter(|e| is_seq(e)));
            let moves = |i: &Item<'a>| {
                let t = self.ty_of(i.e);
                let held = t.is_none_or(|t| self.has_memory(t, Into::Any, &mut Vec::new()));
                // Anything with heap memory can't change while the sequence exists.
                !self.is_borrowed(i)
                    && !held
                    && match self.place_of(i.e) {
                        Some((Root::Local(c), _)) => written.contains(&c),
                        Some((Root::Any, _)) => true,
                        Some((Root::Lent, _)) | None => false,
                    }
            };
            let Some(last) = parts.iter().rposition(moves) else {
                continue;
            };
            if out.contains_key(&e.id) {
                // Everything up to the last part that has an effect is listed.
                let plan = out.entry(e.id).or_default();
                for i in &parts {
                    if moves(i) && !plan.contains(&i.e.id) {
                        plan.push(i.e.id);
                    }
                }
                continue;
            }
            let mut plan = Vec::new();
            for (k, i) in parts[..=last].iter().enumerate() {
                let later: Vec<&Expr> = parts[k + 1..].iter().map(|i| i.e).collect();
                match moves(i) {
                    true => plan.push(i.e.id),
                    false => self.turn(i, &later, false, &mut plan),
                }
            }
            out.insert(e.id, plan);
        }
    }

    /// The places that are changed under their own name.
    fn changed_places(&self, w: &Walk<'a>) -> Vec<&'a Expr> {
        let mut tops: Vec<&'a Expr> = Vec::new();
        for s in &w.stmts {
            match &s.kind {
                StmtKind::Assign { place, .. } => tops.push(place),
                StmtKind::Let { value, .. } | StmtKind::Yield(Some(value))
                    if value.mode == UseMode::Mut =>
                {
                    tops.push(&value.expr)
                }
                // Depends on how the method called by the loop takes the value.
                StmtKind::Loop {
                    kind: LoopKind::For { iter, mode, .. },
                    ..
                } if loop_takes(self.p, iter, *mode) != UseMode::Plain => tops.push(iter),
                StmtKind::Let { .. }
                | StmtKind::Yield(..)
                | StmtKind::Loop { .. }
                | StmtKind::Const(..)
                | StmtKind::ConstAssert(..)
                | StmtKind::ConstLoop { .. }
                | StmtKind::Defer(..)
                | StmtKind::Expr(..)
                | StmtKind::Error => {}
            }
        }
        for &e in &w.all {
            if let ExprKind::Match {
                mode: UseMode::Mut,
                scrutinee,
                ..
            } = &e.kind
            {
                tops.push(scrutinee);
            }
            let muts = self.parts(e, false).into_iter();
            tops.extend(muts.filter(|i| i.mode == UseMode::Mut).map(|i| i.e));
        }
        tops
    }

    /// The parts of `e` to evaluate, in source order. `changed` says that `e` is a
    /// place being changed, or leads to one.
    ///
    /// On the way to a changed place, `a` in `a[i]` is that place itself, never a copy,
    /// even if its type is copyable (an array).
    pub(crate) fn parts(&self, e: &'a Expr, changed: bool) -> Vec<Item<'a>> {
        let plain = |e: &'a Expr| Item {
            e,
            mode: UseMode::Plain,
        };
        let base_mode = match changed {
            true => UseMode::Mut,
            false => UseMode::Plain,
        };
        match &e.kind {
            ExprKind::Call { callee, args } => {
                let mut out = Vec::new();
                match (self.p.calls.get(&e.id).map(|c| &c.kind), callee.called()) {
                    (Some(CallKind::Method(_) | CallKind::Dyn(_)), Called::Member { base, .. }) => {
                        out.push(Item {
                            e: base,
                            mode: match self.p.recv_modes.get(&e.id) {
                                Some(Mode::Mut) => UseMode::Mut,
                                Some(Mode::Own) => UseMode::Own,
                                Some(Mode::Read | Mode::Const) | None => UseMode::Plain,
                            },
                        })
                    }
                    (Some(CallKind::Value), _) => out.push(plain(callee)),
                    // No receiver: the callee is a name or a method without a base. (`called()`
                    // only returns `Plain` if the callee isn't `a.m`.)
                    (
                        None
                        | Some(
                            CallKind::Fn(_)
                            | CallKind::BuiltinFn(_)
                            | CallKind::Ctor(_)
                            | CallKind::VariantCtor(_)
                            | CallKind::RefinedNew(_)
                            | CallKind::Check(_)
                            | CallKind::FromInt(_)
                            | CallKind::CollectionNew
                            | CallKind::Method(_)
                            | CallKind::Dyn(_),
                        ),
                        _,
                    ) => {}
                }
                out.extend(args.iter().map(|a| Item {
                    e: &a.value.expr,
                    mode: a.value.mode,
                }));
                out
            }
            ExprKind::Index { base, index } => {
                let user = self.p.lend.index_calls.contains_key(&e.id);
                let mode = match user && self.p.lend.lend_calls.get(&e.id) == Some(&Mode::Mut) {
                    true => UseMode::Mut,
                    false if user => UseMode::Plain,
                    false => base_mode,
                };
                let mut out = vec![Item { e: base, mode }];
                // `a[i..]`: the bounds are values, but the range itself isn't one.
                match &index.expr.kind {
                    ExprKind::Range { lo, hi, .. } if !user || lo.is_none() || hi.is_none() => {
                        out.extend(index.expr.eager_children().into_iter().map(plain))
                    }
                    _ => out.push(plain(&index.expr)),
                }
                out
            }
            // Operators on user types are calls.
            ExprKind::Unary { .. } | ExprKind::Binary { .. }
                if self.p.lend.ops.contains_key(&e.id) =>
            {
                let es = e.eager_children();
                let modes = op_modes(self.p, e, es.len());
                es.into_iter()
                    .zip(modes)
                    .map(|(e, mode)| Item { e, mode })
                    .collect()
            }
            ExprKind::Field { base, .. } | ExprKind::Generic { base, .. } => vec![Item {
                e: base,
                mode: base_mode,
            }],
            ExprKind::Tuple(vs) | ExprKind::List(vs) => vs
                .iter()
                .map(|v| Item {
                    e: &v.expr,
                    mode: v.mode,
                })
                .collect(),
            ExprKind::Map(kvs) => kvs
                .iter()
                .flat_map(|(k, v)| {
                    let v = Item {
                        e: &v.expr,
                        mode: v.mode,
                    };
                    [plain(k), v]
                })
                .collect(),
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
            | ExprKind::RepeatList { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Else { .. }
            | ExprKind::Try(..)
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
            | ExprKind::With { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Group(..)
            | ExprKind::Unsafe(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => e.eager_children().into_iter().map(plain).collect(),
        }
    }

    /// The parts of `e` if there's more than one, and whether a call takes its
    /// arguments in a different order.
    fn items(&self, e: &'a Expr, changed: bool) -> Option<(Vec<Item<'a>>, bool)> {
        work(1, &limits::OWN);
        match &e.kind {
            ExprKind::Call { args, .. } => {
                let info = self.p.calls.get(&e.id)?;
                let mut items = self.parts(e, changed);
                let n = items.len() - args.len();
                if info.safe {
                    // `a?.m(x)`: `a` always comes first. The list is about the arguments, which
                    // only run if it's present.
                    items.drain(..n);
                    return Some((items, self.shuffled(&info.args, args)));
                }
                Some((items, self.shuffled(&info.args, args)))
            }
            ExprKind::Binary { .. }
            | ExprKind::Str(_)
            | ExprKind::Tuple(_)
            | ExprKind::List(_)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(_)
            | ExprKind::Range { .. }
            | ExprKind::Index { .. } => Some((self.parts(e, changed), false)),
            ExprKind::Int(..)
            | ExprKind::Float(..)
            | ExprKind::Duration(..)
            | ExprKind::Size(..)
            | ExprKind::Char(..)
            | ExprKind::Bool(..)
            | ExprKind::None
            | ExprKind::CStr(..)
            | ExprKind::Name(..)
            | ExprKind::SelfValue
            | ExprKind::Unary { .. }
            | ExprKind::Else { .. }
            | ExprKind::Try(..)
            | ExprKind::Generic { .. }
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
            | ExprKind::With { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Group(..)
            | ExprKind::Unsafe(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => None,
        }
    }

    /// Whether the arguments have to be evaluated in a different order from the
    /// parameters, which is the order the call takes them in.
    fn shuffled(&self, srcs: &[ArgSrc], args: &'a [Arg]) -> bool {
        let order: Vec<usize> = srcs
            .iter()
            .filter_map(|a| match a {
                ArgSrc::Arg(i) => Some(*i),
                ArgSrc::Default(_) => None,
            })
            .collect();
        if !order.windows(2).any(|w| w[0] > w[1]) {
            return false;
        }
        let busy = |i: usize| !self.simple(&args[i].value.expr);
        if (0..args.len()).filter(|&i| busy(i)).count() > 1 {
            return true;
        }
        // In `f(b: g(mut n), a: n)` the call would read `n` first.
        order.iter().enumerate().any(|(k, &later)| {
            order[k + 1..].iter().any(|&first| {
                first < later
                    && busy(first)
                    && self.reads_changed(&args[later].value.expr, &args[first].value.expr)
            })
        })
    }

    /// Which of `items` to evaluate ahead of the expression, because evaluating them
    /// where they're used could give a different result.
    fn plan(&self, items: &[Item<'a>], shuffled: bool, way: bool) -> Vec<NodeId> {
        let Some(last) = items.iter().rposition(|i| !self.simple(i.e)) else {
            return Vec::new();
        };
        let later =
            |k: usize| -> Vec<&'a Expr> { items[k + 1..=last].iter().map(|i| i.e).collect() };
        // `f(mut xs[g(mut i)], i)`: the place is located after reading `i`.
        let found = &items[last];
        let after = |i: &Item<'a>| self.reads_changed(i.e, found.e);
        let needed = shuffled
            || (0..last).any(|k| self.late(&items[k], &later(k)))
            || found.mode == UseMode::Mut && items[last + 1..].iter().any(after);
        if !needed {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (k, i) in items[..=last].iter().enumerate() {
            self.turn_at(i, &later(k), false, way && k == 0, &mut out);
        }
        out
    }

    /// Whether part `i` would have a different value, or run at a different time, if
    /// `later` ran before its value is used.
    fn late(&self, i: &Item<'a>, later: &[&Expr]) -> bool {
        match self.kept(i.e) {
            // On the way to a place, indexes are checked at the end.
            Kept::Place(root, indexed) => {
                indexed && self.is_borrowed(i)
                    || has_try(i.e)
                    || later.iter().any(|x| self.changes(x, root))
            }
            Kept::Made | Kept::Open if i.mode == UseMode::Mut => true,
            Kept::Made => false,
            Kept::Open => later.iter().any(|x| self.reads_changed(i.e, x)),
        }
    }

    /// Lists what to evaluate for part `i` in its turn, while `later` is still to run.
    /// That's the entire part, unless reading it later gives the same result, or only
    /// the indexes if it's a borrowed place, which gets located once all parts have
    /// run. With `all`, unchanged parts are listed too: code around a lending call
    /// becomes a function that shouldn't have to capture every name.
    pub(crate) fn turn(&self, i: &Item<'a>, later: &[&Expr], all: bool, out: &mut Vec<NodeId>) {
        self.turn_at(i, later, all, false, out)
    }

    /// Like `turn`. `way` means the part only leads to a place (`a` in `a[i]`), which
    /// is located after all parts have run, not read.
    pub(crate) fn turn_at(
        &self,
        i: &Item<'a>,
        later: &[&Expr],
        all: bool,
        way: bool,
        out: &mut Vec<NodeId>,
    ) {
        let e = i.e;
        if let ExprKind::Closure { is_own, .. } = &e.kind {
            // A closure that owns its captures takes them when it's created.
            if *is_own && later.iter().any(|x| self.reads_changed(e, x)) {
                out.push(e.id);
            }
            return;
        }
        let place = self.place_of(e).is_some();
        if !way && !later.is_empty() && self.found_early(i) {
            // Reading `a[k]` does the lookup in its turn. From then on the value borrows `a`,
            // and `k` is no longer needed.
            out.push(e.id);
            return;
        }
        if place && self.is_borrowed(i) {
            return self.pins(e, later, out);
        }
        if i.mode == UseMode::Mut {
            // Part of a value created right here, which stays where it is.
            let mut root = e;
            while let Some(base) = base_of(root) {
                root = base;
            }
            if !self.simple(root) {
                out.push(root.id);
            }
            return self.pins(e, later, out);
        }
        if all && i.mode == UseMode::Plain && self.keepable(e) {
            out.push(e.id);
        } else if !is_literal(e) {
            self.pin(e, later, out);
        }
    }

    /// What we know about the value of `e` while later parts run.
    fn kept(&self, e: &Expr) -> Kept {
        work(1, &limits::OWN);
        if let Some((root, indexed)) = self.place_of(e) {
            return Kept::Place(root, indexed);
        }
        // A sequence holds on to its arguments until it runs (spec §18.2).
        if self.is_seq_ty(self.ty_of(e)) {
            return Kept::Open;
        }
        let made = match &e.kind {
            ExprKind::Int(..)
            | ExprKind::Float(..)
            | ExprKind::Duration(..)
            | ExprKind::Size(..)
            | ExprKind::Char(..)
            | ExprKind::Bool(..)
            | ExprKind::None
            | ExprKind::Str(..)
            | ExprKind::CStr(..)
            | ExprKind::Tuple(..)
            | ExprKind::List(..)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(..)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::As { .. }
            | ExprKind::Closure { .. }
            | ExprKind::Return(..)
            | ExprKind::Fail(..)
            | ExprKind::Break(..)
            | ExprKind::Continue(..)
            | ExprKind::Shared { .. } => true,
            // A choice between copied values copies where it's evaluated.
            ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Else { .. }
            | ExprKind::ConstIf { .. } => !self.is_move_ty(self.ty_of(e)),
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => {
                matches!(self.kept(base), Kept::Made)
            }
            ExprKind::Call { callee, .. } => match self.p.calls.get(&e.id).map(|c| &c.kind) {
                Some(CallKind::Fn(_) | CallKind::Method(_)) => !self.is_deref(callee),
                Some(
                    CallKind::Value
                    | CallKind::Ctor(_)
                    | CallKind::VariantCtor(_)
                    | CallKind::FromInt(_)
                    | CallKind::CollectionNew,
                ) => true,
                // Some of them return their argument.
                Some(
                    CallKind::Dyn(_)
                    | CallKind::BuiltinFn(_)
                    | CallKind::RefinedNew(_)
                    | CallKind::Check(_),
                )
                | None => false,
            },
            ExprKind::Name(..)
            | ExprKind::SelfValue
            | ExprKind::Try(..)
            | ExprKind::Generic { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::Block(..)
            | ExprKind::With { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Group(..)
            | ExprKind::Unsafe(..)
            | ExprKind::Error => false,
        };
        match made {
            true => Kept::Made,
            false => Kept::Open,
        }
    }

    /// Whether running `x` can change something that `e` reads.
    fn reads_changed(&self, e: &Expr, x: &Expr) -> bool {
        work(1, &limits::OWN);
        any_expr(e, &mut |r| match &r.kind {
            ExprKind::Name(_) | ExprKind::SelfValue | ExprKind::Field { .. } => self
                .place_of(r)
                .is_some_and(|(root, _)| self.changes(x, root)),
            ExprKind::Call { callee, .. } => self.is_deref(callee) && self.has_effect(x),
            _ => false,
        })
    }

    /// `place = value`: indexes of the place first, then the value, and then
    /// the place is located.
    fn assign_plan(&self, place: &'a Expr, value: &'a Expr) -> Vec<NodeId> {
        let Some((root, indexed)) = self.place_of(place) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let has_value = !self.simple(value);
        if !has_value && !indexed {
            return out;
        }
        let rest: &[&Expr] = if has_value { &[value] } else { &[] };
        self.pins(place, rest, &mut out);
        let moved_by_value = !matches!(place.kind, ExprKind::Name(_) | ExprKind::SelfValue)
            && has_value
            && self.changes(value, root);
        if has_value && (indexed || moved_by_value) {
            out.push(value.id);
        }
        out
    }

    /// Lists `e` for early evaluation, unless reading it later is equivalent.
    fn pin(&self, e: &'a Expr, later: &[&Expr], out: &mut Vec<NodeId>) {
        let same = self.simple(e)
            && match self.place_of(e) {
                Some((root, _)) => !later.iter().any(|x| self.changes(x, root)),
                None => true,
            };
        if !same {
            out.push(e.id);
        }
    }

    /// Lists the index expressions of the place `e`, innermost first.
    pub(crate) fn pins(&self, e: &'a Expr, later: &[&Expr], out: &mut Vec<NodeId>) {
        work(1, &limits::OWN);
        if self.p.lend.lend_calls.contains_key(&e.id) {
            // Its index is an argument, needed when the call starts.
            return;
        }
        match &e.kind {
            ExprKind::Field { base, .. } | ExprKind::Generic { base, .. } => {
                self.pins(base, later, out)
            }
            // By its turn we know if the call lends.
            ExprKind::Try(x) if self.lends_in(x) => {
                self.pins(x, later, out);
                out.push(e.id);
            }
            ExprKind::Index { base, index } => {
                // The indexes in `base` are read before this one runs.
                let mut then = vec![&index.expr];
                then.extend(later);
                self.pins(base, &then, out);
                match &index.expr.kind {
                    ExprKind::Range { lo, hi, .. } => {
                        if let Some(lo) = lo {
                            let mut then: Vec<&Expr> = hi.as_deref().into_iter().collect();
                            then.extend(later);
                            self.pin(lo, &then, out);
                        }
                        if let Some(hi) = hi {
                            self.pin(hi, later, out);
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
                    | ExprKind::Else { .. }
                    | ExprKind::Try(..)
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
                    | ExprKind::With { .. }
                    | ExprKind::ConstIf { .. }
                    | ExprKind::Spawn(..)
                    | ExprKind::Select(..)
                    | ExprKind::Group(..)
                    | ExprKind::Unsafe(..)
                    | ExprKind::Shared { .. }
                    | ExprKind::Error => self.pin(&index.expr, later, out),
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
            | ExprKind::Else { .. }
            | ExprKind::Try(..)
            | ExprKind::Call { .. }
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
            | ExprKind::With { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Group(..)
            | ExprKind::Unsafe(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => {}
        }
    }

    /// Whether the item reads an element `a[k]`, or part of one, that's borrowed and
    /// not copied. The lookup then happens in its turn, and from there on the value
    /// borrows `a`. By contrast, a place that's changed or borrowed with `mut` is
    /// located after all parts have run.
    pub(crate) fn found_early(&self, i: &Item<'a>) -> bool {
        i.mode == UseMode::Plain
            && matches!(self.place_of(i.e), Some((Root::Local(_) | Root::Any, true)))
            && self.is_borrowed(i)
    }

    /// Whether the item borrows its place.
    pub(crate) fn is_borrowed(&self, i: &Item<'a>) -> bool {
        match i.mode {
            UseMode::Mut => true,
            UseMode::Own => false,
            UseMode::Plain => {
                self.is_move_ty(self.ty_of(i.e)) || self.p.lend.views.contains_key(&i.e.id)
            }
        }
    }

    /// Whether evaluating `e` has no effects and can't fail.
    fn simple(&self, e: &Expr) -> bool {
        work(1, &limits::OWN);
        match &e.kind {
            ExprKind::Name(_) | ExprKind::SelfValue | ExprKind::Closure { .. } => true,
            ExprKind::Field { base, .. } => self.p.res.contains_key(&e.id) || self.simple(base),
            ExprKind::Generic { base, .. } => self.simple(base),
            ExprKind::Int(..)
            | ExprKind::Float(..)
            | ExprKind::Duration(..)
            | ExprKind::Size(..)
            | ExprKind::Char(..)
            | ExprKind::Bool(..)
            | ExprKind::None
            | ExprKind::Str(..)
            | ExprKind::CStr(..)
            | ExprKind::Tuple(..)
            | ExprKind::List(..)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(..)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Else { .. }
            | ExprKind::Try(..)
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::As { .. }
            | ExprKind::If { .. }
            | ExprKind::Match { .. }
            | ExprKind::Block(..)
            | ExprKind::Return(..)
            | ExprKind::Fail(..)
            | ExprKind::Break(..)
            | ExprKind::Continue(..)
            | ExprKind::With { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Group(..)
            | ExprKind::Unsafe(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => is_literal(e),
        }
    }

    /// If `e` reads a place: its root, and whether it involves an index.
    fn place_of(&self, e: &Expr) -> Option<(Root, bool)> {
        work(1, &limits::OWN);
        if self.p.lend.lend_calls.contains_key(&e.id) {
            return Some((Root::Lent, false));
        }
        match &e.kind {
            ExprKind::Name(_) | ExprKind::SelfValue => match self.p.res.get(&e.id) {
                Some(Res::Local(id)) => Some((Root::Local(*id), false)),
                Some(Res::Def(d)) if matches!(self.p.def(*d).kind, DefKind::Static { .. }) => {
                    Some((Root::Any, false))
                }
                _ => None,
            },
            ExprKind::Field { base, .. } if !self.p.res.contains_key(&e.id) => Some((
                self.place_of(base)?.0.through(self, base),
                self.place_of(base)?.1,
            )),
            ExprKind::Field { .. } => match self.p.res.get(&e.id) {
                Some(Res::Def(d)) if matches!(self.p.def(*d).kind, DefKind::Static { .. }) => {
                    Some((Root::Any, false))
                }
                _ => None,
            },
            ExprKind::Index { base, .. } if !self.p.lend.index_calls.contains_key(&e.id) => {
                Some((self.place_of(base)?.0.through(self, base), true))
            }
            ExprKind::Try(x) if self.lends_in(x) => self.place_of(x),
            // `p.deref()` is the place that a raw pointer points to.
            ExprKind::Call { callee, .. } if self.is_deref(callee) => match callee.called() {
                Called::Member { base, .. } if self.simple(base) => Some((Root::Any, false)),
                Called::Member { .. } | Called::Plain(_) => None,
            },
            ExprKind::Generic { base, .. } => self.place_of(base),
            ExprKind::Int(..)
            | ExprKind::Float(..)
            | ExprKind::Duration(..)
            | ExprKind::Size(..)
            | ExprKind::Char(..)
            | ExprKind::Bool(..)
            | ExprKind::None
            | ExprKind::Str(..)
            | ExprKind::CStr(..)
            | ExprKind::Tuple(..)
            | ExprKind::List(..)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(..)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Else { .. }
            | ExprKind::Try(..)
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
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
            | ExprKind::With { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Group(..)
            | ExprKind::Unsafe(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => None,
        }
    }

    fn is_raw(&self, e: &Expr) -> bool {
        self.ty_of(e)
            .is_some_and(|t| matches!(self.p.types.get(t), Ty::Raw(_)))
    }

    /// Whether calling `callee` yields the target of a raw pointer.
    fn is_deref(&self, callee: &Expr) -> bool {
        matches!(callee.called(), Called::Member { base, name } if name.name == "deref" && self.is_raw(base))
    }

    /// Whether evaluating `e` may change or move the place with this root.
    fn changes(&self, e: &Expr, root: Root) -> bool {
        work(1, &limits::OWN);
        match root {
            Root::Local(c) => {
                // `c` may itself be a borrow or view. Collect what it refers to, plus all
                // other names for that.
                let mut same = HashSet::from([c]);
                if let Some(of) = self.stands.get(&c) {
                    same.extend(of);
                }
                let others =
                    |(n, of): (&NodeId, &HashSet<NodeId>)| (!of.is_disjoint(&same)).then_some(*n);
                let names: Vec<NodeId> = self.stands.iter().filter_map(others).collect();
                same.extend(names);
                same.iter().any(|&c| mutates_expr(self.p, e, c))
                    || any_expr(e, &mut |x| {
                        self.facts.moves.contains(&x.id)
                            && place_root(self.p, x).is_some_and(|r| same.contains(&r))
                            || self.runs_for(x, &same)
                    })
            }
            Root::Any => self.has_effect(e),
            Root::Lent => false,
        }
    }

    /// Whether `x` names something that borrows from `of` and may contain a
    /// closure. Wherever it's passed on to, that closure could be called and
    /// change its captures.
    fn runs_for(&self, x: &Expr, of: &HashSet<NodeId>) -> bool {
        matches!(x.kind, ExprKind::Name(_) | ExprKind::SelfValue)
            && place_root(self.p, x).is_some_and(|n| of.contains(&n))
            && self
                .ty_of(x)
                .is_some_and(|t| self.has_code(t, &mut Vec::new()))
    }

    /// Whether a value of this type may contain a function value.
    fn has_code(&self, t: TyId, seen: &mut Vec<DefId>) -> bool {
        work(1, &limits::OWN);
        // Refined types are followed through their shape, after `seen`.
        match self.p.types.get(t) {
            Ty::Fn(..) | Ty::Seq(..) => true,
            Ty::List(a)
            | Ty::Set(a)
            | Ty::Opt(a)
            | Ty::Array(a, _)
            | Ty::Range(a)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Cell(a)
            | Ty::Lend(a, _) => self.has_code(*a, seen),
            Ty::Map(a, b) | Ty::Res(a, b) => self.has_code(*a, seen) || self.has_code(*b, seen),
            Ty::Tuple(ts) => ts.iter().any(|a| self.has_code(*a, seen)),
            Ty::Adt(d, args) => {
                if args.iter().any(|a| self.has_code(*a, seen)) {
                    return true;
                }
                if seen.contains(d) {
                    return false;
                }
                seen.push(*d);
                match self.p.type_info.get(d).map(|i| &i.shape) {
                    Some(Shape::Record(fs)) => fs.iter().any(|f| self.has_code(f.ty, seen)),
                    Some(Shape::Choice(vs)) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().flatten())
                        .any(|f| self.has_code(f.ty, seen)),
                    Some(Shape::Refined(a)) => self.has_code(*a, seen),
                    Some(Shape::Opaque | Shape::Pending) | None => false,
                }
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
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_)
            // Whatever is behind an interface or type parameter was created elsewhere, and
            // borrowing closures can't get there.
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy => false,
        }
    }

    /// Contains a call or a block, i.e. something that may write memory.
    fn has_effect(&self, e: &Expr) -> bool {
        any_expr(e, &mut |x| {
            matches!(x.kind, ExprKind::Call { .. })
                || self.p.lend.index_calls.contains_key(&x.id)
                || self.p.lend.ops.contains_key(&x.id)
                || !sub_blocks(x).is_empty()
        })
    }

    /// Whether `e` is, or reads a place in, the value of a lending call. The order of
    /// such loans is up to `lend_holders`.
    pub(crate) fn lends_in(&self, e: &Expr) -> bool {
        work(1, &limits::OWN);
        self.p.lend.lend_calls.contains_key(&e.id)
            || match &e.kind {
                ExprKind::Field { base, .. }
                | ExprKind::SafeField { base, .. }
                | ExprKind::Index { base, .. }
                | ExprKind::Generic { base, .. } => self.lends_in(base),
                ExprKind::Try(x) | ExprKind::As { expr: x, .. } => self.lends_in(x),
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
                | ExprKind::Call { .. }
                | ExprKind::DotIndex { .. }
                | ExprKind::If { .. }
                | ExprKind::Match { .. }
                | ExprKind::Block(..)
                | ExprKind::Closure { .. }
                | ExprKind::Return(..)
                | ExprKind::Fail(..)
                | ExprKind::Break(..)
                | ExprKind::Continue(..)
                | ExprKind::With { .. }
                | ExprKind::ConstIf { .. }
                | ExprKind::Spawn(..)
                | ExprKind::Select(..)
                | ExprKind::Group(..)
                | ExprKind::Unsafe(..)
                | ExprKind::Shared { .. }
                | ExprKind::Error => false,
            }
    }
}

/// What a place belongs to.
#[derive(Clone, Copy)]
enum Root {
    Local(NodeId),
    /// A `static var` or memory behind a raw pointer: any call
    /// may change it.
    Any,
    /// The value of a lending call. Nothing else can reach it during the loan.
    Lent,
}

impl Root {
    /// The root of something inside `base`.
    fn through(self, cx: &Cx, base: &Expr) -> Root {
        if cx.is_raw(base) {
            Root::Any
        } else {
            self
        }
    }
}

/// If `e` names a part of something, what that is.
pub(crate) fn base_of(e: &Expr) -> Option<&Expr> {
    match &e.kind {
        ExprKind::Field { base, .. }
        | ExprKind::Index { base, .. }
        | ExprKind::Generic { base, .. } => Some(base),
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
        | ExprKind::Try(..)
        | ExprKind::Call { .. }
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
        | ExprKind::With { .. }
        | ExprKind::ConstIf { .. }
        | ExprKind::Spawn(..)
        | ExprKind::Select(..)
        | ExprKind::Group(..)
        | ExprKind::Unsafe(..)
        | ExprKind::Shared { .. }
        | ExprKind::Error => None,
    }
}

/// Whether `e` names a part of the result of a `try`.
fn has_try(e: &Expr) -> bool {
    matches!(e.kind, ExprKind::Try(_)) || base_of(e).is_some_and(has_try)
}

fn is_literal(e: &Expr) -> bool {
    match &e.kind {
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Duration(_)
        | ExprKind::Size(_)
        | ExprKind::Char(_)
        | ExprKind::Bool(_)
        | ExprKind::None
        | ExprKind::Closure { .. } => true,
        ExprKind::Str(parts) => parts.iter().all(|p| !matches!(p, StrPart::Interp { .. })),
        ExprKind::Unary { expr, .. } => {
            matches!(expr.kind, ExprKind::Int(_) | ExprKind::Float(_))
        }
        ExprKind::CStr(..)
        | ExprKind::Name(..)
        | ExprKind::SelfValue
        | ExprKind::Tuple(..)
        | ExprKind::List(..)
        | ExprKind::RepeatList { .. }
        | ExprKind::Map(..)
        | ExprKind::Binary { .. }
        | ExprKind::Range { .. }
        | ExprKind::Else { .. }
        | ExprKind::Try(..)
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
        | ExprKind::Return(..)
        | ExprKind::Fail(..)
        | ExprKind::Break(..)
        | ExprKind::Continue(..)
        | ExprKind::With { .. }
        | ExprKind::ConstIf { .. }
        | ExprKind::Spawn(..)
        | ExprKind::Select(..)
        | ExprKind::Group(..)
        | ExprKind::Unsafe(..)
        | ExprKind::Shared { .. }
        | ExprKind::Error => false,
    }
}

/// Whether `f` holds for `e` or any expression in it.
pub(crate) fn any_expr(e: &Expr, f: &mut dyn FnMut(&Expr) -> bool) -> bool {
    work(1, &limits::OWN);
    f(e) || sub_exprs(e).into_iter().any(|x| any_expr(x, f))
        || sub_blocks(e).into_iter().any(|b| any_block(b, f))
}

fn any_block(b: &Block, f: &mut dyn FnMut(&Expr) -> bool) -> bool {
    work(1, &limits::OWN);
    b.stmts.iter().any(|s| {
        let (es, bs) = stmt_exprs(s);
        es.into_iter().any(|e| any_expr(e, f)) || bs.into_iter().any(|b| any_block(b, f))
    })
}
