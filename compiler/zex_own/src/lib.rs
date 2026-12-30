//! zex_own: flow-sensitive ownership and borrow checking.
//!
//! Runs on the checked [`Program`], after `zex_check` and before anything is
//! executed. Checks that only need types (`E0504` to `E0510`) live in `zex_check`;
//! here we do the ones that depend on control flow:
//!
//! 1. classify every local as an owner, a read borrow, a `mut` borrow or a copy,
//!    and turn every place expression into `root + path`;
//! 2. in a backward pass, compute which locals are still used later at each
//!    expression (the "until its last use" of the table in spec §16.3);
//! 3. in a forward pass, track whether each owner is full, empty or maybe empty,
//!    and check every read, change, `mut` borrow and move against the borrows
//!    open at that point.

mod cells;
mod holders;
mod map;
mod order;
mod val;

pub use holders::{exprs_by_id, LendStep};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use zex_check::program::{ArgSrc, CallKind, DefKind, Program, Res, Shape};
use zex_check::types::{DefId, Ty, TyId};
use zex_syntax::ast::*;
use zex_syntax::diag::Diagnostic;
use zex_syntax::limits::{self, work};
use zex_syntax::span::Span;
use zex_syntax::Diags;

use map::Map;
use val::{add_loan, add_loans, add_names, Into, Leave, Root, Val, What};

/// What a local binding is in terms of ownership (spec §16).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocalKind {
    Owner,
    ReadBorrow,
    MutBorrow,
    Copy,
}

/// Result of the ownership check, for the interpreter and later passes.
#[derive(Default)]
pub struct OwnFacts {
    /// Kind of each local, by binding id.
    pub kinds: HashMap<NodeId, LocalKind>,
    /// Ids of place expressions whose value is moved out of a variable.
    pub moves: HashSet<NodeId>,
    /// Ids of `x else ...` expressions where `x` is a variable and the right side takes
    /// its error. The variable is empty there.
    pub err_takes: HashSet<NodeId>,
    /// Borrowing names that are still used later: before each statement, and in
    /// `live_after` also after each statement and each expression in `moves`. Only
    /// filled in if the program has a type with `Drop`, since only then does it matter
    /// when a name was last used.
    pub live_before: HashMap<NodeId, Vec<NodeId>>,
    pub live_after: HashMap<NodeId, Vec<NodeId>>,
    /// The expressions and statements at which the loans of directly used lending calls
    /// end, each with its calls (spec §18.1).
    pub lend_holders: HashMap<NodeId, Vec<LendStep>>,
    /// Parts of an expression or assignment to evaluate and keep beforehand, in this
    /// order (spec §4, §16.3; see `order.rs`).
    pub early: HashMap<NodeId, Vec<NodeId>>,
    /// Same for the arguments of `a?.m(x, y)`, which run once we know
    /// that `a` is present.
    pub early_safe: HashMap<NodeId, Vec<NodeId>>,
    /// Those parts from the plans above (and from `LendStep::pre`) that are kept
    /// as a borrow of their place and not as a copy. The place must not change
    /// until the part is used.
    pub held: HashSet<NodeId>,
    /// Copied arguments whose source may be changed while the function runs, like
    /// `f(s, mut s)` with a `str`. The function needs a copy with its own
    /// reference count. Also contains names bound by copy in a `match` if the arm
    /// changes the matched value.
    pub keep: HashSet<NodeId>,
    /// Captures (as in `Program::captures`) of closures passed to a `group`.
    /// `Some(changes)` marks a borrowed one.
    pub lent: HashMap<NodeId, Vec<Option<bool>>>,
}

/// Checks all functions, methods and tests of the program.
pub fn check(p: &Program) -> (OwnFacts, Diags) {
    let mut cx = Cx {
        p,
        self_view: false,
        diags: Diags::default(),
        seen: HashSet::new(),
        facts: OwnFacts::default(),
        after: HashMap::new(),
        before: HashMap::new(),
        fx: Fx::default(),
        calls: HashMap::new(),
        closure_loans: HashMap::new(),
        seen_held: HashMap::new(),
        last_nameless: u32::MAX,
        spans: HashMap::new(),
        view_calls: HashSet::new(),
        reported: HashSet::new(),
        leaving: HashSet::new(),
        unheld: HashSet::new(),
        lent_fns: HashSet::new(),
        read_names: HashSet::new(),
        unused: HashSet::new(),
        defaults: HashMap::new(),
        consts: HashMap::new(),
        anywhere: false,
        told: HashSet::new(),
        copied: HashMap::new(),
        gone: Vec::new(),
        stands: HashMap::new(),
        keys_done: Vec::new(),
    };
    let done = limits::within(limits::OWNERSHIP, p.sm.bytes(), || cx.program());
    if let Err(t) = done {
        cx.diags.push(t.diagnostic());
    }
    (cx.facts, cx.diags)
}

// ---- places

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Comp {
    Field(String),
    /// Any element of a collection. Indexes are never told apart (spec §16.3, rule 3).
    Index,
    /// The result of the call, which may be any part of the place up to here. Whatever
    /// follows is a part of that.
    Given(NodeId),
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Place {
    root: NodeId,
    path: Vec<Comp>,
    /// Somewhere inside the place: a view borrows it, but doesn't
    /// say which part.
    within: bool,
}

impl Place {
    fn extend(&self, more: &[Comp]) -> Place {
        if self.within {
            return self.clone();
        }
        let mut path = self.path.clone();
        if let [Comp::Given(_), ..] = more {
            // Already the result of another call, so any part of the same place. This keeps
            // paths from growing when a value is repeatedly made from itself in a loop.
            let at = path.iter().position(|c| matches!(c, Comp::Given(_)));
            path.truncate(at.unwrap_or(path.len()));
        }
        path.extend_from_slice(more);
        Place {
            root: self.root,
            path,
            within: false,
        }
    }
}

/// Two places overlap if one path is a prefix of the other.
fn overlaps(a: &Place, b: &Place) -> bool {
    let differ = a.path.iter().zip(&b.path).find(|(x, y)| x != y);
    // Only two different fields of the same value are certain to be disjoint.
    a.root == b.root && !matches!(differ, Some((Comp::Field(_), Comp::Field(_))))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LoanKind {
    Read,
    Mut,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Loan {
    place: Place,
    kind: LoanKind,
}

/// What a name borrows.
#[derive(Clone, Debug, PartialEq)]
struct Borrow {
    /// The places the name stands for; empty if it has its own value.
    loans: Vec<Loan>,
    /// Borrows held by the name's value (a view, a `Seq` or a
    /// borrowing closure).
    held: Vec<Loan>,
    /// Names this borrow was made from; reborrowing uses their loans.
    parents: Vec<NodeId>,
    /// Where the borrow starts
    span: Span,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    Param,
    Let,
    LoopVar,
    Pattern,
    /// The `err` in `x else ...`
    Err,
    Closure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Owner,
    Copy,
    Borrow {
        mutable: bool,
        origin: Origin,
    },
    /// A variable of an enclosing function, used in a closure body
    Captured,
    /// The `err` in `a else b`, and anything else we don't track
    Untracked,
}

// ---- owner states

#[derive(Clone, Copy, Debug)]
enum OSt {
    Full,
    /// Moved, at the span
    Empty(Span),
    /// Moved on some path, at the span
    Maybe(Span),
}

impl OSt {
    fn rank(self) -> u8 {
        match self {
            OSt::Full => 0,
            OSt::Empty(_) => 1,
            OSt::Maybe(_) => 2,
        }
    }
}

fn join_st(a: OSt, b: OSt) -> OSt {
    match (a, b) {
        (OSt::Full, OSt::Full) => OSt::Full,
        (OSt::Empty(s), OSt::Empty(_)) => OSt::Empty(s),
        (OSt::Maybe(s), _) | (_, OSt::Maybe(s)) => OSt::Maybe(s),
        (OSt::Full, OSt::Empty(s)) | (OSt::Empty(s), OSt::Full) => OSt::Maybe(s),
    }
}

#[derive(Clone, Debug)]
struct State {
    reach: bool,
    owners: Map<OSt>,
    borrows: Map<Rc<Borrow>>,
}

impl Default for State {
    fn default() -> State {
        State {
            reach: true,
            owners: Map::default(),
            borrows: Map::default(),
        }
    }
}

impl State {
    fn unreachable() -> State {
        State {
            reach: false,
            owners: Map::default(),
            borrows: Map::default(),
        }
    }

    fn join(&self, o: &State) -> State {
        if !self.reach {
            return o.clone();
        }
        if !o.reach {
            return self.clone();
        }
        let owners = |a: &OSt, b: &OSt| {
            let same = matches!(a, OSt::Maybe(_)) || a.rank() == b.rank();
            (!same).then(|| join_st(*a, *b))
        };
        // A name may borrow whatever it borrows on any of the paths.
        let borrows = |a: &Rc<Borrow>, b: &Rc<Borrow>| {
            if Rc::ptr_eq(a, b) || a == b {
                return None;
            }
            let mut a = Borrow::clone(a);
            add_loans(&mut a.loans, &b.loans);
            add_loans(&mut a.held, &b.held);
            add_names(&mut a.parents, &b.parents);
            Some(Rc::new(a))
        };
        State {
            reach: true,
            owners: self.owners.join(&o.owners, &owners),
            borrows: self.borrows.join(&o.borrows, &borrows),
        }
    }

    fn same(&self, o: &State) -> bool {
        self.reach == o.reach
            && self
                .owners
                .all_same(&o.owners, &|v, w| v.rank() == w.rank())
            && self.borrows.all_same(&o.borrows, &|v, w| {
                Rc::ptr_eq(v, w) || v.loans.len() == w.loans.len() && v.held.len() == w.held.len()
            })
    }
}

fn join_all(states: &[State]) -> State {
    states
        .iter()
        .fold(State::unreachable(), |acc, s| acc.join(s))
}

// ---- context

/// Locals that are still used later, each with the span of one such use.
type Live = Map<Span>;

#[derive(Default)]
struct LoopFx {
    label: Option<String>,
    breaks: Vec<State>,
    conts: Vec<State>,
    /// Number of blocks with `defer`s around the loop
    defers: usize,
}

/// Forward state of the function being checked.
#[derive(Default)]
struct Fx<'a> {
    state: State,
    kinds: HashMap<NodeId, Kind>,
    /// Everything that can be borrowed from, and the number of the youngest.
    roots: HashMap<NodeId, Root>,
    next: u32,
    nameless: HashMap<(NodeId, u32), NodeId>,
    /// Outer variables changed by the closure being checked.
    changed: HashSet<NodeId>,
    /// Variables that a `spawn` body has its own copy of (spec §28).
    copied: HashSet<NodeId>,
    /// Loans of the active loops (`loop x in xs` borrows `xs`).
    loop_loans: Vec<(Place, LoanKind, Span, Vec<NodeId>)>,
    /// Loans held by the active `with` blocks, with the id of the `with` (spec §18.1).
    with_loans: Vec<(Loan, NodeId, Span)>,
    /// Keys of places passed as `mut` or moved. They stay borrowed until the call
    /// starts, i.e. while later arguments run.
    arg_keys: Vec<(Loan, NodeId, Span)>,
    /// Variables whose value was moved into a part of an expression that's
    /// still being evaluated.
    given: Vec<(NodeId, Span)>,
    /// For the active match arms: the names bound, and the value matched.
    matched: Vec<(Vec<NodeId>, Vec<Place>)>,
    /// What unnamed values use when they're dropped at the end of the statement, with
    /// the expression that creates each.
    temps: Vec<(Loan, NodeId, Span)>,
    /// Active guards. Anything older than the given number can't be moved.
    guards: Vec<u32>,
    loops: Vec<LoopFx>,
    /// The `defer`s of the active blocks, each with the state it may run in.
    /// A panic can end the block anywhere after the `defer`, and in a
    /// sequence so can a `yield`.
    defers: Vec<Vec<(&'a Expr, State)>>,
    /// The `defer`s being run, nested, as block number and index within it; those
    /// before it are still pending. The third number is the first of its own blocks.
    runs: Vec<(usize, usize, usize)>,
    /// The function returns `Seq<own T>`: yielded values are given away, and the caller
    /// may keep them after the function ends (spec §19, rule 3).
    yields_own: bool,
    /// Loans of the values yielded by such a function, with the `yield` and its value.
    /// A `yield` doesn't end the function and the caller may still hold the value, so
    /// these last until the function ends.
    yielded: Vec<(Loan, NodeId, Span)>,
}

struct Cx<'a> {
    p: &'a Program,
    /// Whether `Self` in the interface being checked can be a view.
    self_view: bool,
    diags: Diags,
    seen: HashSet<(&'static str, Span)>,
    facts: OwnFacts,
    /// Locals live right after each expression and statement.
    after: HashMap<NodeId, Live>,
    before: HashMap<NodeId, Live>,
    fx: Fx<'a>,
    /// What the results of lending calls, sequence calls and calls returning a view
    /// depend on (spec §18 and §19, rule 3).
    calls: HashMap<NodeId, Val>,
    /// The loans of borrowing closures.
    closure_loans: HashMap<NodeId, Vec<Loan>>,
    /// Ids for unnamed roots, counting down from the maximum.
    last_nameless: u32,
    /// What a variable, or part of one, held at the time it was read.
    seen_held: HashMap<NodeId, Vec<Loan>>,
    /// Where each variable is declared.
    spans: HashMap<NodeId, Span>,
    /// Calls whose result borrows the arguments only because it's a view (spec §19,
    /// rule 3); needed for messages.
    view_calls: HashSet<Span>,
    /// Borrows that already caused a conflict error, by start and by holder. Each
    /// borrowing mistake is reported once.
    reported: HashSet<Span>,
    /// The owners each borrow or view may refer to, anywhere in the function.
    stands: HashMap<NodeId, HashSet<NodeId>>,
    /// Keys of changed places that `hold_keys` evaluated before the right side. Skipped
    /// when the place itself is evaluated.
    keys_done: Vec<NodeId>,
    /// Variables used as the final value of a block or arm.
    leaving: HashSet<NodeId>,
    /// Values that `let` and `var` can't hold (E0734). Suppresses further errors about them.
    unheld: HashSet<NodeId>,
    /// Names of values containing a function that we can't prove owns its captures
    /// (`Cx::owns_fn`). They keep their value and can't give it away.
    lent_fns: HashSet<NodeId>,
    /// Names that a pattern binds to something a view borrows for reading. Nothing can
    /// be changed through them, not even in a `match mut`.
    read_names: HashSet<NodeId>,
    /// Final expressions of blocks whose value is unused.
    unused: HashSet<NodeId>,
    /// Default values of parameters and fields.
    defaults: HashMap<NodeId, &'a Expr>,
    /// Values of constants declared inside bodies, by declaration.
    consts: HashMap<NodeId, &'a Expr>,
    /// Set while checking `defer`s for exits that aren't in the source.
    anywhere: bool,
    /// Unnamed values that a view was found to outlive.
    told: HashSet<NodeId>,
    /// Borrowed values that become part of a new one, along with their type if it
    /// doesn't contain a `Cell` by itself (cells.rs).
    copied: HashMap<NodeId, TyId>,
    /// Arguments holding a borrow of something a later argument moves, and where.
    gone: Vec<(Span, Span)>,
}

/// How the value of an expression is taken.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ctx {
    Read,
    /// `own e`
    Move,
    /// `return e`, `fail e` or the final expression of a function body
    MoveOut,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Acc {
    Read,
    Write,
    MutBorrow,
    Move,
}

/// A borrow made by an argument of the call being checked.
pub(crate) struct ArgLoan {
    places: Vec<Place>,
    /// `None` means a move
    kind: Option<LoanKind>,
    parents: Vec<NodeId>,
    arg: NodeId,
    span: Span,
    /// The argument is the result of a call and not a place, so it could have been
    /// computed before the call
    hoist: bool,
    /// The function gets a copy of the place's value
    copy: bool,
    /// ... and what it returns may point into memory of the value
    parts: bool,
    /// The places were full when the argument was evaluated
    full: bool,
    /// The argument isn't the place itself but holds a borrow of it
    holds: bool,
}

/// A loan that's open at some point.
struct Open {
    place: Place,
    kind: LoanKind,
    by: Option<NodeId>,
    /// Names that may still be used without conflicting with the loan: its holder, or
    /// the variables of the active loop.
    holders: Vec<NodeId>,
    start: Span,
    later: Option<Span>,
}

impl<'a> Cx<'a> {
    fn program(&mut self) {
        let p = self.p;
        for m in &p.modules {
            for item in &m.ast.items {
                self.values(&item.kind);
            }
        }
        // Functions returning `Seq<own T>`, by declaration.
        let mut seqs = HashSet::new();
        work(p.defs.len(), &limits::OWN);
        for (i, def) in p.defs.iter().enumerate() {
            if let DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::IfaceMethod { .. } =
                def.kind
            {
                let d = DefId(i as u32);
                let ret = p.fn_sigs.get(&d).map(|s| p.types.get(s.ret));
                if matches!(ret, Some(Ty::Seq(_, Mode::Own))) {
                    seqs.insert(p.fn_decl(d).id);
                }
            }
        }
        for (mi, m) in p.modules.iter().enumerate() {
            for (ii, item) in m.ast.items.iter().enumerate() {
                match &item.kind {
                    ItemKind::Fn(f) => self.fn_decl(f, &seqs),
                    ItemKind::Type(t) => {
                        if let TypeBody::Members(ms) = &t.body {
                            for mem in ms {
                                if let Member::Method(f) = mem {
                                    self.fn_decl(f, &seqs);
                                }
                            }
                        }
                    }
                    ItemKind::Interface(i) => {
                        work(p.type_info.len(), &limits::OWN);
                        self.self_view = p.type_info.values().any(|t| {
                            t.is_view && t.impls.iter().any(|d| {
                                let def = p.def(*d);
                                def.module == mi
                                    && matches!(def.kind, DefKind::Interface { item } if item == ii)
                            })
                        });
                        for f in &i.methods {
                            self.fn_decl(f, &seqs);
                        }
                        self.self_view = false;
                    }
                    ItemKind::Test(t) => self.body(&[], &t.body, false, false),
                    _ => {}
                }
            }
        }
        self.lend_holders();
        self.early();
        self.keep_live();
        self.cells();
        self.said_twice();
    }

    // ---- helpers

    /// The type of the value before any implicit conversion.
    fn ty_of(&self, e: &Expr) -> Option<TyId> {
        self.p
            .raw_tys
            .get(&e.id)
            .or_else(|| self.p.expr_ty.get(&e.id))
            .copied()
    }

    fn is_move_ty(&self, t: Option<TyId>) -> bool {
        match t {
            Some(t) => {
                !self.p.is_copy(t)
                    && !matches!(self.p.types.get(t), Ty::Error | Ty::Never | Ty::Void)
            }
            None => false,
        }
    }

    fn local_is_move(&self, id: NodeId) -> bool {
        self.is_move_ty(self.p.local_tys.get(&id).copied())
    }

    /// Whether a value of the type is a closure, which may borrow.
    /// Refined types count as their base. Closures can also be inside
    /// `T?`, `T ! E`, tuples, arrays and `shared T`, since they go into
    /// those unchanged and without getting a name. Nothing else can
    /// hold one that way.
    pub(crate) fn is_fn_ty(&self, t: Option<TyId>) -> bool {
        work(1, &limits::OWN);
        match t.map(|t| self.p.types.get(self.p.types.base(t))) {
            Some(Ty::Fn(..)) => true,
            Some(Ty::Opt(a) | Ty::Array(a, _) | Ty::Shared(a)) => self.is_fn_ty(Some(*a)),
            Some(Ty::Res(a, b)) => self.is_fn_ty(Some(*a)) || self.is_fn_ty(Some(*b)),
            Some(Ty::Tuple(ts)) => ts.iter().any(|a| self.is_fn_ty(Some(*a))),
            // Functions stored in a collection, record or cell are checked at the point where
            // they're stored (E0510, `holds`).
            Some(
                Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Seq(..)
                | Ty::Lend(..)
                | Ty::Adt(..)
                | Ty::Iface(..)
                | Ty::Param(_)
                | Ty::SelfTy
                | Ty::Weak(_)
                | Ty::Cell(_)
                | Ty::Raw(_)
                | Ty::CFn(..)
                | Ty::Error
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
                | Ty::Val(_)
                | Ty::Poly(_),
            )
            | None => false,
        }
    }

    fn local_is_view(&self, id: NodeId) -> bool {
        self.is_view_ty(self.p.local_tys.get(&id).copied())
    }

    /// Whether taking the value of `e` borrows it: it's of a type that moves, or it's a
    /// view, copyable or not.
    fn borrows_value(&self, e: &Expr) -> bool {
        let t = self.ty_of(e);
        self.is_move_ty(t) || self.is_view_ty(t)
    }

    /// If `e` is a lent value or a view of one, the lending call it comes from (spec
    /// §18.1): `stack.top()`, `stack.top().name`, `stack.top_list()[0..2]`,
    /// `stack.top_list().view()`.
    fn lend_root<'e>(&self, e: &'e Expr) -> Option<&'e Expr> {
        work(1, &limits::OWN);
        match &e.kind {
            ExprKind::Call { callee, args } => {
                if self.p.lend.lend_calls.contains_key(&e.id) {
                    return Some(e);
                }
                if !self.is_view_ty(self.ty_of(e)) {
                    return None;
                }
                let recv = callee.called_base();
                recv.into_iter()
                    .chain(args.iter().map(|a| &a.value.expr))
                    .find_map(|x| self.lend_root(x))
            }
            // An operator on a user type is a method call. If it returns a view, that's
            // a view of the operands, just as an explicit call's view is of its
            // receiver and arguments.
            ExprKind::Binary { lhs, rhs, .. } if self.p.lend.ops.contains_key(&e.id) => {
                if !self.is_view_ty(self.ty_of(e)) {
                    return None;
                }
                self.lend_root(lhs).or_else(|| self.lend_root(rhs))
            }
            ExprKind::Unary { expr, .. } if self.p.lend.ops.contains_key(&e.id) => {
                if !self.is_view_ty(self.ty_of(e)) {
                    return None;
                }
                self.lend_root(expr)
            }
            // `a[i]` on a user type lends (spec §26).
            ExprKind::Index { .. } if self.p.lend.lend_calls.contains_key(&e.id) => Some(e),
            ExprKind::Field { base, .. }
            | ExprKind::SafeField { base, .. }
            | ExprKind::Index { base, .. } => self.lend_root(base),
            ExprKind::Try(x) => self.lend_root(x),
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

    fn text(&self, s: Span) -> String {
        self.p.source_text(s).to_string()
    }

    fn loc(&self, s: Span) -> String {
        self.p.location(s)
    }

    fn emit(&mut self, d: Diagnostic) {
        if !self.fx.state.reach {
            return;
        }
        if self.seen.insert((d.code, d.span)) {
            self.diags.push(d);
        }
    }

    /// Drops "what `a` borrows is moved" errors if the move itself is an error.
    fn said_twice(&mut self) {
        for (arg, at) in std::mem::take(&mut self.gone) {
            let moved = |d: &Diagnostic| d.code == "E0704" && d.span == at;
            if self.diags.list().iter().any(moved) {
                self.diags.retain(|d| d.code != "E0701" || d.span != arg);
            }
        }
    }

    fn set_kind(&mut self, id: NodeId, k: Kind) {
        self.fx.kinds.insert(id, k);
        let pk = match k {
            Kind::Owner => LocalKind::Owner,
            Kind::Borrow { mutable: true, .. } => LocalKind::MutBorrow,
            Kind::Borrow { .. } => LocalKind::ReadBorrow,
            Kind::Copy | Kind::Untracked | Kind::Captured => LocalKind::Copy,
        };
        self.facts.kinds.insert(id, pk);
        let what = match k {
            Kind::Borrow {
                origin: Origin::Param,
                ..
            } => What::Param,
            _ => What::Var,
        };
        let span = self.spans.get(&id).copied().unwrap_or_default();
        self.root(id, what, span);
        // All locals start out full. For non-owners, this state only tracks the single use
        // of a `Seq` (spec §18.2).
        self.fx.state.owners.insert(id, OSt::Full);
    }

    /// Splits a place expression (a local, or a field or element of one) into `root + path`.
    fn syn_place(&self, e: &Expr) -> Option<(NodeId, Vec<Comp>)> {
        work(1, &limits::OWN);
        match &e.kind {
            ExprKind::Name(_) | ExprKind::SelfValue => match self.p.res.get(&e.id) {
                Some(Res::Local(id)) => Some((*id, Vec::new())),
                _ => None,
            },
            ExprKind::Field { base, name } | ExprKind::SafeField { base, name } => {
                let (r, mut path) = self.syn_place(base)?;
                path.push(Comp::Field(name.name.clone()));
                Some((r, path))
            }
            // On user types, `a[i]` is a lending call (spec §26).
            ExprKind::Index { base, .. } if !self.p.lend.index_calls.contains_key(&e.id) => {
                let (r, mut path) = self.syn_place(base)?;
                path.push(Comp::Index);
                Some((r, path))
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
            | ExprKind::Tuple(..)
            | ExprKind::List(..)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(..)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Else { .. }
            | ExprKind::Try(..)
            | ExprKind::Generic { .. }
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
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

    /// The places a syntactic place stands for. If the root is a borrowing name, that's
    /// whatever it borrows, with the path appended.
    fn resolve(&self, root: NodeId, path: &[Comp]) -> Vec<Place> {
        match self.fx.state.borrows.get(&root) {
            Some(b) if !b.loans.is_empty() => {
                b.loans.iter().map(|l| l.place.extend(path)).collect()
            }
            _ => vec![Place {
                root,
                path: path.to_vec(),
                within: false,
            }],
        }
    }

    /// The borrowing names that an access through `root` goes through. They don't conflict with it.
    fn chain(&self, root: NodeId) -> Vec<NodeId> {
        let mut out = vec![root];
        let mut i = 0;
        while i < out.len() {
            if let Some(b) = self.fx.state.borrows.get(&out[i]) {
                for p in &b.parents {
                    if !out.contains(p) {
                        out.push(*p);
                    }
                }
            }
            i += 1;
        }
        out
    }

    fn open_loans(&self, at: NodeId) -> Vec<Open> {
        let mut v = Vec::new();
        if let Some(live) = self.after.get(&at) {
            let borrows = &self.fx.state.borrows;
            // Names in both maps, in order. Iterate over the
            // smaller map.
            let names: Vec<(&NodeId, &Span, &Rc<Borrow>)> = if live.len() < borrows.len() {
                let of = live.iter();
                of.filter_map(|(n, at)| Some((n, at, borrows.get(n)?)))
                    .collect()
            } else {
                let of = borrows.iter();
                of.filter_map(|(n, b)| Some((n, live.get(n)?, b))).collect()
            };
            work(2 * live.len().min(borrows.len()), &limits::OWN);
            for (name, later, b) in names {
                // If it's been moved away, it no longer borrows anything here.
                let gone = self.fx.kinds.get(name) == Some(&Kind::Owner)
                    && matches!(self.fx.state.owners.get(name), Some(OSt::Empty(_)));
                if gone {
                    continue;
                }
                for l in b.loans.iter().chain(&b.held) {
                    v.push(Open {
                        place: l.place.clone(),
                        kind: l.kind,
                        by: Some(*name),
                        holders: vec![*name],
                        start: b.span,
                        later: Some(*later),
                    });
                }
            }
        }
        for (pl, k, s, vars) in &self.fx.loop_loans {
            work(vars.len(), &limits::OWN);
            v.push(Open {
                place: pl.clone(),
                kind: *k,
                by: None,
                holders: vars.clone(),
                start: *s,
                later: None,
            });
        }
        let held = self.fx.with_loans.iter().chain(&self.fx.arg_keys);
        let held = held.chain(&self.fx.yielded);
        for (l, by, s) in held.chain(&self.fx.temps) {
            v.push(Open {
                place: l.place.clone(),
                kind: l.kind,
                by: Some(*by),
                holders: vec![*by],
                start: *s,
                later: None,
            });
        }
        work(2 * v.len(), &limits::OWN);
        v
    }

    /// Whether the loan exists only because a call returns a view (spec §19, rule 3).
    fn rule3(&self, o: &Open) -> bool {
        o.by.is_some() && !self.held_by_caller(o) && self.view_calls.contains(&o.start)
    }

    /// Whether the loan belongs to a value yielded by a `Seq<own T>`.
    fn held_by_caller(&self, o: &Open) -> bool {
        o.by.is_some_and(|b| self.fx.yielded.iter().any(|y| y.1 == b))
    }

    /// Help text for a conflict with such a loan.
    fn rule3_help(&self, text: &str, root: NodeId, path: &[Comp]) -> String {
        let ty = if path.is_empty() {
            self.p.local_tys.get(&root).copied()
        } else {
            None
        };
        let len = matches!(
            ty.map(|t| self.p.types.get(t)),
            Some(Ty::List(..) | Ty::Map(..) | Ty::Set(..) | Ty::Str | Ty::Bytes)
        );
        if len {
            format!("pass a copy value such as `{text}.len()`, split the function, or use `Lend`")
        } else {
            format!("pass a copy value instead of `{text}`, split the function, or use `Lend`")
        }
    }

    fn borrow_notes(&self, d: Diagnostic, o: &Open) -> Diagnostic {
        let what = self.text(o.start);
        let mut d = match o.by {
            Some(_) if self.rule3(o) => d.with_note(format!(
                "`{}` at {} returns a view, and a function that returns a view borrows every borrowed argument for as long as the view is used (§19 rule 3)",
                what,
                self.loc(o.start)
            )),
            Some(_) if self.held_by_caller(o) => d.with_note(format!(
                "the value yielded at {} (`{}`) is still held by the caller: a `Seq<own T>` gives its elements away, and the function goes on after `yield`",
                self.loc(o.start),
                what
            )),
            Some(_) => d.with_note(format!("borrowed by `{}` at {}", what, self.loc(o.start))),
            None => d.with_note(format!(
                "`{}` is being looped over (loop at {})",
                what,
                self.loc(o.start)
            )),
        };
        if let Some(l) = o.later {
            d = d.with_note(format!("the borrow is used later at {}", self.loc(l)));
        }
        d
    }

    // ---- accesses

    /// Checks an access to the place `root + path`, written as `text` at `span`,
    /// against the owner state and the loans open after `at`. Also checks if a task
    /// changes a copy that nobody else can see.
    fn access(&mut self, root: NodeId, path: &[Comp], acc: Acc, at: NodeId, span: Span) {
        if matches!(acc, Acc::Write | Acc::MutBorrow) && self.fx.copied.contains(&root) {
            self.lost_in_task(span, root);
        }
        self.take_in(root, path, acc, at, span);
    }

    /// Same for a closure capturing the variable. What the closure does with it gets
    /// checked in its body.
    fn take_in(&mut self, root: NodeId, path: &[Comp], acc: Acc, at: NodeId, span: Span) {
        work(1, &limits::OWN);
        let text = self.text(span);
        // Anything a view borrows for reading can't be changed. The checker has already
        // looked at this (`Local::read_by`); here we go by the pattern again.
        if matches!(acc, Acc::Write | Acc::MutBorrow) && self.read_names.contains(&root) {
            let code = match acc {
                Acc::Write if path.is_empty() => "E0501",
                Acc::Write => "E0502",
                _ => "E0504",
            };
            let name = self.root_text(root, span, path);
            let d = Diagnostic::error(code, span, format!("cannot change `{text}`"))
                .with_note(format!(
                    "`{name}` names what a view borrows for reading (§19)"
                ))
                .with_help("declare the field of the view as `mut`");
            self.emit(d);
            return;
        }
        // Owner state
        let needs_full = acc != Acc::Write || !path.is_empty();
        if needs_full && self.fx.kinds.get(&root) == Some(&Kind::Owner) {
            if let Some(st) = self.fx.state.owners.get(&root).copied() {
                let (moved, maybe) = match st {
                    OSt::Full => (None, false),
                    OSt::Empty(s) => (Some(s), false),
                    OSt::Maybe(s) => (Some(s), true),
                };
                if let Some(m) = moved {
                    let name = self.root_text(root, span, path);
                    let note = if self.anywhere {
                        format!(
                            "`{name}` is moved at {}, and a panic after that runs the `defer`",
                            self.loc(m)
                        )
                    } else if maybe {
                        format!("`{name}` is moved at {} on some path to here", self.loc(m))
                    } else {
                        format!("`{name}` is moved at {}", self.loc(m))
                    };
                    let d = Diagnostic::error(
                        "E0701",
                        span,
                        format!("`{name}` is used after its value was moved"),
                    )
                    .with_note(note)
                    .with_help(if self.fx.state.borrows.contains_key(&root) {
                        "give it a new value first".to_string()
                    } else {
                        format!("give `{name}` a new value first, or move `{name}.clone()` instead")
                    });
                    self.emit(d);
                    return;
                }
            }
        }
        if acc == Acc::Write && path.is_empty() {
            let first = self.fx.given.iter().find(|g| g.0 == root).copied();
            if let Some((_, s)) = first {
                let d = Diagnostic::error(
                    "E0704",
                    span,
                    format!(
                        "cannot give `{text}` a new value here: its old one is still being moved"
                    ),
                )
                .with_note(format!(
                    "it is moved at {}, and the expression it is moved into is not finished",
                    self.loc(s)
                ))
                .with_help("change the variable in a statement of its own");
                self.emit(d);
                return;
            }
        }
        // Loans
        let places = self.resolve(root, path);
        // Names bound by copy need their own reference if the value changes.
        if acc != Acc::Read {
            for (names, of) in &self.fx.matched {
                if of.iter().any(|x| places.iter().any(|y| overlaps(x, y))) {
                    self.facts.keep.extend(names);
                }
            }
        }
        let chain = self.chain(root);
        // If a borrow already caused a conflict error, don't report its
        // later uses again.
        if chain.iter().any(|c| {
            self.fx
                .state
                .borrows
                .get(c)
                .is_some_and(|b| self.reported.contains(&b.span))
        }) {
            return;
        }
        for o in self.open_loans(at) {
            if o.holders.iter().any(|b| chain.contains(b)) {
                continue;
            }
            if self.reported.contains(&o.start) {
                continue;
            }
            if !places.iter().any(|pl| overlaps(pl, &o.place)) {
                continue;
            }
            let d = match (acc, o.kind) {
                (Acc::Read, LoanKind::Read) => continue,
                (Acc::Read, LoanKind::Mut) => Diagnostic::error(
                    "E0706",
                    span,
                    format!("cannot use `{text}` while it is borrowed with `mut`"),
                )
                .with_help("use it through the `mut` borrow, or after the borrow's last use"),
                (Acc::Write | Acc::MutBorrow, LoanKind::Read) => {
                    let verb = if acc == Acc::Write {
                        "change"
                    } else {
                        "change (borrow with `mut`)"
                    };
                    let help = if o.by.is_some() {
                        format!("{verb} `{text}` after the borrow's last use")
                    } else {
                        "collect the changes and apply them after the loop".to_string()
                    };
                    Diagnostic::error(
                        "E0705",
                        span,
                        format!("cannot {verb} `{text}` while it is borrowed for reading"),
                    )
                    .with_help(help)
                }
                (Acc::Write | Acc::MutBorrow, LoanKind::Mut) => Diagnostic::error(
                    "E0706",
                    span,
                    format!("cannot use `{text}` while it is borrowed with `mut`"),
                )
                .with_help("change it through the `mut` borrow, or after the borrow's last use"),
                (Acc::Move, _) => Diagnostic::error(
                    "E0704",
                    span,
                    format!("cannot move `{text}` while it is borrowed"),
                )
                .with_help("move it after the borrow's last use, or move a clone"),
            };
            let d = if self.held_by_caller(&o) {
                d.with_help("do it before the `yield`, or yield a value of its own, such as a copy")
            } else if self.rule3(&o) {
                d.with_help(self.rule3_help(&text, root, path))
            } else {
                d
            };
            let d = self.borrow_notes(d, &o);
            self.emit(d);
            self.reported.insert(o.start);
            return;
        }
    }

    fn root_text(&self, _root: NodeId, span: Span, path: &[Comp]) -> String {
        let t = self.text(span);
        if path.is_empty() {
            return t;
        }
        // The root is the first name in the place.
        t.split(['.', '[', '?'])
            .next()
            .unwrap_or(&t)
            .trim()
            .to_string()
    }

    /// Evaluates the keys of the changed place `e` before the right side.
    /// Keys that aren't copied stay borrowed until the place is located
    /// and written. They won't be evaluated a second time with the place
    /// (see `keys_done`).
    fn hold_keys(&mut self, e: &'a Expr) {
        let mut keys = Vec::new();
        self.pinned_keys(e, &mut keys);
        for k in keys {
            self.expr(k, Ctx::Read);
            self.hold_key(k);
            self.keys_done.push(k.id);
        }
    }

    /// Keeps the evaluated key `k` borrowed: its loans stay open while
    /// later parts run.
    fn hold_key(&mut self, k: &'a Expr) {
        let v = self.val(k, LoanKind::Read);
        for l in v.all() {
            self.fx.with_loans.push((l, k.id, k.span));
        }
    }

    /// The keys of the place `e`, in evaluation order, to pin as borrows when the
    /// place is changed or borrowed with `mut`. That's every key that isn't copied, no
    /// matter what it looks like: a place, `if`, `match`, a slice, or a call that
    /// lends or returns a view.
    fn pinned_keys(&self, e: &'a Expr, out: &mut Vec<&'a Expr>) {
        work(1, &limits::OWN);
        if let Some(b) = order::base_of(e) {
            self.pinned_keys(b, out);
        } else if let ExprKind::SafeField { base, .. } = &e.kind {
            self.pinned_keys(base, out);
        }
        if let ExprKind::Index { index, .. } = &e.kind {
            let k = &index.expr;
            let plain = index.mode == UseMode::Plain;
            if plain && (self.kept_borrowed(k) || !self.copied(k)) {
                out.push(k);
            }
        }
    }

    /// Evaluates the index expressions inside a place, in order.
    fn place_subexprs(&mut self, e: &'a Expr) {
        work(1, &limits::OWN);
        match &e.kind {
            ExprKind::Field { base, .. } | ExprKind::SafeField { base, .. } => {
                self.place_subexprs(base)
            }
            ExprKind::Index { base, index } => {
                self.place_subexprs(base);
                self.value(index);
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
            | ExprKind::Generic { .. }
            | ExprKind::Call { .. }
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

    fn read_place(&mut self, e: &'a Expr, root: NodeId, path: &[Comp], at: NodeId) {
        self.seen_now(e, root);
        if !self.seq_use(e, root, path) {
            return;
        }
        self.access(root, path, Acc::Read, at, e.span);
        self.seq_used(e, root, path);
    }

    /// Remembers what the variable `root` holds at this point as what the value of `e`
    /// holds, in case the variable is reassigned before that value is used.
    fn seen_now(&mut self, e: &Expr, root: NodeId) {
        if self.holds(self.ty_of(e)) {
            let held = self.held_at(root);
            self.seen_held.insert(e.id, held);
        }
    }

    /// Marks `root` as moved away at `span`.
    fn emptied(&mut self, root: NodeId, span: Span) {
        // If the guard fails, the next arms look at the same values (spec §9).
        let old = self.fx.roots.get(&root).map_or(0, |r| r.ord);
        if self.fx.guards.iter().any(|g| old <= *g) {
            let text = self.text(span);
            let d = Diagnostic::error("E0703", span, format!("a guard cannot move `{text}`"))
                .with_note("when the guard says no, the next arms still need the value")
                .with_help(format!(
                    "use `{text}` in the arm, or copy it: `{text}.clone()`"
                ));
            self.emit(d);
            return;
        }
        self.fx.state.owners.insert(root, OSt::Empty(span));
        // A pending `defer` may run before it gets a new value.
        if self.fx.state.reach {
            self.pending_defers(|any| {
                let st = any.owners.get(&root).copied().unwrap_or(OSt::Full);
                any.owners.insert(root, join_st(st, OSt::Empty(span)));
            });
        }
    }

    /// Calls `f` on the state of every `defer` that's still pending.
    fn pending_defers(&mut self, mut f: impl FnMut(&mut State)) {
        for (i, block) in self.fx.defers.iter_mut().enumerate() {
            for (k, d) in block.iter_mut().enumerate() {
                let runs = &self.fx.runs;
                if runs.iter().all(|r| (i, k) < (r.0, r.1) || i >= r.2) {
                    f(&mut d.1);
                }
            }
        }
    }

    /// Marks a `Seq` local as consumed after its first use (spec §18.2).
    fn seq_used(&mut self, e: &'a Expr, root: NodeId, path: &[Comp]) {
        if path.is_empty() && self.is_seq(e) {
            self.emptied(root, e.span);
        }
    }

    /// `test.expect_fail(r)` gives away the error in `r`, so `r` must be a new value or
    /// the error must be copyable (spec §36).
    fn error_taken_out(&mut self, e: &'a Expr, args: &'a [Arg]) {
        let fails = matches!(
            self.p.calls.get(&e.id).map(|c| &c.kind),
            Some(CallKind::BuiltinFn("test.expect_fail"))
        );
        let Some(x) = args.first().map(|a| &a.value.expr).filter(|_| fails) else {
            return;
        };
        // All values the argument may take: the tails of `if`, `match` and blocks. Places,
        // and values borrowing from one, keep their error.
        let mut tails = Vec::new();
        self.tails(x, &mut tails);
        let kept = tails.iter().find(|t| {
            self.syn_place(t).is_some()
                || !self.error_is_new(t)
                    && (self.lend_root(t).is_some() || self.val(t, LoanKind::Read).at.is_some())
        });
        if let Some(t) = kept.filter(|_| self.is_move_ty(self.ty_of(e))) {
            let x = *t;
            let text = self.text(x.span);
            let d = Diagnostic::error("E0703", x.span, format!("cannot move out of `{text}`"))
                .with_note("`test.expect_fail` gives the error away, and this is a borrow (§36)")
                .with_help("write the call that fails in it, not a variable");
            self.emit(d);
        }
    }

    fn is_seq(&self, e: &Expr) -> bool {
        matches!(
            self.ty_of(e).map(|t| self.p.types.get(t)),
            Some(Ty::Seq(..))
        )
    }

    /// A `Seq` can only be used once (spec §18.2), whether by iterating over it,
    /// calling a method on it or passing it on. A second use is E0703, in which case
    /// this returns `false`.
    fn seq_use(&mut self, e: &'a Expr, root: NodeId, path: &[Comp]) -> bool {
        if !path.is_empty() || !self.is_seq(e) {
            return true;
        }
        if self.fx.kinds.get(&root) == Some(&Kind::Captured) {
            let text = self.text(e.span);
            let d = Diagnostic::error(
                "E0703",
                e.span,
                format!("a closure cannot use the sequence `{text}` from outside"),
            )
            .with_note("a closure may run more than once, and a `Seq` is used once (§18.2)")
            .with_help(format!(
                "walk `{text}` outside the closure, or keep its elements with `.to_list()` and capture the list"
            ));
            self.emit(d);
            return false;
        }
        let first = match self.fx.state.owners.get(&root).copied() {
            None | Some(OSt::Full) => return true,
            Some(OSt::Empty(s)) => (s, false),
            Some(OSt::Maybe(s)) => (s, true),
        };
        let text = self.text(e.span);
        let note = if first.0 == e.span {
            format!("the loop uses `{text}` again on its next pass")
        } else if first.1 {
            format!(
                "`{text}` is used at {} on some path to here",
                self.loc(first.0)
            )
        } else {
            format!("`{text}` is used at {}", self.loc(first.0))
        };
        let d = Diagnostic::error(
            "E0703",
            e.span,
            format!("the sequence `{text}` is used a second time"),
        )
        .with_note(note)
        .with_note(
            "a `Seq` is used once: walking it, calling a method on it, or passing it uses it up (§18.2)",
        )
        .with_help("make the sequence again for the second use, or keep its elements with `.to_list()`");
        self.emit(d);
        false
    }

    /// The kind of `id` for someone who wants its value. A name holding a function that
    /// may borrow never counts as an owner (spec §16.5).
    fn owner_kind(&self, id: NodeId) -> Kind {
        match self.fx.kinds.get(&id).copied().unwrap_or(Kind::Untracked) {
            Kind::Owner if self.lent_fns.contains(&id) => Kind::Borrow {
                mutable: false,
                origin: Origin::Closure,
            },
            k => k,
        }
    }

    /// `own e`, or the implicit move of a `return`.
    fn move_place(&mut self, e: &'a Expr, root: NodeId, path: &[Comp], ctx: Ctx, at: NodeId) {
        self.seen_now(e, root);
        if !self.seq_use(e, root, path) {
            return;
        }
        if !self.is_move_ty(self.ty_of(e)) {
            self.read_place(e, root, path, at);
            return;
        }
        if !path.is_empty() {
            if ctx == Ctx::MoveOut {
                let name = self.root_text(root, e.span, path);
                let text = self.text(e.span);
                let (how, verb) = if self.leaving.contains(&e.id) {
                    (", which ends with this block", "use")
                } else {
                    (" by returning it", "return")
                };
                let d = Diagnostic::error(
                    "E0708",
                    e.span,
                    format!("cannot move `{text}` out of `{name}`{how}"),
                )
                .with_help(format!("{verb} a copy: `{}`", self.copy_of(e, &text)));
                self.emit(d);
            } else if ctx == Ctx::Move {
                self.stays(e, false);
            }
            self.read_place(e, root, path, at);
            return;
        }
        let kind = self.owner_kind(root);
        let text = self.text(e.span);
        match kind {
            Kind::Owner => {
                self.access(root, path, Acc::Move, at, e.span);
                self.emptied(root, e.span);
                self.facts.moves.insert(e.id);
            }
            Kind::Borrow { mutable, origin } => {
                let why = match origin {
                    Origin::Param if mutable => {
                        format!("`{text}` is a `mut` parameter: the caller owns the value")
                    }
                    Origin::Param => {
                        format!("`{text}` is a borrowed parameter: the caller owns the value")
                    }
                    Origin::Let => format!("`{text}` is a borrow name, not an owner"),
                    Origin::LoopVar => format!("`{text}` is a loop variable, not an owner"),
                    Origin::Pattern => format!("`{text}` is bound by a pattern, not an owner"),
                    Origin::Closure if self.is_plain_fn(self.ty_of(e)) => {
                        format!("`{text}` is a borrowing closure")
                    }
                    Origin::Closure => format!("`{text}` holds a borrowing closure"),
                    Origin::Err => format!("`{text}` is a part of a value that stays where it is"),
                };
                let one = self.one_only(self.ty_of(e));
                let help = if one && origin == Origin::Param && !mutable {
                    format!("declare the parameter as `own {text}: ...`")
                } else if origin == Origin::Param && !mutable {
                    format!("declare the parameter as `own {text}: ...`, or use `{text}.clone()`")
                } else if origin == Origin::Closure {
                    "write `own fc` to make a closure that owns what it uses".to_string()
                } else if origin == Origin::Err {
                    format!("make a new error, such as `error({text}.message())`")
                } else if one && origin == Origin::Let {
                    format!(
                        "write `fix {text} = own …`, when the value is used under this name only"
                    )
                } else if one {
                    "make the view again from what it is of, when this one is used no more"
                        .to_string()
                } else {
                    format!("use `{text}.clone()`")
                };
                let d = Diagnostic::error("E0703", e.span, format!("cannot move `{text}`"))
                    .with_note(why)
                    .with_help(help);
                self.emit(d);
            }
            Kind::Captured => {
                let d = Diagnostic::error("E0703", e.span, format!("cannot move `{text}`"))
                    .with_note(format!(
                        "`{text}` belongs to the enclosing function; the closure only uses it"
                    ))
                    .with_help(format!("use `{text}.clone()`"));
                self.emit(d);
            }
            Kind::Copy | Kind::Untracked => self.read_place(e, root, path, at),
        }
    }

    /// Fills in `live_before` and `live_after` of the facts.
    fn keep_live(&mut self) {
        let drop = |d: &DefId| {
            let def = self.p.def(*d);
            def.name == "Drop" && self.p.modules[def.module].is_prelude
        };
        if !self.p.type_info.values().any(|t| t.impls.iter().any(drop)) {
            return;
        }
        let facts = &self.facts;
        let borrows = |l: &Live| -> Vec<NodeId> {
            work(l.len(), &limits::OWN);
            l.keys()
                .filter(|id| facts.kinds.get(id) == Some(&LocalKind::ReadBorrow))
                .copied()
                .collect()
        };
        let before: HashMap<_, _> = self.before.iter().map(|(k, l)| (*k, borrows(l))).collect();
        let after = self
            .after
            .iter()
            .filter(|(k, _)| before.contains_key(k) || facts.moves.contains(k))
            .map(|(k, l)| (*k, borrows(l)))
            .collect();
        self.facts.live_before = before;
        self.facts.live_after = after;
    }

    // ---- functions

    /// Checks values outside of functions: defaults of parameters and fields, constants
    /// and statics. They're evaluated where they're used, and each is checked like a
    /// function that returns it.
    fn values(&mut self, item: &'a ItemKind) {
        let params = |cx: &mut Self, f: &'a FnDecl| {
            for p in &f.params {
                if let Some(d) = &p.default {
                    cx.defaults.insert(p.id, d);
                    cx.lone_value(d);
                }
            }
        };
        match item {
            ItemKind::Fn(f) => params(self, f),
            ItemKind::Type(t) => {
                let TypeBody::Members(ms) = &t.body else {
                    return;
                };
                for m in ms {
                    match m {
                        Member::Field(f) => self.field_value(f, t.is_view),
                        Member::Variant(v) => {
                            for f in v.fields.iter().flatten() {
                                self.field_value(f, false);
                            }
                        }
                        Member::Method(f) => params(self, f),
                    }
                }
            }
            ItemKind::Interface(i) => i.methods.iter().for_each(|f| params(self, f)),
            ItemKind::Const(c) => self.lone_value(&c.value),
            ItemKind::Static(s) => self.lone_value(&s.value),
            ItemKind::Import(_)
            | ItemKind::Test(_)
            | ItemKind::Link
            | ItemKind::AnnotationDecl(_)
            | ItemKind::ConstAssert(_) => {}
        }
    }

    fn field_value(&mut self, f: &'a Field, view: bool) {
        let Some(d) = &f.default else { return };
        self.defaults.insert(f.id, d);
        self.lone_value(d);
        // There'd be no owner for what this field of a view borrows.
        let t = self.p.expr_ty.get(&d.id).copied();
        let borrows = view && f.mode != Mode::Own && self.is_move_ty(t);
        if borrows && !self.forever(d) {
            let name = &f.name.name;
            self.emit(
                Diagnostic::error(
                    "E0726",
                    d.span,
                    format!("`{name}` borrows its value, and nothing would own this one"),
                )
                .with_note(
                    "a value without a name is destroyed at the end of its statement (§16.1)",
                )
                .with_help(format!("write `own {name}`, or leave the default out")),
            );
        }
    }

    fn lone_value(&mut self, e: &'a Expr) {
        let mut lv = Lv {
            p: self.p,
            after: &mut self.after,
            before: &mut self.before,
            loops: Vec::new(),
            ends: Vec::new(),
            owners: HashSet::new(),
        };
        lv.expr(e, Live::default());
        let saved = std::mem::take(&mut self.fx);
        self.expr(e, Ctx::MoveOut);
        self.fx = saved;
    }

    fn fn_decl(&mut self, f: &'a FnDecl, seqs: &HashSet<NodeId>) {
        let Some(body) = &f.body else { return };
        let ret_value = f.ret.is_some();
        self.body(&f.params, body, ret_value, seqs.contains(&f.id));
    }

    fn body(&mut self, params: &'a [Param], body: &'a Block, ret_value: bool, own_seq: bool) {
        // Backward pass
        let mut lv = Lv {
            p: self.p,
            after: &mut self.after,
            before: &mut self.before,
            loops: Vec::new(),
            ends: Vec::new(),
            owners: HashSet::new(),
        };
        let own = params.iter().filter(|p| p.mode == Mode::Own);
        let own: Vec<NodeId> = own.map(|p| p.id).collect();
        lv.scope(&own, body.span, Live::default(), |lv, l| lv.block(body, l));
        // Forward pass
        let saved = std::mem::take(&mut self.fx);
        self.fx.yields_own = own_seq;
        for prm in params {
            self.param(prm.mode, prm.id, prm.name.span);
        }
        if !ret_value {
            self.no_value(body);
        }
        self.block(body, if ret_value { Ctx::MoveOut } else { Ctx::Read });
        self.fx = saved;
    }

    fn param(&mut self, mode: Mode, id: NodeId, span: Span) {
        self.spans.insert(id, span);
        let k = self.param_kind(mode, id);
        self.set_kind(id, k);
        // Even if it's copied, the caller still has the value. Only an `own` parameter may
        // be all that's left of it.
        if mode != Mode::Own {
            self.root(id, What::Param, span);
        }
        self.far(id, span);
    }

    /// The view `id` comes from outside, so what it borrows outlives the function.
    fn far(&mut self, id: NodeId, span: Span) {
        if self.local_is_view(id) {
            let far = self.nameless(id, What::Far, span);
            let held = vec![Loan {
                place: Place {
                    root: far,
                    path: Vec::new(),
                    within: false,
                },
                kind: LoanKind::Read,
            }];
            self.set_borrow(
                id,
                Borrow {
                    loans: Vec::new(),
                    held,
                    parents: Vec::new(),
                    span,
                },
            );
        }
    }

    fn param_kind(&self, mode: Mode, id: NodeId) -> Kind {
        let mv = self.local_is_move(id);
        match mode {
            Mode::Read if mv => Kind::Borrow {
                mutable: false,
                origin: Origin::Param,
            },
            Mode::Mut => Kind::Borrow {
                mutable: true,
                origin: Origin::Param,
            },
            Mode::Own if mv => Kind::Owner,
            _ => Kind::Copy,
        }
    }

    // ---- statements

    fn block(&mut self, b: &'a Block, ctx: Ctx) {
        self.fx.defers.push(Vec::new());
        let since = self.fx.next;
        let n = b.stmts.len();
        for (i, s) in b.stmts.iter().enumerate() {
            match &s.kind {
                StmtKind::Expr(e) if i + 1 == n => {
                    let lets = b.stmts.iter().filter_map(|s| match &s.kind {
                        StmtKind::Let { pat, .. } => Some(pat),
                        StmtKind::Const(..)
                        | StmtKind::ConstAssert(..)
                        | StmtKind::Assign { .. }
                        | StmtKind::Loop { .. }
                        | StmtKind::ConstLoop { .. }
                        | StmtKind::Defer(..)
                        | StmtKind::Yield(..)
                        | StmtKind::Expr(..)
                        | StmtKind::Error => None,
                    });
                    self.leave_with(e, ctx, &lets.collect::<Vec<_>>(), since);
                }
                StmtKind::Let { .. }
                | StmtKind::Const(..)
                | StmtKind::ConstAssert(..)
                | StmtKind::Assign { .. }
                | StmtKind::Loop { .. }
                | StmtKind::ConstLoop { .. }
                | StmtKind::Defer(..)
                | StmtKind::Yield(..)
                | StmtKind::Expr(..)
                | StmtKind::Error => self.stmt(s),
            }
        }
        let value = match b.stmts.last().map(|s| &s.kind) {
            Some(StmtKind::Expr(e)) => Some(e),
            _ => None,
        };
        self.run_defers(self.fx.defers.len() - 1, value, ctx);
        self.defers_anywhere();
        self.fx.defers.pop();
    }

    /// The `defer`s of the innermost block may run after any statement that follows
    /// them: a panic ends the block right there, and a sequence that isn't iterated to
    /// the end is dropped at a `yield`.
    fn defers_anywhere(&mut self) {
        let i = self.fx.defers.len() - 1;
        if self.fx.defers[i].is_empty() {
            return;
        }
        let saved = std::mem::take(&mut self.fx.state);
        let before = std::mem::replace(&mut self.anywhere, true);
        let temps = std::mem::take(&mut self.fx.temps);
        // The effects of one are visible to the ones that run after it.
        for k in (0..self.fx.defers[i].len()).rev() {
            self.fx.state = self.fx.defers[i][k].1.clone();
            if self.fx.state.reach {
                self.defer_runs(i, k);
            }
        }
        self.fx.temps = temps;
        self.anywhere = before;
        self.fx.state = saved;
    }

    /// Runs the `defer` with index `k` in block `i`.
    fn defer_runs(&mut self, i: usize, k: usize) {
        let n = self.fx.temps.len();
        let own = self.fx.defers.len();
        self.fx.runs.push((i, k, own));
        let d = self.fx.defers[i][k].0;
        self.expr(d, Ctx::Read);
        self.fx.temps.truncate(n);
        self.seen_by_defers();
        self.fx.runs.pop();
    }

    /// The current state is one that a pending `defer` may run in.
    fn seen_by_defers(&mut self) {
        if !self.fx.state.reach {
            return;
        }
        let now = std::mem::take(&mut self.fx.state);
        self.pending_defers(|any| *any = any.join(&now));
        self.fx.state = now;
    }

    /// Runs the `defer`s of all blocks from number `from` up, innermost first. This
    /// happens when the blocks end and at every `return`, `fail`, `try`, `break` and
    /// `continue` that leaves them. If a `value` is on its way out, whatever it borrows
    /// stays borrowed meanwhile.
    fn run_defers(&mut self, from: usize, value: Option<&'a Expr>, ctx: Ctx) {
        if !self.fx.state.reach || self.fx.defers[from..].iter().all(|f| f.is_empty()) {
            return;
        }
        let open = self.fx.with_loans.len();
        if let Some(e) = value {
            let mut tails = Vec::new();
            self.tails(e, &mut tails);
            tails.retain(|t| !self.unused.contains(&t.id));
            for t in tails {
                let mut v = self.val(t, LoanKind::Read);
                let ty = self.ty_of(t);
                let there = self.is_move_ty(ty)
                    || ty.is_some_and(|t| self.has_memory(t, val::Into::Any, &mut Vec::new()));
                if ctx != Ctx::Read || !there {
                    // It's a copy, or the value itself.
                    v.at = None;
                }
                for l in v.all() {
                    self.fx.with_loans.push((l, t.id, t.span));
                }
            }
        }
        // Any `defer`s in the code run here are its own.
        for i in (from..self.fx.defers.len()).rev() {
            for k in (0..self.fx.defers[i].len()).rev() {
                self.defer_runs(i, k);
            }
        }
        self.fx.with_loans.truncate(open);
    }

    /// Nobody uses the value of `b`.
    fn no_value(&mut self, b: &'a Block) {
        let mut tails = Vec::new();
        self.block_tail(b, &mut tails);
        self.unused.extend(tails.into_iter().map(|t| t.id));
    }

    /// `e` is the final value of a block or arm that declares the variables in
    /// `pats`. Such a variable is moved out, as when a function returns it. A
    /// borrow of one can't leave.
    fn leave_with(&mut self, e: &'a Expr, ctx: Ctx, pats: &[&Pattern], since: u32) {
        let mut ends = Vec::new();
        for p in pats {
            self.pat_binds(p, &mut ends);
        }
        let mut tails = Vec::new();
        self.tails(e, &mut tails);
        tails.retain(|t| !self.unused.contains(&t.id));
        if ctx == Ctx::Read {
            for t in &tails {
                if let Some((root, path)) = self.syn_place(t) {
                    let ty = self.ty_of(t);
                    if ends.contains(&root)
                        && self.is_move_ty(ty)
                        && (path.is_empty() || !self.is_view_ty(ty))
                        && self.fx.kinds.get(&root).is_none_or(|k| *k == Kind::Owner)
                    {
                        self.leaving.insert(t.id);
                    }
                }
            }
        }
        self.expr(e, ctx);
        for t in tails {
            let mut v = self.val(t, LoanKind::Read);
            let ty = self.ty_of(t);
            if ctx != Ctx::Read && (self.syn_place(t).is_some() || self.is_move_ty(ty)) {
                // We need an owned value here; `stays` reports that.
                v.at = None;
            }
            self.leaves(t, &v, since, Leave::Block);
        }
    }

    fn stmt(&mut self, s: &'a Stmt) {
        let temps = self.fx.temps.len();
        let given = self.fx.given.len();
        self.stmt_inner(s);
        self.fx.given.truncate(given);
        self.fx.temps.truncate(temps);
        self.seen_by_defers();
    }

    fn stmt_inner(&mut self, s: &'a Stmt) {
        match &s.kind {
            StmtKind::Let {
                is_var, pat, value, ..
            } => self.let_stmt(s, *is_var, pat, value),
            StmtKind::Assign { op, place, value } => {
                // The keys of the place come first and stay borrowed while the
                // right side runs.
                let open = self.fx.with_loans.len();
                let done = self.keys_done.len();
                self.hold_keys(place);
                if *op != AssignOp::Assign && self.p.lend.ops.contains_key(&place.id) {
                    self.op_assign(s, place, value);
                    self.fx.with_loans.truncate(open);
                    self.keys_done.truncate(done);
                    return;
                }
                self.value(value);
                if let Some((root, path)) = self.syn_place(place) {
                    self.place_subexprs(place);
                    if *op != AssignOp::Assign {
                        self.access(root, &path, Acc::Read, s.id, place.span);
                    }
                    self.access(root, &path, Acc::Write, s.id, place.span);
                    if path.is_empty() && self.fx.kinds.get(&root) == Some(&Kind::Owner) {
                        self.fx.state.owners.insert(root, OSt::Full);
                    }
                    if *op == AssignOp::Assign && self.is_view_ty(self.ty_of(place)) {
                        let v = self.val(&value.expr, LoanKind::Read);
                        self.keep_in(place, root, &path, &value.expr, &v);
                    }
                } else {
                    self.expr(place, Ctx::Read);
                    if *op == AssignOp::Assign && self.is_view_ty(self.ty_of(place)) {
                        self.keep_behind(place, &value.expr);
                    }
                }
                // Until the place has been located and written (`m[m[a][0]] = v`).
                self.fx.with_loans.truncate(open);
                self.keys_done.truncate(done);
            }
            StmtKind::Loop { label, kind, body } => self.loop_stmt(label.as_ref(), kind, body),
            StmtKind::Defer(e) => {
                if let Some(f) = self.fx.defers.last_mut() {
                    f.push((e, State::unreachable()));
                }
            }
            StmtKind::Yield(Some(v)) => {
                self.value(v);
                // An element of a `Seq<own T>` is given away like a return value, so it may only
                // borrow from parameters (spec §19, rule 3). What counts is the type, not whether
                // it says `own`: `yield V(xs: l)` gives it away too.
                if self.fx.yields_own {
                    let mut tails = Vec::new();
                    self.tails(&v.expr, &mut tails);
                    for t in tails {
                        let val = self.val(t, LoanKind::Read);
                        self.leaves(t, &val, 0, Leave::Yield);
                        let mut ls = val.held.clone();
                        if self.is_move_ty(self.ty_of(t)) && self.syn_place(t).is_none() {
                            add_loans(&mut ls, val.at.as_deref().unwrap_or_default());
                        }
                        for l in ls {
                            let y = (l, s.id, t.span);
                            if !self.fx.yielded.contains(&y) {
                                self.fx.yielded.push(y);
                            }
                        }
                    }
                }
            }
            StmtKind::Yield(None) => {}
            StmtKind::Expr(e) => {
                let mut tails = Vec::new();
                self.tails(e, &mut tails);
                self.unused.extend(tails.into_iter().map(|t| t.id));
                self.expr(e, Ctx::Read)
            }
            StmtKind::Const(c) => {
                self.consts.insert(c.id, &c.value);
                self.lone_value(&c.value);
            }
            StmtKind::ConstAssert(_) | StmtKind::ConstLoop { .. } | StmtKind::Error => {}
        }
    }

    /// The task changes its own copy of a variable, and nobody else would see it.
    fn lost_in_task(&mut self, at: Span, v: NodeId) {
        let Some(span) = self.spans.get(&v) else {
            return;
        };
        let name = self.text(*span);
        let d = Diagnostic::error(
            "E0856",
            at,
            format!("the task changes its own copy of `{name}`: the variable outside stays as it is"),
        )
        .with_note("a `spawn` block takes a copy of every variable that can be copied (§28)")
        .with_help(format!(
            "give the new value back as the result of the task (`wait`), share an `Atomic` or a `Mutex`, or begin with a variable of the task: `var mine = {name}`"
        ));
        self.emit(d);
    }

    /// A function value that runs in several tasks at once changes `c`.
    fn changed_by_parts(&mut self, at: Span, body: &Block, c: NodeId) {
        let name = self.capture_name(body, c);
        let d = Diagnostic::error(
            "E0857",
            at,
            format!("this runs in several tasks at the same time, and changes `{name}`"),
        )
        .with_note("what `std.par` gets may only read what is outside of it (§37.7)")
        .with_help("give the new value back, and let `par.sum` or `par.reduce` put the parts together, or share an `Atomic` or a `Mutex`");
        self.emit(d);
    }

    /// `place += value` on a user type: either a call of `add_assign` with a `mut`
    /// receiver, or `place = place + value` (spec §26).
    fn op_assign(&mut self, s: &'a Stmt, place: &'a Expr, value: &'a Value) {
        // The keys pinned by its arguments (`pinned_keys`) are released with it.
        let open = self.fx.with_loans.len();
        let keys = self.fx.arg_keys.len();
        self.op_assign_now(s, place, value);
        self.fx.with_loans.truncate(open);
        self.fx.arg_keys.truncate(keys);
    }

    fn op_assign_now(&mut self, s: &'a Stmt, place: &'a Expr, value: &'a Value) {
        let op = &self.p.lend.ops[&place.id];
        let in_place = op.in_place;
        // How the method takes the place and the value.
        let (recv, args) = inserted(self.p, op.def);
        let arg = args.first().copied().unwrap_or(UseMode::Mut);
        let e = &value.expr;
        let mut loans = Vec::new();
        // The value is evaluated first.
        let open = self.fx.with_loans.len();
        self.arg(place.id, e, arg, &mut loans, open);
        let n = loans.len();
        if in_place {
            self.later_arg(place.id, place, recv, &mut loans);
            // Same order as in a call, with the receiver first.
            loans.rotate_left(n);
            let recv = loans.len() - n;
            self.overlaps(&mut loans, recv);
            return;
        }
        self.later_arg(place.id, place, recv, &mut loans);
        self.overlaps(&mut loans, 0);
        self.result_val(place, &loans);
        let v = self.call_val(place);
        if let Some((root, path)) = self.syn_place(place) {
            self.access(root, &path, Acc::Write, s.id, place.span);
            self.keep_in(place, root, &path, e, &v);
        }
    }

    fn pat_binds(&mut self, pat: &Pattern, out: &mut Vec<NodeId>) {
        work(1, &limits::OWN);
        match &pat.kind {
            PatKind::Name(_) => {
                if self.p.res.get(&pat.id) == Some(&Res::Local(pat.id)) {
                    self.spans.insert(pat.id, pat.span);
                    out.push(pat.id);
                }
            }
            PatKind::Ctor { subs, .. } => {
                for s in subs {
                    self.pat_binds(&s.pat, out);
                }
            }
            PatKind::Tuple(ps) => {
                for p in ps {
                    self.pat_binds(p, out);
                }
            }
            _ => {}
        }
    }

    /// The expressions a `let` may take its value from: the tails of `if`, `match` and
    /// blocks, and both sides of `else` (spec §16.2, last item).
    fn tails<'b>(&self, e: &'b Expr, out: &mut Vec<&'b Expr>) {
        work(1, &limits::OWN);
        match &e.kind {
            ExprKind::If { then, els, .. } => {
                self.block_tail(then, out);
                if let Some(x) = els {
                    self.tails(x, out);
                }
            }
            ExprKind::Match { arms, .. } => {
                for a in arms {
                    self.tails(&a.body, out);
                }
            }
            ExprKind::ConstIf { then, els, .. } => {
                self.block_tail(then, out);
                if let Some(x) = els {
                    self.tails(x, out);
                }
            }
            ExprKind::Block(b)
            | ExprKind::Unsafe(b)
            | ExprKind::Group(b)
            | ExprKind::With { body: b, .. } => self.block_tail(b, out),
            ExprKind::Else { lhs, rhs } => {
                self.tails(lhs, out);
                self.tails(rhs, out);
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
            | ExprKind::Closure { .. }
            | ExprKind::Return(..)
            | ExprKind::Fail(..)
            | ExprKind::Break(..)
            | ExprKind::Continue(..)
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => out.push(e),
        }
    }

    fn block_tail<'b>(&self, b: &'b Block, out: &mut Vec<&'b Expr>) {
        if let Some(Stmt {
            kind: StmtKind::Expr(e),
            ..
        }) = b.stmts.last()
        {
            self.tails(e, out);
        }
    }

    /// A field on the way to `place` that a view borrows. With `only_mut`, just fields
    /// borrowed for changing.
    pub(crate) fn behind_view(&self, place: &Expr, only_mut: bool) -> Option<String> {
        let mut x = place;
        loop {
            let (base, name) = match &x.kind {
                ExprKind::Field { base, name } | ExprKind::SafeField { base, name } => {
                    (base, Some(name))
                }
                ExprKind::Index { base, .. } => (base, None),
                _ => return None,
            };
            // A refined view is still a view.
            let types = &self.p.types;
            let mut bt = self.ty_of(base).map(|t| types.get(types.base(t)));
            if let Some(Ty::Opt(t)) = bt {
                bt = Some(types.get(types.base(*t)));
            }
            if let (Some(name), Some(Ty::Adt(d, _))) = (name, bt) {
                let info = self.p.type_info.get(d).filter(|i| i.is_view);
                if let Some(Shape::Record(fs)) = info.map(|i| &i.shape) {
                    let f = fs.iter().find(|f| f.name == name.name);
                    if f.is_some_and(|f| match f.mode {
                        Mode::Mut => true,
                        Mode::Own => false,
                        _ => !only_mut,
                    }) {
                        return Some(self.text(x.span));
                    }
                }
            }
            x = base;
        }
    }

    /// `place = value`: whatever the value depends on must outlive the variable
    /// containing the place, and that variable now borrows it.
    fn keep_in(&mut self, place: &'a Expr, root: NodeId, path: &[Comp], e: &'a Expr, v: &Val) {
        if !self.is_view_ty(self.ty_of(place)) {
            return;
        }
        let mut v = v.clone();
        v.held = v.all();
        if let (Some(f), false) = (self.behind_view(place, true), v.held.is_empty()) {
            // The new value ends up in what the view borrows, which outlives the view.
            if self.told.insert(e.id) {
                let (text, of) = (self.text(e.span), self.text(place.span));
                let d = Diagnostic::error(
                    "E0728",
                    e.span,
                    format!("cannot keep `{text}` in `{of}`: it borrows something itself"),
                )
                .with_note(format!(
                    "`{f}` is a `mut` field: the value goes to what the view was made of, which may live longer (§19)"
                ))
                .with_help("change the variable that the view borrows, after the view");
                self.emit(d);
            }
            return;
        }
        for to in self.resolve(root, path) {
            let Some(r) = self.fx.roots.get(&to.root).copied() else {
                continue;
            };
            // What the variable owns goes away with its old value, or moves with it.
            if v.held.iter().any(|l| l.place.root == to.root) {
                if self.told.insert(e.id) {
                    let (text, of) = (self.text(e.span), self.text(place.span));
                    let d = Diagnostic::error(
                        "E0728",
                        e.span,
                        format!(
                            "cannot keep `{text}` in `{of}`: it borrows a part of `{of}` itself"
                        ),
                    )
                    .with_note(
                        "a value that borrows from itself could not be moved or changed (§19)",
                    )
                    .with_help("keep the view in a variable of its own");
                    self.emit(d);
                }
                continue;
            }
            let itself = self.held_at(to.root);
            let deps = Val {
                at: None,
                held: v
                    .held
                    .iter()
                    .filter(|l| !itself.iter().any(|x| x.place.root == l.place.root))
                    .cloned()
                    .collect(),
                parents: Vec::new(),
            };
            if matches!(r.what, What::Param | What::Captured) {
                // We can't tell how long the caller's view lives.
                if let Some(l) = deps.held.first() {
                    let of = self.text(self.fx.roots[&l.place.root].span);
                    let (text, to) = (self.text(e.span), self.text(place.span));
                    let thread = self.of_thread(&deps.held);
                    if self.told.insert(e.id) {
                        let of = thread.map_or(of, |r| self.text(r.span));
                        let d = Diagnostic::error(
                            "E0728",
                            e.span,
                            format!("cannot keep `{text}` in `{to}`: it borrows `{of}`"),
                        )
                        .with_note(format!(
                            "`{to}` belongs to who called, and may live longer (§19)"
                        ));
                        self.emit(match thread {
                            Some(_) => d.with_note(val::IN_ITS_THREAD).with_help(
                                "make the view where it is used, or keep a copy of the value",
                            ),
                            None => d.with_help("return the view instead"),
                        });
                    }
                }
                continue;
            }
            if self.leaves(e, &deps, r.ord, Leave::Assign) {
                continue;
            }
            // Replacing the whole variable resets its borrows; replacing a part adds to them.
            let old = self.fx.state.borrows.get(&to.root).cloned();
            let whole = to.path.is_empty() && to.root == root;
            let mut b = match old {
                Some(b) => Borrow::clone(&b),
                None => Borrow {
                    loans: Vec::new(),
                    held: Vec::new(),
                    parents: Vec::new(),
                    span: e.span,
                },
            };
            if whole {
                b.held = v.held.clone();
                b.span = e.span;
            } else {
                add_loans(&mut b.held, &deps.held);
            }
            self.set_borrow(to.root, b);
        }
    }

    /// `place = e` where a function lends the place. We don't know how long the view in
    /// there lives, so it can't be given a borrow.
    fn keep_behind(&mut self, place: &'a Expr, e: &'a Expr) {
        let v = self.val(e, LoanKind::Read);
        if v.held.is_empty() || !self.told.insert(e.id) {
            return;
        }
        let (text, of) = (self.text(e.span), self.text(place.span));
        let d = Diagnostic::error(
            "E0728",
            e.span,
            format!("cannot keep `{text}` in `{of}`: it borrows something itself"),
        )
        .with_note(format!(
            "`{of}` is a part of what a function lends, and may live longer (§19)"
        ))
        .with_help("change the field of the view itself, without the call");
        self.emit(d);
    }

    /// `a[i]` on a user type calls `at` or `at_mut`, which lends (spec §26). It
    /// borrows all of `a`.
    fn index_call(&mut self, e: &'a Expr, base: &'a Expr, index: &'a Value) {
        // The keys pinned by its arguments (`pinned_keys`) are released with it.
        let open = self.fx.with_loans.len();
        let keys = self.fx.arg_keys.len();
        self.index_call_now(e, base, index);
        self.fx.with_loans.truncate(open);
        self.fx.arg_keys.truncate(keys);
    }

    fn index_call_now(&mut self, e: &'a Expr, base: &'a Expr, index: &'a Value) {
        let mut loans = Vec::new();
        let mode = match self.p.lend.lend_calls.get(&e.id) {
            Some(Mode::Mut) => UseMode::Mut,
            _ => UseMode::Plain,
        };
        self.arg(e.id, base, mode, &mut loans, self.fx.with_loans.len());
        let n = loans.len();
        self.later_arg(e.id, &index.expr, index.mode, &mut loans);
        self.overlaps(&mut loans, n);
        self.result_val(e, &loans);
    }

    fn let_stmt(&mut self, s: &'a Stmt, is_var: bool, pat: &'a Pattern, value: &'a Value) {
        let mut binds = Vec::new();
        self.pat_binds(pat, &mut binds);
        let since = self.fx.next;
        for b in &binds {
            self.fx.state.borrows.remove(b);
        }
        // `let` and `var` can't hold a lent value, or a view of one, unless it's
        // copied (spec §18.1).
        let mut tails = Vec::new();
        if value.mode != UseMode::Own {
            self.tails(&value.expr, &mut tails);
        }
        for t in tails {
            if value.mode != UseMode::Mut && !self.borrows_value(t) {
                continue;
            }
            if let Some(call) = self.lend_root(t) {
                self.unheld.insert(t.id);
                self.told.insert(t.id);
                let name = match &pat.kind {
                    PatKind::Name(n) => n.name.to_string(),
                    _ => "x".to_string(),
                };
                let kw = if is_var { "var" } else { "fix" };
                let callt = self.text(call.span);
                let d = Diagnostic::error(
                    "E0734",
                    t.span,
                    format!("`{kw}` cannot hold the value that `{callt}` lends"),
                )
                .with_note(
                    "a lending function must finish at a fixed point, and the value it lends may be its own temporary (§18.1)".to_string(),
                )
                .with_help(format!("write `with {name} = {callt} {{ ... }}`, or use the value directly"));
                self.emit(d);
            }
        }
        let e = &value.expr;
        self.reads_only(std::slice::from_ref(pat));
        let kind = match value.mode {
            UseMode::Mut => {
                if let Some((root, path)) = self.syn_place(e) {
                    self.place_subexprs(e);
                    self.access(root, &path, Acc::MutBorrow, s.id, e.span);
                    // A view created here also remains a view of the place.
                    let v = Val {
                        at: Some(self.place_loans(e, root, &path, LoanKind::Mut)),
                        held: if self.holds(self.ty_of(e)) {
                            self.held_at(root)
                        } else {
                            Vec::new()
                        },
                        parents: self.chain(root),
                    };
                    for b in binds {
                        self.name_it(b, &v, true, Origin::Let, e.span);
                    }
                    return;
                }
                self.expr(e, Ctx::Read);
                LoanKind::Mut
            }
            UseMode::Own => {
                self.expr(e, Ctx::Move);
                LoanKind::Read
            }
            UseMode::Plain => {
                if let ExprKind::Closure {
                    is_own: false,
                    params,
                    body,
                    ..
                } = &e.kind
                {
                    let held = self.closure(e, false, params, body);
                    let v = Val {
                        at: None,
                        held,
                        parents: Vec::new(),
                    };
                    for b in binds {
                        self.name_it(b, &v, false, Origin::Closure, e.span);
                    }
                    return;
                }
                self.expr(e, Ctx::Read);
                LoanKind::Read
            }
        };
        let mut v = self.val(e, kind);
        if v.at.is_some() && !is_leaf(e) {
            // On some paths the name refers to a new value, which lives as
            // long as the name.
            self.new_ends(e, &mut v, kind, val::Into::Any, What::Var);
        }
        // Lent values have been dealt with above.
        let mut tails = Vec::new();
        self.tails(e, &mut tails);
        if !tails.iter().any(|t| self.unheld.contains(&t.id)) {
            self.leaves(e, &v, since, Leave::Statement);
        }
        let new = is_var || value.mode == UseMode::Own;
        let by = self.pat_modes(pat);
        // A `static` stays put. `let` names it the way it names a variable that it borrows
        // (spec §16.3), so the name doesn't own it.
        let fixed = tails.iter().any(|t| self.static_of(t).is_some());
        for t in tails {
            if self.static_of(t).is_some() || value.mode == UseMode::Mut {
                if let Some(l) = self.thread_loan(t, kind) {
                    val::add_loan(v.at.get_or_insert_with(Vec::new), l);
                }
            }
        }
        self.lends_fns(&binds, e);
        for b in binds {
            // A `Seq` is iterated in place (spec §18.2), and a borrowed value stays in place too.
            let seq = self.is_seq_ty(self.p.local_tys.get(&b).copied()) && !v.held.is_empty();
            // And so does a view that moves (one with a `mut` or `own` field): if it's only
            // lent, it's still lent under another name. A copyable view becomes a value in its
            // own right, holding the same borrows as the original.
            let copied = self.local_is_view(b) && !self.local_is_move(b);
            if !new && !copied && (v.at.is_some() || seq || fixed) {
                self.name_it(b, &v, value.mode == UseMode::Mut, Origin::Let, e.span);
            } else {
                self.take_name(b, &v, by.get(&b), Origin::Let, e.span);
            }
        }
    }

    /// How the view in the matched value borrows the parts that `pat` gives names to.
    fn pat_modes(&self, pat: &Pattern) -> HashMap<NodeId, Mode> {
        let mut out = Vec::new();
        pat_paths(self.p, pat, &[], None, &mut out);
        out.into_iter()
            .filter_map(|(b, _, by)| Some((b, by?)))
            .collect()
    }

    /// Adds to `read_names` all names in `pats` that refer to something a view borrows
    /// for reading in at least one alternative.
    fn reads_only(&mut self, pats: &[Pattern]) {
        let mut out = Vec::new();
        for p in pats {
            pat_paths(self.p, p, &[], None, &mut out);
        }
        let names = out.into_iter().filter(|(_, _, by)| *by == Some(Mode::Read));
        self.read_names.extend(names.map(|(b, _, _)| b));
    }

    /// In `p | q` a name is one variable, so it owns its value in both or in neither.
    fn same_modes(&mut self, pats: &[Pattern]) {
        let Some((p0, rest)) = pats.split_first() else {
            return;
        };
        if rest.is_empty() {
            return;
        }
        let first = self.pat_modes(p0);
        for p in rest {
            let modes = self.pat_modes(p);
            if modes != first {
                let d = Diagnostic::error(
                    "E0605",
                    p.span,
                    "this alternative borrows a value with a name that has its value in the first one, or the other way around",
                )
                .with_help("write an arm for each of the alternatives");
                self.emit(d);
                return;
            }
        }
    }

    /// `b` names a new value, or part of one, with the borrows in `v`. `by` is set if a view
    /// only borrows that part, so that taking the view apart doesn't make us its owner.
    fn take_name(&mut self, b: NodeId, v: &Val, by: Option<&Mode>, origin: Origin, at: Span) {
        let Some(m) = by else {
            return self.give_name(b, v, at);
        };
        let part = Val {
            at: Some(v.all()),
            held: v.all(),
            parents: v.parents.clone(),
        };
        self.name_it(b, &part, *m == Mode::Mut, origin, at);
    }

    fn bind_owned(&mut self, binds: &[NodeId]) {
        for &b in binds {
            let k = if self.local_is_move(b) {
                Kind::Owner
            } else {
                Kind::Copy
            };
            self.set_kind(b, k);
        }
    }

    fn loop_stmt(&mut self, label: Option<&Ident>, kind: &'a LoopKind, body: &'a Block) {
        let mut loans_pushed = 0;
        // The loop's own variables get new values in every iteration.
        let loop_vars: Vec<NodeId> = match kind {
            LoopKind::For { binding, .. } => binding.iter().map(|b| b.id).collect(),
            _ => Vec::new(),
        };
        if let LoopKind::For {
            binding,
            iter,
            mode,
            tuple,
        } = kind
        {
            let vars: Vec<NodeId> = binding.iter().map(|b| b.id).collect();
            let it = self.ty_of(iter);
            let it_kind = it.map(|t| self.p.types.get(t).clone());
            // A `Seq<mut T>` lends its elements as `mut` (spec §18.2).
            let seq_mut = matches!(it_kind, Some(Ty::Seq(_, Mode::Mut)));
            // A `Seq<own T>` hands over each element to the loop variable.
            let seq_own = matches!(it_kind, Some(Ty::Seq(_, Mode::Own)));
            let is_map = matches!(it_kind, Some(Ty::Map(..)));
            let elem_kind = if *mode == UseMode::Mut || seq_mut {
                LoanKind::Mut
            } else {
                LoanKind::Read
            };
            let mut elem = Val::default();
            let temps = self.fx.temps.len();
            let place = self.syn_place(iter);
            // How the loop takes the value depends on the method it calls (spec §18.3).
            let from = match (loop_takes(self.p, iter, *mode), place) {
                // `loop x in mut xs` borrows `xs` as `mut` for the whole loop. With `loop x in own
                // xs`, a collection is emptied but remains usable, while a value of a user type is
                // moved into `drain` (spec §18.3).
                (UseMode::Mut, Some((root, path))) => {
                    self.place_subexprs(iter);
                    self.access(root, &path, Acc::MutBorrow, iter.id, iter.span);
                    Some(LoanKind::Mut)
                }
                (UseMode::Own, Some((root, path)))
                    if !matches!(self.p.lend.loop_methods.get(&iter.id), Some((_, Mode::Own)))
                        && !self.p.lend.moved_loops.contains(&iter.id) =>
                {
                    self.place_subexprs(iter);
                    self.access(root, &path, Acc::MutBorrow, iter.id, iter.span);
                    Some(LoanKind::Mut)
                }
                (UseMode::Own, _) => {
                    self.expr(iter, Ctx::Move);
                    // An element that's given away may borrow whatever the sequence holds borrowed,
                    // i.e. the borrowed arguments of the call, but not from the sequence itself,
                    // which belongs to the loop (spec §19, rule 3).
                    elem.held = self.val(iter, LoanKind::Read).held;
                    None
                }
                (UseMode::Mut, None) => {
                    self.expr(iter, Ctx::Read);
                    Some(LoanKind::Mut)
                }
                (UseMode::Plain, _) => {
                    self.expr(iter, Ctx::Read);
                    Some(LoanKind::Read)
                }
            };
            // Whatever we iterate over can't change during the loop. The loop variables borrow
            // through the names it was borrowed with (a view, a `let x = mut ...`), so those
            // don't conflict with them.
            elem.parents = vars.clone();
            let step = if self.p.lend.loop_methods.contains_key(&iter.id) {
                Comp::Given(iter.id)
            } else {
                Comp::Index
            };
            if let Some(kind) = from {
                let v = self.borrow_of(iter, kind, Into::Any);
                add_names(&mut elem.parents, &v.parents);
                // Same for the sequence being iterated and what it was made from.
                let made: Vec<NodeId> = self.fx.temps[temps..].iter().map(|t| t.1).collect();
                add_names(&mut elem.parents, &made);
                let mut at = Vec::new();
                for l in v.all() {
                    self.fx
                        .loop_loans
                        .push((l.place.clone(), l.kind, iter.span, vars.clone()));
                    loans_pushed += 1;
                    add_loan(
                        &mut at,
                        Loan {
                            place: l.place.extend(std::slice::from_ref(&step)),
                            kind: if l.kind == LoanKind::Mut {
                                elem_kind
                            } else {
                                LoanKind::Read
                            },
                        },
                    );
                }
                // A sequence may produce a value of its own, which is gone by
                // the next iteration.
                if self.is_seq_ty(it) || self.p.lend.loop_methods.contains_key(&iter.id) {
                    let id = self.nameless(iter.id, What::Lent, iter.span);
                    self.root(id, What::Lent, iter.span);
                    add_loan(
                        &mut at,
                        Loan {
                            place: Place {
                                root: id,
                                path: Vec::new(),
                                within: false,
                            },
                            kind: elem_kind,
                        },
                    );
                }
                elem.held = at.clone();
                elem.at = Some(at);
            }
            for (i, b) in binding.iter().enumerate() {
                self.spans.insert(b.id, b.name.span);
                if *mode == UseMode::Own || seq_own {
                    self.lends_fns(&[b.id], iter);
                    self.give_name(b.id, &elem, iter.span);
                    continue;
                }
                // `loop (k, v) in mut map`: the key is read-only, the value can be changed.
                let mutable = elem_kind == LoanKind::Mut && !(*tuple && is_map && i == 0);
                let mut v = elem.clone();
                if !mutable {
                    for l in v.at.iter_mut().flatten() {
                        l.kind = LoanKind::Read;
                    }
                }
                self.name_it(b.id, &v, mutable, Origin::LoopVar, iter.span);
            }
        }
        let inside = self.fx.next;
        let entry = self.fx.state.clone();
        let mut head = entry.clone();
        // A value yielded in the body is still held in the next iteration.
        let mut yields = self.fx.yielded.len();
        let (exit_cond, breaks, back) = loop {
            self.fx.state = head.clone();
            // Whatever begins in the body begins afresh.
            work(self.fx.roots.len(), &limits::OWN);
            self.fx.roots.retain(|_, r| r.ord <= inside);
            let roots = &self.fx.roots;
            let borrows = &self.fx.state.borrows;
            work(borrows.len(), &limits::OWN);
            let gone = borrows.keys().filter(|n| !roots.contains_key(n));
            for n in gone.copied().collect::<Vec<_>>() {
                self.fx.state.borrows.remove(&n);
            }
            self.fx.loops.push(LoopFx {
                label: label.map(|l| l.name.clone()),
                defers: self.fx.defers.len(),
                ..Default::default()
            });
            let mut exit_cond = None;
            if let LoopKind::While(c) = kind {
                self.expr(c, Ctx::Read);
                exit_cond = Some(self.fx.state.clone());
            }
            self.no_value(body);
            self.block(body, Ctx::Read);
            let lf = self.fx.loops.pop().unwrap_or_default();
            let mut back = self.fx.state.clone();
            for c in &lf.conts {
                back = back.join(c);
            }
            // An outer variable moved in the body needs a new value on every path back to
            // the start (spec §16.2).
            let mut fixed = back.clone();
            if back.reach {
                work(entry.owners.len(), &limits::OWN);
                for (&k, &before) in entry.owners.iter() {
                    if loop_vars.contains(&k) {
                        fixed.owners.insert(k, before);
                        continue;
                    }
                    if self.fx.kinds.get(&k) != Some(&Kind::Owner) {
                        continue;
                    }
                    let now = back.owners.get(&k).copied().unwrap_or(OSt::Full);
                    if matches!(before, OSt::Full) && !matches!(now, OSt::Full) {
                        let s = match now {
                            OSt::Empty(s) | OSt::Maybe(s) => s,
                            OSt::Full => continue,
                        };
                        let name = self.text(s);
                        let d = Diagnostic::error(
                            "E0702",
                            s,
                            format!("`{name}` is moved inside the loop and is empty on the next pass"),
                        )
                        .with_note(format!("`{name}` is declared outside the loop"))
                        .with_help(format!(
                            "give `{name}` a new value before the end of the loop body, or move `{name}.clone()`"
                        ));
                        let reach = self.fx.state.reach;
                        self.fx.state.reach = true;
                        self.emit(d);
                        self.fx.state.reach = reach;
                        fixed.owners.insert(k, before);
                    }
                }
            }
            // Terminates: the state only grows, and the number of places is finite.
            let new_head = head.join(&entry.join(&fixed));
            let more = self.fx.yielded.len() != yields;
            yields = self.fx.yielded.len();
            if new_head.same(&head) && !more {
                break (exit_cond, lf.breaks, back);
            }
            head = new_head;
        };
        let mut exits = breaks;
        match kind {
            LoopKind::Infinite => {}
            LoopKind::While(_) => exits.extend(exit_cond),
            LoopKind::For { .. } => {
                exits.push(head.clone());
                exits.push(back);
            }
        }
        self.fx.state = join_all(&exits);
        for _ in 0..loans_pushed {
            self.fx.loop_loans.pop();
        }
    }

    /// `break` or `continue`: runs the `defer`s inside the loop.
    fn leave_loop(&mut self, label: Option<&Ident>) {
        if let Some(n) = self.loop_target(label).map(|t| t.defers) {
            self.run_defers(n, None, Ctx::Read);
        }
    }

    fn loop_target(&mut self, label: Option<&Ident>) -> Option<&mut LoopFx> {
        match label {
            None => self.fx.loops.last_mut(),
            Some(l) => self
                .fx
                .loops
                .iter_mut()
                .rev()
                .find(|x| x.label.as_deref() == Some(l.name.as_str())),
        }
    }

    // ---- expressions

    fn value(&mut self, v: &'a Value) {
        match v.mode {
            UseMode::Own => self.expr(&v.expr, Ctx::Move),
            UseMode::Mut => {
                if let Some((root, path)) = self.syn_place(&v.expr) {
                    self.place_subexprs(&v.expr);
                    self.access(root, &path, Acc::MutBorrow, v.expr.id, v.expr.span);
                } else {
                    self.expr(&v.expr, Ctx::Read);
                }
            }
            UseMode::Plain => self.expr(&v.expr, Ctx::Read),
        }
    }

    /// E0508: the value being taken is lent, may be lent in one branch of a choice,
    /// or is a variable or part of one, and those stay put. That includes views
    /// that move, i.e. with a `mut` or `own` field: a second one could change what
    /// the first one holds.
    fn new_value(&mut self, e: &'a Expr) {
        let mut tails = Vec::new();
        self.tails(e, &mut tails);
        // Suggest `own` in front of the choice if all its values could be moved.
        let movable = tails.iter().all(|t| {
            !self.is_move_ty(self.ty_of(t))
                || match self.syn_place(t) {
                    Some(p) => self.owned_whole(&p),
                    None => self.val(t, LoanKind::Read).at.is_none(),
                }
        });
        for t in tails {
            self.static_left(t);
            let ty = self.ty_of(t);
            let known = self.leaving.contains(&t.id) || self.unheld.contains(&t.id);
            if known || !self.is_move_ty(ty) {
                continue;
            }
            let place = self.syn_place(t);
            // A variable or part on its own was handled along with the types.
            if place.is_some() && t.id == e.id && !matches!(t.kind, ExprKind::SafeField { .. })
                || place.is_none() && self.val(t, LoanKind::Read).at.is_none()
            {
                continue;
            }
            self.stays(t, movable);
        }
    }

    /// Whether the place is a name that owns its value.
    fn owned_whole(&self, (root, path): &(NodeId, Vec<Comp>)) -> bool {
        path.is_empty() && self.owner_kind(*root) == Kind::Owner
    }

    /// E0438: `e` is a `static` or part of one, its type moves, and the value would leave:
    /// through `own` or `shared`, as an argument that's taken by value, in a `let`, as a
    /// field or element of a new value, as the value of a function or closure, by `return`
    /// or `fail`, or via the arms of a choice in any of these positions. But a `static`
    /// keeps its value for the entire program (spec §25.2). Every way out has to go
    /// through here, including those the checker doesn't look at.
    fn static_left(&mut self, e: &Expr) {
        let Some(d) = self.static_of(e) else {
            return;
        };
        let name = self.p.def(d).name.clone();
        let text = self.text(e.span);
        let d = Diagnostic::error(
            "E0438",
            e.span,
            format!("`{name}` is a `static`: `{text}` cannot be moved out of it"),
        )
        .with_help(format!(
            "read it in place, or copy it: `{}`",
            self.copy_of(e, &text)
        ));
        self.emit(d);
    }

    /// If `e` is a `static` or part of one and its type moves, that `static`. The value
    /// stays put, like that of a borrowed variable.
    fn static_of(&self, e: &Expr) -> Option<DefId> {
        let mut root = e;
        while let ExprKind::Field { base, .. }
        | ExprKind::SafeField { base, .. }
        | ExprKind::Index { base, .. } = &root.kind
        {
            // `m.G` names a `static` in another module.
            if matches!(self.p.res.get(&root.id), Some(Res::Def(_))) {
                break;
            }
            // `a[i]` on a user type lends, so what would leave is the result of a call. That's
            // covered by the rules for loans.
            if self.p.lend.index_calls.contains_key(&root.id) {
                return None;
            }
            root = base;
        }
        let d = match (&root.kind, self.p.res.get(&root.id)) {
            (ExprKind::Name(_) | ExprKind::Field { .. }, Some(Res::Def(d))) => *d,
            _ => return None,
        };
        let t = self.ty_of(e);
        let moves = self.is_move_ty(t) && !self.is_view_ty(t);
        (matches!(self.p.def(d).kind, DefKind::Static { .. }) && moves).then_some(d)
    }

    /// `try x` moves the error in `x` to the caller. An unnamed value, or a variable
    /// that owns its value, can give it up since the function ends there. A part of
    /// something, or a borrowed value, can't.
    fn error_goes(&mut self, x: &'a Expr) {
        // Never a refined `T!`, because `try` and `else` reject those.
        let moves = match self
            .ty_of(x)
            .map(|t| self.p.types.get(self.p.types.base(t)))
        {
            Some(Ty::Res(_, e)) => self.is_move_ty(Some(*e)),
            Some(_) | None => false,
        };
        if !moves {
            return;
        }
        match self.syn_place(x) {
            Some((root, path))
                if path.is_empty() && self.fx.kinds.get(&root) == Some(&Kind::Owner) =>
            {
                self.access(root, &[], Acc::Move, x.id, x.span);
                self.emptied(root, x.span);
                self.facts.err_takes.insert(x.id);
            }
            // With `-> Lend<T> ! E` only the value is lent and the error is new, but with `->
            // Lend<T ! E>` the error is lent as well.
            None if self.error_is_new(x) || self.val(x, LoanKind::Read).at.is_none() => {}
            _ => {
                let text = self.text(x.span);
                self.emit(
                    Diagnostic::error(
                        "E0703",
                        x.span,
                        format!("`try` cannot move the error out of `{text}`"),
                    )
                    .with_note("a part of a value and what is borrowed stay where they are")
                    .with_help(format!(
                        "make a new error: `{text} else fail error(err.message())`"
                    )),
                );
            }
        }
    }

    /// Whether `x` has an error of its own even though it's lent: it must be a direct
    /// call of a lending function that doesn't lend the error.
    fn error_is_new(&self, x: &Expr) -> bool {
        let lent = |e: &Expr| self.p.lend.lent_errors.contains(&e.id);
        match self.lend_root(x) {
            Some(r) => r.id == x.id && !lent(r),
            None => false,
        }
    }

    /// How to write a copy of `e`, for help texts.
    fn copy_of(&self, e: &Expr, text: &str) -> String {
        match self.ty_of(e).map(|t| self.p.types.get(t)) {
            Some(Ty::Opt(_)) => format!("{text}?.clone()"),
            Some(Ty::Res(..)) => format!("({text} else …).clone()"),
            _ if matches!(e.kind, ExprKind::SafeField { .. }) => format!("{text}?.clone()"),
            _ if matches!(e.kind, ExprKind::Try(_)) => format!("({text}).clone()"),
            Some(_) | None => format!("{text}.clone()"),
        }
    }

    fn stays(&mut self, e: &Expr, movable: bool) {
        if !self.told.insert(e.id) {
            // Report it only once, and prefer this error because it suggests a fix.
            self.diags.retain(|d| d.code != "E0728" || d.span != e.span);
        }
        let text = self.text(e.span);
        let copy = self.copy_of(e, &text);
        let help = match (self.one_only(self.ty_of(e)), movable) {
            (false, true) => {
                format!("write `{copy}` to copy it, or `own` before the whole choice to move it")
            }
            (false, false) => format!("write `{copy}` to copy it"),
            (true, true) => "write `own` before the whole choice to move it".to_string(),
            (true, false) => self.use_it_there(e, &text),
        };
        let d = Diagnostic::error(
            "E0508",
            e.span,
            format!("`{text}` stays where it is, and a value of its own is needed here"),
        )
        .with_help(help);
        self.emit(d);
    }

    /// What to suggest for a view with a `mut` field that can't be moved; those have no
    /// `clone`. For an example of each, see tests/run/h13v_ways_of_a_lent_view.zex.
    fn use_it_there(&self, e: &Expr, text: &str) -> String {
        if let ExprKind::Try(x) = &e.kind {
            if self.syn_place(x).is_some_and(|p| self.owned_whole(&p)) {
                let x = self.text(x.span);
                return format!("write `own {x} else …`, which moves it");
            }
        }
        let opt = (self.ty_of(e)).is_some_and(|t| matches!(self.p.types.get(t), Ty::Opt(_)));
        let changes = self.syn_place(e).is_some_and(|(root, path)| {
            path.is_empty() && matches!(self.owner_kind(root), Kind::Borrow { mutable: true, .. })
        });
        if opt && changes {
            return format!("use it where it is: `match mut {text} {{ none -> …, x -> … }}`");
        }
        "name it with `fix` to read it, or make the view again from what it is of".to_string()
    }

    /// Whether a value of this type holds a `mut` borrow, so that it's unique and has
    /// no `clone`. Only used for help texts; the real decision is `Checker::holds_mut`.
    fn one_only(&self, t: Option<TyId>) -> bool {
        let mut todo: Vec<TyId> = t.into_iter().collect();
        let mut seen: HashSet<TyId> = todo.iter().copied().collect();
        while let Some(t) = todo.pop() {
            work(1, &limits::OWN);
            let mut parts = Vec::new();
            if let Ty::Adt(d, args) = self.p.types.get(self.p.types.base(t)) {
                parts.extend(args);
                if let Some(i) = self.p.type_info.get(d).filter(|i| i.is_view) {
                    if i.mut_field().is_some() {
                        return true;
                    }
                    if let Shape::Record(fs) = &i.shape {
                        let had = fs.iter().filter(|f| f.mode == Mode::Own);
                        parts.extend(had.map(|f| f.ty));
                    }
                }
            } else if self.is_view_ty(Some(t)) {
                self.p.types.parts(t, &mut parts);
            }
            todo.extend(parts.into_iter().filter(|&x| seen.insert(x)));
        }
        false
    }

    fn expr(&mut self, e: &'a Expr, ctx: Ctx) {
        limits::at(e.span);
        work(2, &limits::OWN);
        if ctx == Ctx::Read && self.keys_done.contains(&e.id) {
            // A key already evaluated before the right side (`hold_keys`).
            return;
        }
        let given = self.fx.given.len();
        self.expr_inner(e, ctx);
        self.fx.given.truncate(given);
        if ctx == Ctx::Read {
            self.temp_made(e);
        }
        if ctx == Ctx::Read && self.p.lend.takes.contains(&e.id) {
            self.new_value(e);
        }
        if (ctx != Ctx::Read || self.leaving.contains(&e.id)) && is_leaf(e) {
            self.static_left(e);
        }
        if ctx != Ctx::Read && self.syn_place(e).is_none() && is_leaf(e) {
            let t = self.ty_of(e);
            if self.is_move_ty(t) && self.val(e, LoanKind::Read).at.is_some() {
                self.stays(e, false);
            }
        }
        if ctx == Ctx::MoveOut && is_leaf(e) {
            let v = self.val(e, LoanKind::Read);
            // Parameters have number 0.
            self.leaves(e, &v, 0, Leave::Function);
        }
    }

    /// `e` is an unnamed value that uses what it borrows when it's dropped, at the
    /// end of the statement.
    fn temp_made(&mut self, e: &'a Expr) {
        let uses = |t: TyId| val::drop_uses(self.p, t, &mut Vec::new());
        if !is_leaf(e) || self.syn_place(e).is_some() || !self.ty_of(e).is_some_and(uses) {
            return;
        }
        let v = self.val(e, LoanKind::Read);
        if v.at.is_none() {
            for l in v.held {
                self.fx.temps.push((l, e.id, e.span));
            }
        }
    }

    /// Whether `e` is a fixed array or `bytes`.
    fn has_no_list(&self, e: &Expr) -> bool {
        let mut t = self.p.expr_ty.get(&e.id).copied();
        while let Some(Ty::Shared(a) | Ty::Lend(a, _)) = t.map(|t| self.p.types.get(t)) {
            t = Some(*a);
        }
        matches!(
            t.map(|t| self.p.types.get(t)),
            Some(Ty::Array(..) | Ty::Bytes)
        )
    }

    fn expr_inner(&mut self, e: &'a Expr, ctx: Ctx) {
        if ctx == Ctx::Read {
            self.wrapped_lent(e);
        }
        match &e.kind {
            ExprKind::Name(_)
            | ExprKind::SelfValue
            | ExprKind::Field { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::Index { .. } => match self.syn_place(e) {
                Some((root, path)) => {
                    self.place_subexprs(e);
                    match ctx {
                        Ctx::Read if self.leaving.contains(&e.id) => {
                            self.move_place(e, root, &path, Ctx::MoveOut, e.id)
                        }
                        Ctx::Read => {
                            self.wrapped_cell(e);
                            self.read_place(e, root, &path, e.id)
                        }
                        _ => self.move_place(e, root, &path, ctx, e.id),
                    }
                }
                None => match &e.kind {
                    ExprKind::Field { base, .. } => self.expr(base, Ctx::Read),
                    ExprKind::SafeField { base, .. } => {
                        self.wrapped_cell(e);
                        self.expr(base, Ctx::Read)
                    }
                    ExprKind::Index { base, index } => {
                        if self.p.lend.index_calls.contains_key(&e.id) {
                            self.index_call(e, base, index);
                        } else {
                            self.expr(base, Ctx::Read);
                            self.later(base, |s| s.value(index));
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
                    | ExprKind::Generic { .. }
                    | ExprKind::Call { .. }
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
                },
            },
            ExprKind::Call { callee, args } => {
                self.error_taken_out(e, args);
                self.call(e, callee, args)
            }
            ExprKind::Closure {
                is_own,
                params,
                body,
                ..
            } => {
                // Names, arguments and calls accept a borrowing closure, but those don't get
                // here (spec §16.5). Anywhere else, such as in the value of a block, it could
                // outlive what it uses.
                if !is_own {
                    self.told.insert(e.id);
                    self.emit(
                        Diagnostic::error(
                            "E0510",
                            e.span,
                            "a borrowing closure cannot be the value of a block, or be given away",
                        )
                        .with_help(
                            "write `own fc(...) { ... }` so the closure owns what it captures",
                        ),
                    );
                }
                self.closure(e, *is_own, params, body);
            }
            ExprKind::If { cond, then, els } => {
                self.expr(cond, Ctx::Read);
                let s0 = self.fx.state.clone();
                self.block(then, ctx);
                let s1 = std::mem::replace(&mut self.fx.state, s0);
                if let Some(x) = els {
                    self.expr(x, ctx);
                }
                self.fx.state = s1.join(&self.fx.state);
            }
            ExprKind::Match {
                mode,
                scrutinee,
                arms,
            } => {
                // `match` borrows for reading and `match mut` for changing, while `match own`
                // consumes the value (spec §16.4).
                let since = self.fx.next;
                let mut mut_place = None;
                let v = match mode {
                    UseMode::Own => {
                        self.expr(scrutinee, Ctx::Move);
                        let v = self.val(scrutinee, LoanKind::Read);
                        // Parts that no name takes are dropped later.
                        let uses = |t: TyId| val::drop_uses(self.p, t, &mut Vec::new());
                        if self.ty_of(scrutinee).is_some_and(uses) {
                            for l in &v.held {
                                self.fx.temps.push((l.clone(), e.id, scrutinee.span));
                            }
                        }
                        Val {
                            at: None,
                            held: v.all(),
                            parents: v.parents,
                        }
                    }
                    UseMode::Mut => {
                        match self.syn_place(scrutinee) {
                            Some((root, path)) => {
                                self.place_subexprs(scrutinee);
                                self.access(
                                    root,
                                    &path,
                                    Acc::MutBorrow,
                                    scrutinee.id,
                                    scrutinee.span,
                                );
                                mut_place = Some((root, path));
                            }
                            None => self.expr(scrutinee, Ctx::Read),
                        }
                        self.borrow_of(scrutinee, LoanKind::Mut, Into::Any)
                    }
                    UseMode::Plain => {
                        self.expr(scrutinee, Ctx::Read);
                        self.borrow_of(scrutinee, LoanKind::Read, Into::Any)
                    }
                };
                // A lent value that's matched directly stays lent until the end of the `match`. If
                // it's copied, the loan ends right away (spec §18.1).
                let mut held = 0;
                if *mode != UseMode::Own
                    && self.syn_place(scrutinee).is_none()
                    && (*mode == UseMode::Mut || self.borrows_value(scrutinee))
                {
                    for l in v.all() {
                        self.fx.with_loans.push((l, e.id, scrutinee.span));
                        held += 1;
                    }
                }
                let whole: Vec<Loan> = match (mode, self.syn_place(scrutinee)) {
                    (UseMode::Plain, Some((root, path))) => {
                        self.place_loans(scrutinee, root, &path, LoanKind::Read)
                    }
                    (UseMode::Plain, None) => {
                        self.borrow_of(scrutinee, LoanKind::Mut, Into::Any).all()
                    }
                    _ => Vec::new(),
                };
                // If a guard fails, the following arms are tried.
                let mut s0 = self.fx.state.clone();
                let mut outs = Vec::new();
                for a in arms {
                    self.fx.state = s0.clone();
                    let mut binds = Vec::new();
                    if let Some(p0) = a.pats.first() {
                        self.pat_binds(p0, &mut binds);
                    }
                    if *mode == UseMode::Own {
                        self.same_modes(&a.pats);
                    }
                    self.reads_only(&a.pats);
                    let arm = self.fx.next;
                    // The parts of the value that each name may borrow, one
                    // per alternative.
                    let mut parts: HashMap<NodeId, Vec<Vec<Comp>>> = HashMap::new();
                    if let Some((_, path)) = &mut_place {
                        for p in &a.pats {
                            let mut out = Vec::new();
                            pat_paths(self.p, p, &[], None, &mut out);
                            for (b, sub, _) in out {
                                let mut full = path.clone();
                                full.extend(sub);
                                parts.entry(b).or_default().push(full);
                            }
                        }
                    }
                    let names = binds.clone();
                    if *mode == UseMode::Own {
                        self.lends_fns(&binds, scrutinee);
                    }
                    let by = match (mode, a.pats.first()) {
                        (UseMode::Own, Some(p0)) => self.pat_modes(p0),
                        _ => HashMap::new(),
                    };
                    for b in binds {
                        if *mode == UseMode::Own {
                            self.take_name(b, &v, by.get(&b), Origin::Pattern, scrutinee.span);
                            continue;
                        }
                        // Names in a `match mut` change the matched value, even if it's copyable.
                        let mut part = v.clone();
                        if let (Some((root, _)), Some(full)) = (&mut_place, parts.get(&b)) {
                            let mut at = Vec::new();
                            for full in full {
                                let ls = self.place_loans(scrutinee, *root, full, LoanKind::Mut);
                                val::add_loans(&mut at, &ls);
                            }
                            part.at = Some(at);
                        }
                        let mutable = *mode == UseMode::Mut;
                        self.name_it(b, &part, mutable, Origin::Pattern, scrutinee.span);
                    }
                    if let Some(g) = &a.guard {
                        // The other arms look at the same value.
                        let n = self.fx.with_loans.len();
                        for l in &whole {
                            let loan = Loan {
                                place: l.place.clone(),
                                kind: LoanKind::Read,
                            };
                            self.fx.with_loans.push((loan, e.id, scrutinee.span));
                        }
                        self.fx.guards.push(self.fx.next);
                        self.expr(g, Ctx::Read);
                        self.fx.guards.pop();
                        self.fx.with_loans.truncate(n);
                        s0 = s0.join(&self.fx.state);
                    }
                    let of = whole.iter().map(|l| l.place.clone()).collect();
                    self.fx.matched.push((names, of));
                    let owned = match mode {
                        UseMode::Own => a.pats.iter().take(1).collect(),
                        _ => Vec::new(),
                    };
                    self.leave_with(&a.body, ctx, &owned, arm);
                    self.fx.matched.pop();
                    outs.push(std::mem::take(&mut self.fx.state));
                }
                for _ in 0..held {
                    self.fx.with_loans.pop();
                }
                self.fx.state = if outs.is_empty() { s0 } else { join_all(&outs) };
                // Whatever was lent is returned here.
                self.ends_here(e, since);
            }
            ExprKind::Block(b) | ExprKind::Group(b) | ExprKind::Unsafe(b) => self.block(b, ctx),
            ExprKind::Else { lhs, rhs } => {
                self.expr(lhs, ctx);
                let s0 = self.fx.state.clone();
                let moves = match self.ty_of(lhs).map(|t| self.p.types.get(t)) {
                    Some(Ty::Res(_, x)) => self.is_move_ty(Some(*x)),
                    _ => false,
                };
                // If the left side is an unnamed value, `err` owns its error. If it's a variable,
                // `err` borrows the error or takes it from there.
                let place = self.syn_place(lhs);
                let new = match &place {
                    Some(_) => self.facts.moves.contains(&lhs.id),
                    None => self.val(lhs, LoanKind::Read).at.is_none(),
                };
                self.spans.insert(e.id, lhs.span);
                let since = self.fx.next;
                // What a view in the error borrows stays borrowed while `err` is in use.
                let mut held = self.val(lhs, LoanKind::Read);
                held.at = None;
                if !moves {
                    self.set_kind(e.id, Kind::Untracked);
                    self.err_holds(e.id, lhs, &held);
                } else if new {
                    self.set_kind(e.id, Kind::Owner);
                    self.err_holds(e.id, lhs, &held);
                } else if let Some((root, _)) = place.filter(|(root, path)| {
                    path.is_empty()
                        && self.fx.kinds.get(root) == Some(&Kind::Owner)
                        && takes(self.p, rhs, e.id)
                }) {
                    self.access(root, &[], Acc::Move, e.id, lhs.span);
                    self.emptied(root, lhs.span);
                    self.facts.err_takes.insert(e.id);
                    self.set_kind(e.id, Kind::Owner);
                    self.err_holds(e.id, lhs, &held);
                } else {
                    let v = self.borrow_of(lhs, LoanKind::Read, Into::Any);
                    self.name_it(e.id, &v, false, Origin::Err, lhs.span);
                }
                self.leave_with(rhs, ctx, &[], since);
                self.fx.state = s0.join(&self.fx.state);
            }
            ExprKind::Try(x) => {
                self.expr(x, Ctx::Read);
                let s0 = self.fx.state.clone();
                self.error_goes(x);
                // The error leaves the function, like with `fail`.
                let err = match self.ty_of(x).map(|t| self.p.types.get(t)) {
                    Some(Ty::Res(_, t)) => Some(*t),
                    _ => None,
                };
                if self.is_view_ty(err) {
                    let mut v = self.val(x, LoanKind::Read);
                    v.at = None;
                    self.leaves(x, &v, 0, Leave::Function);
                }
                self.run_defers(0, None, Ctx::Read);
                self.fx.state = s0;
            }
            ExprKind::Binary {
                op: BinOp::And | BinOp::Or,
                lhs,
                rhs,
            } => {
                self.expr(lhs, Ctx::Read);
                let s0 = self.fx.state.clone();
                self.expr(rhs, Ctx::Read);
                self.fx.state = s0.join(&self.fx.state);
            }
            ExprKind::Return(x) => {
                if let Some(x) = x {
                    self.expr(x, Ctx::MoveOut);
                }
                self.run_defers(0, x.as_deref(), Ctx::MoveOut);
                self.fx.state = State::unreachable();
            }
            ExprKind::Fail(x) => {
                self.expr(x, Ctx::MoveOut);
                self.run_defers(0, Some(x), Ctx::MoveOut);
                self.fx.state = State::unreachable();
            }
            // `shared x` moves the value into the cell (spec §20.2).
            ExprKind::Shared { expr: x, .. } => self.expr(x, Ctx::Move),
            ExprKind::Break(l) => {
                self.leave_loop(l.as_ref());
                let st = std::mem::replace(&mut self.fx.state, State::unreachable());
                if let Some(t) = self.loop_target(l.as_ref()) {
                    t.breaks.push(st);
                }
            }
            ExprKind::Continue(l) => {
                self.leave_loop(l.as_ref());
                let st = std::mem::replace(&mut self.fx.state, State::unreachable());
                if let Some(t) = self.loop_target(l.as_ref()) {
                    t.conts.push(st);
                }
            }
            ExprKind::Tuple(vs) | ExprKind::List(vs) => {
                let n = self.fx.with_loans.len();
                for v in vs {
                    self.value(v);
                    self.part_made(&v.expr);
                }
                self.fx.with_loans.truncate(n);
            }
            ExprKind::Map(kvs) => {
                let n = self.fx.with_loans.len();
                for (k, v) in kvs {
                    self.expr(k, Ctx::Read);
                    self.part_made(k);
                    self.value(v);
                    self.part_made(&v.expr);
                }
                self.fx.with_loans.truncate(n);
            }
            ExprKind::With { name, expr, body } => {
                // The lent value stays borrowed for the whole block, and so do the arguments that
                // the lending function borrows (spec §18.1).
                let since = self.fx.next;
                self.expr(expr, Ctx::Read);
                let mutable = self
                    .lend_root(expr)
                    .and_then(|c| self.p.lend.lend_calls.get(&c.id))
                    == Some(&Mode::Mut);
                let kind = if mutable {
                    LoanKind::Mut
                } else {
                    LoanKind::Read
                };
                // Inside the block, even a copied value remains lent.
                let v = match self.lend_root(expr) {
                    Some(c) => self.call_val(c),
                    None => self.borrow_of(expr, kind, Into::Any),
                };
                if let Some(n) = name {
                    self.spans.insert(e.id, n.span);
                    self.name_it(e.id, &v, mutable, Origin::Let, expr.span);
                }
                let loans = v.all();
                let n = loans.len();
                for l in loans {
                    self.fx.with_loans.push((l, e.id, expr.span));
                }
                self.block(body, ctx);
                for _ in 0..n {
                    self.fx.with_loans.pop();
                }
                if self.is_view_ty(self.ty_of(e)) {
                    let d = Diagnostic::error(
                        "E0728",
                        e.span,
                        "a view cannot be the value of a `with` block",
                    )
                    .with_note("what the block borrows is given back at its end")
                    .with_help("use the view inside the block");
                    self.emit(d);
                } else {
                    self.ends_here(e, since);
                }
            }
            ExprKind::ConstIf { cond, then, els } => {
                self.expr(cond, Ctx::Read);
                let s0 = self.fx.state.clone();
                self.block(then, ctx);
                let s1 = std::mem::replace(&mut self.fx.state, s0);
                if let Some(x) = els {
                    self.expr(x, ctx);
                }
                self.fx.state = s1.join(&self.fx.state);
            }
            ExprKind::Unary { .. } | ExprKind::Binary { .. }
                if self.p.lend.ops.contains_key(&e.id) =>
            {
                self.op_call(e, &sub_exprs(e));
            }
            // Whatever is in there can't be moved out (spec §20.2).
            ExprKind::Str(_)
            | ExprKind::RepeatList { .. }
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Generic { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::As { .. }
            | ExprKind::Spawn(_)
            | ExprKind::Select(_)
            | ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::CStr(_)
            | ExprKind::Error => {
                let n = self.fx.with_loans.len();
                for c in sub_exprs(e) {
                    self.expr(c, Ctx::Read);
                    self.part_made(c);
                }
                self.fx.with_loans.truncate(n);
            }
        }
    }

    /// Gives `err` (the name `id`) an error with the borrows in `v`.
    fn err_holds(&mut self, id: NodeId, lhs: &Expr, v: &Val) {
        let b = Borrow {
            loans: Vec::new(),
            held: if self.local_is_view(id) {
                v.held.clone()
            } else {
                Vec::new()
            },
            parents: v.parents.clone(),
            span: lhs.span,
        };
        self.set_borrow(id, b);
    }

    /// Whatever `e`, a `match` or `with`, was lent at its start is returned at its end,
    /// so its value can't be part of that.
    fn ends_here(&mut self, e: &'a Expr, since: u32) {
        if self.unused.contains(&e.id) {
            return;
        }
        let mut tails = Vec::new();
        self.tails(e, &mut tails);
        tails.retain(|t| !self.unused.contains(&t.id));
        for t in tails {
            let v = self.val(t, LoanKind::Read);
            self.leaves(t, &v, since, Leave::Lent);
        }
    }

    fn call(&mut self, e: &'a Expr, callee: &'a Expr, args: &'a [Arg]) {
        // The keys pinned by its arguments (`pinned_keys`) are released with it.
        let open = self.fx.with_loans.len();
        let keys = self.fx.arg_keys.len();
        self.call_now(e, callee, args);
        self.fx.with_loans.truncate(open);
        self.fx.arg_keys.truncate(keys);
    }

    fn call_now(&mut self, e: &'a Expr, callee: &'a Expr, args: &'a [Arg]) {
        let kind = self.p.calls.get(&e.id).map(|c| &c.kind);
        let mut loans: Vec<ArgLoan> = Vec::new();
        let mut is_method = false;
        match (kind, callee.called()) {
            (Some(CallKind::Method(_) | CallKind::Dyn(_)), Called::Member { base, .. }) => {
                let mode = match self.p.recv_modes.get(&e.id) {
                    Some(Mode::Mut) => UseMode::Mut,
                    Some(Mode::Own) => UseMode::Own,
                    Some(Mode::Read | Mode::Const) | None => UseMode::Plain,
                };
                self.arg(e.id, base, mode, &mut loans, self.fx.with_loans.len());
                if mode == UseMode::Mut {
                    self.view_itself(base, &mut loans);
                }
                is_method = true;
            }
            (Some(CallKind::Value), _) => {
                let open = self.fx.with_loans.len();
                self.arg(e.id, callee, UseMode::Plain, &mut loans, open)
            }
            // No receiver: the callee is a name or a method without a base. (`called()` only
            // returns `Plain` if the callee isn't `a.m`.)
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
            ) => self.expr(callee, Ctx::Read),
        }
        // `a.view()` borrows an array or `bytes`, even though they're copyable.
        if let (true, Called::Member { base, name }) = (is_method, callee.called()) {
            if name.name == "view" && self.is_view_ty(self.ty_of(e)) && self.has_no_list(base) {
                let mut held = Vec::new();
                self.array_loans(e, base, &mut held);
                for l in held {
                    let places = vec![l.place];
                    loans.push(ArgLoan {
                        full: self.all_full(&places),
                        holds: true,
                        places,
                        kind: Some(LoanKind::Read),
                        parents: Vec::new(),
                        arg: base.id,
                        span: base.span,
                        hoist: false,
                        copy: false,
                        parts: true,
                    });
                }
            }
        }
        let n_recv = if is_method { loans.len() } else { 0 };
        // `a?.m(x)`: `a` is tested before the arguments run and must not change
        // afterwards. The arguments only run if it's present (spec §8).
        let safe = self.p.calls.get(&e.id).is_some_and(|c| c.safe);
        let skipped = safe.then(|| self.fx.state.clone());
        let held = self.fx.with_loans.len();
        if safe {
            for l in loans.iter().filter(|l| l.kind.is_some() && !l.copy) {
                for place in &l.places {
                    let loan = Loan {
                        place: place.clone(),
                        kind: LoanKind::Read,
                    };
                    self.fx.with_loans.push((loan, e.id, l.span));
                }
            }
        }
        let given = self.given_away(e, args.len());
        for (i, a) in args.iter().enumerate() {
            let n = loans.len();
            self.later_arg(e.id, &a.value.expr, a.value.mode, &mut loans);
            // What the function or the new value takes over isn't borrowed.
            if given.contains(&i) {
                // For a refined type, `F(x)` is just `x`, borrows included.
                if a.value.mode == UseMode::Plain && !self.is_refining(e) {
                    self.gives_fn(&a.value.expr);
                }
                let own = self.own_value(&a.value.expr);
                let mut k = n;
                while k < loans.len() {
                    if own.contains(&loans[k].places[0].root) {
                        loans.remove(k);
                    } else {
                        k += 1;
                    }
                }
            }
        }
        self.fx.with_loans.truncate(held);
        if let Some(s) = skipped {
            self.fx.state = join_all(&[s, self.fx.state.clone()]);
        }
        self.left_out(e, &mut loans);
        self.overlaps(&mut loans, n_recv);
        self.result_val(e, &loans);
        if let Some(a) = args.first() {
            self.group_has(&a.value.expr);
        }
    }

    /// `mut v`, where the local `v` is a view, lends the view itself on top of what it
    /// borrows. The view belongs to this function, and a view that the method makes
    /// from it may point into it (spec §19, rule 3). This is the most restrictive
    /// choice: after `let s = mut xs[..]` you can't return `s.slice(0, 2)`, no more
    /// than if `s` were a `var` or the view had no name.
    fn view_itself(&mut self, base: &'a Expr, loans: &mut Vec<ArgLoan>) {
        let Some(Res::Local(id)) = self.p.res.get(&base.id) else {
            return;
        };
        let local = match self.fx.kinds.get(id) {
            Some(Kind::Borrow { origin, .. }) => *origin != Origin::Param,
            Some(Kind::Owner | Kind::Copy | Kind::Untracked | Kind::Captured) | None => false,
        };
        if !local || !self.is_view_ty(self.ty_of(base)) {
            return;
        }
        let places = vec![Place {
            root: *id,
            path: Vec::new(),
            within: false,
        }];
        loans.push(ArgLoan {
            full: self.all_full(&places),
            places,
            kind: Some(LoanKind::Mut),
            parents: Vec::new(),
            arg: base.id,
            span: base.span,
            hoist: false,
            copy: false,
            parts: false,
            holds: false,
        });
    }

    /// Omitted arguments take their default, which is an unnamed value that belongs to
    /// the statement, as if written here.
    fn left_out(&mut self, e: &'a Expr, loans: &mut Vec<ArgLoan>) {
        let Some(call) = self.p.calls.get(&e.id) else {
            return;
        };
        let modes = self.param_modes(e);
        for (i, a) in call.args.iter().enumerate() {
            let ArgSrc::Default(id) = a else { continue };
            let Some(&d) = self.defaults.get(id) else {
                continue;
            };
            let t = self.p.expr_ty.get(&d.id).copied();
            let there = self.is_move_ty(t)
                || t.is_some_and(|t| self.has_memory(t, Into::Any, &mut Vec::new()));
            if modes.get(i) == Some(&Mode::Own) || !there || self.forever(d) {
                continue;
            }
            let id = self.nameless_of(e.id, val::DEFAULTS + i as u32, What::Temp, d.span);
            loans.push(ArgLoan {
                places: vec![Place {
                    root: id,
                    path: Vec::new(),
                    within: false,
                }],
                kind: Some(LoanKind::Read),
                parents: Vec::new(),
                arg: d.id,
                span: d.span,
                hoist: false,
                copy: !self.is_move_ty(t),
                parts: t.is_some_and(|t| self.has_memory(t, Into::Parts, &mut Vec::new())),
                full: false,
                holds: false,
            });
        }
    }

    /// An operator on a user type is a method call (spec §26). The receiver is `lhs`,
    /// or `rhs` for `x in c`.
    fn op_call(&mut self, e: &'a Expr, parts: &[&'a Expr]) {
        // The keys pinned by its arguments (`pinned_keys`) are released with it.
        let open = self.fx.with_loans.len();
        let keys = self.fx.arg_keys.len();
        self.op_call_now(e, parts);
        self.fx.with_loans.truncate(open);
        self.fx.arg_keys.truncate(keys);
    }

    fn op_call_now(&mut self, e: &'a Expr, parts: &[&'a Expr]) {
        let modes = op_modes(self.p, e, parts.len());
        let mut loans = Vec::new();
        self.arg(
            e.id,
            parts[0],
            modes[0],
            &mut loans,
            self.fx.with_loans.len(),
        );
        let n = loans.len();
        for (x, &m) in parts[1..].iter().zip(&modes[1..]) {
            self.later_arg(e.id, x, m, &mut loans);
        }
        self.overlaps(&mut loans, n);
        self.result_val(e, &loans);
    }

    /// How the call `e` takes its arguments, in parameter order. Whatever goes into
    /// a new value is `own`.
    fn param_modes(&self, e: &Expr) -> Vec<Mode> {
        let Some(call) = self.p.calls.get(&e.id) else {
            return Vec::new();
        };
        match &call.kind {
            CallKind::Fn(d) | CallKind::Method(d) => self
                .p
                .fn_sigs
                .get(d)
                .map(|s| s.params.iter().map(|p| p.mode).collect())
                .unwrap_or_default(),
            CallKind::Value => {
                let ExprKind::Call { callee, .. } = &e.kind else {
                    return Vec::new();
                };
                match self
                    .ty_of(callee)
                    .map(|t| self.p.types.get(self.p.types.base(t)))
                {
                    Some(Ty::Fn(ps, _)) => ps.iter().map(|p| p.0).collect(),
                    _ => Vec::new(),
                }
            }
            CallKind::Dyn(_) | CallKind::BuiltinFn(_) => {
                let ms = self.p.lend.call_modes.get(&e.id);
                ms.cloned().unwrap_or_default()
            }
            CallKind::Ctor(d) | CallKind::Check(d) => match self.p.type_info.get(d) {
                // A view's fields are borrows, unless they're `own` or copied.
                Some(i) if i.is_view => match &i.shape {
                    Shape::Record(fs) => fs
                        .iter()
                        .map(|f| match f.mode {
                            Mode::Read if self.p.is_copy(f.ty) => Mode::Own,
                            m => m,
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                _ => vec![Mode::Own; call.args.len()],
            },
            CallKind::VariantCtor(_)
            | CallKind::RefinedNew(_)
            | CallKind::FromInt(_)
            | CallKind::CollectionNew => vec![Mode::Own; call.args.len()],
        }
    }

    /// Indexes of the arguments that the function, or the value it creates, takes over.
    fn given_away(&self, e: &Expr, n: usize) -> Vec<usize> {
        let Some(call) = self.p.calls.get(&e.id) else {
            return Vec::new();
        };
        let modes = self.param_modes(e);
        let mut out = Vec::new();
        for (i, a) in call.args.iter().enumerate() {
            if let ArgSrc::Arg(k) = a {
                if *k < n && modes.get(i) == Some(&Mode::Own) {
                    out.push(*k);
                }
            }
        }
        out
    }

    /// The roots that stand for the value of `e` itself.
    fn own_value(&self, e: &Expr) -> Vec<NodeId> {
        match self.syn_place(e) {
            // `xs[a..b]` is a new view that borrows `xs`.
            Some(_) if self.p.lend.views.contains_key(&e.id) => Vec::new(),
            // The value is copied, and the copy holds the same borrows.
            Some((root, path)) if !self.is_move_ty(self.ty_of(e)) => self
                .resolve(root, &path)
                .into_iter()
                .map(|p| p.root)
                .collect(),
            Some(_) => Vec::new(),
            None if !self.is_move_ty(self.ty_of(e)) && self.thread_root(e).is_some() => {
                self.thread_root(e).into_iter().collect()
            }
            None => [What::Temp, What::Made]
                .iter()
                .filter_map(|w| self.fx.nameless.get(&(e.id, *w as u32)).copied())
                .collect(),
        }
    }

    /// Two arguments can't borrow overlapping places if one of them borrows with `mut`
    /// or moves (spec §16.3).
    fn overlaps(&mut self, loans: &mut [ArgLoan], n_recv: usize) {
        // A copied value isn't borrowed. But if its source may change
        // while the function runs, the function needs a copy with its own
        // reference count.
        for j in 0..loans.len() {
            let hit = loans[j].copy
                && loans.iter().enumerate().any(|(i, a)| {
                    i != j
                        && a.kind != Some(LoanKind::Read)
                        && a.places
                            .iter()
                            .any(|x| loans[j].places.iter().any(|y| overlaps(x, y)))
                });
            if hit {
                let (id, span) = (loans[j].arg, loans[j].span);
                self.facts.keep.insert(id);
                let root = self.nameless(id, What::Temp, span);
                loans[j].places = vec![Place {
                    root,
                    path: Vec::new(),
                    within: false,
                }];
            }
        }
        // A borrowed argument must still exist when the function starts. A later one may
        // have moved its owner: `v.xs.push(eat(own v))`.
        for a in loans.iter() {
            if a.kind.is_none() || a.copy || !a.full {
                continue;
            }
            let gone = a.places.iter().find_map(|p| {
                let st = self.fx.state.owners.get(&p.root)?;
                match *st {
                    _ if self.fx.kinds.get(&p.root) != Some(&Kind::Owner) => None,
                    OSt::Full => None,
                    OSt::Empty(s) | OSt::Maybe(s) => Some(s),
                }
            });
            // `f(v, own v)` is an overlap instead.
            let Some(s) = gone else { continue };
            if loans.iter().any(|b| b.kind.is_none() && b.span == s) {
                continue;
            }
            let ta = self.text(a.span);
            let msg = if a.holds {
                self.gone.push((a.span, s));
                format!("what `{ta}` borrows is moved by an argument before the call")
            } else {
                format!("`{ta}` is moved by an argument before the call borrows it")
            };
            let d = Diagnostic::error("E0701", a.span, msg)
                .with_note(format!("its value is moved at {}", self.loc(s)))
                .with_help("compute that argument into a `fix` first".to_string());
            self.emit(d);
            return;
        }
        'outer: for j in 1..loans.len() {
            for i in 0..j {
                let (a, b) = (&loans[i], &loans[j]);
                let read = a.kind == Some(LoanKind::Read) && b.kind == Some(LoanKind::Read);
                // Multiple borrows by the same argument don't conflict.
                if read || a.copy || b.copy || a.arg == b.arg {
                    continue;
                }
                let hit = a
                    .places
                    .iter()
                    .any(|x| b.places.iter().any(|y| overlaps(x, y)));
                if !hit {
                    continue;
                }
                let how = |k: Option<LoanKind>| match k {
                    Some(LoanKind::Read) => "borrows",
                    Some(LoanKind::Mut) => "borrows with `mut`",
                    None => "moves",
                };
                let (ta, tb) = (self.text(a.span), self.text(b.span));
                let earlier = if i < n_recv {
                    format!("the receiver `{ta}`, which the call")
                } else {
                    format!("`{ta}`, which an earlier argument")
                };
                let d = Diagnostic::error(
                    "E0707",
                    b.span,
                    format!(
                        "`{tb}` overlaps with {earlier} {}",
                        how(a.kind)
                    ),
                )
                .with_note(format!(
                    "two arguments of one call (the receiver of a method counts as one) may not overlap when one of them borrows with `mut`; two elements of one collection always overlap ({} at {})",
                    if i < n_recv { "receiver" } else { "earlier argument" },
                    self.loc(a.span)
                ))
                .with_help(if b.hoist {
                    format!(
                        "compute the value into a `fix` first, such as `fix v = {tb}.clone()`"
                    )
                } else if ta == tb {
                    format!("pass `{ta}` once, or pass `{tb}.clone()`")
                } else {
                    "pass the places in separate calls, or use a method of the collection (such as `xs.swap(i, j)`)".to_string()
                });
                self.emit(d);
                break 'outer;
            }
        }
        // An unnamed value made in a later argument uses what it borrows one last time
        // when it's dropped, which is after the call.
        let inside = |a: Span, b: Span| b.file == a.file && b.lo >= a.lo && b.hi <= a.hi;
        let hit = loans.iter().find_map(|a| {
            let (l, _, s) = self.fx.temps.iter().find(|(l, _, s)| {
                a.kind == Some(LoanKind::Mut)
                    && !inside(a.span, *s)
                    && a.places.iter().any(|p| overlaps(p, &l.place))
            })?;
            Some((a.span, l.kind, *s))
        });
        if let Some((at, kind, s)) = hit {
            let (ta, ts) = (self.text(at), self.text(s));
            let (code, how) = match kind {
                LoanKind::Read => ("E0705", "for reading"),
                LoanKind::Mut => ("E0706", "with `mut`"),
            };
            let d = Diagnostic::error(
                code,
                at,
                format!("the call changes `{ta}` while `{ts}` borrows it {how}"),
            )
            .with_note(format!(
                "`{ts}` at {} has a `drop` that runs after the call, at the end of the statement (§16.1)",
                self.loc(s)
            ))
            .with_help("compute that argument into a `fix` first".to_string());
            self.emit(d);
        }
    }

    /// `x` has been evaluated. If that moved a variable, the variable must stay as it
    /// is until the whole expression is done.
    fn given_now(&mut self, x: &Expr) {
        if let Some((root, path)) = self.syn_place(x) {
            if path.is_empty()
                && matches!(self.fx.state.owners.get(&root), Some(OSt::Empty(s)) if *s == x.span)
            {
                self.fx.given.push((root, x.span));
            }
        }
    }

    /// `x` has been evaluated and is part of a value whose remaining parts run now.
    /// What it borrows stays borrowed until the value is complete. A place that's read
    /// in place isn't located until all parts have run (spec §16.3).
    fn part_made(&mut self, x: &'a Expr) {
        self.given_now(x);
        let v = self.val(x, LoanKind::Read);
        let item = order::Item {
            e: x,
            mode: UseMode::Plain,
        };
        // But for `a[k]` the lookup happens in its turn.
        let loans = match self.syn_place(x) {
            Some(_) if !self.p.lend.views.contains_key(&x.id) && !self.found_early(&item) => v.held,
            _ => v.all(),
        };
        for l in loans {
            self.fx.with_loans.push((l, x.id, x.span));
        }
    }

    /// Runs `f`, which is evaluated after `x`, while keeping the loans of `x` open.
    fn later(&mut self, x: &Expr, f: impl FnOnce(&mut Self)) {
        let n = self.fx.with_loans.len();
        if self.syn_place(x).is_none() {
            let v = self.val(x, LoanKind::Read);
            for l in v.all() {
                self.fx.with_loans.push((l, x.id, x.span));
            }
        }
        f(self);
        self.fx.with_loans.truncate(n);
    }

    /// Checks an argument that comes after others. Lent values and views created by the
    /// earlier ones are still around while it runs.
    fn later_arg(&mut self, call: NodeId, x: &'a Expr, mode: UseMode, loans: &mut Vec<ArgLoan>) {
        let n = self.fx.with_loans.len();
        for l in loans.iter().filter(|l| l.holds && !l.copy) {
            let Some(kind) = l.kind else { continue };
            for place in &l.places {
                let loan = Loan {
                    place: place.clone(),
                    kind,
                };
                self.fx.with_loans.push((loan, l.arg, l.span));
            }
        }
        self.arg(call, x, mode, loans, n);
        self.fx.with_loans.truncate(n);
    }

    /// Checks one argument (or the receiver) of the call `call`. All arguments are
    /// borrowed at the same time, so a place isn't checked against the loans from index
    /// `open` on, which belong to the other arguments.
    fn arg(
        &mut self,
        call: NodeId,
        x: &'a Expr,
        mode: UseMode,
        loans: &mut Vec<ArgLoan>,
        open: usize,
    ) {
        if let (
            ExprKind::Closure {
                is_own: false,
                params,
                body,
                ..
            },
            // What's given away doesn't end with the call (`own (fn ...)`).
            UseMode::Plain | UseMode::Mut,
        ) = (&x.kind, mode)
        {
            self.fx.with_loans.truncate(open);
            for l in self.closure(x, false, params, body) {
                let places = vec![l.place];
                loans.push(ArgLoan {
                    full: self.all_full(&places),
                    holds: true,
                    places,
                    kind: Some(l.kind),
                    parents: Vec::new(),
                    arg: x.id,
                    span: x.span,
                    hoist: false,
                    copy: false,
                    parts: true,
                });
            }
            return;
        }
        let place = self.syn_place(x);
        if mode == UseMode::Plain && place.is_some() && self.p.lend.takes.contains(&x.id) {
            self.new_value(x);
        }
        let Some((root, path)) = place else {
            match mode {
                UseMode::Own => {
                    self.expr(x, Ctx::Move);
                    self.gives_fn(x);
                }
                _ => self.expr(x, Ctx::Read),
            }
            // A lent value or a view created in the argument keeps its loans until the call
            // returns. A copied value ends them right away (spec §18.1).
            let kind = if mode == UseMode::Mut {
                LoanKind::Mut
            } else {
                LoanKind::Read
            };
            let copy = mode != UseMode::Mut
                && !self.borrows_value(x)
                && !self.made_for(x)
                && !self.is_seq(x);
            let v = self.borrow_of(x, kind, Into::Any);
            let parts = self.has_parts(x);
            for l in v.all() {
                let places = vec![l.place];
                loans.push(ArgLoan {
                    full: self.all_full(&places),
                    holds: true,
                    places,
                    kind: Some(l.kind),
                    parents: v.parents.clone(),
                    arg: x.id,
                    span: x.span,
                    hoist: true,
                    copy,
                    parts,
                });
            }
            return;
        };
        if mode == UseMode::Plain {
            self.wrapped_cell(x);
        }
        self.place_subexprs(x);
        self.fx.with_loans.truncate(open);
        if mode != UseMode::Plain {
            // The place is located when the call starts, and its keys are pinned
            // while later arguments run. The caller of this function releases
            // them after the call.
            let mut keys = Vec::new();
            self.pinned_keys(x, &mut keys);
            for k in keys {
                for l in self.val(k, LoanKind::Read).all() {
                    self.fx.arg_keys.push((l, k.id, k.span));
                }
            }
        }
        // When `a[k]` is read, the lookup happens in its turn, and it borrows `a`
        // while later arguments run. Any other place is located after all
        // arguments have run.
        let early = self.found_early(&order::Item { e: x, mode });
        let kind = match mode {
            UseMode::Plain => {
                self.read_place(x, root, &path, if early { x.id } else { call });
                Some(LoanKind::Read)
            }
            UseMode::Mut => {
                self.access(root, &path, Acc::MutBorrow, call, x.span);
                Some(LoanKind::Mut)
            }
            UseMode::Own => None,
        };
        let v = self.borrow_of(x, kind.unwrap_or(LoanKind::Read), Into::Any);
        let copy =
            mode != UseMode::Mut && !self.borrows_value(x) && !self.made_for(x) && !self.is_seq(x);
        let parts = self.has_parts(x);
        // A view that's passed on keeps its loans open (spec §19, rule 3).
        for l in v.held {
            let places = vec![l.place];
            loans.push(ArgLoan {
                full: self.all_full(&places),
                holds: true,
                places,
                kind: Some(l.kind),
                parents: v.parents.clone(),
                arg: x.id,
                span: x.span,
                hoist: false,
                copy: false,
                parts: true,
            });
        }
        let places: Vec<Place> = v.at.into_iter().flatten().map(|l| l.place).collect();
        if mode == UseMode::Own {
            self.move_place(x, root, &path, Ctx::Move, call);
            self.given_now(x);
        }
        if !places.is_empty() {
            loans.push(ArgLoan {
                full: self.all_full(&places),
                holds: early,
                places,
                // If a copy is given away, the original stays put.
                kind: if copy { Some(LoanKind::Read) } else { kind },
                parents: v.parents,
                arg: x.id,
                span: x.span,
                hoist: false,
                copy,
                parts,
            });
        }
    }

    /// Whether none of the owners of `places` has been moved from.
    fn all_full(&self, places: &[Place]) -> bool {
        places.iter().all(|p| {
            self.fx.kinds.get(&p.root) != Some(&Kind::Owner)
                || !matches!(
                    self.fx.state.owners.get(&p.root),
                    Some(OSt::Empty(_) | OSt::Maybe(_))
                )
        })
    }

    /// Whether a function that gets a copy of `x` could return a view of
    /// something inside `x`.
    fn has_parts(&self, x: &Expr) -> bool {
        self.ty_of(x)
            .is_some_and(|t| self.has_memory(t, Into::Parts, &mut Vec::new()))
    }

    /// A closure may run more than once, so it can't change something that another one
    /// of its captures borrows.
    fn captured_twice(
        &mut self,
        e: &Expr,
        body: &Block,
        c: NodeId,
        of: &[Loan],
        each: &[(NodeId, Vec<Loan>)],
    ) {
        for (d, other) in each {
            let hit = of.iter().find_map(|a| {
                let mut bs = other.iter();
                let b = bs.find(|b| {
                    (a.kind == LoanKind::Mut || b.kind == LoanKind::Mut)
                        && overlaps(&a.place, &b.place)
                })?;
                Some((a.kind, b.kind))
            });
            let Some((a, b)) = hit else { continue };
            // `w` borrows `x`, or whatever `x` borrows.
            let (w, x, kind) = match self.fx.state.borrows.contains_key(&c) {
                true => (c, *d, a),
                false => (*d, c, b),
            };
            let (w, x) = (self.capture_name(body, w), self.capture_name(body, x));
            let (code, what) = match kind {
                LoanKind::Read => (
                    "E0705",
                    format!("changes `{x}` and uses `{w}`, which borrows it"),
                ),
                LoanKind::Mut => (
                    "E0706",
                    format!("uses `{x}` and `{w}`, which borrows it with `mut`"),
                ),
            };
            let d = Diagnostic::error(
                code,
                e.span,
                format!("the closure {what}"),
            )
            .with_note("a closure may run more than once, and may change one of them before it uses the other again")
            .with_help("use only one of them in the closure, or copy what it needs before");
            self.emit(d);
            return;
        }
    }

    /// Checks a closure literal. For a borrowing closure, returns its loans.
    fn closure(
        &mut self,
        e: &'a Expr,
        is_own: bool,
        params: &'a [ClosureParam],
        body: &'a Block,
    ) -> Vec<Loan> {
        let caps: Vec<NodeId> = self.p.captures.get(&e.id).cloned().unwrap_or_default();
        let mut loans = Vec::new();
        let mut each: Vec<(NodeId, Vec<Loan>)> = Vec::new();
        let mut changed = HashSet::new();
        let group = self.p.lent_to_group.get(&e.id).copied();
        let mut lent = HashSet::new();
        for &c in &caps {
            if let Some(g) = group {
                let mut of = Vec::new();
                let by = self.lend_to_group(e, body, c, g, &mut of);
                self.captured_twice(e, body, c, &of, &each);
                add_loans(&mut loans, &of);
                each.push((c, of));
                if let Some(changes) = by {
                    lent.insert(c);
                    if changes {
                        changed.insert(c);
                    }
                }
                self.facts.lent.entry(e.id).or_default().push(by);
                continue;
            }
            let kind = if mutates(self.p, body, c) {
                changed.insert(c);
                if self.p.side_by_side.contains(&e.id) {
                    self.changed_by_parts(e.span, body, c);
                }
                LoanKind::Mut
            } else {
                LoanKind::Read
            };
            let ck = self.owner_kind(c);
            if is_own {
                if self.local_is_view(c) {
                    let name = self.capture_name(body, c);
                    let d = Diagnostic::error(
                        "E0726",
                        e.span,
                        format!("`own fc` cannot take `{name}`: it is a view"),
                    )
                    .with_note("an `own fc` may live longer than what the view is of (§19)")
                    .with_help("make the view inside the closure, or write `fc` without `own`");
                    self.emit(d);
                    continue;
                }
                if !self.local_is_move(c) {
                    continue;
                }
                match ck {
                    Kind::Owner => {
                        self.take_in(c, &[], Acc::Move, e.id, e.span);
                        self.emptied(c, e.span);
                    }
                    Kind::Borrow { .. } | Kind::Captured => {
                        let name = self.capture_name(body, c);
                        let d = Diagnostic::error(
                            "E0703",
                            e.span,
                            format!("`own fc` cannot take `{name}`: it is not an owner here"),
                        )
                        .with_note(format!(
                            "an `own fc` moves the variables it uses; `{name}` is borrowed"
                        ))
                        .with_help(format!(
                            "make a copy first: `fix {name}_copy = {name}.clone()`"
                        ));
                        self.emit(d);
                    }
                    _ => {}
                }
            } else {
                let acc = if kind == LoanKind::Mut {
                    Acc::MutBorrow
                } else {
                    Acc::Read
                };
                self.take_in(c, &[], acc, e.id, e.span);
                let mut of = self.loans_at(c, &[], kind);
                add_loans(&mut of, &self.held_at(c));
                self.captured_twice(e, body, c, &of, &each);
                add_loans(&mut loans, &of);
                each.push((c, of));
            }
        }
        if !is_own && !caps.is_empty() {
            let env = self.nameless(e.id, What::Env, e.span);
            let place = Place {
                root: env,
                path: Vec::new(),
                within: false,
            };
            let kind = LoanKind::Read;
            add_loan(&mut loans, Loan { place, kind });
        }
        self.closure_loans.insert(e.id, loans.clone());
        // Something that belongs to the current thread is no good to another one.
        let of_thread: Vec<(NodeId, Root)> = each
            .iter()
            .filter_map(|(c, of)| Some((*c, self.of_thread(of)?)))
            .collect();
        if self.p.sent.contains(&e.id) {
            self.not_of_thread(e, body, &of_thread);
        }
        // The body is checked as a function of its own.
        let ret_value = match self
            .ty_of(e)
            .map(|t| self.p.types.get(self.p.types.base(t)))
        {
            Some(Ty::Fn(_, r)) => !matches!(self.p.types.get(*r), Ty::Void | Ty::Never),
            _ => false,
        };
        let mut lv = Lv {
            p: self.p,
            after: &mut self.after,
            before: &mut self.before,
            loops: Vec::new(),
            ends: Vec::new(),
            owners: HashSet::new(),
        };
        let own = params.iter().filter(|p| p.mode == Mode::Own);
        let mut own: Vec<NodeId> = own.map(|p| p.id).collect();
        let once = self.p.once.contains(&e.id);
        if once {
            own.extend(caps.iter().filter(|c| !lent.contains(c)));
        }
        lv.scope(&own, body.span, Live::default(), |lv, l| lv.block(body, l));
        let reach = self.fx.state.reach;
        let saved = std::mem::take(&mut self.fx);
        self.fx.state.reach = reach;
        self.fx.changed = changed;
        // An `own fc` has its own variables, which persist between calls. If any other
        // closure in a task changes something, that's the task's copy.
        if !is_own {
            self.fx.copied = saved.copied.clone();
        } else if once {
            // What a task in a group borrows may itself be a copy belonging to the surrounding
            // task. `spawn f(mut c)` in a group has already been reported as E0851.
            let copied = |c: &&NodeId| match lent.contains(c) {
                true => saved.copied.contains(c),
                false => {
                    !self.local_is_move(**c) && !(group.is_some() && self.only_lends(body, **c))
                }
            };
            self.fx.copied = caps.iter().filter(copied).copied().collect();
        }
        for &c in &caps {
            let span = self.spans.get(&c).copied().unwrap_or_default();
            if once && !lent.contains(&c) {
                self.param(Mode::Own, c, span);
                continue;
            }
            self.fx.kinds.insert(c, Kind::Captured);
            self.root(c, What::Captured, span);
            self.far(c, span);
            if let Some((_, r)) = of_thread.iter().find(|x| x.0 == c) {
                self.thread_far(c, *r);
            }
        }
        for prm in params {
            self.param(prm.mode, prm.id, prm.name.span);
        }
        self.block(body, if ret_value { Ctx::MoveOut } else { Ctx::Read });
        self.fx = saved;
        loans
    }

    /// E0850: the closure `e` goes to another task or thread but uses a name that
    /// borrows a `@thread_local static`.
    fn not_of_thread(&mut self, e: &Expr, body: &Block, of: &[(NodeId, Root)]) {
        for (c, r) in of {
            let (name, of) = (self.capture_name(body, *c), self.text(r.span));
            let d = Diagnostic::error(
                "E0850",
                e.span,
                format!(
                    "`{name}` goes to another task or thread, and it borrows `{of}`, which each thread has for itself"
                ),
            )
            .with_note(val::IN_ITS_THREAD)
            .with_help(format!(
                "use `{of}` by its name there, which is the one of that thread, or send a copy of the value"
            ));
            self.emit(d);
        }
    }

    /// How a task in the group `g` gets the variable `c` (spec §30.1). If it was
    /// declared outside the group, it's borrowed until the group ends, which returns
    /// `Some(changes)`. One declared inside is moved or copied.
    fn lend_to_group(
        &mut self,
        e: &'a Expr,
        body: &'a Block,
        c: NodeId,
        g: NodeId,
        loans: &mut Vec<Loan>,
    ) -> Option<bool> {
        let ord = |cx: &Self, id| cx.fx.roots.get(&id).map_or(0, |r: &Root| r.ord);
        let kind = self.owner_kind(c);
        let inside = ord(self, c) > ord(self, g);
        let moves = takes_in(self.p, body, c) && self.local_is_move(c);
        let changes = mutates(self.p, body, c);
        // A name for part of something else stands for that part, wherever it was declared.
        // Likewise for what the function around the group only borrows: it can't be moved.
        let borrowed = matches!(kind, Kind::Borrow { .. } | Kind::Captured);
        if !(inside || moves) || borrowed && !self.local_is_view(c) {
            let (acc, kind) = match changes {
                true => (Acc::MutBorrow, LoanKind::Mut),
                false => (Acc::Read, LoanKind::Read),
            };
            self.take_in(c, &[], acc, e.id, e.span);
            add_loans(loans, &self.loans_at(c, &[], kind));
            add_loans(loans, &self.held_at(c));
            return Some(changes);
        }
        if changes && self.only_lends(body, c) {
            let name = self.capture_name(body, c);
            let d = Diagnostic::error(
                "E0851",
                e.span,
                format!(
                    "a task cannot borrow `{name}` to change it: it is gone before the group ends"
                ),
            )
            .with_note(
                "a task of a `group` may borrow a variable that is declared outside of it (§30.1)",
            )
            .with_help(
                "declare the variable before the `group`, or give the task a value of its own",
            );
            self.emit(d);
        }
        // A view that can only be moved, like one for changing something, goes to the
        // task. The group holds its loans until the end, so what it borrows has to be
        // declared outside of the group; anything else is an error.
        if self.local_is_view(c) {
            add_loans(loans, &self.held_at(c));
            if changes || matches!(kind, Kind::Borrow { .. }) {
                let kind = if changes {
                    LoanKind::Mut
                } else {
                    LoanKind::Read
                };
                add_loans(loans, &self.loans_at(c, &[], kind));
            }
        }
        if self.local_is_view(c) && !self.local_is_move(c) {
            let acc = if changes { Acc::MutBorrow } else { Acc::Read };
            self.take_in(c, &[], acc, e.id, e.span);
        } else if self.local_is_move(c) {
            self.take_in(c, &[], Acc::Move, e.id, e.span);
            self.emptied(c, e.span);
        }
        None
    }

    /// Whether `body` is just the call from a `spawn f(mut c)`.
    fn only_lends(&self, body: &Block, c: NodeId) -> bool {
        let [Stmt {
            kind:
                StmtKind::Expr(Expr {
                    kind: ExprKind::Call { args, .. },
                    ..
                }),
            ..
        }] = &body.stmts[..]
        else {
            return false;
        };
        args.iter()
            .any(|a| a.value.mode == UseMode::Mut && place_root(self.p, &a.value.expr) == Some(c))
    }

    /// The group now holds the closure passed by `spawn`, with everything it borrows.
    fn group_has(&mut self, e: &Expr) {
        let Some(&g) = self.p.lent_to_group.get(&e.id) else {
            return;
        };
        let held = self.closure_loans.get(&e.id).cloned().unwrap_or_default();
        let v = Val {
            at: None,
            held,
            parents: Vec::new(),
        };
        let since = self.fx.roots.get(&g).map_or(0, |r| r.ord);
        if v.held.is_empty() || self.leaves(e, &v, since, Leave::Assign) {
            return;
        }
        let old = self.fx.state.borrows.get(&g).cloned();
        let mut b = old.map_or_else(
            || Borrow {
                loans: Vec::new(),
                held: Vec::new(),
                parents: Vec::new(),
                span: e.span,
            },
            |b| Borrow::clone(&b),
        );
        add_loans(&mut b.held, &v.held);
        self.set_borrow(g, b);
    }

    fn capture_name(&self, body: &Block, c: NodeId) -> String {
        let mut found = None;
        find_name(self.p, body, c, &mut found);
        found.map(|s| self.text(s)).unwrap_or_else(|| "it".into())
    }
}

// ---- AST walking

/// Whether `e` produces its value itself. For blocks and arms, we look at their
/// final expressions instead.
fn is_leaf(e: &Expr) -> bool {
    !matches!(
        e.kind,
        ExprKind::If { .. }
            | ExprKind::ConstIf { .. }
            | ExprKind::Match { .. }
            | ExprKind::Block(_)
            | ExprKind::Unsafe(_)
            | ExprKind::Group(_)
            | ExprKind::With { .. }
            | ExprKind::Else { .. }
    )
}

/// Direct subexpressions of `e`, in evaluation order. Doesn't include blocks.
fn sub_exprs(e: &Expr) -> Vec<&Expr> {
    work(1, &limits::OWN);
    let mut v: Vec<&Expr> = Vec::new();
    match &e.kind {
        ExprKind::Str(parts) => {
            for p in parts {
                if let StrPart::Interp { expr, .. } = p {
                    v.push(expr);
                }
            }
        }
        ExprKind::Tuple(vs) | ExprKind::List(vs) => v.extend(vs.iter().map(|x| &x.expr)),
        ExprKind::RepeatList { elem, count } => {
            v.push(elem);
            v.push(count);
        }
        ExprKind::Map(kvs) => {
            for (k, x) in kvs {
                v.push(k);
                v.push(&x.expr);
            }
        }
        ExprKind::Unary { expr, .. } => v.push(expr),
        ExprKind::Binary { lhs, rhs, .. } | ExprKind::Else { lhs, rhs } => {
            v.push(lhs);
            v.push(rhs);
        }
        ExprKind::Range { lo, hi, .. } => {
            v.extend(lo.as_deref());
            v.extend(hi.as_deref());
        }
        ExprKind::Try(x)
        | ExprKind::Spawn(x)
        | ExprKind::Shared { expr: x, .. }
        | ExprKind::Fail(x) => v.push(x),
        ExprKind::Return(Some(x)) => v.push(x),
        ExprKind::Generic { base, .. } => v.push(base),
        ExprKind::As { expr, .. } => v.push(expr),
        ExprKind::Call { callee, args } => {
            v.push(callee);
            v.extend(args.iter().map(|a| &a.value.expr));
        }
        ExprKind::Index { base, index } => {
            v.push(base);
            v.push(&index.expr);
        }
        ExprKind::Field { base, .. } | ExprKind::SafeField { base, .. } => v.push(base),
        ExprKind::DotIndex { base, args } => {
            v.push(base);
            v.extend(args.iter());
        }
        ExprKind::If { cond, els, .. } | ExprKind::ConstIf { cond, els, .. } => {
            v.push(cond);
            if let Some(x) = els {
                v.push(x);
            }
        }
        ExprKind::Match {
            scrutinee, arms, ..
        } => {
            v.push(scrutinee);
            for a in arms {
                if let Some(g) = &a.guard {
                    v.push(g);
                }
                v.push(&a.body);
            }
        }
        ExprKind::With { expr, .. } => v.push(expr),
        ExprKind::Select(arms) => {
            for a in arms {
                match &a.kind {
                    SelectArmKind::Recv { expr, .. } | SelectArmKind::After(expr) => v.push(expr),
                    SelectArmKind::Else => {}
                }
                v.push(&a.body);
            }
        }
        ExprKind::Int(..)
        | ExprKind::Return(None)
        | ExprKind::Float(..)
        | ExprKind::Duration(..)
        | ExprKind::Size(..)
        | ExprKind::Char(..)
        | ExprKind::Bool(..)
        | ExprKind::None
        | ExprKind::CStr(..)
        | ExprKind::Name(..)
        | ExprKind::SelfValue
        | ExprKind::Block(..)
        | ExprKind::Closure { .. }
        | ExprKind::Break(..)
        | ExprKind::Continue(..)
        | ExprKind::Group(..)
        | ExprKind::Unsafe(..)
        | ExprKind::Error => {}
    }
    v
}

/// Blocks directly inside `e`.
fn sub_blocks(e: &Expr) -> Vec<&Block> {
    match &e.kind {
        ExprKind::If { then, .. } | ExprKind::ConstIf { then, .. } => vec![then],
        ExprKind::Block(b)
        | ExprKind::Group(b)
        | ExprKind::Unsafe(b)
        | ExprKind::With { body: b, .. }
        | ExprKind::Closure { body: b, .. } => vec![b],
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
        | ExprKind::Generic { .. }
        | ExprKind::Call { .. }
        | ExprKind::Index { .. }
        | ExprKind::Field { .. }
        | ExprKind::SafeField { .. }
        | ExprKind::DotIndex { .. }
        | ExprKind::As { .. }
        | ExprKind::Match { .. }
        | ExprKind::Return(..)
        | ExprKind::Fail(..)
        | ExprKind::Break(..)
        | ExprKind::Continue(..)
        | ExprKind::Spawn(..)
        | ExprKind::Select(..)
        | ExprKind::Shared { .. }
        | ExprKind::Error => Vec::new(),
    }
}

fn stmt_exprs(s: &Stmt) -> (Vec<&Expr>, Vec<&Block>) {
    match &s.kind {
        StmtKind::Let { value, .. } => (vec![&value.expr], vec![]),
        StmtKind::Assign { place, value, .. } => (vec![&value.expr, place], vec![]),
        StmtKind::Loop { kind, body, .. } => {
            let es = match kind {
                LoopKind::Infinite => vec![],
                LoopKind::While(c) => vec![c],
                LoopKind::For { iter, .. } => vec![iter],
            };
            (es, vec![body])
        }
        StmtKind::ConstLoop { iter, body, .. } => (vec![iter], vec![body]),
        StmtKind::Defer(e) | StmtKind::Expr(e) => (vec![e], vec![]),
        StmtKind::Yield(Some(v)) => (vec![&v.expr], vec![]),
        StmtKind::Yield(None)
        | StmtKind::Const(..)
        | StmtKind::ConstAssert(..)
        | StmtKind::Error => (vec![], vec![]),
    }
}

/// The local at the root of a place expression, if there is one.
fn place_root(p: &Program, e: &Expr) -> Option<NodeId> {
    work(1, &limits::OWN);
    match &e.kind {
        ExprKind::Name(_) | ExprKind::SelfValue => match p.res.get(&e.id) {
            Some(Res::Local(id)) => Some(*id),
            _ => None,
        },
        ExprKind::Field { base, .. }
        | ExprKind::SafeField { base, .. }
        | ExprKind::Index { base, .. } => place_root(p, base),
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
        | ExprKind::Generic { .. }
        | ExprKind::Call { .. }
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

/// Whether a closure body changes the local `c`: assigns to it, borrows it with
/// `mut`, empties it with `loop x in own`, or calls a `mut self` method on it.
pub fn mutates(p: &Program, b: &Block, c: NodeId) -> bool {
    b.stmts.iter().any(|s| mutates_stmt(p, s, c))
}

/// Whether `f` holds for some expression in `b`.
pub fn any_expr(b: &Block, f: &mut dyn FnMut(&Expr) -> bool) -> bool {
    fn of(e: &Expr, f: &mut dyn FnMut(&Expr) -> bool) -> bool {
        f(e) || sub_exprs(e).into_iter().any(|x| of(x, f))
            || sub_blocks(e).into_iter().any(|b| any_expr(b, f))
    }
    b.stmts.iter().any(|s| {
        let (es, bs) = stmt_exprs(s);
        es.into_iter().any(|e| of(e, f)) || bs.into_iter().any(|b| any_expr(b, f))
    })
}

/// How a compiler-inserted call takes its receiver and arguments. This must come
/// from the signature of the called method, never from the syntax at the point of
/// use. All inserted calls go through here: `each`, `each_mut` and `drain` in
/// loops, operators, `in`, and `op=`.
pub(crate) fn inserted(p: &Program, m: DefId) -> (UseMode, Vec<UseMode>) {
    let um = |m: Mode| match m {
        Mode::Mut => UseMode::Mut,
        Mode::Own => UseMode::Own,
        Mode::Read | Mode::Const => UseMode::Plain,
    };
    match p.fn_sigs.get(&m) {
        Some(s) => (
            // Can't happen, inserted calls always have a `self`. To be safe,
            // assume a change.
            s.self_mode.map_or(UseMode::Mut, um),
            s.params.iter().map(|x| um(x.mode)).collect(),
        ),
        None => (UseMode::Mut, Vec::new()),
    }
}

/// How `loop x in iter` takes `iter`. On a user type, that's how the method it
/// calls takes `self`; for a collection, range or sequence it's as written.
pub(crate) fn loop_takes(p: &Program, iter: &Expr, mode: UseMode) -> UseMode {
    match p.lend.loop_methods.get(&iter.id) {
        Some(&(m, _)) => inserted(p, m).0,
        None => mode,
    }
}

/// How the operator `e` on a user type takes its `n` operands, in
/// source order. Note that `x in c` is `c.contains(x)`, so there the
/// receiver is on the right.
pub(crate) fn op_modes(p: &Program, e: &Expr, n: usize) -> Vec<UseMode> {
    let Some(op) = p.lend.ops.get(&e.id) else {
        return vec![UseMode::Mut; n];
    };
    let (recv, args) = inserted(p, op.def);
    let mut out = vec![recv];
    out.extend((1..n).map(|i| args.get(i - 1).copied().unwrap_or(UseMode::Mut)));
    if op.method == "contains" {
        out.reverse();
    }
    out
}

fn mutates_stmt(p: &Program, s: &Stmt, c: NodeId) -> bool {
    match &s.kind {
        StmtKind::Assign { place, .. } if place_root(p, place) == Some(c) => return true,
        StmtKind::Let { value, .. } | StmtKind::Assign { value, .. }
            if value.mode == UseMode::Mut && place_root(p, &value.expr) == Some(c) =>
        {
            return true
        }
        // `loop x in own xs` leaves `xs` empty.
        StmtKind::Loop {
            kind: LoopKind::For { iter, mode, .. },
            ..
        } if loop_takes(p, iter, *mode) != UseMode::Plain && place_root(p, iter) == Some(c) => {
            return true
        }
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
        | StmtKind::Error => {}
    }
    let (es, bs) = stmt_exprs(s);
    es.into_iter().any(|e| mutates_expr(p, e, c)) || bs.into_iter().any(|b| mutates(p, b, c))
}

fn mutates_expr(p: &Program, e: &Expr, c: NodeId) -> bool {
    work(1, &limits::OWN);
    if let ExprKind::Call { callee, args } = &e.kind {
        if args
            .iter()
            .any(|a| a.value.mode == UseMode::Mut && place_root(p, &a.value.expr) == Some(c))
        {
            return true;
        }
        if p.recv_modes.get(&e.id) == Some(&Mode::Mut)
            || p.lend.index_calls.contains_key(&e.id)
                && p.lend.lend_calls.get(&e.id) == Some(&Mode::Mut)
        {
            if let Called::Member { base, .. } = callee.called() {
                if place_root(p, base) == Some(c) {
                    return true;
                }
            }
        }
    }
    if let ExprKind::Match {
        mode: UseMode::Mut,
        scrutinee,
        ..
    } = &e.kind
    {
        if place_root(p, scrutinee) == Some(c) {
            return true;
        }
    }
    sub_exprs(e).into_iter().any(|x| mutates_expr(p, x, c))
        || sub_blocks(e).into_iter().any(|b| mutates(p, b, c))
}

fn find_name(p: &Program, b: &Block, c: NodeId, out: &mut Option<Span>) {
    work(1, &limits::OWN);
    for s in &b.stmts {
        let (es, bs) = stmt_exprs(s);
        for e in es {
            find_name_expr(p, e, c, out);
        }
        for b in bs {
            find_name(p, b, c, out);
        }
    }
}

/// Whether `e` takes away the value of the local `id`: `fail x`,
/// `return x` or `own x`.
fn takes(p: &Program, e: &Expr, id: NodeId) -> bool {
    work(1, &limits::OWN);
    let is =
        |x: &Expr| matches!(x.kind, ExprKind::Name(_)) && p.res.get(&x.id) == Some(&Res::Local(id));
    let own = |v: &Value| v.mode == UseMode::Own && is(&v.expr);
    let here = match &e.kind {
        ExprKind::Fail(x) | ExprKind::Return(Some(x)) => is(x),
        // With `fn eat(own self)`, `err.eat()` takes it just like `eat(own err)`.
        ExprKind::Call { callee, args } => {
            let recv = match callee.called() {
                Called::Member { base, .. } => {
                    p.recv_modes.get(&e.id) == Some(&Mode::Own) && is(base)
                }
                Called::Plain(_) => false,
            };
            recv || args.iter().any(|a| own(&a.value))
        }
        ExprKind::Tuple(vs) | ExprKind::List(vs) => vs.iter().any(own),
        ExprKind::Map(kvs) => kvs.iter().any(|(_, v)| own(v)),
        ExprKind::Int(..)
        | ExprKind::Return(None)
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
    };
    here || sub_exprs(e).into_iter().any(|x| takes(p, x, id))
        || sub_blocks(e).into_iter().any(|b| takes_in(p, b, id))
}

fn takes_in(p: &Program, b: &Block, id: NodeId) -> bool {
    work(1, &limits::OWN);
    b.stmts.iter().any(|s| {
        let own = match &s.kind {
            StmtKind::Let { value, .. } | StmtKind::Assign { value, .. } => {
                value.mode == UseMode::Own
                    && matches!(value.expr.kind, ExprKind::Name(_))
                    && p.res.get(&value.expr.id) == Some(&Res::Local(id))
            }
            StmtKind::Const(..)
            | StmtKind::ConstAssert(..)
            | StmtKind::Loop { .. }
            | StmtKind::ConstLoop { .. }
            | StmtKind::Defer(..)
            | StmtKind::Yield(..)
            | StmtKind::Expr(..)
            | StmtKind::Error => false,
        };
        let (es, bs) = stmt_exprs(s);
        own || es.into_iter().any(|x| takes(p, x, id)) || bs.into_iter().any(|b| takes_in(p, b, id))
    })
}

fn find_name_expr(p: &Program, e: &Expr, c: NodeId, out: &mut Option<Span>) {
    work(1, &limits::OWN);
    if out.is_some() {
        return;
    }
    if matches!(e.kind, ExprKind::Name(_) | ExprKind::SelfValue)
        && p.res.get(&e.id) == Some(&Res::Local(c))
    {
        *out = Some(e.span);
        return;
    }
    for x in sub_exprs(e) {
        find_name_expr(p, x, c, out);
    }
    for b in sub_blocks(e) {
        find_name(p, b, c, out);
    }
}

// ---- liveness

/// The backward pass: which locals are used after each expression.
struct Lv<'a, 'b> {
    p: &'a Program,
    after: &'b mut HashMap<NodeId, Live>,
    before: &'b mut HashMap<NodeId, Live>,
    /// For each enclosing loop: its label, and the live sets at the exit and at the head.
    loops: Vec<(Option<String>, Live, Live)>,
    /// For each enclosing block, the names used when it's left in any way, including by
    /// a panic: those used by the `defer`s before this point, and those whose value
    /// uses its borrows when dropped. Each entry includes the ones further out.
    ends: Vec<Live>,
    /// Names known to own their value: a `var` of this function, unless a pattern binds
    /// it to something a view borrows. Assigning to any other name writes through it,
    /// into whatever it borrows.
    owners: HashSet<NodeId>,
}

/// The names a pattern binds, each with the part of the matched value it refers
/// to: `Point(x, y)` binds `x` to `.x` and `y` to `.y`. This way the names in a
/// `match mut` arm borrow different places. `by` is how a view borrows the thing
/// we're matching. It's the weakest access of all fields on the way, so anything
/// inside a read-only part is read-only. If we don't know the type of a part,
/// that's read-only as well.
fn pat_paths(
    p: &Program,
    pat: &Pattern,
    path: &[Comp],
    by: Option<Mode>,
    out: &mut Vec<(NodeId, Vec<Comp>, Option<Mode>)>,
) {
    work(1, &limits::OWN);
    match &pat.kind {
        PatKind::Name(_) => {
            // Later alternatives share the names of the first.
            if let Some(Res::Local(b)) = p.res.get(&pat.id) {
                out.push((*b, path.to_vec(), by));
            }
        }
        PatKind::Ctor { subs, .. } => {
            let mut view = false;
            let fields = match p.pat_variant.get(&pat.id) {
                // A variant owns its fields, even in a `view type`.
                Some(v) => p.type_info.values().find_map(|ti| match &ti.shape {
                    Shape::Choice(vs) => vs.iter().find(|x| x.def == *v)?.fields.as_ref(),
                    _ => None,
                }),
                None => match p.pat_ty.get(&pat.id).map(|t| p.types.get(p.types.base(*t))) {
                    Some(Ty::Adt(d, _)) => p.type_info.get(d).and_then(|ti| {
                        view = ti.is_view;
                        match &ti.shape {
                            Shape::Record(fs) => Some(fs),
                            _ => None,
                        }
                    }),
                    _ => None,
                },
            };
            for (i, sp) in subs.iter().enumerate() {
                let f = fields.and_then(|fs| match &sp.name {
                    Some(n) => fs.iter().find(|f| f.name == n.name),
                    None => fs.get(i),
                });
                match f {
                    Some(f) => {
                        let mut sub = path.to_vec();
                        sub.push(Comp::Field(f.name.clone()));
                        let by = match f.mode {
                            _ if by == Some(Mode::Read) || !view => by,
                            Mode::Own => by,
                            Mode::Read if p.is_copy(f.ty) => by,
                            m => Some(m),
                        };
                        pat_paths(p, &sp.pat, &sub, by, out);
                    }
                    None => pat_paths(p, &sp.pat, path, Some(Mode::Read), out),
                }
            }
        }
        PatKind::Tuple(ps) => {
            for (i, sp) in ps.iter().enumerate() {
                let mut sub = path.to_vec();
                sub.push(Comp::Field(i.to_string()));
                pat_paths(p, sp, &sub, by, out);
            }
        }
        _ => {}
    }
}

/// The names a pattern binds.
fn pat_names(pat: &Pattern, out: &mut Vec<NodeId>) {
    work(1, &limits::OWN);
    match &pat.kind {
        PatKind::Name(_) => out.push(pat.id),
        PatKind::Ctor { subs, .. } => subs.iter().for_each(|s| pat_names(&s.pat, out)),
        PatKind::Tuple(ps) => ps.iter().for_each(|p| pat_names(p, out)),
        _ => {}
    }
}

/// All names in either set. If a name is in both, the span from `a` wins.
fn union(a: Live, b: &Live) -> Live {
    a.join(b, &|_, _| None)
}

fn same_keys(a: &Live, b: &Live) -> bool {
    a.all_same(b, &|_, _| true)
}

impl Lv<'_, '_> {
    /// `x` is part `i` of `e`. If it's a place, the name it's in remains in use,
    /// unless `x` is copied.
    fn stays(&self, e: &Expr, i: usize, x: &Expr, live: &mut Live) {
        let mut changed = false;
        let mut x = x;
        if let ExprKind::Call { args, .. } = &e.kind {
            let kind = self.p.calls.get(&e.id).map(|c| &c.kind);
            // Find the receiver like `call()` does: `a.m<T>(x)` is `a.m(x)` (spec §26).
            match (i, kind, x.called()) {
                (0, Some(CallKind::Method(_) | CallKind::Dyn(_)), Called::Member { base, .. }) => {
                    changed = self.p.recv_modes.get(&e.id) == Some(&Mode::Mut);
                    x = base;
                }
                (0, _, Called::Member { .. } | Called::Plain(_)) => {}
                _ => changed = args[i - 1].value.mode == UseMode::Mut,
            }
        }
        let Some(c) = place_root(self.p, x) else {
            return;
        };
        let Some(&t) = self.p.expr_ty.get(&x.id) else {
            return;
        };
        // Views can be copyable, so check for them separately.
        let is_view = |w: val::Who| match w {
            val::Who::Type(d) => self.p.type_info.get(&d).is_some_and(|i| i.is_view),
            val::Who::Param(_) | val::Who::SelfTy => true,
        };
        let holds = changed
            || !self.p.is_copy(t)
            || self.p.types.has_view(t, &is_view)
            || self.p.lend.views.contains_key(&x.id);
        if holds && !live.contains_key(&c) {
            live.insert(c, x.span);
        }
    }

    /// Everything that's used if the function is left at this point.
    fn all_ends(&self) -> Live {
        self.ends.last().cloned().unwrap_or_default()
    }

    /// `live`, plus whatever is used if the function is left at this point.
    fn with_ends(&self, live: &Live) -> Live {
        match self.ends.last() {
            Some(e) if !e.is_empty() => union(live.clone(), e),
            _ => live.clone(),
        }
    }

    /// Those of `ids` whose value uses its borrows when dropped. That makes the end of
    /// their block, at `at`, a use of them.
    fn dropped(&self, ids: &[NodeId], at: Span) -> Live {
        let mut live = Live::default();
        for id in ids {
            let t = self.p.local_tys.get(id);
            let group = self.p.groups.contains(id);
            if group || t.is_some_and(|t| val::drop_uses(self.p, *t, &mut Vec::new())) {
                live.insert(*id, at);
            }
        }
        live
    }

    /// Runs `f` for a stretch of code at whose end the names `ids` go away.
    fn scope(
        &mut self,
        ids: &[NodeId],
        at: Span,
        live: Live,
        f: impl FnOnce(&mut Self, Live) -> Live,
    ) -> Live {
        self.scope_ends(ids, ids, at, live, f)
    }

    /// Like `scope`, but only the names in `ends` may use their borrows
    /// when they're dropped.
    fn scope_ends(
        &mut self,
        ids: &[NodeId],
        ends: &[NodeId],
        at: Span,
        live: Live,
        f: impl FnOnce(&mut Self, Live) -> Live,
    ) -> Live {
        let drops = self.dropped(ends, at);
        if drops.is_empty() {
            return f(self, live);
        }
        let ends = union(drops.clone(), &self.all_ends());
        self.ends.push(ends);
        let mut l = f(self, union(live, &drops));
        self.ends.pop();
        for id in ids {
            l.remove(id);
        }
        l
    }

    fn block(&mut self, b: &Block, out: Live) -> Live {
        let mut names = Vec::new();
        let mut ends = Vec::new();
        for s in &b.stmts {
            if let StmtKind::Let {
                is_var, pat, value, ..
            } = &s.kind
            {
                if *is_var && value.mode != UseMode::Mut {
                    let mut out = Vec::new();
                    pat_paths(self.p, pat, &[], None, &mut out);
                    let own = out.into_iter().filter(|(_, _, by)| by.is_none());
                    self.owners.extend(own.map(|(b, _, _)| b));
                }
                pat_names(pat, &mut names);
                if !(!*is_var && self.owns_no_drop(pat, &value.expr)) {
                    pat_names(pat, &mut ends);
                }
            }
        }
        let end = Span {
            lo: b.span.hi.saturating_sub(1),
            ..b.span
        };
        self.scope_ends(&names, &ends, end, out, |lv, out| lv.block_stmts(b, out))
    }

    /// Whether `let name = e` binds a closure literal that won't use any borrows when
    /// it's dropped. The type doesn't tell us, so `drop_uses` says yes for any function
    /// value, but the literal does. A closure that borrows its captures owns nothing.
    /// An `own fn` owns them, and here we know their types. This only works for `let`,
    /// which can't be reassigned.
    fn owns_no_drop(&self, pat: &Pattern, e: &Expr) -> bool {
        let ExprKind::Closure { is_own, .. } = &e.kind else {
            return false;
        };
        if !matches!(pat.kind, PatKind::Name(_)) {
            return false;
        }
        !*is_own
            || self.p.captures.get(&e.id).is_some_and(|cs| {
                cs.iter().all(|c| {
                    self.p
                        .local_tys
                        .get(c)
                        .is_some_and(|t| !val::drop_uses(self.p, *t, &mut Vec::new()))
                })
            })
    }

    fn block_stmts(&mut self, b: &Block, out: Live) -> Live {
        // For each `defer`, what it and the ones before it use. Those run after it.
        let mut uses = vec![Live::default()];
        let defers = b.stmts.iter().filter_map(|s| match &s.kind {
            StmtKind::Defer(d) => Some(d),
            StmtKind::Let { .. }
            | StmtKind::Const(..)
            | StmtKind::ConstAssert(..)
            | StmtKind::Assign { .. }
            | StmtKind::Loop { .. }
            | StmtKind::ConstLoop { .. }
            | StmtKind::Yield(..)
            | StmtKind::Expr(..)
            | StmtKind::Error => None,
        });
        for d in defers {
            let g = self.expr(d, Live::default());
            uses.push(union(g, &uses[uses.len() - 1]));
        }
        // After a `defer`, control follows whatever way out of the block was taken, and
        // that may be the one of a surrounding loop.
        let mut live = out;
        let mut left = Live::default();
        if uses.len() > 1 {
            left = self
                .loops
                .iter()
                .fold(live.clone(), |l, (_, brk, cont)| union(union(l, brk), cont));
            left = union(left, &self.all_ends());
            live = union(live, &uses[uses.len() - 1]);
        }
        let around = self.all_ends();
        self.ends.push(union(around.clone(), &uses[uses.len() - 1]));
        for s in b.stmts.iter().rev() {
            self.after.insert(s.id, self.with_ends(&live));
            if let StmtKind::Defer(d) = &s.kind {
                uses.pop();
                let before = &uses[uses.len() - 1];
                self.ends.pop();
                self.ends.push(union(around.clone(), before));
                self.expr(d, union(left.clone(), before));
            }
            live = self.stmt(s, live);
            self.before.insert(s.id, self.with_ends(&live));
        }
        self.ends.pop();
        live
    }

    /// The names in `pat` begin here, so nothing before this point can be a use of
    /// them, whether they own or borrow. In a loop, every iteration creates them again.
    fn kill_pat(&self, pat: &Pattern, live: &mut Live) {
        work(1, &limits::OWN);
        match &pat.kind {
            PatKind::Name(_) => {
                live.remove(&pat.id);
            }
            PatKind::Ctor { subs, .. } => {
                for s in subs {
                    self.kill_pat(&s.pat, live);
                }
            }
            PatKind::Tuple(ps) => {
                for p in ps {
                    self.kill_pat(p, live);
                }
            }
            _ => {}
        }
    }

    fn stmt(&mut self, s: &Stmt, live: Live) -> Live {
        match &s.kind {
            StmtKind::Let { pat, value, .. } => {
                let mut l = live;
                self.kill_pat(pat, &mut l);
                self.expr(&value.expr, l)
            }
            StmtKind::Assign { op, place, value } => {
                // `x = v` ends the old value of `x`. That doesn't count as a use of what
                // it borrows, unless dropping it does (a view with a `drop`). But this
                // only applies if `x` owns its value. If it's a `let x = mut p`, a name
                // from a `match mut` or `loop .. in mut`, a `mut` parameter or a
                // capture, then `x = v` writes to the place it borrows, which is a use
                // of `x` (spec §16.3).
                let ends = |t: &TyId| !val::drop_uses(self.p, *t, &mut Vec::new());
                let l = match (op, &place.kind, self.p.res.get(&place.id)) {
                    (AssignOp::Assign, ExprKind::Name(_), Some(Res::Local(id)))
                        if self.owners.contains(id)
                            && self.p.local_tys.get(id).is_some_and(ends) =>
                    {
                        let mut l = live;
                        l.remove(id);
                        l
                    }
                    // The place is located after the value, but its keys run before it. So whatever
                    // the value uses is live after them.
                    _ => self.expr(place, live),
                };
                let l = self.expr(&value.expr, l);
                self.keys_first(place, l)
            }
            StmtKind::Loop { label, kind, body } => {
                let label = label.as_ref().map(|l| l.name.clone());
                let exit = live;
                let mut head = match kind {
                    LoopKind::Infinite => Live::default(),
                    LoopKind::While(c) => self.expr(c, exit.clone()),
                    LoopKind::For { .. } => exit.clone(),
                };
                // In `loop x in own xs` and the like, `x` owns the value.
                let own: Vec<NodeId> = match kind {
                    LoopKind::For { binding, .. } => binding.iter().map(|b| b.id).collect(),
                    _ => Vec::new(),
                };
                loop {
                    self.loops.push((label.clone(), exit.clone(), head.clone()));
                    let end = body.span;
                    let mut b = self.scope(&own, end, head.clone(), |lv, l| lv.block(body, l));
                    self.loops.pop();
                    let new_head = match kind {
                        LoopKind::Infinite => b,
                        LoopKind::While(c) => self.expr(c, union(b, &exit)),
                        LoopKind::For { binding, .. } => {
                            for x in binding {
                                b.remove(&x.id);
                            }
                            union(b, &exit)
                        }
                    };
                    let done = same_keys(&new_head, &head);
                    head = union(new_head, &head);
                    if done {
                        break;
                    }
                }
                match kind {
                    LoopKind::For { iter, .. } => self.expr(iter, head),
                    _ => head,
                }
            }
            StmtKind::ConstLoop { iter, body, .. } => {
                let b = self.block(body, live.clone());
                let l = union(b, &live);
                self.expr(iter, l)
            }
            StmtKind::Defer(_) => live,
            StmtKind::Yield(Some(v)) => self.expr(&v.expr, live),
            StmtKind::Yield(None) => live,
            StmtKind::Expr(e) => self.expr(e, live),
            StmtKind::Const(_) | StmtKind::ConstAssert(_) | StmtKind::Error => live,
        }
    }

    /// The keys of the changed place `e`. They run before the value, whose uses are in
    /// `live`, and are kept as borrows across it. Keys that are copied get checked with
    /// the place, like copied arguments.
    fn keys_first(&mut self, e: &Expr, live: Live) -> Live {
        let mut live = live;
        if let ExprKind::Index { index, .. } = &e.kind {
            let k = &index.expr;
            let ty = self
                .p
                .raw_tys
                .get(&k.id)
                .or_else(|| self.p.expr_ty.get(&k.id));
            if ty.is_some_and(|t| !self.p.is_copy(*t)) {
                live = self.expr(k, live);
            }
        }
        match order::base_of(e) {
            Some(b) => self.keys_first(b, live),
            None => live,
        }
    }

    fn target(&self, label: Option<&Ident>) -> Option<&(Option<String>, Live, Live)> {
        match label {
            None => self.loops.last(),
            Some(l) => self
                .loops
                .iter()
                .rev()
                .find(|x| x.0.as_deref() == Some(l.name.as_str())),
        }
    }

    fn expr(&mut self, e: &Expr, live: Live) -> Live {
        limits::at(e.span);
        self.after.insert(e.id, self.with_ends(&live));
        match &e.kind {
            ExprKind::Name(_) | ExprKind::SelfValue => {
                let mut live = live;
                if let Some(Res::Local(id)) = self.p.res.get(&e.id) {
                    live.insert(*id, e.span);
                }
                live
            }
            ExprKind::If { cond, then, els } | ExprKind::ConstIf { cond, then, els } => {
                let t = self.block(then, live.clone());
                let f = match els {
                    Some(x) => self.expr(x, live),
                    None => live,
                };
                self.expr(cond, union(t, &f))
            }
            ExprKind::Match {
                scrutinee,
                arms,
                mode,
            } => {
                // If an arm's guard fails, the next ones are tried.
                let mut next = live.clone();
                for (i, a) in arms.iter().enumerate().rev() {
                    let mut names = Vec::new();
                    if *mode == UseMode::Own {
                        a.pats.iter().for_each(|p| pat_names(p, &mut names));
                    }
                    let l = self.scope(&names, a.body.span, live.clone(), |lv, live| {
                        let l = lv.expr(&a.body, live);
                        match &a.guard {
                            Some(g) => lv.expr(g, union(l, &next)),
                            None => l,
                        }
                    });
                    let mut l = l;
                    for p in &a.pats {
                        self.kill_pat(p, &mut l);
                    }
                    next = match i + 1 == arms.len() {
                        true => l,
                        false => union(next, &l),
                    };
                }
                self.expr(scrutinee, next)
            }
            ExprKind::Block(b) | ExprKind::Group(b) | ExprKind::Unsafe(b) => self.block(b, live),
            ExprKind::With { expr, body, .. } => {
                let mut l = self.block(body, live);
                l.remove(&e.id);
                self.expr(expr, l)
            }
            ExprKind::Else { lhs, rhs } => {
                // This is where `err` begins.
                let mut r = self.scope(&[e.id], rhs.span, live.clone(), |lv, l| lv.expr(rhs, l));
                r.remove(&e.id);
                self.expr(lhs, union(live, &r))
            }
            ExprKind::Binary {
                op: BinOp::And | BinOp::Or,
                lhs,
                rhs,
            } => {
                let r = self.expr(rhs, live.clone());
                self.expr(lhs, union(live, &r))
            }
            ExprKind::Return(x) => {
                let l = self.all_ends();
                match x {
                    Some(x) => self.expr(x, l),
                    None => l,
                }
            }
            ExprKind::Fail(x) => {
                let l = self.all_ends();
                self.expr(x, l)
            }
            ExprKind::Break(l) => {
                let t = self
                    .target(l.as_ref())
                    .map(|t| t.1.clone())
                    .unwrap_or_default();
                union(t, &self.all_ends())
            }
            ExprKind::Continue(l) => {
                let t = self
                    .target(l.as_ref())
                    .map(|t| t.2.clone())
                    .unwrap_or_default();
                union(t, &self.all_ends())
            }
            ExprKind::Try(x) => {
                let l = union(live, &self.all_ends());
                self.expr(x, l)
            }
            // The body is analysed as a function of its own.
            ExprKind::Closure { .. } => {
                let mut live = live;
                if let Some(caps) = self.p.captures.get(&e.id) {
                    for c in caps {
                        live.insert(*c, e.span);
                    }
                }
                live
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
            | ExprKind::Tuple(..)
            | ExprKind::List(..)
            | ExprKind::RepeatList { .. }
            | ExprKind::Map(..)
            | ExprKind::Unary { .. }
            | ExprKind::Binary { .. }
            | ExprKind::Range { .. }
            | ExprKind::Generic { .. }
            | ExprKind::Call { .. }
            | ExprKind::Index { .. }
            | ExprKind::Field { .. }
            | ExprKind::SafeField { .. }
            | ExprKind::DotIndex { .. }
            | ExprKind::As { .. }
            | ExprKind::Spawn(..)
            | ExprKind::Select(..)
            | ExprKind::Shared { .. }
            | ExprKind::Error => {
                let parts = sub_exprs(e);
                let mut l = live;
                // A borrow or view that an earlier part reads isn't used until all
                // parts are known.
                if let Some((_, earlier)) = parts.split_last() {
                    for (i, c) in earlier.iter().enumerate() {
                        self.stays(e, i, c, &mut l);
                    }
                }
                for c in parts.into_iter().rev() {
                    l = self.expr(c, l);
                }
                l
            }
        }
    }
}
