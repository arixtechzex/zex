//! Second line of defence for the ownership check: a borrow check on ZIR.
//!
//! `zex_own` checks the program as written. Here we also see everything the
//! compiler added: temporaries, drops, environments, unwind edges. Whatever
//! we find is therefore a compiler bug, not the way users learn about their
//! own mistakes. The exceptions are E0737, for code rejected only because
//! of what we assume about memory behind a `shared` (`check_with`), and
//! E0752 (`Found::paused`).
//!
//! Every `&P` creates a **loan** of `P`. The local it's stored in **holds** the
//! loan, and so does whatever that value goes into. A loan is **alive** while a
//! local holding it is used later on some path. As long as a loan of `P` is alive,
//! nothing may change, move or drop `P`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use crate::flow::{self, edges};
use crate::ir::*;
use crate::pause::{Pauses, Why};
use crate::pay;
use crate::region::{each_place, term_places};
use entries::lines;

mod entries;
mod gives;
mod hold;
mod parts;
mod rooms;
mod runs;

/// Result of checking a module.
#[derive(Default)]
pub struct Found {
    /// One line per violation.
    pub wrong: Vec<String>,
    /// One line per function that couldn't be analysed completely.
    pub large: Vec<String>,
    /// For each line of `wrong`: the file (index into `Module::files`), the line, and
    /// the message without the place.
    pub at: Vec<(u32, u32, String)>,
    /// Borrows of thread-local variables that are alive while the task may pause
    /// (E0752). These are errors in the program, and `zex_own` doesn't look for them.
    pub paused: Vec<Paused>,
}

/// A borrow of a thread-local variable that's alive at a call that may pause.
pub struct Paused {
    pub func: FuncId,
    /// The variable, or the part of it that's borrowed.
    pub what: String,
    /// File and line of the call and of the borrow. They point into the program rather
    /// than the library whenever we can tell.
    pub call: (u32, u32),
    pub from: (u32, u32),
    pub(crate) why: Why,
}

pub fn check(m: &mut Module) -> Found {
    check_with(m, false)
}

/// Like `check`. With `lenient`, we assume that nothing behind a `shared` or `weak`
/// holds a borrow, and values may go into memory that has other owners too, except
/// where a `shared` is made from them. Never accept a program based on the lenient
/// check: its only purpose is to tell errors caused by those assumptions from all
/// the others (`lib.rs`, E0737).
pub fn check_with(m: &mut Module, lenient: bool) -> Found {
    // The check uses pointer types that the program itself may not have.
    let (tys, all) = (m.tys.len(), m.tys.clone());
    for t in all {
        if let Ty::Raw(t) | Ty::Ptr(t, false) = t {
            m.intern(Ty::Ptr(t, true));
        }
    }
    let found = check_all(m, lenient);
    for t in m.tys.split_off(tys) {
        m.ty_map.remove(&t);
    }
    found
}

fn check_all(m: &Module, lenient: bool) -> Found {
    let mut cx = Cx::new(m);
    cx.lenient = lenient;
    cx.pauses = Pauses::of(m).map(Rc::new);
    let has_code: Vec<FuncId> = (0..m.funcs.len() as u32)
        .map(FuncId)
        .filter(|i| !m.func(*i).blocks.is_empty())
        .collect();
    for id in &has_code {
        m.at(id.ix());
        cx.sum(*id);
    }
    for id in &has_code {
        m.at(id.ix());
        cx.rooms(*id);
    }
    #[cfg(feature = "internal-switches")]
    if std::env::var_os("ZEX_ZIR_BORROW_AT").is_some() {
        let (steps, blocks) = cx.ways.most;
        eprintln!("borrow: at most {steps} states of an owner, in a function of {blocks} blocks");
    }
    let mut found = Found {
        paused: std::mem::take(&mut cx.paused),
        ..Found::default()
    };
    for (id, errs) in &cx.errs {
        for e in errs {
            let text = format!("in `{}`: {}", m.func(*id).name, e.text);
            let to = match e.large {
                true => &mut found.large,
                false => &mut found.wrong,
            };
            if to.contains(&text) {
                continue;
            }
            to.push(text);
            if !e.large {
                let said = format!("in `{}`: {}", m.func(*id).name, e.said);
                found.at.push((e.line.0, e.line.1, said));
            }
        }
    }
    found
}

/// A violation at some step.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Wrong {
    at: (u32, u32),
    text: String,
    /// Nothing is known to be wrong, but the analysis didn't finish.
    large: bool,
    /// File and line of `at`.
    line: (u32, u32),
    /// `text` without the place.
    said: String,
}

// ---- types

/// What one step of a place goes through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    /// Part of the value itself.
    In,
    /// Memory owned by the value: a list element, a box, a `shared`.
    Own,
    /// `&T`
    Read,
    /// `&mut T`
    Mut,
    /// `*T`. We don't track what's behind it.
    Raw,
    /// The contents of a `Cell`, which does its own check at run time.
    Cell,
}

/// What the check caches about the types and functions of a module.
struct Cx<'m> {
    m: &'m Module,
    facts: HashMap<TyId, Facts>,
    /// Whether a value of the first type may hold a borrow of a
    /// place of the second.
    may: HashMap<(TyId, TyId), bool>,
    reach: HashMap<TyId, Rc<HashSet<TyId>>>,
    wants: HashMap<TyId, Rc<HashSet<TyId>>>,
    forms: HashMap<FuncId, Rc<Form>>,
    caps: HashMap<FuncId, Rc<Vec<Cap>>>,
    sums: HashMap<FuncId, Rc<Sum>>,
    counts: Option<HashMap<FuncId, runs::Count>>,
    ways: rooms::Ways,
    hold: hold::Hold,
    errs: BTreeMap<FuncId, BTreeSet<Wrong>>,
    opens: HashMap<TyId, Rc<Opens>>,
    /// Per interface: whether its values may hold a borrow
    /// (`Cx::dyn_holds`).
    dyn_holds: Option<Rc<Vec<bool>>>,
    /// See `gives.rs`.
    hands_nothing: HashMap<TyId, bool>,
    /// See `check_with`.
    lenient: bool,
    /// Calls that may pause the task, if that matters in this program.
    pauses: Option<Rc<Pauses>>,
    /// See `Found::paused`.
    paused: Vec<Paused>,
}

/// The locals containing a `shared` with a `Cell` inside, and the types of those
/// (`None` if unknown).
type SharedLocals = Rc<Vec<(LocalId, Option<Vec<TyId>>)>>;

/// Where code that gets a value of some type can store something (`Cx::opens`).
#[derive(Default)]
struct Opens {
    /// Types of the places behind a `&mut` or in a `Cell`. A type we can't see into (a
    /// `*T`, code) stands for itself.
    kept: Vec<TyId>,
    /// There's a `Cell` or something unknown in it or behind it.
    cell: bool,
    /// The `shared` types with a `Cell` inside, or `None` if unknown.
    shared: Option<Vec<TyId>>,
}

/// What the code around a body needs to know about it.
#[derive(Default)]
struct Sum {
    /// The bodies that the call ending each block may run.
    runs: HashMap<u32, Vec<runs::Run>>,
    /// What it assumes about the captured variables when it starts.
    needs: Vec<parts::Need>,
    /// Why it must not run twice, and where.
    again: Option<((u32, u32), String)>,
}

#[derive(Clone, Copy, Default)]
struct Facts {
    /// Contains a `&T` or a sequence.
    refs: bool,
    /// Contains a function or interface value, so anything may be behind it.
    any: bool,
    /// Contains a function value that isn't behind an interface value. It may be a
    /// closure that borrows, and the type won't tell.
    fun: bool,
    /// Contains an interface value, which in turn may hold a closure that
    /// borrows. `MakeDyn` only rejects borrows that the value's type names and
    /// the local loans it carries (`kept_for_good`), not what came in through a
    /// parameter of a function type.
    dynv: bool,
    /// Its `drop` runs user code that can see a borrow in it.
    drop_looks: bool,
    owned: bool,
    /// A `Cell` that contains an owner is part of the value itself.
    cell: bool,
}

/// What a body does to a variable it captures.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Cap {
    used: bool,
    /// Changed, moved out, or lent mutably.
    changed: bool,
    /// May receive a value that holds borrows.
    filled: bool,
    /// The body borrows the variable's own memory in a way that may outlive a call, so
    /// the borrow may end up wherever the body stores things.
    lent: bool,
    /// The body reads its value or borrows what it points to, so whatever it holds may
    /// end up where the body stores things.
    flows: bool,
    /// A place in it or behind it is passed to code that may store into it something of
    /// its own. Either the body calls a function value (it lends the variable on to the
    /// body it runs), or it's a use we don't follow.
    handed: bool,
}

impl<'m> Cx<'m> {
    fn new(m: &'m Module) -> Self {
        Cx {
            m,
            facts: HashMap::new(),
            may: HashMap::new(),
            reach: HashMap::new(),
            wants: HashMap::new(),
            forms: HashMap::new(),
            caps: HashMap::new(),
            sums: HashMap::new(),
            counts: None,
            ways: rooms::Ways::default(),
            hold: hold::Hold::default(),
            errs: BTreeMap::new(),
            opens: HashMap::new(),
            dyn_holds: None,
            hands_nothing: HashMap::new(),
            lenient: false,
            pauses: None,
            paused: Vec::new(),
        }
    }

    /// Types of the parts of a value of type `t`, including memory it owns but
    /// not what it borrows.
    fn parts(&self, t: TyId) -> Vec<TyId> {
        let v = self.parts_of(t);
        pay(1 + v.len() / 4);
        v
    }

    /// Those `parts` that can hold a borrow. With `lenient`, that excludes what's
    /// behind a `shared` or `weak` (`check_with`).
    fn held_parts(&self, t: TyId) -> Vec<TyId> {
        match self.m.ty(t) {
            Ty::Shared(_) | Ty::Weak(_) if self.lenient => Vec::new(),
            _ => self.parts(t),
        }
    }

    fn parts_of(&self, t: TyId) -> Vec<TyId> {
        let fields = |d: &AdtDef| match &d.kind {
            AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect::<Vec<_>>(),
            AdtKind::Choice(vs) => vs
                .iter()
                .flat_map(|v| v.fields.iter().map(|f| f.ty))
                .collect(),
        };
        match self.m.ty(t) {
            Ty::Tuple(ts) => ts.clone(),
            Ty::Adt(a) => fields(&self.m.adts[a.ix()]),
            Ty::Opt(a)
            | Ty::List(a)
            | Ty::Set(a)
            | Ty::Range(a)
            | Ty::Array(a, _)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Cell(a)
            | Ty::Box(a) => vec![*a],
            Ty::Res(a, b) | Ty::Map(a, b) => vec![*a, *b],
            // Memory of a library type (`Deque`). What it points to belongs to the value just
            // like the elements of a list do.
            Ty::Raw(a) => vec![*a],
            // A borrow isn't a part; `facts` and `wants` look behind it.
            Ty::Ptr(..) => Vec::new(),
            // We can't know what's behind these, so `facts` marks them `any`.
            Ty::Fn(..) | Ty::Dyn(_) | Ty::Seq(..) => Vec::new(),
            // No parts, nothing behind them.
            Ty::FnPtr(..)
            | Ty::CFn(..)
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Int(_)
            | Ty::F32
            | Ty::F64
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size => Vec::new(),
        }
    }

    fn facts(&mut self, t: TyId) -> Facts {
        if let Some(f) = self.facts.get(&t) {
            return *f;
        }
        let m = self.m;
        let mut f = Facts {
            owned: m.needs_drop(t),
            ..Facts::default()
        };
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        let mut droppers = Vec::new();
        while let Some(x) = work.pop() {
            match m.ty(x) {
                Ty::Ptr(..) => f.refs = true,
                Ty::Seq(..) => (f.refs, f.any) = (true, true),
                Ty::Fn(..) => (f.any, f.fun) = (true, true),
                Ty::Dyn(_) => (f.any, f.dynv) = (true, true),
                Ty::Adt(a) if x != t && m.adts[a.ix()].user_drop.is_some() => droppers.push(x),
                // Whatever these hold is in their parts (`parts_of`, which follows `*T` too). The
                // others hold nothing.
                Ty::Adt(_)
                | Ty::Tuple(_)
                | Ty::Opt(_)
                | Ty::Res(..)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Array(..)
                | Ty::Shared(_)
                | Ty::Weak(_)
                | Ty::Cell(_)
                | Ty::Box(_)
                | Ty::Raw(_)
                | Ty::FnPtr(..)
                | Ty::CFn(..)
                | Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Bytes
                | Ty::Duration
                | Ty::Size => {}
            }
            for p in self.held_parts(x) {
                if seen.insert(p) {
                    work.push(p);
                }
            }
        }
        let mut seen = HashSet::new();
        let mut work = vec![t];
        while let Some(x) = work.pop().filter(|_| f.owned) {
            match m.ty(x) {
                Ty::Cell(_) if m.needs_drop(x) => f.cell = true,
                Ty::Tuple(_) | Ty::Adt(_) | Ty::Opt(_) | Ty::Res(..) | Ty::Array(..) => {
                    work.extend(self.parts(x).into_iter().filter(|p| seen.insert(*p)));
                }
                // Behind a pointer, or without parts: not part of the value itself.
                Ty::Cell(_)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Shared(_)
                | Ty::Weak(_)
                | Ty::Box(_)
                | Ty::Ptr(..)
                | Ty::Raw(_)
                | Ty::Fn(..)
                | Ty::FnPtr(..)
                | Ty::CFn(..)
                | Ty::Dyn(_)
                | Ty::Seq(..)
                | Ty::Bytes
                | Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Duration
                | Ty::Size => {}
            }
        }
        // A function or interface value inside may hold a borrow as well, without
        // its type saying so.
        f.drop_looks = droppers.into_iter().any(|d| self.may_borrow(d))
            || matches!(m.ty(t), Ty::Adt(a) if m.adts[a.ix()].user_drop.is_some())
                && self.may_borrow(t);
        self.facts.insert(t, f);
        f
    }

    /// Whether a value of type `t` may hold a borrow: it contains a `&T`, a function
    /// value or a sequence, or an interface value that may itself hold one (`dyn_holds`).
    fn may_borrow(&mut self, t: TyId) -> bool {
        let holds = self.dyn_holds();
        self.borrows_with(t, &holds)
    }

    /// `may_borrow`, given the answer for each interface in `holds`.
    fn borrows_with(&self, t: TyId, holds: &[bool]) -> bool {
        let m = self.m;
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            pay(1);
            match m.ty(x) {
                Ty::Ptr(..) | Ty::Seq(..) | Ty::Fn(..) => return true,
                Ty::Dyn(i) if holds.get(i.ix()).copied().unwrap_or(true) => return true,
                _ => {}
            }
            work.extend(self.parts(x).into_iter().filter(|p| seen.insert(*p)));
        }
        false
    }

    /// For each interface, whether its values may hold a borrow, i.e. whether some
    /// type implementing it can. The vtables tell us which types those are: the module
    /// is the whole program, and every interface value is made with a vtable.
    /// Implementing types can contain interface values themselves, so this computes
    /// the least fixed point.
    fn dyn_holds(&mut self) -> Rc<Vec<bool>> {
        if let Some(h) = &self.dyn_holds {
            return h.clone();
        }
        let m = self.m;
        let mut holds = vec![false; m.ifaces.len()];
        loop {
            let mut more = false;
            for v in &m.vtables {
                pay(1);
                let i = v.iface.ix();
                if !holds[i] && self.borrows_with(v.ty, &holds) {
                    holds[i] = true;
                    more = true;
                }
            }
            if !more {
                break;
            }
        }
        let h = Rc::new(holds);
        self.dyn_holds = Some(h.clone());
        h
    }

    /// Whether values of the type can hold a borrow at all.
    fn carries(&mut self, t: TyId) -> bool {
        let f = self.facts(t);
        f.refs || f.any
    }

    /// Whether a value of this type, returned by a call or taken from memory
    /// that some value owns, can hold a borrow we don't know about: there's a
    /// `&T` in it, or a closure.
    fn may_hold(&mut self, t: TyId) -> bool {
        let f = self.facts(t);
        f.refs || f.fun
    }

    /// Types that a `&` into a place of type `t` may point to, including what's behind
    /// any `&mut` in it. Meaningless if `any` is set.
    fn reach(&mut self, t: TyId) -> Rc<HashSet<TyId>> {
        if let Some(r) = self.reach.get(&t) {
            return r.clone();
        }
        let m = self.m;
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            let mut next = self.parts(x);
            match m.ty(x) {
                Ty::Ptr(a, true) => next.push(*a),
                // Memory of a library type.
                Ty::Raw(a) => next.push(*a),
                // The list header created to view an array as a list.
                Ty::Array(a, _) => next.extend(m.ty_map.get(&Ty::List(*a))),
                Ty::Bytes => {
                    let l = m.ty_map.get(&Ty::Int(IntK::U8)).map(|b| Ty::List(*b));
                    next.extend(l.and_then(|l| m.ty_map.get(&l)));
                }
                _ => {}
            }
            for p in next {
                if seen.insert(p) {
                    work.push(p);
                }
            }
        }
        pay(seen.len());
        let r = Rc::new(seen);
        self.reach.insert(t, r.clone());
        r
    }

    /// Whether a `&` to a value of type `t` gives no way of changing anything,
    /// however far you follow it.
    fn tame(&mut self, t: TyId) -> bool {
        let (m, r) = (self.m, self.reach(t));
        pay(r.len() / 4);
        !r.iter().any(|x| {
            matches!(
                m.ty(*x),
                Ty::Ptr(_, true) | Ty::Fn(..) | Ty::Dyn(_) | Ty::Seq(..) | Ty::Cell(_)
            )
        })
    }

    /// Types that the borrows in a value of type `t` point to.
    fn wants(&mut self, t: TyId) -> Rc<HashSet<TyId>> {
        if let Some(r) = self.wants.get(&t) {
            return r.clone();
        }
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        let mut out = HashSet::new();
        while let Some(x) = work.pop() {
            let mut next = self.held_parts(x);
            if let Ty::Ptr(a, _) = self.m.ty(x) {
                out.insert(*a);
                next.push(*a);
            }
            for p in next {
                if seen.insert(p) {
                    work.push(p);
                }
            }
        }
        let r = Rc::new(out);
        self.wants.insert(t, r.clone());
        r
    }

    /// Whether a value of type `t` contains or leads to a `Seq`.
    fn has_seq(&self, t: TyId) -> bool {
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            pay(1);
            let mut next = self.parts(x);
            match self.m.ty(x) {
                Ty::Seq(..) => return true,
                Ty::Ptr(a, _) | Ty::Raw(a) => next.push(*a),
                // These don't count, even though we don't look behind them. A `Seq` can't be a
                // field (E0422), so no interface value contains one, and a closure with one in
                // its environment is rejected in its own body ("a closure uses the sequence").
                // Counting them would reject many valid programs, among them uses of
                // `List.map` and `filter`.
                Ty::Fn(..) | Ty::Dyn(_) => {}
                // Their parts are in `next`, and the others have none.
                Ty::Tuple(_)
                | Ty::Adt(_)
                | Ty::Opt(_)
                | Ty::Res(..)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Array(..)
                | Ty::Shared(_)
                | Ty::Weak(_)
                | Ty::Cell(_)
                | Ty::Box(_)
                | Ty::FnPtr(..)
                | Ty::CFn(..)
                | Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Bytes
                | Ty::Duration
                | Ty::Size => {}
            }
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        false
    }

    /// Where code that's given a value of type `t` can store something. Cached.
    /// Walks all parts, goes behind every `&` and `&mut` and into each `Cell`.
    /// Whatever we can't see into (a `*T` in the library, functions, interface
    /// values, sequences) may lead anywhere, so unknown means yes. The match
    /// deliberately lists every type.
    fn opens(&mut self, t: TyId) -> Rc<Opens> {
        if let Some(o) = self.opens.get(&t) {
            return o.clone();
        }
        let mut o = Opens {
            shared: Some(Vec::new()),
            ..Opens::default()
        };
        let mut shareds = Vec::new();
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            pay(1);
            let mut next = self.parts(x);
            match self.m.ty(x) {
                Ty::Ptr(a, true) => {
                    o.kept.push(*a);
                    next.push(*a);
                }
                Ty::Cell(a) => {
                    o.kept.push(*a);
                    o.cell = true;
                }
                Ty::Ptr(a, false) => next.push(*a),
                Ty::Shared(a) => shareds.push((x, *a)),
                // Unknown, may lead to anything.
                Ty::Raw(_) | Ty::Fn(..) | Ty::Dyn(_) | Ty::Seq(..) => {
                    o.kept.push(x);
                    o.cell = true;
                    o.shared = None;
                }
                Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Bytes
                | Ty::Duration
                | Ty::Size
                | Ty::Tuple(_)
                | Ty::Adt(_)
                | Ty::Opt(_)
                | Ty::Res(..)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Array(..)
                | Ty::Weak(_)
                | Ty::Box(_)
                | Ty::FnPtr(..)
                | Ty::CFn(..) => {}
            }
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        // All `shared` values of a type may be the same memory.
        let cells: Vec<TyId> = shareds
            .iter()
            .filter(|(_, a)| self.opens_shallow_cell(*a))
            .map(|(x, _)| *x)
            .collect();
        if let Some(s) = &mut o.shared {
            s.extend(cells);
        }
        let o = Rc::new(o);
        self.opens.insert(t, o.clone());
        o
    }

    /// Whether the contents `a` of a `shared a` have a `Cell`, or something unknown, in
    /// them or behind them.
    fn opens_shallow_cell(&mut self, a: TyId) -> bool {
        if let Some(o) = self.opens.get(&a) {
            return o.cell;
        }
        let mut seen = HashSet::from([a]);
        let mut work = vec![a];
        while let Some(x) = work.pop() {
            pay(1);
            let mut next = self.parts(x);
            match self.m.ty(x) {
                Ty::Cell(_) | Ty::Raw(_) | Ty::Fn(..) | Ty::Dyn(_) | Ty::Seq(..) => return true,
                Ty::Ptr(b, _) => next.push(*b),
                // `parts` takes us into the others.
                Ty::Shared(_)
                | Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Bytes
                | Ty::Duration
                | Ty::Size
                | Ty::Tuple(_)
                | Ty::Adt(_)
                | Ty::Opt(_)
                | Ty::Res(..)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Array(..)
                | Ty::Weak(_)
                | Ty::Box(_)
                | Ty::FnPtr(..)
                | Ty::CFn(..) => {}
            }
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        false
    }

    /// Types of the places where code that's given a value of type `t` can store
    /// something: behind each `&mut` it leads to and in each `Cell`, at any depth.
    /// Unknown types stand for themselves.
    fn kept_in(&mut self, t: TyId) -> Vec<TyId> {
        self.opens(t).kept.clone()
    }

    /// The `shared` types with a `Cell` inside that a value of type `t` contains or
    /// leads to. `None` if unknown, so it could be any.
    fn shared_cells(&mut self, t: TyId) -> Option<Vec<TyId>> {
        self.opens(t).shared.clone()
    }

    /// Whether a value of type `t` contains or leads to a `Cell` or
    /// something unknown.
    fn has_cell(&mut self, t: TyId) -> bool {
        self.opens(t).cell
    }

    /// Whether a callee that's given a value of type `t` may get hold of unknown
    /// code that could keep what the callee passes to it: a sequence, an
    /// interface value, a `*T`, a code pointer, or a function value that the
    /// callee may replace (behind a `&mut` or in a `Cell`). A function value
    /// that's passed directly or behind a `&` doesn't keep its borrowed
    /// arguments, since the checks of closures and functions reject that. It
    /// could keep an `own` function value, which `given` takes care of. The match
    /// deliberately lists every type.
    fn keeps_code(&mut self, t: TyId, under_mut: bool) -> bool {
        let m = self.m;
        let mut seen = HashSet::from([(t, under_mut)]);
        let mut work = vec![(t, under_mut)];
        while let Some((x, mt)) = work.pop() {
            pay(1);
            let mut next: Vec<(TyId, bool)> = Vec::new();
            match m.ty(x) {
                Ty::Seq(..) | Ty::Dyn(_) | Ty::Raw(_) | Ty::FnPtr(..) | Ty::CFn(..) => return true,
                Ty::Fn(..) if mt => return true,
                Ty::Fn(..) => continue,
                Ty::Ptr(a, false) => next.push((*a, mt)),
                Ty::Ptr(a, true) => next.push((*a, true)),
                Ty::Cell(a) => next.push((*a, true)),
                Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Bytes
                | Ty::Duration
                | Ty::Size
                | Ty::Tuple(_)
                | Ty::Adt(_)
                | Ty::Opt(_)
                | Ty::Res(..)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Array(..)
                | Ty::Shared(_)
                | Ty::Weak(_)
                | Ty::Box(_) => next.extend(self.parts(x).into_iter().map(|p| (p, mt))),
            }
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        false
    }

    /// Whether code that's given a place of type `t` can get from there to other
    /// memory where it could store a borrow of its own: behind a `&mut` or `*T`, in a
    /// `Cell`, or in a place lent while walking a sequence. Function values and
    /// methods of interface values don't keep their borrowed arguments (the checks of
    /// closures and functions reject that), so for those we follow what they return.
    /// They could keep an `own` function value passed to them
    /// (`closure_into_cell_through_iface_arg`, `..._through_closure_arg`), which
    /// `given` takes care of. The match deliberately lists every type.
    fn leads_on(&mut self, t: TyId) -> bool {
        let m = self.m;
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            pay(1);
            let mut next = self.parts(x);
            match m.ty(x) {
                Ty::Ptr(_, true) | Ty::Raw(_) | Ty::Cell(_) | Ty::Seq(..) => return true,
                Ty::Ptr(a, false) => next.push(*a),
                Ty::Fn(_, r) | Ty::FnPtr(_, r) | Ty::CFn(_, r) => next.push(*r),
                Ty::Dyn(i) => match m.ifaces.get(i.ix()) {
                    Some(d) => next.extend(d.methods.iter().map(|x| x.ret)),
                    None => return true,
                },
                Ty::Void
                | Ty::Never
                | Ty::Bool
                | Ty::Char
                | Ty::Int(_)
                | Ty::F32
                | Ty::F64
                | Ty::Str
                | Ty::Bytes
                | Ty::Duration
                | Ty::Size
                | Ty::Tuple(_)
                | Ty::Adt(_)
                | Ty::Opt(_)
                | Ty::Res(..)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Array(..)
                | Ty::Shared(_)
                | Ty::Weak(_)
                | Ty::Box(_) => {}
            }
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        false
    }

    /// Whether a value of type `t` can hold a borrow of a place of type `of`.
    fn may(&mut self, t: TyId, of: TyId) -> bool {
        if let Some(r) = self.may.get(&(t, of)) {
            return *r;
        }
        let (a, b) = (self.facts(t), self.facts(of));
        let r = if a.any || b.any {
            a.any || a.refs
        } else {
            let (w, r) = (self.wants(t), self.reach(of));
            pay(4 + w.len() / 2);
            w.iter().any(|x| r.contains(x) || self.facts(*x).any)
        };
        self.may.insert((t, of), r);
        r
    }

    /// Whether a value of type `t` can borrow from inside a value of type `of` itself,
    /// as opposed to what that value borrows mutably.
    fn may_in(&mut self, t: TyId, of: TyId) -> bool {
        if self.facts(t).any || self.facts(of).any {
            return true;
        }
        let wants = self.wants(t);
        let mut seen = HashSet::from([of]);
        let mut work = vec![of];
        while let Some(x) = work.pop() {
            pay(1);
            if wants.contains(&x) {
                return true;
            }
            let mut next = self.parts(x);
            match self.m.ty(x) {
                Ty::Raw(a) => next.push(*a),
                Ty::Array(..) | Ty::Bytes => return true,
                _ => {}
            }
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        false
    }

    /// Whether a value of type `t` can lead to a function or interface value, whose
    /// type doesn't tell what it borrows.
    fn leads_to_fn(&mut self, t: TyId) -> bool {
        self.facts(t).any || self.wants(t).iter().any(|x| self.facts(*x).any)
    }

    /// `may`, but also considering everything that a parameter of type `of` points to.
    fn may_from(&mut self, t: TyId, of: TyId) -> bool {
        if self.may(t, of) {
            return true;
        }
        let all: Vec<TyId> = self.wants(of).iter().copied().collect();
        pay(all.len() / 4);
        all.into_iter().any(|x| self.may(t, x))
    }

    /// The type after one step of a place, and what the step goes through.
    fn step(&self, t: TyId, variant: Option<u32>, p: &Proj) -> Option<(TyId, Way)> {
        let m = self.m;
        let field = |fs: &[FieldDef], i: u32| fs.get(i as usize).map(|f| (f.ty, Way::In));
        match (p, m.ty(t)) {
            (Proj::Variant(_), _) => Some((t, Way::In)),
            (Proj::Deref, Ty::Ptr(a, false)) => Some((*a, Way::Read)),
            (Proj::Deref, Ty::Ptr(a, true)) => Some((*a, Way::Mut)),
            (Proj::Deref, Ty::Raw(a)) => Some((*a, Way::Raw)),
            (Proj::Deref, Ty::Box(a) | Ty::Shared(a)) => Some((*a, Way::Own)),
            (Proj::Deref, Ty::Cell(a)) => Some((*a, Way::Cell)),
            (Proj::Index(_) | Proj::ConstIndex(_), Ty::Array(a, _)) => Some((*a, Way::In)),
            (Proj::Index(_) | Proj::ConstIndex(_), Ty::List(a)) => Some((*a, Way::Own)),
            (Proj::Index(_) | Proj::ConstIndex(_), Ty::Raw(a)) => Some((*a, Way::Raw)),
            // See `entries.rs`: the keys and the values.
            (Proj::ConstIndex(_), Ty::Map(..)) => Some((t, Way::In)),
            (Proj::Field(i), Ty::Tuple(ts)) => ts.get(*i as usize).map(|t| (*t, Way::In)),
            (Proj::Field(2), Ty::Range(_)) => Some((m.ty_map[&Ty::Bool], Way::In)),
            (Proj::Field(_), Ty::Range(a) | Ty::Opt(a)) => Some((*a, Way::In)),
            (Proj::Field(_), Ty::Res(a, b)) => {
                Some((if variant == Some(1) { *b } else { *a }, Way::In))
            }
            (Proj::Field(i), Ty::Adt(a)) => match (&m.adts[a.ix()].kind, variant) {
                (AdtKind::Record(fs), _) => field(fs, *i),
                (AdtKind::Choice(vs), Some(v)) => field(&vs.get(v as usize)?.fields, *i),
                _ => None,
            },
            (Proj::Field(i), Ty::List(_) | Ty::Map(..) | Ty::Set(_)) => field(m.colls.get(&t)?, *i),
            _ => None,
        }
    }

    fn root_ty(&self, f: &Func, r: Root) -> TyId {
        match r {
            Root::Local(l) => f.locals[l.ix()].ty,
            Root::Global(g) => self.m.globals[g.ix()].ty,
        }
    }

    /// What each step of a place goes through, and the type of the place.
    fn ways(&self, f: &Func, p: &Place) -> (Vec<Way>, TyId) {
        let mut t = self.root_ty(f, p.root);
        let mut variant = None;
        let mut out = Vec::with_capacity(p.proj.len());
        for x in &p.proj {
            let Some((n, w)) = self.step(t, variant, x) else {
                // Such a place is malformed, and `verify` reports it.
                out.resize(p.proj.len(), Way::Raw);
                return (out, t);
            };
            t = n;
            out.push(w);
            variant = match x {
                Proj::Variant(v) => Some(*v),
                _ => None,
            };
        }
        (out, t)
    }

    /// Paths to the `&mut` that a value of type `t` holds directly. Only descends into
    /// parts that contain one: records nested 20 levels deep, with two of the next kind
    /// in each, have 2^20 leaves.
    fn mut_paths(&self, t: TyId) -> Vec<Vec<Proj>> {
        let mut holds = HashMap::new();
        if !self.holds_mut(t, &mut holds) {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut work = vec![(t, Vec::new())];
        while let Some((t, at)) = work.pop() {
            let mut on = |t: TyId, more: &[Proj]| {
                if !holds.get(&t).copied().unwrap_or(true) {
                    return;
                }
                let mut p: Vec<Proj> = at.clone();
                p.extend(more.iter().cloned());
                pay(4);
                work.push((t, p));
            };
            match self.m.ty(t) {
                Ty::Ptr(_, true) => out.push(at),
                Ty::Tuple(ts) => {
                    for (i, t) in ts.iter().enumerate() {
                        on(*t, &[Proj::Field(i as u32)]);
                    }
                }
                Ty::Array(a, _) => on(*a, &[Proj::Index(SOME)]),
                Ty::Opt(a) => on(*a, &[Proj::Variant(1), Proj::Field(0)]),
                Ty::Res(a, b) => {
                    on(*a, &[Proj::Variant(0), Proj::Field(0)]);
                    on(*b, &[Proj::Variant(1), Proj::Field(0)]);
                }
                Ty::Adt(a) => match &self.m.adts[a.ix()].kind {
                    AdtKind::Record(fs) => {
                        for (i, f) in fs.iter().enumerate() {
                            on(f.ty, &[Proj::Field(i as u32)]);
                        }
                    }
                    AdtKind::Choice(vs) => {
                        for (v, d) in vs.iter().enumerate() {
                            for (i, f) in d.fields.iter().enumerate() {
                                on(f.ty, &[Proj::Variant(v as u32), Proj::Field(i as u32)]);
                            }
                        }
                    }
                },
                _ => {}
            }
        }
        out
    }

    /// Whether a value of type `t` directly holds a `&mut`, in the places `mut_paths`
    /// looks at. Records the answer for every type it meets.
    fn holds_mut(&self, t: TyId, holds: &mut HashMap<TyId, bool>) -> bool {
        if let Some(&h) = holds.get(&t) {
            return h;
        }
        pay(1);
        // Recursive types go through a `Box`, and `mut_paths` doesn't look there.
        holds.insert(t, false);
        let inner: Vec<TyId> = match self.m.ty(t) {
            Ty::Ptr(_, true) => {
                holds.insert(t, true);
                return true;
            }
            Ty::Tuple(ts) => ts.clone(),
            Ty::Array(a, _) | Ty::Opt(a) => vec![*a],
            Ty::Res(a, b) => vec![*a, *b],
            Ty::Adt(a) => match &self.m.adts[a.ix()].kind {
                AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                AdtKind::Choice(vs) => vs
                    .iter()
                    .flat_map(|v| v.fields.iter().map(|f| f.ty))
                    .collect(),
            },
            _ => Vec::new(),
        };
        // No short circuit: `mut_paths` needs the answer for every part.
        let h = (inner.into_iter()).fold(false, |h, x| self.holds_mut(x, holds) | h);
        holds.insert(t, h);
        h
    }
}

// ---- the function

/// A function in which pointers the compiler created for outlined code are replaced
/// by what they point to. Only used for analysis.
struct Form {
    f: Func,
    /// Index of the first captured variable; a body has these as locals of its own.
    outer: usize,
    /// Environments of bodies, with what the body does to each variable in them.
    envs: HashMap<LocalId, Vec<(LocalId, Cap)>>,
    /// In a closure: the result of an earlier call, which the caller may still have.
    kept: Option<LocalId>,
    /// Pointers created only for such an environment, with what's
    /// done through them.
    env_ptrs: HashMap<LocalId, Cap>,
    /// Pointers of environments that nothing uses any more because the body was inlined.
    idle_ptrs: HashSet<LocalId>,
    /// Locals of owners that a region changes, each with the pointer to it. For every
    /// one of them `carry.rs` keeps a `bool` that tells whether the value is there.
    rooms: HashMap<LocalId, LocalId>,
    /// Closures that borrow what they capture.
    lent_fns: HashSet<LocalId>,
    closures: gives::Closures,
    /// Pointers that only serve to get the address of an array (`elems`).
    elems: HashMap<LocalId, bool>,
    /// `&mut`s that are only read through, which makes them as good as a `&`.
    quiet: HashSet<LocalId>,
    /// Blocks that end by starting (true) or ending a borrow of a `Cell`'s
    /// contents, with the cell.
    cells: HashMap<u32, (bool, Place)>,
    /// Blocks that start a mutable borrow of a cell's contents.
    edits: HashSet<u32>,
    /// Blocks that end with a check that a cell isn't borrowed at all (true) or not borrowed
    /// mutably (false). They panic otherwise, so past the check we can rely on it.
    checks: HashMap<u32, (bool, Place)>,
    /// Pointers to a cell that only tell whose borrow ends.
    ends: HashSet<LocalId>,
    /// How each local gets its value, for the current state of `f`.
    d: Vec<Def>,
    /// The bodies that each environment is passed to.
    bodies: HashMap<LocalId, Vec<FuncId>>,
    /// Targets of the pointers in `env_ptrs`.
    to: HashMap<LocalId, Place>,
    /// Environments of `Seq` values.
    seqs: HashSet<LocalId>,
    /// Captured variables that a closure only reads, according to the type of its environment.
    fixed: HashSet<LocalId>,
    /// Pointers into a table, returned by library functions. They borrow the
    /// table and nothing else.
    entries: HashSet<LocalId>,
    /// Values created from such a pointer.
    views: HashSet<LocalId>,
    /// Blocks that pass a body an environment we can't identify.
    lost: Vec<u32>,
    /// Source line at the start of each block.
    lines: Vec<(u32, u32)>,
    /// Cached results of `runs.rs` for each call and the environments passed to it,
    /// because the check visits a block many times.
    runs_of: std::cell::RefCell<HashMap<(usize, Vec<LocalId>), runs::Runs>>,
    /// The function values created with each environment, and what's made from those.
    made_of: std::cell::RefCell<HashMap<LocalId, runs::Made>>,
    graph: std::cell::OnceCell<runs::Graph>,
}

/// An index we don't know.
const SOME: LocalId = LocalId(u32::MAX);

/// How a local gets its value.
#[derive(Clone)]
enum Def {
    None,
    One(Rvalue),
    Many,
}

impl Form {
    /// Resolves pointers and copies of pointers in `p`, as long as each local involved
    /// has a single definition. This lets us recognize two paths to the same `Cell`.
    fn through(&self, p: &Place) -> Place {
        let mut p = p.clone();
        for _ in 0..=self.d.len() {
            pay(1 + p.proj.len() / 8);
            let Root::Local(l) = p.root else { break };
            let next = match (&self.d[l.ix()], p.proj.first()) {
                (Def::One(Rvalue::Use(Operand::Copy(q))), _) => (q.clone(), 0),
                (Def::One(Rvalue::Ref(q, _)), Some(Proj::Deref)) => (q.clone(), 1),
                (Def::One(Rvalue::Aggregate(AggKind::Tuple, ops)), Some(Proj::Field(i))) => {
                    match ops.get(*i as usize) {
                        Some(Operand::Copy(q)) => (q.clone(), 1),
                        _ => break,
                    }
                }
                _ => break,
            };
            let (mut q, skip) = next;
            q.proj.extend_from_slice(&p.proj[skip..]);
            p = q;
        }
        p
    }
}

fn defs(f: &Func) -> Vec<Def> {
    let mut d = vec![Def::None; f.locals.len()];
    for p in d.iter_mut().take(f.params + 1) {
        *p = Def::Many;
    }
    let mut see = |p: &Place, r: Option<&Rvalue>| {
        let Some(l) = p.root_local() else { return };
        if p.proj.contains(&Proj::Deref) {
            return;
        }
        let new = match (&d[l.ix()], r) {
            (Def::None, Some(r)) if p.proj.is_empty() => Def::One(r.clone()),
            _ => Def::Many,
        };
        d[l.ix()] = new;
    };
    for b in &f.blocks {
        for s in &b.stmts {
            if let Stmt::Assign(p, r) = s {
                see(p, Some(r));
            }
        }
        if let Terminator::Call { dest, .. } = &b.term {
            see(dest, None);
        }
    }
    d
}

/// Whether `p` points to an environment that shares variables with others.
fn lends(m: &Module, f: &Func, p: &Place) -> bool {
    let t = p.as_local().map(|l| m.ty(f.locals[l.ix()].ty));
    matches!(t, Some(Ty::Ptr(t, _)) if matches!(m.ty(*t), Ty::Tuple(ts)
        if ts.iter().any(|t| matches!(m.ty(*t), Ty::Ptr(..)))))
}

/// Environments still in use once the pointers have been put back: all except those
/// that are merely created and pointed to, with that pointer copied at most.
/// Missing one here hides a use from the check, because `rooms` doesn't ask whether
/// the targets of an unused environment's pointers still exist.
fn used_envs<'a>(f: &'a Func, back: &Back) -> HashSet<LocalId> {
    let mut used = HashSet::new();
    // The root local is enough: an index in a place is an `int` (`verify`).
    let mut see = |p: &Place| {
        let Some(l) = p.root_local() else { return };
        match back.envs.contains_key(&l) {
            true => drop(used.insert(l)),
            false => used.extend(back.env_of(l)),
        }
    };
    let place = |o: &'a Operand| match o {
        Operand::Copy(p) | Operand::Move(p) => Some(p),
        Operand::Const(..) => None,
    };
    for b in &f.blocks {
        for s in &b.stmts {
            // The other statements use nothing. `forget` and `init` only say whether a local
            // has a value from here on and don't read it.
            let Stmt::Assign(p, r) = s else { continue };
            // A pointer to an environment, or a copy of one. Whether the environment is used
            // depends on what happens to that pointer.
            if p.as_local().is_some_and(|l| back.env_of(l).is_some()) {
                continue;
            }
            // Creating an environment doesn't use it, but does use what goes into it. If that
            // were a pointer to another environment, it would count as a use of that one.
            if !p.as_local().is_some_and(|l| back.envs.contains_key(&l)) {
                see(p);
            }
            flow::rvalue_places(r).into_iter().for_each(&mut see);
            let of = flow::rvalue_operands(r).into_iter();
            of.filter_map(place).for_each(&mut see);
        }
        // A closure that's called here but not inlined gets its environment through the
        // call, and nothing else can name it.
        flow::term_place(&b.term).into_iter().for_each(&mut see);
        let of = flow::term_operands(&b.term).into_iter();
        of.filter_map(place).for_each(&mut see);
    }
    used
}

/// Whether `l` always contains a closure that borrows what it captures.
fn lent_fn(d: &[Def], mut l: LocalId) -> bool {
    for _ in 0..d.len() {
        pay(1);
        match &d[l.ix()] {
            Def::One(Rvalue::MakeFn(_, _, own)) => return !own,
            Def::One(Rvalue::Use(Operand::Move(p))) => match p.as_local() {
                Some(q) => l = q,
                None => return false,
            },
            _ => return false,
        }
    }
    false
}

impl Cx<'_> {
    /// The function in the form that the check works on.
    fn form(&mut self, id: FuncId) -> Rc<Form> {
        if let Some(f) = self.forms.get(&id) {
            return f.clone();
        }
        let m = self.m;
        pay(2 * m.func(id).weight());
        let mut f = m.func(id).clone();
        let outer = f.locals.len();
        let mut fixed = HashSet::new();
        if matches!(f.kind, FuncKind::Body | FuncKind::Closure) {
            fixed = self.name_outer(&mut f);
        }
        let lines = lines(&f);
        let (entries, views) = self.entries(&mut f, &lines);
        let ret = f.locals[0].clone();
        let kept = (f.kind == FuncKind::Closure && self.may_hold(ret.ty)).then(|| {
            f.locals.push(LocalDecl {
                kind: LocalKind::Plain,
                name: Some("the result of an earlier call".into()),
                ..ret
            });
            LocalId(f.locals.len() as u32 - 1)
        });
        let d = defs(&f);
        let made = |l: LocalId| match &d[l.ix()] {
            Def::One(r) => Some(r),
            _ => None,
        };
        // `_p = &mut _room`: the place of an owner that a region changes.
        let mut carried: HashMap<LocalId, LocalId> = HashMap::new();
        // Environments are tuples of pointers.
        let mut envs: HashMap<LocalId, Vec<LocalId>> = HashMap::new();
        for (i, l) in f.locals.iter().enumerate() {
            let id = LocalId(i as u32);
            match made(id) {
                Some(Rvalue::Ref(p, true)) if l.name.is_none() => {
                    if let Some(r) = p.as_local() {
                        let room = &f.locals[r.ix()];
                        if room.kind == LocalKind::Plain
                            && r.ix() > f.params
                            && m.needs_drop(room.ty)
                            && !matches!(made(r), Some(Rvalue::Aggregate(AggKind::Coll, _)))
                        {
                            carried.insert(id, r);
                        }
                    }
                }
                Some(Rvalue::Aggregate(AggKind::Tuple, os)) if !os.is_empty() => {
                    let ptrs: Option<Vec<LocalId>> = os
                        .iter()
                        .map(|o| match o {
                            Operand::Copy(p) => p
                                .as_local()
                                .filter(|l| matches!(made(*l), Some(Rvalue::Ref(..)))),
                            _ => None,
                        })
                        .collect();
                    if let Some(ptrs) = ptrs {
                        envs.insert(id, ptrs);
                    }
                }
                _ => {}
            }
        }
        let back = Back {
            d: &d,
            carried: &carried,
            envs: &envs,
        };
        let put_back = |p: &mut Place| back.place(p, 0);
        let env_of = |l: LocalId| back.env_of(l);
        let in_env: HashSet<LocalId> = envs.values().flatten().copied().collect();
        for b in &mut f.blocks {
            for s in &mut b.stmts {
                each_place(s, &mut { put_back });
                // A body that's passed such a pointer works on its target.
                if let Stmt::Assign(p, Rvalue::Ref(q, _)) = s {
                    if p.as_local().is_some_and(|l| in_env.contains(&l)) {
                        if let Some(r) = q.as_local().and_then(|l| carried.get(&l)) {
                            *q = Place::local(*r);
                        }
                    }
                }
            }
            term_places(&mut b.term, &mut { put_back });
        }
        // For the walks below, which look for closures, bodies, cells and
        // environment pointers.
        pay(5 * f.weight());
        let used = used_envs(&f, &back);
        let mut seqs: HashSet<LocalId> = HashSet::new();
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Stmt::Assign(to, Rvalue::MakeFn(_, Operand::Copy(p) | Operand::Move(p), _)) = s {
                let env = p.as_local().and_then(env_of);
                let t = to.as_local().map(|l| m.ty(f.locals[l.ix()].ty));
                if matches!(t, Some(Ty::Seq(..))) {
                    seqs.extend(env);
                }
            }
        }
        // What the bodies that are passed an environment do with it.
        let mut bodies: BTreeMap<LocalId, Vec<FuncId>> = BTreeMap::new();
        let mut lost = Vec::new();
        let mut gets = |b: usize, g: FuncId, o: Option<&Operand>| {
            let Some(Operand::Copy(p)) = o.filter(|_| m.func(g).kind == FuncKind::Body) else {
                return;
            };
            let Some(t) = p.as_local().and_then(env_of) else {
                lost.extend(lends(m, &f, p).then_some(b as u32));
                return;
            };
            let v = bodies.entry(t).or_default();
            if !v.contains(&g) {
                v.push(g);
            }
        };
        for (n, b) in f.blocks.iter().enumerate() {
            for s in &b.stmts {
                if let Stmt::Assign(_, Rvalue::MakeFn(Operand::Const(Const::Func(g), _), e, _)) = s
                {
                    gets(n, *g, Some(e));
                }
            }
            if let Terminator::Call {
                callee: Callee::Func(g) | Callee::Known(g),
                args,
                ..
            } = &b.term
            {
                gets(n, *g, args.first());
            }
        }
        let mut form = Form {
            d: defs(&f),
            bodies: HashMap::new(),
            to: HashMap::new(),
            seqs,
            fixed,
            entries,
            views,
            lost,
            lines,
            outer,
            kept,
            envs: HashMap::new(),
            env_ptrs: HashMap::new(),
            idle_ptrs: HashSet::new(),
            rooms: carried.iter().map(|(p, r)| (*r, *p)).collect(),
            lent_fns: (0..f.locals.len() as u32)
                .map(LocalId)
                .filter(|l| lent_fn(&d, *l))
                .collect(),
            closures: gives::Closures::default(),
            elems: elems(self.m, &f),
            quiet: quiet(&f).into_iter().chain(self.quiet_names(&f)).collect(),
            cells: HashMap::new(),
            edits: HashSet::new(),
            checks: HashMap::new(),
            ends: HashSet::new(),
            runs_of: Default::default(),
            made_of: Default::default(),
            graph: Default::default(),
            f,
        };
        for (b, blk) in form.f.blocks.iter().enumerate() {
            let Terminator::Call {
                callee: Callee::Intrinsic(name, _),
                args,
                ..
            } = &blk.term
            else {
                continue;
            };
            let (begin, check) = match name.as_str() {
                "cell.begin_read" | "cell.begin_edit" => (true, None),
                "cell.end_read" | "cell.end_edit" => (false, None),
                "cell.check_edit" => (false, Some(true)),
                "cell.check_read" => (false, Some(false)),
                _ => continue,
            };
            if name == "cell.begin_edit" {
                form.edits.insert(b as u32);
            }
            let Some(Operand::Copy(p)) = args.first() else {
                continue;
            };
            let Some(l) = p.as_local() else { continue };
            // As it's written now, i.e. after putting the pointers back.
            let made = blk.stmts.iter().rev().find_map(|s| match s {
                Stmt::Assign(p, Rvalue::Ref(q, _)) if p.as_local() == Some(l) => Some(q),
                _ => None,
            });
            match (made, check) {
                (Some(q), Some(all)) => {
                    form.checks.insert(b as u32, (all, q.clone()));
                    continue;
                }
                (Some(q), None) => {
                    form.cells.insert(b as u32, (begin, q.clone()));
                }
                (None, _) => {}
            }
            if !begin {
                form.ends.insert(l);
            }
        }
        // There are three kinds of `envs`. What matters is who gets the environment, not
        // what its pointers would allow: a loop inside a closure gets a `&` for what the
        // closure only reads, next to `&mut` for its own variables.
        // 1. A body of this function (`bodies`): the caps say what it does through each
        //   pointer.
        // 2. Nobody (`used`): the body or closure was inlined, every use has been put
        //   back, and the pointers do nothing.
        // 3. Other code, i.e. that of a closure: its pointers are ordinary borrows.
        for (t, ptrs) in &envs {
            let mut what = vec![Cap::default(); ptrs.len()];
            let Some(gs) = bodies.get(t) else {
                if !used.contains(t) {
                    form.idle_ptrs.extend(ptrs);
                }
                continue;
            };
            for g in gs {
                for (w, c) in what.iter_mut().zip(self.caps(*g).iter()) {
                    w.used |= c.used;
                    w.changed |= c.changed;
                    w.filled |= c.filled;
                    w.lent |= c.lent;
                    w.flows |= c.flows;
                    w.handed |= c.handed;
                }
            }
            let mut v = Vec::new();
            for (p, c) in ptrs.iter().zip(&what) {
                form.env_ptrs.insert(*p, *c);
                v.push((*p, *c));
            }
            form.envs.insert(*t, v);
        }
        for s in form.f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Stmt::Assign(p, Rvalue::Ref(q, _)) = s {
                if let Some(l) = p.as_local().filter(|l| form.env_ptrs.contains_key(l)) {
                    form.to.insert(l, q.clone());
                }
            }
        }
        form.bodies = bodies.into_iter().collect();
        form.closures = self.closures_made_here(&form);
        let form = Rc::new(form);
        self.forms.insert(id, form.clone());
        form
    }

    /// Turns `_1.*.i.*` in a body into a local of its own, which stands for the
    /// captured variable. Returns the ones captured by `&T`.
    fn name_outer(&self, f: &mut Func) -> HashSet<LocalId> {
        let m = self.m;
        let mut fixed = HashSet::new();
        let Some(d) = f.locals.get(1).filter(|_| f.params >= 1) else {
            return fixed;
        };
        let Ty::Ptr(t, _) = m.ty(d.ty) else {
            return fixed;
        };
        let Ty::Tuple(ts) = m.ty(*t) else {
            return fixed;
        };
        if f.kind == FuncKind::Closure && !ts.iter().all(|t| matches!(m.ty(*t), Ty::Ptr(..))) {
            return fixed;
        }
        let base = f.locals.len() as u32;
        pay(f.weight() + ts.len());
        for (i, t) in ts.iter().enumerate() {
            if matches!(m.ty(*t), Ty::Ptr(_, false)) {
                fixed.insert(LocalId(base + i as u32));
            }
        }
        for t in ts {
            let ty = match m.ty(*t) {
                Ty::Ptr(x, _) => *x,
                _ => *t,
            };
            f.locals.push(LocalDecl {
                ty,
                kind: LocalKind::Owner,
                name: None,
            });
        }
        let name = |p: &mut Place| {
            if p.root != Root::Local(LocalId(1)) {
                return;
            }
            if let [Proj::Deref, Proj::Field(i), Proj::Deref, rest @ ..] = &p.proj[..] {
                let rest = rest.to_vec();
                p.root = Root::Local(LocalId(base + i));
                p.proj = rest;
            }
        };
        for b in &mut f.blocks {
            for s in &mut b.stmts {
                each_place(s, &mut { name });
                if let Stmt::Assign(_, r) = s {
                    if let Rvalue::Use(Operand::Copy(p)) = r {
                        if p.root == Root::Local(LocalId(1)) {
                            if let [Proj::Deref, Proj::Field(i)] = p.proj[..] {
                                let mt = !matches!(m.ty(ts[i as usize]), Ty::Ptr(_, false));
                                *r = Rvalue::Ref(Place::local(LocalId(base + i)), mt);
                            }
                        }
                    }
                }
            }
            term_places(&mut b.term, &mut { name });
        }
        fixed
    }

    /// Tracks what happens to the pointer `l` created by a body, and to whatever is
    /// read through it. Returns `None` if it may outlive the call it's passed to, or go
    /// somewhere we can't follow. We follow it into locals of the body that receive it
    /// or a value made with it (a borrow of a part, a view, a tuple), and into results
    /// of calls that can hold it. It may be passed to functions of the program or of C
    /// that don't get any code that could keep it (`Cx::keeps_code`, looking behind
    /// pointers as well), to a method of an interface value if all implementing types
    /// pass that same test, and to a call of a function value. None of these keep an
    /// argument, except in their result.
    ///
    /// Returns `Some(true)` if it's passed to a function value as an argument: that code
    /// may store something of its own in it, like a body that lends it to the body it runs.
    fn short(&mut self, form: &Form, l: LocalId) -> Option<bool> {
        let f = &form.f;
        let mut hot: HashSet<LocalId> = HashSet::from([l]);
        let mut handed = false;
        // The local that receives it, if it's one that we allow.
        let fit = |p: &Place| {
            p.root_local()
                .filter(|r| r.0 != 0 && r.ix() < form.outer && !p.proj.contains(&Proj::Deref))
        };
        loop {
            pay(f.weight());
            let n = hot.len();
            for b in &f.blocks {
                for s in &b.stmts {
                    let Stmt::Assign(p, r) = s else { continue };
                    if p.as_local() == Some(l) && matches!(r, Rvalue::Ref(..)) {
                        continue;
                    }
                    let names = |q: &Place| {
                        q.root_local().is_some_and(|x| hot.contains(&x))
                            || q.proj
                                .iter()
                                .any(|x| matches!(x, Proj::Index(i) if hot.contains(i)))
                    };
                    let reads = flow::rvalue_places(r).into_iter().any(names)
                        || flow::rvalue_operands(r).into_iter().any(|o| match o {
                            Operand::Copy(q) | Operand::Move(q) => names(q),
                            Operand::Const(..) => false,
                        });
                    if !reads {
                        continue;
                    }
                    let t = self.ways(f, p).1;
                    if !self.carries(t) {
                        continue;
                    }
                    let made = matches!(
                        r,
                        Rvalue::MakeFn(..)
                            | Rvalue::MakeDyn(..)
                            | Rvalue::BoxNew(..)
                            | Rvalue::SharedNew(..)
                    );
                    match fit(p) {
                        Some(x) if !made => {
                            hot.insert(x);
                        }
                        _ => return None,
                    }
                }
                let names = |q: &Place| {
                    q.root_local().is_some_and(|x| hot.contains(&x))
                        || q.proj
                            .iter()
                            .any(|x| matches!(x, Proj::Index(i) if hot.contains(i)))
                };
                let Terminator::Call {
                    callee, args, dest, ..
                } = &b.term
                else {
                    if let Terminator::Drop { place, .. } = &b.term {
                        let t = self.ways(f, place).1;
                        if names(place) && self.facts(t).drop_looks {
                            return None;
                        }
                    }
                    for o in flow::term_operands(&b.term) {
                        if let Operand::Copy(q) | Operand::Move(q) = o {
                            let t = self.ways(f, q).1;
                            if names(q) && self.carries(t) {
                                return None;
                            }
                        }
                    }
                    continue;
                };
                let mut at = Vec::new();
                for (i, o) in args.iter().enumerate() {
                    if let Operand::Copy(q) | Operand::Move(q) = o {
                        let t = self.ways(f, q).1;
                        if names(q) && self.carries(t) {
                            at.push(i);
                        }
                    }
                }
                if at.is_empty() {
                    continue;
                }
                // Functions of the program don't keep borrowed arguments, unless
                // they are given unknown code that does (`Cx::keeps_code`). For a
                // method of an interface value, the receiver is the data of each
                // type that implements it.
                let plain = |cx: &mut Self, g: FuncId, recv: Option<(TyId, bool)>| {
                    let kind = cx.m.func(g).kind;
                    matches!(kind, FuncKind::User | FuncKind::Test | FuncKind::Glue)
                        && args.iter().enumerate().all(|(i, o)| match o {
                            Operand::Copy(q) | Operand::Move(q) => match recv {
                                Some((t, under_mut)) if i == 0 => !cx.keeps_code(t, under_mut),
                                _ => {
                                    let t = cx.ways(f, q).1;
                                    !cx.keeps_code(t, false)
                                }
                            },
                            Operand::Const(..) => true,
                        })
                };
                let ok = match callee {
                    Callee::Value => {
                        handed |= at.iter().any(|i| *i > 0);
                        true
                    }
                    Callee::Known(_) if !at.contains(&0) => {
                        handed = true;
                        true
                    }
                    Callee::C(_) => args.iter().all(|o| match o {
                        Operand::Copy(q) | Operand::Move(q) => {
                            let t = self.ways(f, q).1;
                            !self.keeps_code(t, false)
                        }
                        Operand::Const(..) => true,
                    }),
                    Callee::Func(g) => plain(self, *g, None),
                    // We see the whole program, so every implementing type has its vtable here. If
                    // anything is unknown, assume the argument is kept.
                    Callee::Virtual(i, k) => {
                        let m = self.m;
                        let under_mut = !matches!(
                            m.ifaces.get(i.ix()).and_then(|d| d.methods.get(*k as usize)),
                            Some(x) if x.recv != ItemMode::Mut
                        );
                        let impls: Option<Vec<(TyId, FuncId)>> = m
                            .vtables
                            .iter()
                            .filter(|v| v.iface == *i)
                            .map(|v| v.methods.get(*k as usize).map(|g| (v.ty, *g)))
                            .collect();
                        match impls {
                            Some(v) if !v.is_empty() => v
                                .into_iter()
                                .all(|(t, g)| plain(self, g, Some((t, under_mut)))),
                            _ => false,
                        }
                    }
                    Callee::Known(_) | Callee::CValue | Callee::Intrinsic(..) => false,
                };
                if !ok {
                    return None;
                }
                let t = self.ways(f, dest).1;
                if self.carries(t) {
                    hot.insert(fit(dest)?);
                }
            }
            if hot.len() == n {
                return Some(handed);
            }
        }
    }

    /// What a body does to each captured variable.
    fn caps(&mut self, g: FuncId) -> Rc<Vec<Cap>> {
        if let Some(c) = self.caps.get(&g) {
            return c.clone();
        }
        let n = match self.m.func(g).locals.get(1).map(|l| self.m.ty(l.ty)) {
            Some(Ty::Ptr(t, _)) => match self.m.ty(*t) {
                Ty::Tuple(ts) => ts.len(),
                _ => 0,
            },
            _ => 0,
        };
        // Assume the worst in case it ever refers to itself.
        let worst = Cap {
            used: true,
            changed: true,
            filled: true,
            lent: false,
            flows: false,
            handed: false,
        };
        let all = Cap {
            lent: true,
            flows: true,
            handed: true,
            ..worst
        };
        self.caps.insert(g, Rc::new(vec![all; n]));
        let form = self.form(g);
        let f = &form.f;
        let mut out = vec![Cap::default(); n];
        let mut fills_behind = false;
        let at = |p: &Place| {
            p.root_local()
                .and_then(|l| l.ix().checked_sub(form.outer))
                .filter(|i| *i < n)
        };
        pay(f.weight());
        let mut see = |cx: &mut Self, p: &Place, how: Cap| {
            let (w, t) = cx.ways(f, p);
            if how.filled && cx.carries(t) && at(p).is_none() && w.contains(&Way::Mut) {
                fills_behind = true;
            }
            if let Some(i) = at(p) {
                let c = &mut out[i];
                c.used = true;
                if !w.contains(&Way::Read) && !w.contains(&Way::Raw) && !w.contains(&Way::Cell) {
                    c.changed |= how.changed;
                }
                c.filled |= how.filled && cx.carries(t);
                // A borrow through a pointer inside it is a borrow of what it holds.
                let through = w.iter().any(|w| matches!(w, Way::Read | Way::Mut));
                c.lent |= how.lent && !through;
                c.flows |= how.lent && through || how.flows && cx.carries(t);
                // When a value that's read out leads to memory, we can't
                // follow where it goes.
                let opens = cx.opens(t);
                let leads = !opens.kept.is_empty() || opens.cell;
                c.handed |= how.handed || how.lent || how.flows && leads;
            }
        };
        let looks = Cap {
            used: true,
            ..Cap::default()
        };
        let changes = Cap {
            changed: true,
            ..looks
        };
        // A value that's read out.
        let (looks_out, moves_out) = (
            Cap {
                flows: true,
                ..looks
            },
            Cap {
                flows: true,
                ..changes
            },
        );
        // The result of a call holds no borrow without its type saying so, except that
        // function values may hold one; see `set_dest`. The same is true of anything
        // assembled from such values.
        let mut fresh: HashSet<LocalId> = (f.params as u32 + 1..f.locals.len() as u32)
            .map(LocalId)
            .filter(|l| !self.may_hold(f.locals[l.ix()].ty))
            .collect();
        let no_borrow = |cx: &mut Self, r: &Rvalue, fresh: &HashSet<LocalId>| {
            matches!(r, Rvalue::Use(_) | Rvalue::Aggregate(..))
                && flow::rvalue_operands(r).into_iter().all(|o| match o {
                    Operand::Const(..) => true,
                    Operand::Copy(q) | Operand::Move(q) => {
                        let t = cx.ways(f, q).1;
                        !cx.carries(t) || q.as_local().is_some_and(|l| fresh.contains(&l))
                    }
                })
        };
        loop {
            let n = fresh.len();
            for s in f.blocks.iter().flat_map(|b| &b.stmts) {
                if let Stmt::Assign(p, r) = s {
                    if !no_borrow(self, r, &fresh) {
                        p.root_local().map(|l| fresh.remove(&l));
                    }
                    // Someone else may store something in it.
                    if let Rvalue::Ref(q, true) = r {
                        q.root_local().map(|l| fresh.remove(&l));
                    }
                }
            }
            if fresh.len() == n {
                break;
            }
        }
        for b in &f.blocks {
            for s in &b.stmts {
                let Stmt::Assign(p, r) = s else { continue };
                let how = if no_borrow(self, r, &fresh) {
                    changes
                } else {
                    worst
                };
                see(self, p, how);
                if let Rvalue::Ref(q, mt) = r {
                    let l = p.as_local();
                    let how = match l.and_then(|l| form.env_ptrs.get(&l)) {
                        Some(c) => *c,
                        None if l.is_some_and(|l| form.elems.contains_key(&l)) => looks,
                        None if l.is_some_and(|l| form.ends.contains(&l)) => looks,
                        None if *mt => changes,
                        None => looks,
                    };
                    // A pointer of the body's own that only goes to calls that keep nothing isn't
                    // lent beyond those calls. For a pointer in an environment, the caps of the
                    // environment's body decide.
                    let named = |l: &LocalId| {
                        form.env_ptrs.contains_key(l)
                            || form.elems.contains_key(l)
                            || form.ends.contains(l)
                    };
                    let (lent, handed) = match l {
                        Some(l) if named(&l) => (false, false),
                        Some(l) => match self.short(&form, l) {
                            Some(handed) => (false, handed),
                            None => (true, true),
                        },
                        None => (true, true),
                    };
                    let how = Cap {
                        lent: how.lent || lent,
                        handed: how.handed || handed,
                        ..how
                    };
                    if how.used {
                        see(self, q, how);
                    }
                    continue;
                }
                // A refcounted copy and the data of an interface value are both
                // what the place holds.
                let out = matches!(r, Rvalue::Retain(_) | Rvalue::DynData(..));
                for q in flow::rvalue_places(r) {
                    see(self, q, if out { looks_out } else { looks });
                }
                for o in flow::rvalue_operands(r) {
                    match o {
                        Operand::Copy(q) => see(self, q, looks_out),
                        Operand::Move(q) => see(self, q, moves_out),
                        Operand::Const(..) => {}
                    }
                }
            }
            for o in flow::term_operands(&b.term) {
                match o {
                    Operand::Copy(q) => see(self, q, looks_out),
                    Operand::Move(q) => see(self, q, moves_out),
                    Operand::Const(..) => {}
                }
            }
            match &b.term {
                Terminator::Call { dest, .. } => {
                    // A closure returned by a call may be one that came in
                    // as an argument.
                    let t = self.ways(f, dest).1;
                    let holds = self.may_hold(t);
                    see(self, dest, if holds { worst } else { changes });
                }
                Terminator::Drop { place, .. } => see(self, place, changes),
                _ => {}
            }
        }
        if fills_behind {
            for (i, c) in out.iter_mut().enumerate() {
                c.filled |= c.changed && self.carries(f.locals[form.outer + i].ty);
            }
        }
        let out = Rc::new(out);
        self.caps.insert(g, out.clone());
        out
    }
}

/// Pointers of a function that always lead to the same local.
struct Back<'a> {
    d: &'a [Def],
    carried: &'a HashMap<LocalId, LocalId>,
    envs: &'a HashMap<LocalId, Vec<LocalId>>,
}

impl Back<'_> {
    fn made(&self, l: LocalId) -> Option<&Rvalue> {
        match &self.d[l.ix()] {
            Def::One(r) => Some(r),
            _ => None,
        }
    }

    /// The environment that the pointer `l` leads to, if it's one.
    fn env_of(&self, mut l: LocalId) -> Option<LocalId> {
        for _ in 0..=self.d.len() {
            match self.made(l)? {
                Rvalue::Ref(p, _) => {
                    return p.as_local().filter(|t| self.envs.contains_key(t));
                }
                Rvalue::Use(Operand::Copy(p)) => l = p.as_local()?,
                _ => return None,
            }
        }
        None
    }

    /// Rewrites `p` to name what it reaches through such pointers directly.
    fn place(&self, p: &mut Place, depth: u32) {
        while let Root::Local(l) = p.root {
            let (to, rest) = match &p.proj[..] {
                [Proj::Deref, rest @ ..] => {
                    if let Some(r) = self.carried.get(&l) {
                        (Place::local(*r), rest)
                    } else if let Some(t) = self.env_of(l) {
                        (Place::local(t), rest)
                    } else {
                        return;
                    }
                }
                [Proj::Field(i), Proj::Deref, rest @ ..] => {
                    let Some(ptr) = self.envs.get(&l).and_then(|v| v.get(*i as usize)) else {
                        return;
                    };
                    let Some(Rvalue::Ref(q, _)) = self.made(*ptr) else {
                        return;
                    };
                    let mut q = q.clone();
                    if (depth as usize) < self.d.len() {
                        self.place(&mut q, depth + 1);
                    }
                    if !q.proj.iter().all(|x| matches!(x, Proj::Field(_))) {
                        return;
                    }
                    (q, rest)
                }
                _ => return,
            };
            let rest = rest.to_vec();
            *p = to;
            p.proj.extend(rest);
        }
    }
}

impl Cx<'_> {
    /// Names of views with `mut` fields through which nothing is changed. With `fix w =
    /// v`, both may well just be reading.
    fn quiet_names(&mut self, f: &Func) -> HashSet<LocalId> {
        let mut out = HashSet::new();
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Stmt::Assign(p, Rvalue::Use(Operand::Copy(_))) = s {
                let l = p.as_local().filter(|l| l.ix() > f.params);
                out.extend(l.filter(|l| f.locals[l.ix()].name.is_some()));
            }
        }
        out.retain(|l| !self.mut_paths(f.locals[l.ix()].ty).is_empty());
        if out.is_empty() {
            return out;
        }
        let names = out.clone();
        // A name for another name.
        let mut again = Vec::new();
        let mut gone = |p: &Place| {
            p.root_local().map(|l| out.remove(&l));
        };
        let mut given = |o: &Operand, gone: &mut dyn FnMut(&Place)| match o {
            Operand::Copy(p) if !self.carries(self.ways(f, p).1) => {}
            Operand::Copy(p) | Operand::Move(p) => gone(p),
            Operand::Const(..) => {}
        };
        for b in &f.blocks {
            for s in &b.stmts {
                let Stmt::Assign(p, r) = s else { continue };
                if p.as_local().is_none() || !matches!(r, Rvalue::Use(Operand::Copy(_))) {
                    gone(p);
                }
                if let Rvalue::Ref(q, true) = r {
                    gone(q);
                }
                if let (Some(l), Rvalue::Use(Operand::Copy(q))) = (p.as_local(), r) {
                    if names.contains(&l) {
                        again.extend(q.root_local().map(|q| (l, q)));
                        continue;
                    }
                }
                for o in flow::rvalue_operands(r) {
                    given(o, &mut gone);
                }
            }
            match &b.term {
                Terminator::Call { dest, .. } => gone(dest),
                Terminator::Drop { place, .. } => gone(place),
                _ => {}
            }
            for o in flow::term_operands(&b.term) {
                given(o, &mut gone);
            }
        }
        while again.iter().any(|(l, q)| !out.contains(l) && out.remove(q)) {
            pay(again.len() / 2);
        }
        out
    }
}

/// The `&mut`s through which nothing is changed. Names bound by a pattern in a
/// `match own` are among them, even if they stand for something behind a `&`.
fn quiet(f: &Func) -> HashSet<LocalId> {
    let mut out = HashSet::new();
    for s in f.blocks.iter().flat_map(|b| &b.stmts) {
        if let Stmt::Assign(p, Rvalue::Ref(_, true)) = s {
            out.extend(p.as_local().filter(|l| l.ix() > f.params));
        }
    }
    let mut change = |p: &Place| {
        p.root_local().map(|l| out.remove(&l));
    };
    let used = |o: &Operand, change: &mut dyn FnMut(&Place)| match o {
        Operand::Copy(p) if !p.proj.is_empty() => {}
        Operand::Copy(p) | Operand::Move(p) => change(p),
        Operand::Const(..) => {}
    };
    for b in &f.blocks {
        for s in &b.stmts {
            let Stmt::Assign(p, r) = s else { continue };
            if p.as_local().is_none() || !matches!(r, Rvalue::Ref(_, true)) {
                change(p);
            }
            if let Rvalue::Ref(q, true) = r {
                change(q);
            }
            for o in flow::rvalue_operands(r) {
                used(o, &mut change);
            }
        }
        match &b.term {
            Terminator::Call { dest, .. } => change(dest),
            Terminator::Drop { place, .. } => change(place),
            _ => {}
        }
        for o in flow::term_operands(&b.term) {
            used(o, &mut change);
        }
    }
    out
}

/// Pointers to an entire array (`&a`, `&mut a`) that only get turned into the
/// address of its first element, and whether that address goes into a list header.
fn elems(m: &Module, f: &Func) -> HashMap<LocalId, bool> {
    let mut ptrs: HashSet<LocalId> = HashSet::new();
    let mut raw: HashMap<LocalId, LocalId> = HashMap::new();
    let mut heads: HashSet<LocalId> = HashSet::new();
    for b in &f.blocks {
        for s in &b.stmts {
            let Stmt::Assign(p, r) = s else { continue };
            match r {
                Rvalue::Ref(_, true) => ptrs.extend(p.as_local()),
                Rvalue::Ref(_, false) => ptrs.extend(p.as_local().filter(|l| {
                    matches!(m.ty(f.locals[l.ix()].ty), Ty::Ptr(t, _)
                        if matches!(m.ty(*t), Ty::Array(..)))
                })),
                Rvalue::Cast(Operand::Copy(q), _) => {
                    if let (Some(p), Some(q)) = (p.as_local(), q.as_local()) {
                        raw.insert(p, q);
                    }
                }
                Rvalue::Aggregate(AggKind::Coll, os) => {
                    for o in os {
                        if let Operand::Copy(q) = o {
                            heads.extend(q.as_local());
                        }
                    }
                }
                _ => {}
            }
        }
    }
    let mut out = HashMap::new();
    for (r, p) in raw {
        if ptrs.contains(&p) {
            *out.entry(p).or_insert(false) |= heads.contains(&r);
        }
    }
    // Drop those that are used for anything else.
    for b in &f.blocks {
        for s in &b.stmts {
            let Stmt::Assign(_, r) = s else { continue };
            if matches!(r, Rvalue::Cast(..)) {
                continue;
            }
            for p in flow::rvalue_places(r) {
                p.root_local().map(|l| out.remove(&l));
            }
            for o in flow::rvalue_operands(r) {
                if let Operand::Copy(p) | Operand::Move(p) = o {
                    p.root_local().map(|l| out.remove(&l));
                }
            }
        }
        for o in flow::term_operands(&b.term) {
            if let Operand::Copy(p) | Operand::Move(p) = o {
                p.root_local().map(|l| out.remove(&l));
            }
        }
    }
    out
}

// ---- loans

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Read,
    Mut,
    /// A bitwise copy of a value owned by something else. Valid until the
    /// owner is dropped.
    Bytes,
}

struct Loan {
    place: Place,
    ways: Vec<Way>,
    ty: TyId,
    kind: Kind,
    /// The address of the place stays the same whatever happens to the
    /// values on the way to it.
    still: bool,
    /// The borrow only begins when the pointer is first used. Until then it's an
    /// argument waiting for the others to be evaluated.
    waits: bool,
    /// For an array behind a list header: the loan to use when the
    /// header is lent mutably.
    twin: Option<u32>,
    /// For each `Cell` on the way, the block whose call started the
    /// borrow of its contents.
    guards: Vec<Option<u32>>,
    /// Held by a task of a group, which may use the place at any time from here on.
    apart: bool,
    at: (u32, u32),
}

/// What a step does with a place.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Acc {
    Look,
    Lend,
    LendMut,
    Write,
    Move,
    Drop,
}

/// A value that a step takes, or a place it looks at.
struct Op {
    place: Place,
    ways: Vec<Way>,
    acc: Acc,
    /// The loans it creates.
    new: Vec<u32>,
    /// If a local isn't used again, copying it hands on what its `&mut`s lead to. That
    /// creates no loan, but it's not allowed while those places are lent through the
    /// old local, since nothing looks there any more.
    on: Vec<(Place, Vec<Way>)>,
    /// Whatever the place holds goes into the result.
    flows: bool,
    /// The type of the value.
    ty: TyId,
    raw: bool,
}

/// A statement or terminator.
#[derive(Default)]
struct Step {
    ops: Vec<Op>,
    dest: Option<Place>,
    dest_ways: Vec<Way>,
    dest_ty: Option<TyId>,
    /// The result is a bitwise copy and holds whatever the original needs.
    bytes: bool,
    /// Call results only hold what their type can.
    call: bool,
    /// Calls a function value whose body we don't analyse here. It may move whatever it
    /// reaches into whatever it can change.
    fn_value: bool,
    /// Whether the result's type can hold a borrow at all.
    holds: bool,
    drops: Option<(Place, Vec<Way>, bool)>,
    ends: Option<LocalId>,
    ret: bool,
    /// Arguments that don't go into the result still exist during the call.
    term: bool,
    raw_head: bool,
    /// The result refers to memory of what it was made from.
    view: bool,
    /// Creates an `own fc` or an owned interface value. Nothing that goes into those
    /// may hold a borrow, no matter what its type says.
    keeps: bool,
    /// Creates a function or interface value. What goes into it is what that value
    /// borrows (`Flow::fn_loans`).
    makes_fn: bool,
    /// A call to something we don't check for keeping its arguments. It may store them
    /// wherever its arguments lead (`hold.rs`).
    open: bool,
    /// Passes a task to a group (`Func::grouped`).
    grouped: bool,
    /// Passes a function value to another task or thread (`Module::sends`).
    sends: bool,
    /// Creates a `shared`, i.e. fills memory for the first time that will have other
    /// owners too (`Flow::made_for_others`).
    shares: bool,
}

/// A small sorted set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct Set(Vec<u32>);

impl Set {
    fn add(&mut self, x: u32) -> bool {
        if self.0.last().is_none_or(|y| *y < x) {
            self.0.push(x);
            return true;
        }
        match self.0.binary_search(&x) {
            Ok(_) => false,
            Err(i) => {
                pay((self.0.len() - i) / 64);
                self.0.insert(i, x);
                true
            }
        }
    }
    fn has(&self, x: u32) -> bool {
        self.0.binary_search(&x).is_ok()
    }
    fn join(&mut self, o: &Set) -> bool {
        if o.0.is_empty() {
            return false;
        }
        if self.0.is_empty() {
            self.0.clone_from(&o.0);
            return true;
        }
        pay((self.0.len() + o.0.len()) / 8);
        let mut new: Vec<u32> = Vec::new();
        let mut i = 0;
        for x in &o.0 {
            while self.0.get(i).is_some_and(|y| y < x) {
                i += 1;
            }
            if self.0.get(i) != Some(x) {
                new.push(*x);
            }
        }
        if new.is_empty() {
            return false;
        }
        // Shift the old ones up, starting from the end.
        let (mut i, mut k) = (self.0.len(), self.0.len() + new.len());
        self.0.resize(k, 0);
        while let Some(&x) = new.last() {
            k -= 1;
            if i > 0 && self.0[i - 1] > x {
                i -= 1;
                self.0[k] = self.0[i];
            } else {
                self.0[k] = x;
                new.pop();
            }
        }
        true
    }
}

/// A bit set of item numbers whose copies share memory until one of them changes.
/// The set grows along a long function, so copying it into every block, or
/// comparing it element by element at every join, would be quadratic in the
/// function's length. That's why the bits are split into pages, and a change only
/// copies one page. Where many paths meet, like at the cleanup following every
/// panic of a long function, `join` skips the pages it has already taken in.
/// `flow::State` works the same way.
#[derive(Clone, Debug, Default)]
struct Shared {
    pages: Rc<Vec<Rc<Vec<u64>>>>,
    /// For each page, the page of another set that `join` merged into it last. Reset
    /// when our page changes in any other way. We hold a reference to that page, so its
    /// address can't be reused.
    took: Rc<Vec<Option<Rc<Vec<u64>>>>>,
}

/// Words in a page of `Shared`.
const PAGE: usize = 16;

impl PartialEq for Shared {
    fn eq(&self, o: &Shared) -> bool {
        if Rc::ptr_eq(&self.pages, &o.pages) {
            return true;
        }
        let n = self.pages.len().max(o.pages.len());
        (0..n).all(|i| match (self.pages.get(i), o.pages.get(i)) {
            (Some(x), Some(y)) => Rc::ptr_eq(x, y) || x == y,
            (Some(x), None) | (None, Some(x)) => x.iter().all(|w| *w == 0),
            (None, None) => true,
        })
    }
}

impl Shared {
    fn has(&self, x: u32) -> bool {
        let w = x as usize / 64;
        self.pages
            .get(w / PAGE)
            .is_some_and(|p| p[w % PAGE] >> (x % 64) & 1 == 1)
    }
    /// All numbers in ascending order.
    fn ids(&self) -> Vec<u32> {
        pay(1 + self.pages.len() * PAGE / 16);
        let mut out = Vec::new();
        for (i, p) in self.pages.iter().enumerate() {
            for (j, w) in p.iter().enumerate() {
                let mut w = *w;
                while w != 0 {
                    out.push(((i * PAGE + j) * 64) as u32 + w.trailing_zeros());
                    w &= w - 1;
                }
            }
        }
        out
    }
    /// Page `i` for writing, copied first if it's shared.
    fn page_mut(&mut self, i: usize) -> &mut Vec<u64> {
        if Rc::strong_count(&self.pages) > 1 {
            pay(1 + self.pages.len() / 16);
        }
        let pages = Rc::make_mut(&mut self.pages);
        if pages.len() <= i {
            pages.resize_with(i + 1, || Rc::new(vec![0; PAGE]));
        }
        let took = Rc::make_mut(&mut self.took);
        if took.len() < pages.len() {
            took.resize(pages.len(), None);
        }
        took[i] = None;
        if Rc::strong_count(&pages[i]) > 1 {
            pay(1 + PAGE / 16);
        }
        Rc::make_mut(&mut pages[i])
    }
    fn add(&mut self, x: u32) {
        if !self.has(x) {
            let w = x as usize / 64;
            self.page_mut(w / PAGE)[w % PAGE] |= 1 << (x % 64);
        }
    }
    fn remove(&mut self, x: u32) {
        if self.has(x) {
            let w = x as usize / 64;
            self.page_mut(w / PAGE)[w % PAGE] &= !(1 << (x % 64));
        }
    }
    fn retain(&mut self, keep: impl Fn(&u32) -> bool) {
        for x in self.ids() {
            if !keep(&x) {
                self.remove(x);
            }
        }
    }
    fn join(&mut self, o: &Shared) -> bool {
        if Rc::ptr_eq(&self.pages, &o.pages) {
            return false;
        }
        pay(1 + (self.pages.len() + o.pages.len()) / 16);
        if self.pages.is_empty() {
            let any = o.pages.iter().any(|p| p.iter().any(|w| *w != 0));
            if any {
                *self = o.clone();
            }
            return any;
        }
        let mut new = false;
        for (i, y) in o.pages.iter().enumerate() {
            let x = self.pages.get(i);
            let took = self.took.get(i).and_then(|t| t.as_ref());
            if x.is_some_and(|x| Rc::ptr_eq(x, y)) || took.is_some_and(|t| Rc::ptr_eq(t, y)) {
                continue;
            }
            pay(1 + PAGE / 16);
            let grows = match x {
                Some(x) => x.iter().zip(y.iter()).any(|(a, b)| b & !a != 0),
                None => y.iter().any(|w| *w != 0),
            };
            if grows {
                new = true;
                for (a, b) in self.page_mut(i).iter_mut().zip(y.iter()) {
                    *a |= b;
                }
            }
            let took = Rc::make_mut(&mut self.took);
            if took.len() <= i {
                took.resize(i + 1, None);
            }
            took[i] = Some(y.clone());
        }
        new
    }
}

/// Which local holds what at some point, and which loans have begun.
#[derive(Clone, Default, PartialEq)]
struct State {
    held: BTreeMap<u32, Set>,
    begun: Set,
    /// Borrows of the contents of cells that haven't ended yet.
    cells: Vec<u32>,
    /// What `parts.rs` can't assume any longer.
    unsure: Shared,
    /// The sequences that have been walked, identified by their environment, or by the
    /// parameter or captured variable they're in.
    walked: Set,
}

impl State {
    /// The amount of data a copy has to duplicate.
    fn size(&self) -> usize {
        let held: usize = self.held.values().map(|s| 2 + s.0.len() / 8).sum();
        // `unsure` is shared, not copied.
        1 + held + (self.begun.0.len() + self.cells.len()) / 8
    }
    /// Copies it and pays for that.
    fn copy(&self) -> State {
        pay(self.size());
        self.clone()
    }
}

/// The set of locals used later, out of the `n` we track. Most locals only
/// live for a few statements, so this is a sorted list for as long as that's
/// smaller than a bitmap of `n` bits. A long function has many such locals,
/// and a full bitmap for every block and after every statement would be
/// quadratic in its length.
#[derive(Clone)]
struct Bits {
    n: usize,
    few: Vec<u32>,
    all: Option<Vec<u64>>,
}

impl Bits {
    fn new(n: usize) -> Self {
        Bits {
            n,
            few: Vec::new(),
            all: None,
        }
    }
    /// Amount of data to copy, in words.
    fn size(&self) -> usize {
        self.all.as_ref().map_or(self.few.len() / 2, Vec::len)
    }
    fn has(&self, i: usize) -> bool {
        match &self.all {
            Some(a) => a[i / 64] & (1 << (i % 64)) != 0,
            None => self.few.binary_search(&(i as u32)).is_ok(),
        }
    }
    fn set(&mut self, i: usize) {
        if let Some(a) = &mut self.all {
            a[i / 64] |= 1 << (i % 64);
            return;
        }
        if let Err(k) = self.few.binary_search(&(i as u32)) {
            pay((self.few.len() - k) / 64);
            self.few.insert(k, i as u32);
            self.fit();
        }
    }
    fn clear(&mut self, i: usize) {
        match &mut self.all {
            Some(a) => a[i / 64] &= !(1 << (i % 64)),
            None => {
                if let Ok(k) = self.few.binary_search(&(i as u32)) {
                    pay((self.few.len() - k) / 64);
                    self.few.remove(k);
                }
            }
        }
    }
    /// Switches to a bitmap once the list would be larger.
    fn fit(&mut self) {
        if self.all.is_none() && self.few.len() * 32 > self.n.div_ceil(64) * 64 {
            pay(self.n / 64);
            let mut a = vec![0u64; self.n.div_ceil(64)];
            for &i in &self.few {
                a[i as usize / 64] |= 1 << (i % 64);
            }
            self.few = Vec::new();
            self.all = Some(a);
        }
    }
    fn join(&mut self, o: &Bits) -> bool {
        pay(1 + (self.size() + o.size()) / 8);
        match (&mut self.all, &o.all) {
            (None, None) => {
                let mut grew = false;
                let mut out = Vec::with_capacity(self.few.len() + o.few.len());
                let (mut i, mut k) = (0, 0);
                while i < self.few.len() || k < o.few.len() {
                    let (a, b) = (self.few.get(i), o.few.get(k));
                    match (a, b) {
                        (Some(x), Some(y)) if x == y => {
                            out.push(*x);
                            i += 1;
                            k += 1;
                        }
                        (Some(x), Some(y)) if x < y => {
                            out.push(*x);
                            i += 1;
                        }
                        (Some(x), None) => {
                            out.push(*x);
                            i += 1;
                        }
                        (_, Some(y)) => {
                            grew = true;
                            out.push(*y);
                            k += 1;
                        }
                        (None, None) => break,
                    }
                }
                self.few = out;
                self.fit();
                grew
            }
            (Some(a), None) => {
                let mut grew = false;
                for &i in &o.few {
                    let (w, b) = (i as usize / 64, 1u64 << (i % 64));
                    grew |= a[w] & b == 0;
                    a[w] |= b;
                }
                grew
            }
            (_, Some(oa)) => {
                if self.all.is_none() {
                    let few = std::mem::take(&mut self.few);
                    let mut a = vec![0u64; self.n.div_ceil(64)];
                    for i in few {
                        a[i as usize / 64] |= 1 << (i % 64);
                    }
                    self.all = Some(a);
                }
                let mut grew = false;
                if let Some(a) = &mut self.all {
                    for (x, y) in a.iter_mut().zip(oa) {
                        grew |= *y & !*x != 0;
                        *x |= y;
                    }
                }
                grew
            }
        }
    }
}

/// A parameter's loan: stands for everything the caller lent through it.
const PARAM: u32 = 1 << 30;

struct Flow<'c, 'm> {
    cx: &'c mut Cx<'m>,
    form: &'c Form,
    f: &'c Func,
    loans: Vec<Loan>,
    /// Loans of places in each local or global.
    by_root: HashMap<u32, Vec<u32>>,
    /// Loans created by `tamed`.
    read_of: HashMap<u32, u32>,
    /// Loans created by `behind`.
    behind_of: HashMap<u32, Vec<u32>>,
    /// Loans that went into a function or interface value when it was
    /// created, or that one returned by a call may hold. In other words,
    /// what closures borrow.
    fn_loans: Set,
    /// Whether a loan is `Loan::apart`.
    apart: bool,
    /// For each loan of `tamed` and `behind`, the one it was made from.
    from: HashMap<u32, u32>,
    /// Locals containing a `shared` with a `Cell` inside, with those types (`None` if
    /// unknown). Computed once per function.
    shared_locals: Option<SharedLocals>,
    parts: parts::Parts,
    steps: Vec<Vec<Step>>,
    /// Index of each local that may hold something.
    num: Vec<Option<u32>>,
    tracked: Vec<LocalId>,
    live_in: Vec<Bits>,
    /// Values that mustn't be created at all, no matter how they're used.
    never: Vec<((u32, u32), String)>,
    id: FuncId,
    sum: Sum,
}

impl Cx<'_> {
    /// Analyses a function, after the bodies inside it.
    fn sum(&mut self, id: FuncId) -> Rc<Sum> {
        if let Some(s) = self.sums.get(&id) {
            return s.clone();
        }
        self.sums.insert(id, Rc::default());
        let form = self.form(id);
        let s = Rc::new(Flow::run(self, id, &form));
        self.sums.insert(id, s.clone());
        s
    }
}

impl<'c, 'm> Flow<'c, 'm> {
    fn run(cx: &'c mut Cx<'m>, id: FuncId, form: &'c Form) -> Sum {
        let f = &form.f;
        pay(2 * f.weight());
        let mut num = vec![None; f.locals.len()];
        let mut tracked = Vec::new();
        for (i, l) in f.locals.iter().enumerate() {
            let facts = cx.facts(l.ty);
            let raw = matches!(cx.m.ty(l.ty), Ty::Raw(_));
            let view = form.views.contains(&LocalId(i as u32));
            // `holds` also covers a `Deque<V>`, whose elements are in raw memory. If
            // there's a `Cell` behind a library's `*T` (a `Deque` of cells), a call may
            // store something in it.
            let cell = facts.owned && cx.has_cell(l.ty);
            if facts.refs
                || facts.any
                || raw
                || view
                || cell
                || (facts.owned && l.kind == LocalKind::Plain)
                || cx.holds(l.ty)
            {
                num[i] = Some(tracked.len() as u32);
                tracked.push(LocalId(i as u32));
            }
        }
        let mut s = Flow {
            cx,
            form,
            f,
            loans: Vec::new(),
            by_root: HashMap::new(),
            read_of: HashMap::new(),
            from: HashMap::new(),
            behind_of: HashMap::new(),
            fn_loans: Set::default(),
            apart: false,
            shared_locals: None,
            parts: parts::Parts::default(),
            steps: Vec::new(),
            num,
            tracked,
            live_in: Vec::new(),
            never: Vec::new(),
            id,
            sum: Sum::default(),
        };
        for b in &form.lost {
            let m = "gives a body an environment that cannot be followed";
            s.error(
                (*b, f.blocks[*b as usize].stmts.len() as u32),
                m.into(),
                u32::MAX,
            );
        }
        s.make_parts();
        if s.tracked.is_empty() && !s.has_parts() {
            return s.sum;
        }
        s.live();
        s.make_steps();
        s.empties();
        for (at, m) in std::mem::take(&mut s.never) {
            s.error(at, m, u32::MAX);
        }
        // A `Seq` that's passed in can be walked twice without there being any loan.
        let given = (1..=f.params).chain(form.outer..f.locals.len());
        let seqs = !form.seqs.is_empty() || given.into_iter().any(|i| s.cx.has_seq(f.locals[i].ty));
        if s.loans.is_empty() && !s.hands_on() && !s.has_parts() && !seqs {
            for b in 0..f.blocks.len() {
                for i in 0..s.steps[b].len() {
                    let st = std::mem::take(&mut s.steps[b][i]);
                    let at = (b as u32, i as u32);
                    for op in &st.ops {
                        s.through_read(at, op.acc, &op.place, &op.ways);
                    }
                    if let Some(p) = &st.dest {
                        s.through_read(at, Acc::Write, p, &st.dest_ways);
                    }
                }
            }
            return s.sum;
        }
        let ins = s.fix();
        for (b, st) in ins.into_iter().enumerate() {
            if let Some(st) = st {
                s.look(b, st);
            }
        }
        s.sum.needs = s.make_needs();
        s.sum
    }

    /// Rejects lending a value that may be gone. Only bodies may be passed a place
    /// that's empty, which they then have to fill.
    fn empties(&mut self) {
        let f = self.f;
        let lends = |s: &Stmt| match s {
            Stmt::Assign(p, Rvalue::Ref(q, _)) => {
                let to_body = p
                    .as_local()
                    .is_some_and(|l| self.form.env_ptrs.contains_key(&l));
                let q = q.as_local()?;
                (!to_body && f.locals[q.ix()].kind == LocalKind::Owner && q.ix() < self.form.outer)
                    .then_some(q)
            }
            _ => None,
        };
        // We only need to know about owners that are lent.
        let mut lent = vec![false; f.locals.len()];
        pay(1 + f.weight() / 4);
        for l in f.blocks.iter().flat_map(|b| &b.stmts).filter_map(lends) {
            lent[l.ix()] = true;
        }
        if !lent.contains(&true) {
            return;
        }
        let slots = flow::Slots::some(f.locals.len(), |l| lent[l.ix()]);
        let mut bad = Vec::new();
        for (b, st) in flow::analyze_some(f, &slots).into_iter().enumerate() {
            let Some(mut st) = st else { continue };
            pay(1 + f.blocks[b].stmts.len() / 4);
            for (i, s) in f.blocks[b].stmts.iter().enumerate() {
                // `slots` has every local that's lent. If one were missing, that would be a bug
                // here, and we treat it as gone (so it's rejected).
                let gone = |l: &LocalId| slots.of(*l).is_none_or(|x| st[x] != flow::INIT);
                if let Some(l) = lends(s).filter(gone) {
                    bad.push(((b as u32, i as u32), l));
                }
                flow::stmt_effect_in(s, &mut st, &slots);
            }
        }
        for (at, l) in bad {
            let m = format!("lends {}, which may be gone", self.local_name(l));
            self.error(at, m, u32::MAX);
        }
    }

    /// Whether the function works on variables of another one and may run again
    /// while those still exist.
    fn body(&self) -> bool {
        matches!(self.f.kind, FuncKind::Body | FuncKind::Closure)
    }

    // ---- last uses

    /// Reports the local that an operand or place uses when it's only read.
    fn uses(&self, p: &Place, out: &mut impl FnMut(usize)) {
        if let Root::Local(l) = p.root {
            if let Some(n) = self.num[l.ix()] {
                out(n as usize);
            }
        }
    }

    /// Updates `live`, going backwards over a statement.
    fn back_stmt(&mut self, s: &Stmt, live: &mut Bits) {
        match s {
            Stmt::Assign(p, r) => {
                if self.idle(p, r, live) {
                    return;
                }
                self.back_def(p, live);
                for q in flow::rvalue_places(r) {
                    self.uses(q, &mut |n| live.set(n));
                }
                for o in flow::rvalue_operands(r) {
                    if let Operand::Copy(q) | Operand::Move(q) = o {
                        self.uses(q, &mut |n| live.set(n));
                    }
                }
            }
            Stmt::Forget(_) | Stmt::Init(_) | Stmt::Line(..) | Stmt::Tidy(_) => {}
        }
    }

    /// Whether a statement merely passes on a borrow that nobody uses.
    fn idle(&self, p: &Place, r: &Rvalue, live: &Bits) -> bool {
        let Some(n) = p.as_local().and_then(|l| self.num[l.ix()]) else {
            return false;
        };
        let direct = |p: &Place| !p.proj.contains(&Proj::Deref);
        !live.has(n as usize)
            && match r {
                Rvalue::Ref(q, _) => direct(q),
                Rvalue::Use(_)
                | Rvalue::Aggregate(..)
                | Rvalue::MakeFn(..)
                | Rvalue::MakeDyn(..)
                | Rvalue::Cast(..) => flow::rvalue_operands(r).iter().all(|o| match o {
                    Operand::Copy(q) => direct(q),
                    Operand::Move(_) => false,
                    Operand::Const(..) => true,
                }),
                _ => false,
            }
    }

    fn back_def(&self, p: &Place, live: &mut Bits) {
        if let Some(l) = p.as_local() {
            if let Some(n) = self.num[l.ix()] {
                live.clear(n as usize);
            }
        } else if p.proj.contains(&Proj::Deref) {
            self.uses(p, &mut |n| live.set(n));
        }
    }

    /// Locals used after the terminator of block `b`.
    fn after_term(&self, b: usize) -> Bits {
        let mut live = Bits::new(self.tracked.len());
        let t = &self.f.blocks[b].term;
        for (to, unwind) in edges(t) {
            pay(1 + self.live_in[to.ix()].size() / 16);
            let mut l = self.live_in[to.ix()].clone();
            if let (Terminator::Call { dest, .. }, false) = (t, unwind) {
                self.back_def(dest, &mut l);
            }
            live.join(&l);
        }
        if matches!(t, Terminator::Return) && self.body() {
            // The body may run again.
            live.join(&self.live_in[0]);
            for n in self.num[self.form.outer..].iter().flatten() {
                live.set(*n as usize);
            }
        }
        live
    }

    fn back_term(&mut self, b: usize, live: &mut Bits) {
        let f = self.f;
        let t = &f.blocks[b].term;
        for o in flow::term_operands(t) {
            if let Operand::Copy(q) | Operand::Move(q) = o {
                self.uses(q, &mut |n| live.set(n));
            }
        }
        match t {
            Terminator::Return => {
                if let Some(n) = self.num[0] {
                    live.set(n as usize);
                }
            }
            Terminator::Drop { place, .. } => {
                let (_, t) = self.cx.ways(f, place);
                let view = place
                    .as_local()
                    .is_some_and(|l| self.form.views.contains(&l));
                if view || self.cx.facts(t).drop_looks || place.proj.contains(&Proj::Deref) {
                    self.uses(place, &mut |n| live.set(n));
                }
            }
            _ => {}
        }
    }

    fn live(&mut self) {
        let f = self.f;
        let n = f.blocks.len();
        pay(n);
        self.live_in = vec![Bits::new(self.tracked.len()); n];
        let mut order = crate::range::order(n, |b| edges(&f.blocks[b].term));
        order.reverse();
        loop {
            let mut grew = false;
            for &b in &order {
                pay(1 + f.blocks[b].stmts.len() / 2);
                let mut live = self.after_term(b);
                self.back_term(b, &mut live);
                for s in f.blocks[b].stmts.iter().rev() {
                    self.back_stmt(s, &mut live);
                }
                grew |= self.live_in[b].join(&live);
            }
            if !grew {
                return;
            }
        }
    }

    /// Locals used after each statement of block `b`, and after its terminator.
    fn lives(&mut self, b: usize) -> Vec<Bits> {
        let f = self.f;
        let n = f.blocks[b].stmts.len();
        pay(1 + n);
        let mut live = self.after_term(b);
        let mut out = vec![live.clone()];
        self.back_term(b, &mut live);
        for s in f.blocks[b].stmts.iter().rev() {
            pay(live.size() / 16);
            out.push(live.clone());
            self.back_stmt(s, &mut live);
        }
        out.reverse();
        out
    }

    // ---- steps

    fn loan(&mut self, place: Place, kind: Kind, at: (u32, u32)) -> Option<u32> {
        let (ways, ty) = self.cx.ways(self.f, &place);
        let cell = ways.iter().rposition(|w| *w == Way::Cell);
        let shut = ways.iter().rposition(|w| matches!(w, Way::Read | Way::Raw));
        if shut > cell {
            // Whoever lent the pointer keeps what's behind it alive, and
            // nobody can change it.
            return None;
        }
        let still = ways
            .iter()
            .all(|w| matches!(w, Way::In | Way::Mut | Way::Read))
            && !place.proj.iter().any(|p| matches!(p, Proj::Variant(_)));
        pay(8);
        let id = self.loans.len() as u32;
        self.by_root.entry(key(place.root)).or_default().push(id);
        self.loans.push(Loan {
            place,
            ways,
            ty,
            kind,
            still,
            waits: false,
            twin: None,
            guards: Vec::new(),
            apart: false,
            at,
        });
        Some(id)
    }

    fn op(&mut self, p: &Place, acc: Acc, flows: bool) -> Op {
        let (ways, ty) = self.cx.ways(self.f, p);
        Op {
            place: p.clone(),
            raw: ways.contains(&Way::Raw),
            ways,
            acc,
            new: Vec::new(),
            on: Vec::new(),
            flows,
            ty,
        }
    }

    /// An operand. `after` has the locals used later, and `twice` means that this step
    /// uses the local once more.
    fn operand(&mut self, o: &Operand, at: (u32, u32), after: &Bits, twice: bool) -> Option<Op> {
        let (p, moves) = match o {
            Operand::Copy(p) => (p, false),
            Operand::Move(p) => (p, true),
            Operand::Const(..) => return None,
        };
        let mut op = self.op(p, if moves { Acc::Move } else { Acc::Look }, false);
        let facts = self.cx.facts(op.ty);
        let raw = matches!(self.cx.m.ty(op.ty), Ty::Raw(_));
        op.flows = (facts.refs || facts.any || facts.owned || raw) && !op.raw;
        if moves || !op.flows {
            return Some(op);
        }
        if facts.owned {
            let own_bytes = matches!(p.root, Root::Local(l)
                if self.f.locals[l.ix()].kind == LocalKind::Plain)
                && op.ways.iter().all(|w| *w == Way::In);
            op.acc = Acc::Lend;
            if facts.cell && !op.raw {
                let m = format!(
                    "copies {}, whose `Cell` can be changed in both",
                    self.place_name(p)
                );
                self.never.push((at, m));
            }
            if !own_bytes {
                op.new.extend(self.loan(p.clone(), Kind::Bytes, at));
            }
        }
        if facts.refs {
            let again = match p.root {
                Root::Local(l) => {
                    twice
                        || !p.proj.is_empty()
                        || self.num[l.ix()].is_none_or(|n| after.has(n as usize))
                }
                Root::Global(_) => true,
            };
            // A raw library pointer that counts as a borrow (`entries.rs`) doesn't have
            // to be the only one.
            let raw = matches!(p.root, Root::Local(l) if self.form.entries.contains(&l));
            for path in self.cx.mut_paths(op.ty) {
                let mut q = p.clone();
                q.proj.extend(path);
                q.proj.push(Proj::Deref);
                if again {
                    op.new.extend(self.loan(q, Kind::Mut, at));
                } else if !raw {
                    let (w, _) = self.cx.ways(self.f, &q);
                    op.on.push((q, w));
                }
            }
        }
        Some(op)
    }

    fn make_steps(&mut self) {
        let f = self.f;
        for (b, blk) in f.blocks.iter().enumerate() {
            let lives = self.lives(b);
            let mut v = Vec::with_capacity(blk.stmts.len() + 1);
            for (i, s) in blk.stmts.iter().enumerate() {
                v.push(self.stmt_step(s, (b as u32, i as u32), &lives[i]));
            }
            let at = (b as u32, blk.stmts.len() as u32);
            v.push(self.term_step(&blk.term, at, &lives[blk.stmts.len()]));
            self.steps.push(v);
        }
    }

    fn set_dest(&mut self, s: &mut Step, p: &Place) {
        let (w, t) = self.cx.ways(self.f, p);
        let facts = self.cx.facts(t);
        let plain = p
            .as_local()
            .is_some_and(|l| self.f.locals[l.ix()].kind == LocalKind::Plain);
        s.bytes = facts.owned && plain && !s.call && s.ops.iter().any(|o| o.acc == Acc::Lend);
        s.view = p.as_local().is_some_and(|l| self.form.views.contains(&l));
        // The result of a call holds the borrows that its type names. `do_step` deals with
        // closures returned from calls.
        s.holds = facts.refs || (facts.any && !s.call) || s.bytes || s.raw_head || s.view;
        s.dest = Some(p.clone());
        s.dest_ways = w;
        s.dest_ty = Some(t);
    }

    fn stmt_step(&mut self, s: &Stmt, at: (u32, u32), after: &Bits) -> Step {
        let mut st = Step::default();
        let (p, r) = match s {
            Stmt::Assign(p, r) => (p, r),
            Stmt::Forget(l) => {
                st.ends = Some(*l);
                return st;
            }
            Stmt::Init(_) | Stmt::Line(..) | Stmt::Tidy(_) => return st,
        };
        if self.idle(p, r, after) {
            return st;
        }
        match r {
            Rvalue::Ref(q, mt) => {
                let l = p.as_local();
                let cap = l.and_then(|l| self.form.env_ptrs.get(&l)).copied();
                let elems = l.and_then(|l| self.form.elems.get(&l)).copied();
                let mut op = match (cap, elems) {
                    (Some(c), _) => {
                        let acc = if c.changed { Acc::LendMut } else { Acc::Lend };
                        self.op(q, acc, c.used)
                    }
                    (_, Some(used)) => self.op(q, Acc::Look, used),
                    _ if l.is_some_and(|l| self.form.ends.contains(&l)) => {
                        self.op(q, Acc::Look, false)
                    }
                    _ => {
                        let mt = *mt && !l.is_some_and(|l| self.form.quiet.contains(&l));
                        self.op(q, if mt { Acc::LendMut } else { Acc::Lend }, true)
                    }
                };
                // A named function's environment contains nothing whose lifetime could end.
                let nothing = self.cx.m.ty(op.ty) == &Ty::Tuple(Vec::new());
                op.flows &= !op.raw && !nothing;
                if op.flows {
                    let kind = match op.acc {
                        Acc::LendMut => Kind::Mut,
                        _ => Kind::Read,
                    };
                    let id = self.loan(q.clone(), kind, at);
                    if elems == Some(true) {
                        let twin = self.loan(q.clone(), Kind::Mut, at);
                        if let Some(id) = id {
                            self.loans[id as usize].twin = twin;
                        }
                    }
                    let temp = l.is_some_and(|l| self.f.locals[l.ix()].name.is_none());
                    if let Some(id) = id {
                        self.loans[id as usize].waits = temp;
                        op.new.push(id);
                    }
                }
                st.ops.push(op);
            }
            Rvalue::Retain(q) => {
                let mut op = self.op(q, Acc::Look, true);
                // The copy holds whatever a function value inside it borrows.
                op.flows = self.cx.carries(op.ty) && !op.raw;
                st.ops.push(op);
            }
            Rvalue::Discriminant(q) | Rvalue::Len(q) | Rvalue::DynIs(q, _) => {
                let op = self.op(q, Acc::Look, false);
                st.ops.push(op);
            }
            Rvalue::DynData(q, _) => {
                let mut op = self.op(q, Acc::Lend, true);
                op.flows = !op.raw;
                if op.flows {
                    op.new.extend(self.loan(q.clone(), Kind::Read, at));
                }
                st.ops.push(op);
            }
            Rvalue::BinOp(..) | Rvalue::CheckedBinOp(..) | Rvalue::UnOp(..) => {
                for o in flow::rvalue_operands(r) {
                    if let Operand::Copy(q) | Operand::Move(q) = o {
                        let op = self.op(q, Acc::Look, false);
                        st.ops.push(op);
                    }
                }
            }
            _ => {
                st.raw_head = matches!(r, Rvalue::Cast(..) | Rvalue::Aggregate(AggKind::Coll, _));
                st.makes_fn = matches!(r, Rvalue::MakeFn(..) | Rvalue::MakeDyn(..));
                st.shares = matches!(r, Rvalue::SharedNew(..));
                // The value may end up where its type no longer reveals the borrow. The closure of
                // a task in a group is treated like one that borrows, because it goes to the
                // group, which keeps it (spec §30.1).
                let grouped = matches!(r, Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..)
                    if self.cx.m.func(*g).grouped);
                if let Rvalue::MakeFn(_, o, true) | Rvalue::MakeDyn(o, _) = r {
                    if let (Operand::Copy(q) | Operand::Move(q), false) = (o, grouped) {
                        let t = self.cx.ways(self.f, q).1;
                        let own = matches!(self.cx.m.ty(t), Ty::Box(_));
                        if own && self.cx.facts(t).refs {
                            let m = format!("{} keeps a borrow for good", self.place_name(p));
                            self.never.push((at, m));
                        }
                        // A closure that borrows has the same type as one that doesn't, so we also
                        // have to look at what the value holds.
                        st.keeps = own;
                    }
                }
                let os = flow::rvalue_operands(r);
                let twice = roots_twice(os.iter().copied());
                for o in &os {
                    let twice = root(o).is_some_and(|r| twice.contains(&r));
                    if let Some(op) = self.operand(o, at, after, twice) {
                        st.ops.push(op);
                    }
                }
                if p.as_local().is_some_and(|l| self.form.quiet.contains(&l)) {
                    for x in st.ops.iter_mut().flat_map(|op| &mut op.new) {
                        *x = self.tamed(*x);
                    }
                }
                let entry = p.as_local().is_some_and(|l| self.form.entries.contains(&l));
                if entry {
                    st.view = true;
                } else if matches!(r, Rvalue::Cast(..)) {
                    // Yields a number, or a pointer that we don't track unless it's the
                    // address of an array.
                    for op in &mut st.ops {
                        op.flows &= matches!(op.place.as_local(), Some(l)
                            if self.form.elems.get(&l) == Some(&true));
                        op.new.clear();
                    }
                } else if !matches!(r, Rvalue::Aggregate(AggKind::Coll, _)) {
                    for op in &mut st.ops {
                        op.flows &= !matches!(self.cx.m.ty(op.ty), Ty::Raw(_));
                    }
                }
            }
        }
        self.set_dest(&mut st, p);
        st
    }

    fn term_step(&mut self, t: &Terminator, at: (u32, u32), after: &Bits) -> Step {
        let mut st = Step {
            term: true,
            ..Step::default()
        };
        match t {
            Terminator::Call {
                callee, args, dest, ..
            } => {
                st.call = true;
                st.open = self.open_call(callee);
                st.grouped = matches!(callee, Callee::Func(g) if self.cx.m.func(*g).grouped);
                st.sends = matches!(callee, Callee::Func(g) if self.cx.m.sends.contains(g));
                let bytes = matches!(callee, Callee::Intrinsic(n, _) if n == "bytes.ptr");
                let twice = roots_twice(args.iter());
                for o in args {
                    let twice = root(o).is_some_and(|r| twice.contains(&r));
                    if let Some(mut op) = self.operand(o, at, after, twice) {
                        op.flows &= !matches!(self.cx.m.ty(op.ty), Ty::Raw(_));
                        st.ops.push(op);
                    }
                }
                st.fn_value = match callee {
                    Callee::Value => true,
                    Callee::Known(g) => self.cx.m.func(*g).kind == FuncKind::Closure,
                    _ => false,
                };
                st.raw_head = bytes;
                self.set_dest(&mut st, dest);
                if let Callee::Virtual(i, k) = callee {
                    st.holds |= self.cx.m.ifaces[i.ix()].methods[*k as usize].up;
                }
            }
            // A closure that borrows what it captures owns nothing. Dropping it changes
            // nothing until its place gets a new value.
            Terminator::Drop { place, .. }
                if place
                    .as_local()
                    .is_some_and(|l| self.form.lent_fns.contains(&l)) => {}
            Terminator::Drop { place, .. } => {
                let (w, ty) = self.cx.ways(self.f, place);
                let looks = self.cx.facts(ty).drop_looks;
                st.drops = Some((place.clone(), w, looks));
            }
            Terminator::Branch(o, ..) | Terminator::Switch(o, ..) => {
                if let Operand::Copy(q) | Operand::Move(q) = o {
                    let op = self.op(q, Acc::Look, false);
                    st.ops.push(op);
                }
            }
            Terminator::Panic { msg, .. } => {
                if let Operand::Copy(q) | Operand::Move(q) = msg {
                    let op = self.op(q, Acc::Move, false);
                    st.ops.push(op);
                }
            }
            Terminator::Return => st.ret = true,
            Terminator::Goto(_) | Terminator::Resume | Terminator::Unreachable => {}
        }
        st
    }

    // ---- flow

    /// Whether a value of type `t` can hold what the loan `x` stands for.
    fn can(&mut self, t: TyId, x: u32) -> bool {
        if x >= PARAM {
            let of = self.f.locals[(x - PARAM) as usize].ty;
            return self.cx.may_from(t, of);
        }
        let of = self.loans[x as usize].ty;
        self.cx.may(t, of)
    }

    fn held(&self, l: LocalId, st: &State) -> Set {
        match self.num[l.ix()].and_then(|n| st.held.get(&n)) {
            Some(s) => {
                pay(s.0.len() / 16);
                s.clone()
            }
            None => Set::default(),
        }
    }

    /// The loan `x` as held by a pointer that only reads what a `&mut` points to.
    /// Others may then read there as well.
    fn tamed(&mut self, x: u32) -> u32 {
        if x >= PARAM || self.loans[x as usize].kind != Kind::Mut {
            return x;
        }
        if let Some(y) = self.read_of.get(&x) {
            return *y;
        }
        let id = self.loans.len() as u32;
        let l = &self.loans[x as usize];
        let l = Loan {
            place: l.place.clone(),
            ways: l.ways.clone(),
            kind: Kind::Read,
            waits: false,
            twin: None,
            guards: l.guards.clone(),
            apart: false,
            ..*l
        };
        self.by_root.entry(key(l.place.root)).or_default().push(id);
        self.loans.push(l);
        self.read_of.insert(x, id);
        self.from.insert(id, x);
        id
    }

    /// What remains of the loan `x` in a result that can't borrow the place itself:
    /// only what's behind the `&mut`s in it.
    fn behind(&mut self, x: u32) -> Vec<u32> {
        if let Some(v) = self.behind_of.get(&x) {
            return v.clone();
        }
        let mut out = Vec::new();
        for path in self.cx.mut_paths(self.loans[x as usize].ty) {
            let l = &self.loans[x as usize];
            let (mut place, kind, at, guards) = (l.place.clone(), l.kind, l.at, l.guards.clone());
            place.proj.extend(path);
            place.proj.push(Proj::Deref);
            if let Some(y) = self.loan(place, kind, at) {
                self.loans[y as usize].guards = guards;
                self.from.entry(y).or_insert(x);
                out.push(y);
            }
        }
        self.behind_of.insert(x, out.clone());
        out
    }

    /// The loans that come with an operand.
    fn brings(&mut self, op: &Op, st: &State, bytes: bool) -> Set {
        let mut s = Set::default();
        if !op.flows {
            return s;
        }
        // Something moved out from behind a pointer that owns all its parts holds no borrow.
        let owns = op.acc == Acc::Move && !op.ways.iter().all(|w| *w == Way::In);
        if owns && !self.cx.may_hold(op.ty) && !self.cx.facts(op.ty).dynv {
            return s;
        }
        if let Root::Local(l) = op.place.root {
            let all = self.held(l, st);
            let whole = op.place.proj.is_empty();
            let tame = op.acc == Acc::Lend && !bytes && self.cx.tame(op.ty);
            pay(all.0.len() / 4);
            for x in all.0 {
                if whole || bytes || op.acc != Acc::Look || self.can(op.ty, x) {
                    s.add(if tame { self.tamed(x) } else { x });
                }
            }
        }
        for x in &op.new {
            s.add(*x);
        }
        s
    }

    /// The locals from which a step reads a pointer.
    fn reads<'a>(step: &'a Step) -> impl Iterator<Item = LocalId> + 'a {
        let deref = |p: &Place, w: &[Way]| {
            w.iter()
                .any(|w| *w != Way::In)
                .then(|| p.root_local())
                .flatten()
        };
        let ops = step.ops.iter().filter_map(move |o| {
            if matches!(o.acc, Acc::Lend | Acc::LendMut) && !o.flows
                // If it's only read and not kept, it ends with the step.
                || (o.acc != Acc::Look || o.flows) && o.ways.iter().any(|w| *w != Way::In)
                || o.flows && !matches!(o.acc, Acc::Lend | Acc::LendMut)
            {
                o.place.root_local()
            } else {
                None
            }
        });
        let dest = step
            .dest
            .iter()
            .filter_map(move |p| deref(p, &step.dest_ways));
        let drops = step.drops.iter().filter_map(
            move |(p, w, looks)| {
                if *looks {
                    p.root_local()
                } else {
                    deref(p, w)
                }
            },
        );
        ops.chain(dest).chain(drops)
    }

    /// Removes the loans of places in `l` from the state, because `l` gets a new value.
    fn forget_root(&self, l: LocalId, st: &mut State) {
        let Some(ids) = self.by_root.get(&key(Root::Local(l))) else {
            return;
        };
        pay(ids.len() / 8);
        let gone = |x: u32| x < PARAM && self.loans[x as usize].place.root == Root::Local(l);
        if !ids.iter().any(|x| st.begun.has(*x))
            && !ids.iter().any(|x| self.loans[*x as usize].waits)
        {
            return;
        }
        pay(st.size());
        st.held.retain(|_, s| {
            s.0.retain(|x| !gone(*x));
            !s.0.is_empty()
        });
        st.begun.0.retain(|x| !gone(*x));
    }

    /// Stores what `h` holds in the memory that pointers held by `l` lead to. Returns
    /// the parameters that lead there as well.
    fn fill_behind(&mut self, l: LocalId, t: TyId, h: &Set, st: &mut State) -> Vec<u32> {
        let mut seen = HashSet::from([l]);
        let mut work = vec![l];
        let mut params = Vec::new();
        while let Some(x) = work.pop() {
            for y in self.held(x, st).0 {
                if y >= PARAM {
                    let of = self.f.locals[(y - PARAM) as usize].ty;
                    if self.leads_to(of, t) {
                        params.push(y);
                    }
                    continue;
                }
                let loan = &self.loans[y as usize];
                let (kind, ty, root) = (loan.kind, loan.ty, loan.place.root);
                if kind != Kind::Mut || !self.cx.reach(ty).contains(&t) {
                    continue;
                }
                if let Root::Local(r) = root {
                    if seen.insert(r) {
                        self.give(r, h, st);
                        work.push(r);
                    }
                }
            }
        }
        params
    }

    /// Stores what `h` holds everywhere that code given `l` could store it: in places
    /// reached by a `&mut` that `l` holds, including through further `&mut`s held there
    /// (a view with a `mut` field), and in anything containing a `Cell`. Returns the
    /// parameters that lead to such places as well. A `&` to a `Cell`, or a copy of a
    /// `shared` one, leads to memory that can change, so in that case `l` itself also
    /// holds `h`. Whatever we don't know, we assume can change.
    fn fill_reached(&mut self, l: LocalId, h: &Set, st: &mut State) -> Vec<u32> {
        self.fill_reached_but(l, h, st, &Set::default(), true)
    }

    /// Like `fill_reached`, but doesn't follow the loans in `skip`. `cells` says
    /// whether to include the `Cell`s of `shared` values.
    fn fill_reached_but(
        &mut self,
        l: LocalId,
        h: &Set,
        st: &mut State,
        skip: &Set,
        cells: bool,
    ) -> Vec<u32> {
        if self.cx.has_cell(self.f.locals[l.ix()].ty) {
            self.give_kept(l, h, st);
        }
        let mut seen = HashSet::from([l]);
        let mut work = vec![l];
        let mut params = Vec::new();
        while let Some(x) = work.pop() {
            for y in self.held(x, st).0 {
                if y >= PARAM {
                    let of = self.f.locals[(y - PARAM) as usize].ty;
                    if !self.cx.kept_in(of).is_empty() && !params.contains(&y) {
                        params.push(y);
                    }
                    continue;
                }
                if skip.has(y) {
                    continue;
                }
                let loan = &self.loans[y as usize];
                let (kind, ty, root) = (loan.kind, loan.ty, loan.place.root);
                if kind != Kind::Mut && !self.cx.has_cell(ty) {
                    continue;
                }
                if let Root::Local(r) = root {
                    if seen.insert(r) {
                        self.give_kept(r, h, st);
                        work.push(r);
                    }
                }
            }
        }
        if !cells {
            return params;
        }
        // All `shared` values of a type with a `Cell` inside may be the same memory, and
        // copying one doesn't create a borrow.
        let f = self.f;
        let mut shared = HashSet::new();
        let mut any = false;
        for r in &seen {
            match self.cx.shared_cells(f.locals[r.ix()].ty) {
                Some(s) => shared.extend(s),
                None => any = true,
            }
        }
        if shared.is_empty() && !any {
            return params;
        }
        let locals = self.shared_locals();
        pay(locals.len());
        for (v, types) in locals.iter() {
            let same = match types {
                None => true,
                Some(s) => any || s.iter().any(|t| shared.contains(t)),
            };
            if !same {
                continue;
            }
            let i = v.ix();
            if (1..=f.params).contains(&i) && !params.contains(&(PARAM + i as u32)) {
                params.push(PARAM + i as u32);
            }
            if !seen.contains(v) {
                self.give_kept(*v, h, st);
            }
        }
        params
    }

    /// The locals containing a `shared` with a `Cell`, or something unknown, along with
    /// those types. Computed once per function.
    fn shared_locals(&mut self) -> SharedLocals {
        if let Some(s) = &self.shared_locals {
            return s.clone();
        }
        let f = self.f;
        let mut out = Vec::new();
        for (i, l) in f.locals.iter().enumerate() {
            match self.cx.shared_cells(l.ty) {
                Some(s) if s.is_empty() => {}
                s => out.push((LocalId(i as u32), s)),
            }
        }
        let out = Rc::new(out);
        self.shared_locals = Some(out.clone());
        out
    }

    /// Whether a `&mut` inside a value of type `of` leads to a place of type `t`.
    fn leads_to(&mut self, of: TyId, t: TyId) -> bool {
        let of = match self.cx.m.ty(of) {
            Ty::Ptr(a, false) => *a,
            _ => of,
        };
        let all = self.cx.reach(of);
        pay(all.len() / 4);
        all.iter().any(|x| {
            matches!(self.cx.m.ty(*x), Ty::Ptr(a, true) if *a == t)
                || matches!(self.cx.m.ty(*x), Ty::Ptr(_, true)) && all.contains(&t) && *x != t
        })
    }

    /// Makes local `l` hold `h` as well.
    fn give(&mut self, l: LocalId, h: &Set, st: &mut State) {
        let Some(n) = self.num[l.ix()] else { return };
        let t = self.f.locals[l.ix()].ty;
        let mut add = Set::default();
        pay(1 + h.0.len() / 4);
        for x in &h.0 {
            let own = *x < PARAM && self.loans[*x as usize].place.root == Root::Local(l);
            if !own && self.can(t, *x) {
                add.add(*x);
            }
        }
        if !add.0.is_empty() {
            st.held.entry(n).or_default().join(&add);
        }
    }

    /// Makes local `l` hold `h` as well, for things a call stores in one of its `Cell`s
    /// or behind one of its `&mut`s. If its type has a `Cell` or something unknown in
    /// it, it may hold anything.
    fn give_kept(&mut self, l: LocalId, h: &Set, st: &mut State) {
        if !self.cx.has_cell(self.f.locals[l.ix()].ty) {
            return self.give(l, h, st);
        }
        let Some(n) = self.num[l.ix()] else { return };
        let mut add = Set::default();
        pay(1 + h.0.len() / 4);
        for x in &h.0 {
            if *x >= PARAM || self.loans[*x as usize].place.root != Root::Local(l) {
                add.add(*x);
            }
        }
        if !add.0.is_empty() {
            st.held.entry(n).or_default().join(&add);
        }
    }

    /// Whether something a parameter holds may go where it mustn't stay.
    fn hands_on(&mut self) -> bool {
        let ret = self.cx.facts(self.f.locals[0].ty);
        let outer = self.form.outer;
        let lent = (1..=self.f.params).any(|i| self.cx.facts(self.f.locals[i].ty).refs);
        ret.any && !ret.refs && lent
            || self.steps.iter().flatten().any(|s| match &s.dest {
                Some(p) if s.holds => {
                    s.dest_ways.contains(&Way::Mut)
                        || !matches!(p.root, Root::Local(l) if l.ix() < outer)
                }
                _ => false,
            })
    }

    /// Applies a step to the state. If `look` is given, with the locals used later, it
    /// also reports what's wrong with the step.
    fn step(&mut self, b: usize, i: usize, st: &mut State, look: Option<&Bits>) {
        let steps = std::mem::take(&mut self.steps);
        self.do_step(&steps[b][i], (b as u32, i as u32), st, look);
        self.steps = steps;
    }

    fn do_step(&mut self, step: &Step, at: (u32, u32), st: &mut State, look: Option<&Bits>) {
        let form = self.form;
        pay(2);
        for x in step.ops.iter().flat_map(|o| &o.new) {
            pay(1);
            let l = &mut self.loans[*x as usize];
            if l.ways.contains(&Way::Cell) {
                l.guards = guards(form, &st.cells, &l.place, &l.ways);
            }
        }
        // What the operands bring along.
        let mut brought = Vec::with_capacity(step.ops.len());
        for op in &step.ops {
            let mut s = self.brings(op, st, step.bytes);
            // For the header of an array that's lent mutably.
            if op.acc == Acc::LendMut && op.place.proj.is_empty() {
                let more: Vec<u32> =
                    s.0.iter()
                        .filter(|x| **x < PARAM)
                        .filter_map(|x| self.loans[*x as usize].twin)
                        .collect();
                for x in more {
                    s.add(x);
                }
            }
            brought.push(s);
        }
        if step.makes_fn {
            for s in &brought {
                self.fn_loans.join(s);
            }
        }
        // Borrows that begin with this step.
        let mut begins = Vec::new();
        for l in Self::reads(step) {
            for x in self.held(l, st).0 {
                if x < PARAM
                    && self.loans[x as usize].waits
                    && !st.begun.has(x)
                    && !begins.contains(&x)
                {
                    begins.push(x);
                }
            }
        }
        for x in &begins {
            st.begun.add(*x);
        }
        if step.grouped {
            for x in brought.iter().take(1).flat_map(|b| &b.0) {
                if *x < PARAM {
                    self.loans[*x as usize].apart = true;
                    self.apart = true;
                    st.begun.add(*x);
                }
            }
        }
        for op in &step.ops {
            for x in &op.new {
                let again = st.begun.has(*x);
                if !self.loans[*x as usize].waits {
                    st.begun.add(*x);
                } else if again && !step.term {
                    // Unless another local still holds one from before.
                    let to = step.dest.as_ref().and_then(|p| p.as_local());
                    let to = to.and_then(|l| self.num[l.ix()]);
                    pay(st.held.len() / 4 + st.begun.0.len() / 16);
                    if !st.held.iter().any(|(n, s)| Some(*n) != to && s.has(*x)) {
                        st.begun.0.retain(|y| y != x);
                    }
                }
            }
        }
        // What the result holds.
        let mut h = Set::default();
        if let (true, Some(t)) = (step.holds, step.dest_ty) {
            // An entry is in the table, which is the first argument.
            let entry = step.dest.as_ref().and_then(|p| p.as_local());
            let entry = step.call && entry.is_some_and(|l| form.entries.contains(&l));
            for s in brought.iter().take(if entry { 1 } else { usize::MAX }) {
                pay(s.0.len() / 4);
                for x in &s.0 {
                    if step.bytes || step.raw_head || step.view {
                        h.add(*x);
                    } else if self.can(t, *x) {
                        let behind = step.call && *x < PARAM && {
                            let of = self.loans[*x as usize].ty;
                            !self.cx.may_in(t, of)
                                // A `&fn` in the result leads to a function value that existed
                                // before the call, along with everything that one borrows.
                                && !(self.cx.leads_to_fn(t) && self.went_into_fn(*x))
                        };
                        match behind {
                            true => self.behind(*x).into_iter().for_each(|y| {
                                h.add(y);
                            }),
                            false => {
                                h.add(*x);
                            }
                        }
                    }
                }
            }
        }
        // A function or interface value that's moved or copied into a call may come
        // back out, since `leaves` lets parameters without pointers go into the
        // result. One that was created by the call holds no borrow of anything it was
        // lent: the check of that function rejects results that borrow something their
        // type can't express. If a result can hold a function value, we treat
        // everything it holds as held by one.
        if let (true, Some(t)) = (step.call, step.dest_ty) {
            if self.cx.facts(t).any {
                if !step.holds {
                    // The same goes for one from memory that an argument points to.
                    let mut back = self.given_back(step, &brought);
                    back.join(&self.taken_back(t, step, &brought, st));
                    for x in back.0 {
                        if self.can(t, x) {
                            h.add(x);
                        }
                    }
                }
                self.fn_loans.join(&h);
            }
        }
        if step.grouped {
            // The task itself holds nothing here. The group does, and when the group ends the
            // closure is gone, even if someone still has the task.
            h = Set::default();
        }
        let mut runs: Rc<Vec<runs::Run>> = Rc::default();
        if step.call && !form.bodies.is_empty() {
            let envs = self.envs_in(&brought);
            runs = self.cx.runs(form, at.0 as usize, &envs);
        }
        if let Some(live) = look {
            self.check(step, at, st, live, &brought, &begins, &h);
            pay(runs.len());
            for r in runs.iter() {
                let again = self.cx.sum(r.body).again.clone();
                if let Some((at, m)) = again.filter(|_| !r.count.once) {
                    self.cx.wrong(r.body, at, m, None);
                }
            }
            if !runs.is_empty() {
                self.sum.runs.insert(at.0, runs.to_vec());
            }
        }
        self.walks(step, at, st, &brought, look.is_some());
        self.parts_step(step, at, st, &brought, &runs, look.is_some());
        self.kept_by_open_call(step, at, st, &brought, look.is_some());
        // Now apply the effects.
        for op in &step.ops {
            if op.acc == Acc::Move {
                if let Some(l) = op.place.as_local() {
                    self.forget_root(l, st);
                    if let Some(n) = self.num[l.ix()] {
                        st.held.remove(&n);
                    }
                }
            }
        }
        if let Some((p, ..)) = &step.drops {
            if let Some(l) = p.as_local() {
                self.forget_root(l, st);
                if let Some(n) = self.num[l.ix()] {
                    st.held.remove(&n);
                }
            }
        }
        if let Some(l) = step.ends {
            self.forget_root(l, st);
            if let Some(n) = self.num[l.ix()] {
                st.held.remove(&n);
            }
        }
        if step.call {
            self.bodies(&brought, st);
            self.lent_through(step, at, st, &brought, look.is_some());
            // A function value that's called here, or passed to the called function,
            // which may call it.
            for (i, op) in step.ops.iter().enumerate() {
                let t = match self.cx.m.ty(op.ty) {
                    Ty::Ptr(t, _) => *t,
                    _ => op.ty,
                };
                if step.grouped && !self.task_moves(op) {
                    continue;
                }
                if i == 0 && step.fn_value || self.cx.facts(t).fun {
                    self.fn_value_moves(step, op, &brought, st);
                }
            }
            let given = self.given(step, &brought);
            if step.grouped {
                // Nothing in a task is memory that others can change (`Send`). What it borrows
                // only goes to the group, and not to what the group holds for its other tasks,
                // even though the pointer to the group brings that along.
                let group = step.ops.get(1).and_then(|o| match self.cx.m.ty(o.ty) {
                    Ty::Ptr(t, true) => Some(*t),
                    _ => None,
                });
                let of: Vec<u32> = brought.iter().skip(1).flat_map(|b| b.0.clone()).collect();
                for x in of.into_iter().filter(|x| *x < PARAM) {
                    if let Root::Local(g) = self.loans[x as usize].place.root {
                        if group.is_none_or(|t| self.f.locals[g.ix()].ty == t) {
                            self.give_kept(g, &given, st);
                        }
                    }
                }
            } else if !given.0.is_empty() {
                for l in self.kept_args(step) {
                    self.fill_reached(l, &given, st);
                }
            }
            if let Some((begin, p)) = form.cells.get(&at.0) {
                if *begin {
                    st.cells.push(at.0);
                    self.cell_begins(p, st);
                } else if let Some(i) = last_of(form, &st.cells, p) {
                    st.cells.remove(i);
                }
            }
        }
        if step.shares && look.is_some() {
            self.made_for_others(step, &h, at);
        }
        let Some(p) = &step.dest else { return };
        if let Some(l) = p.as_local() {
            self.forget_root(l, st);
            // The path to the cell now leads to a different one.
            if !st.cells.is_empty() {
                st.cells.retain(|b| match form.cells.get(b) {
                    Some((_, c)) => c.root != Root::Local(l) && !c.proj.contains(&Proj::Index(l)),
                    None => true,
                });
            }
            if form.seqs.contains(&l) {
                // From here on it's a different sequence.
                st.walked.0.retain(|x| *x != l.0);
            }
            if let Some(n) = self.num[l.ix()] {
                let own =
                    |x: &u32| *x >= PARAM || self.loans[*x as usize].place.root != Root::Local(l);
                h.0.retain(own);
                if h.0.is_empty() {
                    st.held.remove(&n);
                } else {
                    st.held.insert(n, h);
                }
            }
        } else if let (Root::Local(l), false) = (p.root, h.0.is_empty()) {
            let t = step.dest_ty.unwrap_or(TyId(0));
            let inside = !step
                .dest_ways
                .iter()
                .any(|w| matches!(w, Way::Mut | Way::Raw));
            if step.dest_ways.contains(&Way::Raw) {
                self.kept_by_raw(p, &h, st, look.map(|_| at));
                return;
            }
            if look.is_some() {
                self.written_for_others(p, t, &h, at, st);
            }
            self.give(l, &h, st);
            if !inside {
                self.fill_behind(l, t, &h, st);
            }
            if step.dest_ways.contains(&Way::Cell) {
                let h = self.fn_part(&h);
                if !h.0.is_empty() {
                    self.fill_reached(l, &h, st);
                }
            }
        }
    }

    /// The environments passed to a call.
    fn envs_in(&self, brought: &[Set]) -> Vec<LocalId> {
        let mut out = BTreeSet::new();
        pay(brought.iter().map(|s| s.0.len()).sum::<usize>() / 4);
        for x in brought.iter().flat_map(|s| &s.0).filter(|x| **x < PARAM) {
            let t = self.loans[*x as usize].place.as_local();
            out.extend(t.filter(|t| self.form.bodies.contains_key(t)));
        }
        out.into_iter().collect()
    }

    /// A `Seq` can only be walked once, because that gives away what's in its
    /// environment. Anything that receives one may walk it.
    fn walks(&mut self, step: &Step, at: (u32, u32), st: &mut State, brought: &[Set], look: bool) {
        let form = self.form;
        if form.f.kind == FuncKind::Closure && look {
            for op in &step.ops {
                let outer = matches!(op.place.root, Root::Local(l)
                    if l.ix() >= form.outer || l.0 == 1 && !op.place.proj.is_empty());
                if outer && self.cx.has_seq(op.ty) {
                    let what = self.place_name(&op.place);
                    let m = format!("a closure uses the sequence {what}, and may run again");
                    self.error(at, m, u32::MAX);
                }
            }
        }
        if !step.call {
            return;
        }
        let mut all = Set::default();
        for (op, s) in step.ops.iter().zip(brought) {
            if !self.gives_seq(op.ty, s) {
                continue;
            }
            pay(1 + s.0.len());
            for x in &s.0 {
                let l = if *x >= PARAM {
                    LocalId(x - PARAM)
                } else {
                    let l = &self.loans[*x as usize];
                    let whole = l.place.proj.is_empty();
                    let derefs = l.place.proj.iter().all(|p| *p == Proj::Deref);
                    let given = |v: LocalId| v.ix() >= form.outer || v.ix() <= form.f.params;
                    match l.place.root_local() {
                        Some(t) if whole && form.seqs.contains(&t) => {
                            all.add(t.0);
                            continue;
                        }
                        // A `Seq` created in this function, so its environment is walked.
                        Some(t) if whole && runs::seq_env(form, t).is_some() => {
                            if let Some(e) = runs::seq_env(form, t) {
                                all.add(e.0);
                            }
                            continue;
                        }
                        Some(v) if derefs && v.0 != 0 && given(v) => v,
                        _ => continue,
                    }
                };
                if self.cx.has_seq(self.f.locals[l.ix()].ty) {
                    all.add(l.0);
                }
            }
        }
        for x in &all.0 {
            if look && st.walked.has(*x) {
                let m = match self.form.seqs.contains(&LocalId(*x)) {
                    true => "uses a sequence a second time".to_string(),
                    false => format!(
                        "uses the sequence {} a second time",
                        self.local_name(LocalId(*x))
                    ),
                };
                self.error(at, m, u32::MAX);
            }
            if look && *x as usize >= form.outer && form.f.kind == FuncKind::Body {
                let m = format!(
                    "uses the sequence {} a second time",
                    self.local_name(LocalId(*x))
                );
                self.sum.again.get_or_insert((at, m));
            }
        }
        st.walked.join(&all);
    }

    /// Whether code that receives an argument of type `t` with the borrows `s` gets a
    /// sequence it could walk.
    fn gives_seq(&mut self, t: TyId, s: &Set) -> bool {
        if self.cx.has_seq(t) {
            return true;
        }
        if !self.cx.facts(t).any {
            return false;
        }
        let envs = self.envs_in(std::slice::from_ref(s));
        let ptrs = envs.iter().filter_map(|t| self.form.envs.get(t)).flatten();
        let tys: Vec<TyId> = ptrs
            .filter(|x| x.1.used)
            .filter_map(|x| self.form.to.get(&x.0))
            .map(|q| self.cx.ways(self.f, q).1)
            .collect();
        pay(1 + tys.len());
        tys.into_iter().any(|t| self.cx.has_seq(t))
    }

    /// What the bodies run by a call may store somewhere. From the environments
    /// that's whatever a captured variable holds, if a body reads it out or lends
    /// what it points to, and the borrow of the variable itself if a body lends it
    /// beyond a call (a read-only borrow, unless some body changes the variable).
    /// Bodies have no way to name the environments themselves. From the other
    /// arguments it's what they bring, if a body could take it from the place it's
    /// given. That's the case if the place can hold a borrow (with `keep`, for
    /// captured variables), or if it leads to other memory where the body could move
    /// it (`Cx::leads_on`, for what the call is given).
    ///
    /// `error` means that the place is a `T!` in which only the `Error` could hold a
    /// borrow. A closure captured by a body, which the body can only call, then stores
    /// nothing if it has nothing to give (`gives.rs`).
    fn for_bodies(&mut self, brought: &[Set], st: &State, keep: bool, error: bool) -> Set {
        let form = self.form;
        let mut out = Set::default();
        let envs = self.envs_in(brought);
        if envs.is_empty() {
            return out;
        }
        let m = self.cx.m;
        let mut given = false;
        for g in envs.iter().filter_map(|e| form.bodies.get(e)).flatten() {
            let f = m.func(*g);
            for l in f.locals.iter().take(f.params + 1).skip(2) {
                // The place behind a pointer, or else the value itself. Unknown types may lead
                // anywhere (`Cx::opens`).
                let t = match m.ty(l.ty) {
                    Ty::Ptr(t, _) => *t,
                    Ty::Void
                    | Ty::Never
                    | Ty::Bool
                    | Ty::Char
                    | Ty::Int(_)
                    | Ty::F32
                    | Ty::F64
                    | Ty::Str
                    | Ty::Bytes
                    | Ty::Duration
                    | Ty::Size
                    | Ty::Tuple(_)
                    | Ty::Adt(_)
                    | Ty::Opt(_)
                    | Ty::Res(..)
                    | Ty::List(_)
                    | Ty::Map(..)
                    | Ty::Set(_)
                    | Ty::Range(_)
                    | Ty::Array(..)
                    | Ty::Shared(_)
                    | Ty::Weak(_)
                    | Ty::Cell(_)
                    | Ty::Raw(_)
                    | Ty::Box(_)
                    | Ty::Fn(..)
                    | Ty::FnPtr(..)
                    | Ty::CFn(..)
                    | Ty::Dyn(_)
                    | Ty::Seq(..) => l.ty,
                };
                given |= match keep {
                    true => self.cx.carries(t),
                    false => self.cx.leads_on(t),
                };
            }
        }
        // The pointers in the environments, and what the bodies do through each.
        let mut ptrs: HashMap<LocalId, Cap> = HashMap::new();
        for e in &envs {
            for (p, c) in form.envs.get(e).into_iter().flatten() {
                pay(1);
                ptrs.insert(*p, *c);
                let v = form.to.get(p).and_then(|q| q.root_local());
                match v {
                    Some(v) if error && !c.changed && self.closure_gives_nothing(v, st) => {}
                    Some(v) if c.lent || c.flows => {
                        out.join(&self.held(v, st));
                    }
                    Some(_) => {}
                    // We don't know where it leads, so take everything it may bring.
                    None => {
                        out.join(&self.held(*p, st));
                    }
                }
            }
        }
        let env = |l: LocalId| form.envs.contains_key(&l) || form.env_ptrs.contains_key(&l);
        let f = self.f;
        for s in brought {
            pay(1 + s.0.len() / 4);
            let of_env = !self.envs_in(std::slice::from_ref(s)).is_empty();
            if !of_env && !given {
                continue;
            }
            for x in s.0.clone() {
                if x >= PARAM {
                    if !of_env {
                        out.add(x);
                    }
                    continue;
                }
                let loan = &self.loans[x as usize];
                if loan.place.root_local().is_some_and(env) {
                    continue;
                }
                let (b, i) = loan.at;
                let made = f
                    .blocks
                    .get(b as usize)
                    .and_then(|k| k.stmts.get(i as usize));
                let by = match made {
                    Some(Stmt::Assign(p, Rvalue::Ref(..))) => {
                        p.as_local().and_then(|p| ptrs.get(&p)).copied()
                    }
                    _ => None,
                };
                match by {
                    Some(c) if c.lent && c.changed => out.add(x),
                    Some(c) if c.lent => out.add(self.tamed(x)),
                    // Borrow of a variable that no body lends.
                    Some(_) => false,
                    // What a captured variable holds was already added from `held` above.
                    None if of_env => false,
                    None => out.add(x),
                };
            }
        }
        out
    }

    /// Handles calls that run a body of this function. Whether the callee gets inlined
    /// or not, we can't see which place it lends to the body. Through that place the
    /// body may store what it takes from its captured variables, and it can be memory
    /// of any argument, any number of `&mut`s away (also in a view with a `mut` field
    /// that's passed by value), or be behind something unknown (a sequence, a function
    /// value). It can also be a variable captured by another body that the call runs,
    /// if that body passes a place in it to a function value (`Cap::handed`: a
    /// sequence made from a body, a `yield`). So we store it in every such place, just
    /// as an assignment would (`stored`). What the other bodies do with their
    /// variables is known from their caps, which is why we don't follow the loans of
    /// environment pointers.
    fn lent_through(
        &mut self,
        step: &Step,
        at: (u32, u32),
        st: &mut State,
        brought: &[Set],
        look: bool,
    ) {
        let w = self.for_bodies(brought, st, false, false);
        if w.0.is_empty() {
            return;
        }
        let form = self.form;
        let f = self.f;
        let mut skip = Set::default();
        pay(1 + self.loans.len() / 4);
        for (x, loan) in self.loans.iter().enumerate() {
            let (b, i) = loan.at;
            let made = f
                .blocks
                .get(b as usize)
                .and_then(|k| k.stmts.get(i as usize));
            if let Some(Stmt::Assign(p, Rvalue::Ref(..))) = made {
                if p.as_local().is_some_and(|p| form.env_ptrs.contains_key(&p)) {
                    skip.add(x as u32);
                }
            }
        }
        // (where, all of it, including the loans of environments)
        let mut to: Vec<(LocalId, bool, bool)> = Vec::new();
        for l in self.kept_args(step) {
            to.push((l, false, false));
        }
        for e in self.envs_in(brought) {
            for (p, c) in form.envs.get(&e).into_iter().flatten() {
                if !c.handed {
                    continue;
                }
                match form.to.get(p).and_then(|q| q.root_local()) {
                    Some(v) => to.push((v, true, false)),
                    None => to.push((*p, false, true)),
                }
            }
        }
        for (l, whole, all) in to {
            if whole {
                self.give_kept(l, &w, st);
            }
            let params = match all {
                true => self.fill_reached(l, &w, st),
                false => self.fill_reached_but(l, &w, st, &skip, true),
            };
            let mut params = params;
            let own = PARAM + l.0;
            if whole && (1..=f.params).contains(&l.ix()) && !params.contains(&own) {
                params.push(own);
            }
            if !look {
                continue;
            }
            for q in params {
                let of = self.f.locals[(q - PARAM) as usize].ty;
                for t in self.cx.kept_in(of) {
                    self.goes_to_params(at, t, &w, vec![q]);
                }
            }
        }
    }

    /// Whether the task `f` of a group may write a borrow into a captured variable,
    /// i.e. it changes one whose type can hold a borrow.
    fn task_moves(&mut self, f: &Op) -> bool {
        let mut at = f.place.as_local();
        for _ in 0..8 {
            let Some(Def::One(r)) = at.and_then(|l| self.form.d.get(l.ix())) else {
                break;
            };
            match r {
                Rvalue::Use(Operand::Copy(p) | Operand::Move(p)) => at = p.as_local(),
                Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..) => {
                    let m = self.cx.m;
                    let Some(&Ty::Ptr(env, _)) = m.func(*g).locals.get(1).map(|l| m.ty(l.ty))
                    else {
                        break;
                    };
                    let Ty::Tuple(ts) = m.ty(env) else { break };
                    return ts
                        .iter()
                        .any(|t| matches!(m.ty(*t), Ty::Ptr(a, true) if self.cx.holds(*a)));
                }
                _ => break,
            }
        }
        // The group itself isn't something to write into.
        !matches!(self.cx.m.ty(f.ty), Ty::Ptr(..))
    }

    /// Calling a function value, or a function that's given one, runs code we don't analyse
    /// here, so we assume the worst. It may take what's held by the variables it reaches,
    /// and what it's given, and store that in any of them it may change, like `g = l.pop()`
    /// in a closure. What it can't store is a borrow of such a variable itself: the check
    /// of the closure's own body rejects one that would remain afterwards.
    fn fn_value_moves(&mut self, step: &Step, called: &Op, brought: &[Set], st: &mut State) {
        let form = self.form;
        let made = |l: LocalId| match form.d.get(l.ix()) {
            Some(Def::One(r)) => Some(r),
            _ => None,
        };
        // The called value and its environment are only the path, and the pointers in that
        // environment aren't passed on either. The same is true of a closure that it
        // reaches as a captured variable.
        let mut way = Set::default();
        let mut ptrs = Set::default();
        // The body of a `with`, loop or generator that's passed to the call, and the
        // pointers in its environment. `bodies` and `lent_through` deal with what
        // may go through those.
        let mut body_ptrs = Set::default();
        for op in &step.ops {
            self.body_env(op, &mut way, &mut body_ptrs);
        }
        let called = called.place.as_local();
        let mut todo: Vec<LocalId> = match called.and_then(made) {
            Some(Rvalue::Ref(q, _)) => q.root_local().into_iter().collect(),
            _ => called.into_iter().collect(),
        };
        while let Some(c) = todo.pop() {
            pay(1);
            let (mut cur, mut env) = (Some(c), None);
            for _ in 0..8 {
                let Some(l) = cur else { break };
                way.add(l.0);
                cur = match made(l) {
                    Some(Rvalue::Use(Operand::Copy(p) | Operand::Move(p))) => p.as_local(),
                    // Body of a `with` or a loop. `bodies` looks at what it does.
                    Some(Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..))
                        if self.cx.m.func(*g).kind == FuncKind::Body =>
                    {
                        return;
                    }
                    Some(Rvalue::MakeFn(_, Operand::Copy(p) | Operand::Move(p), _)) => {
                        env = p.as_local();
                        None
                    }
                    _ => None,
                };
            }
            let Some(e) = env else { continue };
            way.add(e.0);
            let Some(Rvalue::Ref(q, _)) = made(e) else {
                continue;
            };
            let Some(t) = q.as_local() else { continue };
            way.add(t.0);
            let Some(Rvalue::Aggregate(AggKind::Tuple, os)) = made(t) else {
                continue;
            };
            for o in os {
                let Some(pl) = (match o {
                    Operand::Copy(q) | Operand::Move(q) => q.as_local(),
                    Operand::Const(..) => None,
                }) else {
                    continue;
                };
                ptrs.add(pl.0);
                if let Some(Rvalue::Ref(q, _)) = made(pl) {
                    let r = q
                        .as_local()
                        .filter(|r| matches!(self.cx.m.ty(self.f.locals[r.ix()].ty), Ty::Fn(..)));
                    if let Some(r) = r.filter(|r| !way.has(r.0)) {
                        todo.push(r);
                    }
                }
            }
        }
        // Everything it reaches, directly or through something else it reaches. What may
        // move is what those places hold (`kept`). The call's own arguments aren't part of
        // that: a pointer isn't kept beyond the call (the check of the code receiving it
        // makes sure), and `given` and `kept_args` determine where the borrows of a value
        // that's passed may go.
        let mut all = Set::default();
        let mut kept = Set::default();
        for s in brought {
            all.join(s);
        }
        let mut seen = Set::default();
        let mut work: Vec<u32> = all.0.clone();
        while !work.is_empty() {
            let mut next = Vec::new();
            for x in work {
                pay(1);
                if x >= PARAM {
                    continue;
                }
                if let Root::Local(r) = self.loans[x as usize].place.root {
                    if seen.add(r.0) {
                        let held = self.held(r, st);
                        next.extend(held.0.iter().copied().filter(|y| !all.has(*y)));
                        all.join(&held);
                        kept.join(&held);
                    }
                }
            }
            work = next;
        }
        let mut inside = Set::default();
        let mut mutable = Vec::new();
        for x in &all.0 {
            pay(1);
            // What came in with a parameter, except when that parameter is the called value,
            // which is only the path.
            let not_held = !kept.has(*x);
            if *x >= PARAM {
                if !way.has(*x - PARAM) && !not_held {
                    inside.add(*x);
                }
                continue;
            }
            let loan = &self.loans[*x as usize];
            let Root::Local(r) = loan.place.root else {
                continue;
            };
            let (b, i) = loan.at;
            let to = match self.f.blocks[b as usize].stmts.get(i as usize) {
                Some(Stmt::Assign(q, _)) => q.as_local(),
                _ => None,
            };
            if to.is_some_and(|l| body_ptrs.has(l.0)) {
                continue;
            }
            if loan.kind == Kind::Mut {
                mutable.push(r);
            }
            if !way.has(r.0) && !to.is_some_and(|l| ptrs.has(l.0)) && !not_held {
                inside.add(*x);
            }
        }
        if inside.0.is_empty() {
            return;
        }
        for v in mutable {
            self.give(v, &inside, st);
        }
    }

    /// Whether `op` is a function value made from a body (the rest of a
    /// statement), possibly copied or moved since. If so, adds its environment
    /// and the locals on the way there to `way`, and the pointers in the
    /// environment to `ptrs`.
    fn body_env(&self, op: &Op, way: &mut Set, ptrs: &mut Set) -> bool {
        let form = self.form;
        let made = |l: LocalId| match form.d.get(l.ix()) {
            Some(Def::One(r)) => Some(r),
            _ => None,
        };
        let mut on = Vec::new();
        let mut cur = op.place.as_local();
        for _ in 0..=form.d.len() {
            pay(1);
            let Some(l) = cur else { return false };
            on.push(l);
            cur = match made(l) {
                Some(Rvalue::Use(Operand::Copy(p) | Operand::Move(p))) => p.as_local(),
                Some(Rvalue::MakeFn(Operand::Const(Const::Func(g), _), env, _))
                    if self.cx.m.func(*g).kind == FuncKind::Body =>
                {
                    let env = match env {
                        Operand::Copy(p) | Operand::Move(p) => p.as_local(),
                        Operand::Const(..) => None,
                    };
                    on.extend(env);
                    let tuple = env.and_then(|e| match made(e) {
                        Some(Rvalue::Ref(q, _)) => q.as_local(),
                        _ => None,
                    });
                    on.extend(tuple);
                    if let Some(Rvalue::Aggregate(AggKind::Tuple, os)) = tuple.and_then(made) {
                        for o in os {
                            if let Operand::Copy(q) | Operand::Move(q) = o {
                                if let Some(p) = q.as_local() {
                                    ptrs.add(p.0);
                                }
                            }
                        }
                    }
                    for l in on {
                        way.add(l.0);
                    }
                    return true;
                }
                _ => return false,
            };
        }
        false
    }

    /// What the bodies run by a call may store in variables of this function.
    fn bodies(&mut self, brought: &[Set], st: &mut State) {
        let form = self.form;
        if form.envs.is_empty() {
            return;
        }
        let mut all = Set::default();
        for s in brought {
            all.join(s);
        }
        let mut fills = Vec::new();
        for x in &all.0 {
            if *x < PARAM {
                if let Some(t) = self.loans[*x as usize].place.as_local() {
                    for (p, c) in form.envs.get(&t).into_iter().flatten() {
                        if c.filled {
                            fills.push(*p);
                        }
                    }
                }
            }
        }
        // Only what the body can store there, not everything the call is given.
        let mut puts = [None, None];
        for p in fills {
            pay(1 + all.0.len() / 4);
            // `p` is the pointer to the variable, and its loan tells which one that is.
            for x in all.0.clone() {
                if x >= PARAM {
                    continue;
                }
                let loan = &self.loans[x as usize];
                let Root::Local(v) = loan.place.root else {
                    continue;
                };
                let (b, i) = loan.at;
                let made = self.f.blocks[b as usize].stmts.get(i as usize);
                let here = matches!(made, Some(Stmt::Assign(q, _)) if q.as_local() == Some(p));
                if here {
                    let error = self.cx.only_error_opaque(self.f.locals[v.ix()].ty);
                    let put = match puts[usize::from(error)].take() {
                        Some(put) => put,
                        None => self.for_bodies(brought, st, true, error),
                    };
                    self.give(v, &put, st);
                    if let Ty::Ptr(t, true) = self.cx.m.ty(self.f.locals[v.ix()].ty) {
                        self.fill_behind(v, *t, &put, st);
                    }
                    puts[usize::from(error)] = Some(put);
                }
            }
        }
    }

    fn start(&self) -> State {
        let mut st = State::default();
        for i in 1..=self.f.params {
            if let Some(n) = self.num[i] {
                if !matches!(self.cx.m.ty(self.f.locals[i].ty), Ty::Raw(_)) {
                    st.held.insert(n, Set(vec![PARAM + i as u32]));
                }
            }
        }
        st
    }

    /// Entry states of all reachable blocks.
    fn fix(&mut self) -> Vec<Option<State>> {
        let f = self.f;
        let n = f.blocks.len();
        let order = crate::range::order(n, |b| edges(&f.blocks[b].term));
        let mut pos = vec![usize::MAX; n];
        for (i, b) in order.iter().enumerate() {
            pos[*b] = i;
        }
        let mut ins: Vec<Option<State>> = vec![None; n];
        ins[0] = Some(self.start());
        let mut work = BTreeSet::from([0usize]);
        while let Some(i) = work.pop_first() {
            let b = order[i];
            let Some(mut st) = ins[b].as_ref().map(State::copy) else {
                continue;
            };
            let last = f.blocks[b].stmts.len();
            for i in 0..last {
                self.step(b, i, &mut st, None);
            }
            let before = st.copy();
            self.step(b, last, &mut st, None);
            let mut go = |s: &Self, to: usize, st: &State, only_outer: bool| {
                if s.enter(&mut ins[to], to, st, only_outer) {
                    work.insert(pos[to]);
                }
            };
            let dies = self.dies(b, &st);
            for (to, unwind) in edges(&f.blocks[b].term) {
                if dies && !unwind {
                    continue;
                }
                if unwind && matches!(f.blocks[b].term, Terminator::Call { .. }) {
                    // There's no result, but whatever was moved is gone.
                    let mut out = st.copy();
                    // The borrow of the cell's contents didn't begin.
                    if matches!(self.form.cells.get(&(b as u32)), Some((true, _))) {
                        out.cells = before.cells.clone();
                    }
                    if let Terminator::Call { dest, .. } = &f.blocks[b].term {
                        if let Some(n) = dest.as_local().and_then(|l| self.num[l.ix()]) {
                            match before.held.get(&n) {
                                Some(s) => out.held.insert(n, s.clone()),
                                None => out.held.remove(&n),
                            };
                        }
                    }
                    go(self, to.ix(), &out, false);
                } else {
                    go(self, to.ix(), &st, false);
                }
            }
            if matches!(f.blocks[b].term, Terminator::Return) && self.body() {
                if let Some(n) = self.form.kept.and_then(|k| self.num[k.ix()]) {
                    let h = self.held(LocalId(0), &st);
                    if !h.0.is_empty() {
                        st.held.entry(n).or_default().join(&h);
                    }
                }
                go(self, 0, &st, true);
            }
        }
        ins
    }

    /// Whether the check at the end of block `b` is known to panic: the cell is
    /// borrowed, and that borrow began with a check of its own.
    fn dies(&self, b: usize, st: &State) -> bool {
        let Some((all, p)) = self.form.checks.get(&(b as u32)) else {
            return false;
        };
        let p = self.form.through(p);
        pay(1 + st.cells.len());
        st.cells.iter().any(|x| {
            let same = self
                .form
                .cells
                .get(x)
                .is_some_and(|c| self.form.through(&c.1) == p);
            same && (*all || self.form.edits.contains(x))
        })
    }

    /// Merges `st` into the entry state of block `to`.
    fn enter(&self, at: &mut Option<State>, to: usize, st: &State, only_outer: bool) -> bool {
        pay(st.size());
        let live = &self.live_in[to];
        let new = at.is_none();
        let cur = at.get_or_insert_with(|| State {
            cells: st.cells.clone(),
            ..State::default()
        });
        let mut grew = new;
        if let Some(i) = (0..cur.cells.len()).find(|i| cur.cells.get(*i) != st.cells.get(*i)) {
            cur.cells.truncate(i);
            grew = true;
        }
        // Many bodies only run once, so nothing here should come from an earlier run.
        if !only_outer {
            grew |= cur.unsure.join(&st.unsure);
            grew |= cur.walked.join(&st.walked);
        }
        for (n, s) in &st.held {
            let outer = self.tracked[*n as usize].ix() >= self.form.outer;
            if live.has(*n as usize) && (!only_outer || outer) {
                grew |= cur.held.entry(*n).or_default().join(s);
                for x in &s.0 {
                    if st.begun.has(*x) {
                        grew |= cur.begun.add(*x);
                    }
                }
            }
        }
        grew
    }

    // ---- the rules

    /// Checks a block, given its final entry state.
    fn look(&mut self, b: usize, mut st: State) {
        let lives = self.lives(b);
        for (i, live) in lives.iter().enumerate() {
            self.step(b, i, &mut st, Some(live));
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn check(
        &mut self,
        step: &Step,
        at: (u32, u32),
        st: &State,
        live: &Bits,
        brought: &[Set],
        begins: &[u32],
        h: &Set,
    ) {
        let whole = step.dest.as_ref().and_then(|p| p.as_local());
        // Loans that are alive after the step.
        pay(1 + st.held.len() / 2);
        let mut alive = Set::default();
        for (n, s) in &st.held {
            let l = self.tracked[*n as usize];
            let raw = matches!(self.cx.m.ty(self.f.locals[l.ix()].ty), Ty::Raw(_));
            let gone = step
                .ops
                .iter()
                .any(|o| o.acc == Acc::Move && o.place.as_local() == Some(l))
                || matches!(&step.drops, Some((p, ..)) if p.as_local() == Some(l));
            if live.has(*n as usize) && Some(l) != whole && !raw && !gone {
                alive.join(s);
            }
        }
        // Add the ones the result had before.
        let raw_dest = step
            .dest_ty
            .is_some_and(|t| matches!(self.cx.m.ty(t), Ty::Raw(_)));
        let new: Vec<u32> = step.ops.iter().flat_map(|o| o.new.clone()).collect();
        let mut after = alive.clone();
        if !raw_dest {
            for x in &h.0 {
                if !new.contains(x) {
                    after.add(*x);
                }
            }
        }
        // Borrows of the same place from an earlier iteration of a loop.
        for x in &new {
            let l = &self.loans[*x as usize];
            if l.kind == Kind::Mut && alive.has(*x) {
                let p = l.place.clone();
                self.say(at, Acc::LendMut, &p, *x);
            }
        }
        // Check those that begin now against all others.
        let mut during = after.clone();
        if step.term {
            for s in brought {
                during.join(s);
            }
        }
        if step.term {
            self.over_pause(step, at, st, &during);
        }
        for x in begins {
            let l = &self.loans[*x as usize];
            let acc = match l.kind {
                Kind::Mut => Acc::LendMut,
                _ => Acc::Lend,
            };
            let (p, w) = (l.place.clone(), l.ways.clone());
            // Loans that this step derives from it don't count as others.
            let mut others = during.clone();
            let mine = self.read_of.get(x).into_iter();
            let mine = mine.chain(self.behind_of.get(x).into_iter().flatten());
            for y in mine.filter(|y| !alive.has(**y)) {
                others.0.retain(|z| z != y);
            }
            self.access(at, acc, &p, &w, &others, st, Some(*x));
        }
        if self.apart {
            self.beside_tasks(step, at, st, &after);
        }
        // The operands.
        for (k, op) in step.ops.iter().enumerate() {
            self.through_read(at, op.acc, &op.place, &op.ways);
            self.through_fixed(at, op.acc, &op.place, &op.ways);
            if op.raw {
                continue;
            }
            for (p, w) in &op.on {
                self.access(at, Acc::LendMut, p, w, &after, st, None);
            }
            let acc = match op.acc {
                Acc::Look => {
                    // Another pointer to what a `&mut` leads to.
                    for x in &op.new {
                        let l = &self.loans[*x as usize];
                        if l.kind == Kind::Mut {
                            let (p, w) = (l.place.clone(), l.ways.clone());
                            self.access(at, Acc::LendMut, &p, &w, &after, st, Some(*x));
                        }
                    }
                    continue;
                }
                Acc::Lend | Acc::LendMut => {
                    let waits = op.new.iter().map(|x| &self.loans[*x as usize]);
                    match waits.filter(|l| l.waits).map(|l| l.still).next() {
                        Some(true) => continue,
                        // The place is located now.
                        Some(false) => Acc::Lend,
                        None => op.acc,
                    }
                }
                a => a,
            };
            let kills = acc == Acc::Move;
            if step.term && (kills || acc == Acc::Lend) {
                // The other arguments exist for as long as the call runs.
                let mut others = after.clone();
                for (j, s) in brought.iter().enumerate() {
                    if j != k {
                        others.join(s);
                    }
                }
                self.access(at, acc, &op.place, &op.ways, &others, st, None);
            } else {
                self.access(at, acc, &op.place, &op.ways, &after, st, None);
            }
        }
        if let Some((p, w, _)) = &step.drops {
            self.through_fixed(at, Acc::Drop, p, w);
            self.access(at, Acc::Drop, p, w, &alive, st, None);
        }
        if let Some((false, p)) = self.form.cells.get(&at.0).filter(|_| step.call) {
            let g = last_of(self.form, &st.cells, p).map(|i| st.cells[i]);
            let left = |x: &u32| *x < PARAM && self.loans[*x as usize].guards.contains(&g);
            if let Some(x) = alive.0.iter().copied().find(left).filter(|_| g.is_some()) {
                let m = format!(
                    "the borrow of the contents of {} ends while they are still used",
                    self.place_name(p)
                );
                self.error(at, m, x);
            }
        }
        if let Some(p) = &step.dest {
            self.through_read(at, Acc::Write, p, &step.dest_ways);
            self.through_fixed(at, Acc::Write, p, &step.dest_ways);
            self.access(at, Acc::Write, p, &step.dest_ways, &after, st, None);
            self.stored(step, at, st, h);
        }
        if step.ret {
            self.leaves(at, st);
        }
        if step.keeps {
            self.kept_for_good(step, at, brought);
        }
        if !st.cells.is_empty() {
            self.cell_roots(step, at, st);
        }
        self.kept_by_call(step, at, st, brought);
        if step.sends {
            self.of_thread(at, st, brought);
        }
    }

    /// Nothing passed to another task or thread may lead to a thread-local variable,
    /// not even through a variable of this function (spec §25.2).
    fn of_thread(&mut self, at: (u32, u32), st: &State, brought: &[Set]) {
        let all = brought.iter().flat_map(|s| s.0.iter().copied()).collect();
        if let Some(x) = self.thread_loans(st, all).first() {
            let m = format!(
                "{}, which each thread has for itself, goes to another one",
                self.what(*x)
            );
            self.error(at, m, *x);
        }
    }

    /// The loans of thread-local variables that `todo` leads to, including through
    /// variables of the function.
    fn thread_loans(&self, st: &State, mut todo: Vec<u32>) -> Vec<u32> {
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        while let Some(x) = todo.pop() {
            pay(1);
            if x >= PARAM || !seen.insert(x) {
                continue;
            }
            match self.loans[x as usize].place.root {
                Root::Global(g) if self.cx.m.globals[g.ix()].per_thread => out.push(x),
                Root::Global(_) => {}
                Root::Local(l) => todo.extend(self.held(l, st).0),
            }
        }
        out
    }

    /// A borrow of a thread-local variable mustn't be alive while the task may pause,
    /// since the task may continue on another thread (spec §25.2, `pause.rs`). `during`
    /// has the loans that are alive while the call or drop runs.
    fn over_pause(&mut self, step: &Step, at: (u32, u32), st: &State, during: &Set) {
        let Some(pauses) = self.cx.pauses.clone() else {
            return;
        };
        if !step.call && step.drops.is_none() {
            return;
        }
        let mut all = during.0.clone();
        // Dropping a value may look at what it holds.
        if let Some((p, ..)) = &step.drops {
            all.extend(p.root_local().into_iter().flat_map(|l| self.held(l, st).0));
        }
        let mut loans = self.thread_loans(st, all);
        if loans.is_empty() || !pauses.may(self.cx.m, self.id, at.0 as usize) {
            return;
        }
        loans.sort_unstable();
        let Some(why) = pauses.why(self.cx.m, self.id, at.0 as usize) else {
            return;
        };
        let call = self.form.program_line(self.cx.m, at);
        for x in loans {
            let from = self.form.program_line(self.cx.m, self.loans[x as usize].at);
            let what = self.what(x);
            self.cx.paused.push(Paused {
                func: self.id,
                what,
                call: call.or(from).unwrap_or((u32::MAX, 0)),
                from: from.unwrap_or((u32::MAX, 0)),
                why: why.clone(),
            });
        }
    }

    /// A `with` borrows the contents of its cell until it ends, even if its name isn't
    /// used again, because the end has to refer to the cell it began with. Until then,
    /// neither the cell nor anything containing it may be written, moved or dropped,
    /// and nothing containing it may be lent mutably as a whole.
    fn cell_roots(&mut self, step: &Step, at: (u32, u32), st: &State) {
        let mut done: Vec<(Acc, Place)> = Vec::new();
        for op in &step.ops {
            if matches!(op.acc, Acc::Move | Acc::LendMut) {
                done.push((op.acc, op.place.clone()));
            }
        }
        done.extend(step.drops.as_ref().map(|(p, ..)| (Acc::Drop, p.clone())));
        done.extend(step.dest.clone().map(|p| (Acc::Write, p)));
        for (acc, p) in done {
            let p = self.plain(&p);
            for b in &st.cells {
                let Some((_, c)) = self.form.cells.get(b) else {
                    continue;
                };
                let c = self.plain(c);
                let n = p.proj.len();
                let whole = c.root == p.root
                    && n <= c.proj.len()
                    && parts::overlap(&c.proj[..n], &p.proj)
                    && (acc != Acc::LendMut || n < c.proj.len());
                if whole {
                    let m = format!(
                        "{} {} while a `with` borrows the contents of {}",
                        verb(acc),
                        self.place_name(&p),
                        self.place_name(&c)
                    );
                    self.error(at, m, u32::MAX);
                    return;
                }
            }
        }
    }

    /// Whatever goes into an `own fc` or an owned interface value must hold no loan,
    /// and no borrow that came in with a parameter, since nothing would ever end it.
    fn kept_for_good(&mut self, step: &Step, at: (u32, u32), brought: &[Set]) {
        let f = self.f;
        let lent = |x: &u32| match x.checked_sub(PARAM) {
            None => true,
            Some(i) => f
                .locals
                .get(i as usize)
                .is_some_and(|l| self.cx.facts(l.ty).refs),
        };
        let Some(x) = brought.iter().flat_map(|s| &s.0).copied().find(lent) else {
            return;
        };
        let Some(p) = &step.dest else { return };
        let m = format!("{} keeps a borrow for good", self.place_name(p));
        self.error(at, m, if x < PARAM { x } else { u32::MAX });
    }

    /// Checks storing a value that holds borrows, in particular in memory of the caller.
    fn stored(&mut self, step: &Step, at: (u32, u32), st: &State, h: &Set) {
        let (Some(p), Some(t)) = (&step.dest, step.dest_ty) else {
            return;
        };
        let Root::Local(l) = p.root else {
            if let Some(x) = h.0.first() {
                let what = self.what(*x);
                self.error(
                    at,
                    format!("a value that borrows {what} goes into a `static`"),
                    *x,
                );
            }
            return;
        };
        let here = |w: &[Way]| w.iter().all(|w| matches!(w, Way::In | Way::Own));
        if p.as_local().is_none() && here(&step.dest_ways) {
            // The borrow would become invalid as soon as the value is moved.
            let own = h.0.iter().find(|x| {
                let l = self.loans.get(**x as usize);
                l.is_some_and(|l| l.place.root == p.root && here(&l.ways))
            });
            if let Some(x) = own.copied() {
                let m = format!("{} borrows {}", self.local_name(l), self.what(x));
                self.error(at, format!("{m}, which is in it"), x);
            }
        }
        if !h.0.is_empty() && step.dest_ways.contains(&Way::Cell) {
            // The contents of a `Cell` are written through a `&` to it, so this is
            // memory that can change.
            let h = self.fn_part(h);
            let mut st = st.copy();
            if !h.0.is_empty() && self.kept_through(at, l, &h, &mut st, true) {
                return;
            }
        }
        if h.0.is_empty() || !step.dest_ways.contains(&Way::Mut) {
            return;
        }
        let mut st = st.copy();
        let to = self.fill_behind(l, t, h, &mut st);
        self.goes_to_params(at, t, h, to);
    }

    /// What a call may keep, namely the borrows of function and interface values moved
    /// into it. A closure that borrows has the same type as one that doesn't. Something
    /// that's copied into a call is only lent, and a function value passed like that
    /// isn't kept (`zex_check`, E0510).
    fn given(&mut self, step: &Step, brought: &[Set]) -> Set {
        let mut s = Set::default();
        if !step.call {
            return s;
        }
        for (op, b) in step.ops.iter().zip(brought) {
            if op.acc == Acc::Move && self.cx.facts(op.ty).any {
                s.join(b);
            }
        }
        self.fn_part(&s)
    }

    /// What may come back from a call: the borrows of function and interface values
    /// passed to it, whether moved, copied or lent. The exception is the rest of a
    /// statement passed to a generator. The generator's code has no name for it and can
    /// only continue with it (`yield`).
    fn given_back(&mut self, step: &Step, brought: &[Set]) -> Set {
        let mut s = Set::default();
        for (op, b) in step.ops.iter().zip(brought) {
            if self.cx.facts(op.ty).any && !self.goes_on(&op.place) {
                s.join(b);
            }
        }
        self.fn_part(&s)
    }

    /// What a call with result type `t` may take from memory that an argument points to
    /// and return, like `pop` on a list of closures. That's whatever this memory holds,
    /// and whatever came in with a parameter that's passed by value. It doesn't include
    /// the argument itself: a result only borrows that if its type says so.
    ///
    /// If the result contains a function value, it may hold anything that any of this memory
    /// holds (the check of the called function permits it, see `may_hold`). An interface
    /// value on its own only holds what came from a function value or from another interface
    /// value (`kept_for_good`) in something an argument owns, like with `pop` on a `List<G>`.
    /// An interface value passed by pointer can't leak anything into the result, because its
    /// methods may not return a borrow that the type doesn't reveal ("the result borrows").
    /// Bodies of a `with` or loop return nothing here (`goes_on`).
    fn taken_back(&mut self, t: TyId, step: &Step, brought: &[Set], st: &State) -> Set {
        let fun = self.cx.facts(t).fun;
        let error = self.cx.only_error_opaque(t);
        let mut s = Set::default();
        for (op, b) in step.ops.iter().zip(brought) {
            let a = match self.cx.m.ty(op.ty) {
                Ty::Ptr(a, _) => *a,
                _ => op.ty,
            };
            let fa = self.cx.facts(a);
            let owned_dyn = fa.dynv && !matches!(self.cx.m.ty(a), Ty::Dyn(_));
            if !(fun || fa.fun || owned_dyn) || self.goes_on(&op.place) {
                continue;
            }
            // A closure that's called or lent and has nothing to give away, when only an
            // `Error` could carry something out (`gives.rs`).
            let code = matches!(self.cx.m.ty(op.ty), Ty::Ptr(_, false))
                && matches!(self.cx.m.ty(a), Ty::Fn(..));
            if error && code && self.error_holds_nothing(b, st) {
                continue;
            }
            for x in &b.0 {
                pay(1);
                match x.checked_sub(PARAM) {
                    None => s.join(&self.memory_holds(*x, st)),
                    // What came in with a parameter passed by value. Memory behind a
                    // pointer parameter belongs to the caller, which can see what it holds
                    // (`memory_holds`).
                    Some(i) => {
                        let ptr = self
                            .f
                            .locals
                            .get(i as usize)
                            .is_none_or(|l| matches!(self.cx.m.ty(l.ty), Ty::Ptr(..)));
                        !ptr && s.add(*x)
                    }
                };
            }
        }
        s
    }

    /// What the memory that the loan `x` points to holds. If the path goes through a
    /// pointer, that's what is held by the memory it points to, and not the loan of the
    /// pointer that some variable holds. We leave out what's behind a pointer that came
    /// in with a parameter, because the caller sees that.
    fn memory_holds(&self, x: u32, st: &State) -> Set {
        let mut out = Set::default();
        let mut seen = Set::default();
        let mut todo = vec![x];
        while let Some(x) = todo.pop() {
            pay(1);
            if x >= PARAM || !seen.add(x) {
                continue;
            }
            let loan = &self.loans[x as usize];
            let Root::Local(r) = loan.place.root else {
                continue;
            };
            let held = self.held(r, st);
            if loan.ways.iter().any(|w| matches!(w, Way::Read | Way::Mut)) {
                todo.extend(held.0);
            } else {
                out.join(&held);
            }
        }
        out
    }

    /// Whether `p` is a local that only ever contains a function value made from a body
    /// (the rest of a statement), possibly copied or moved.
    fn goes_on(&self, p: &Place) -> bool {
        let Some(mut l) = p.as_local() else {
            return false;
        };
        for _ in 0..=self.form.d.len() {
            pay(1);
            match &self.form.d[l.ix()] {
                Def::One(Rvalue::Use(Operand::Copy(q) | Operand::Move(q))) => match q.as_local() {
                    Some(k) => l = k,
                    None => return false,
                },
                Def::One(Rvalue::MakeFn(Operand::Const(Const::Func(g), _), _, false)) => {
                    return self.cx.m.func(*g).kind == FuncKind::Body;
                }
                _ => return false,
            }
        }
        false
    }

    /// The part of `h` that a function or interface value may hold. That's the loans
    /// that went into one when it was created, everything that one returned by a
    /// call may hold, whatever was derived from those (`tamed`, `behind`), and what
    /// came in with a pointer parameter. Other borrows of a value only go where its
    /// type says. For what came in with a parameter passed by value, the caller sees
    /// where the call puts it.
    fn fn_part(&mut self, h: &Set) -> Set {
        let mut s = Set::default();
        for x in &h.0 {
            let keep = match x.checked_sub(PARAM) {
                None => self.went_into_fn(*x),
                Some(i) => self
                    .f
                    .locals
                    .get(i as usize)
                    .is_some_and(|l| matches!(self.cx.m.ty(l.ty), Ty::Ptr(..))),
            };
            if keep {
                s.add(*x);
            }
        }
        s
    }

    /// Whether the loan `x`, or one it was derived from, went into a function
    /// or interface value.
    fn went_into_fn(&self, mut x: u32) -> bool {
        // Bounded, as `from` may lead back to a loan that `behind` found already made.
        for _ in 0..=self.from.len() {
            pay(1);
            if self.fn_loans.has(x) {
                return true;
            }
            match self.from.get(&x) {
                Some(y) => x = *y,
                None => return false,
            }
        }
        false
    }

    /// Stores `h` in the places that `l` leads to, like a call would. Returns true,
    /// after reporting it, if one of them is something a parameter points to.
    fn kept_through(
        &mut self,
        at: (u32, u32),
        l: LocalId,
        h: &Set,
        st: &mut State,
        cells: bool,
    ) -> bool {
        for q in self.fill_reached_but(l, h, st, &Set::default(), cells) {
            let of = self.f.locals[(q - PARAM) as usize].ty;
            for t in self.cx.kept_in(of) {
                if self.goes_to_params(at, t, h, vec![q]) {
                    return true;
                }
            }
        }
        false
    }

    /// Arguments through which a call can store what it's given: those that contain or
    /// lead to a `&mut` or a `Cell`.
    fn kept_args(&mut self, step: &Step) -> Vec<LocalId> {
        let mut out = Vec::new();
        for op in &step.ops {
            if let Some(l) = op.place.as_local() {
                let t = op.ty;
                if !out.contains(&l) && (!self.cx.kept_in(t).is_empty() || self.cx.has_cell(t)) {
                    out.push(l);
                }
            }
        }
        out
    }

    /// Checks what a call may store wherever its arguments lead. If that's something a
    /// parameter points to, it ends up in the caller's memory.
    fn kept_by_call(&mut self, step: &Step, at: (u32, u32), st: &State, brought: &[Set]) {
        let given = self.given(step, brought);
        if given.0.is_empty() {
            return;
        }
        let mut st = st.copy();
        for l in self.kept_args(step) {
            // A group and its tasks have no `Cell`, since everything in them has to be `Send`.
            if self.kept_through(at, l, &given, &mut st, !step.grouped) {
                return;
            }
        }
    }

    /// Checks storing `h`, as a value of type `t`, in what the parameters `to` point
    /// to. Returns whether that's an error.
    fn goes_to_params(&mut self, at: (u32, u32), t: TyId, h: &Set, to: Vec<u32>) -> bool {
        for q in to {
            let param = LocalId(q - PARAM);
            for x in &h.0 {
                let same = *x == q
                    || *x < PARAM
                        && self.loans[*x as usize].place.root == Root::Local(param)
                        && self.loans[*x as usize].ways.contains(&Way::Mut);
                if !same && self.can(t, *x) {
                    let what = self.what(*x);
                    let name = self.local_name(param);
                    let m = format!("a value that borrows {what} goes into what {name} points to");
                    self.error(at, m, *x);
                    return true;
                }
            }
        }
        false
    }

    /// Checks what is left when the frame ends.
    fn leaves(&mut self, at: (u32, u32), st: &State) {
        // A vtable entry that returns its data as another interface value. Its caller
        // keeps track of the borrow (`term_step`).
        let up = self.f.kind == FuncKind::Glue
            && matches!(self.cx.m.ty(self.f.locals[0].ty), Ty::Dyn(_));
        let mut out = vec![LocalId(0)];
        if self.body() {
            out.extend((self.form.outer..self.f.locals.len()).map(|i| LocalId(i as u32)));
        }
        for l in out {
            if Some(l) == self.form.kept {
                continue;
            }
            let h = self.held(l, st);
            let t = self.f.locals[l.ix()].ty;
            let outer = l.0 != 0;
            for x in h.0 {
                if x >= PARAM {
                    let of = &self.f.locals[(x - PARAM) as usize];
                    let lent = of.kind != LocalKind::Owner || self.cx.facts(of.ty).refs;
                    // Something passed to a body only exists while the body runs.
                    if outer && x != PARAM + 1 && lent {
                        let m = format!(
                            "what is lent to the body stays in {} after it",
                            self.local_name(l)
                        );
                        self.error(at, m, x);
                    }
                    // An interface value in the result may hold what's held by one that
                    // the parameter points to. The caller sees that it comes back
                    // (`taken_back`). It can't hold a borrow of that memory itself,
                    // because `MakeDyn` rejects what the value's type names
                    // (`kept_for_good`).
                    let a = match self.cx.m.ty(of.ty) {
                        Ty::Ptr(a, _) => *a,
                        _ => of.ty,
                    };
                    let owned_dyn = self.cx.facts(a).dynv && !matches!(self.cx.m.ty(a), Ty::Dyn(_));
                    let says = self.cx.facts(t).refs || self.cx.facts(t).dynv && owned_dyn;
                    if !outer && !up && !says && self.cx.facts(of.ty).refs {
                        let what = self.what(x);
                        let m = format!("the result borrows {what}, which its type cannot say");
                        self.error(at, m, x);
                    }
                    continue;
                }
                let loan = &self.loans[x as usize];
                // The caller of a closure doesn't see what it stores where.
                let shut = outer && self.f.kind == FuncKind::Closure;
                // A thread may end, and its copy of a variable with it. So we treat that copy like
                // a variable of the function around the body, or of the closure.
                let of_thread = matches!(loan.place.root, Root::Global(g)
                    if self.cx.m.globals[g.ix()].per_thread);
                let here = match loan.place.root {
                    Root::Local(r) => r.ix() < self.form.outer || shut && r != l,
                    Root::Global(_) => of_thread && (!outer || shut),
                };
                let inside = loan
                    .ways
                    .iter()
                    .all(|w| *w == Way::In || of_thread && *w == Way::Own);
                if here && loan.kind != Kind::Bytes && inside {
                    let what = self.what(x);
                    let who = if outer {
                        self.local_name(l)
                    } else {
                        "the result".to_string()
                    };
                    let m = match loan.place.root {
                        Root::Local(r) if r.ix() >= self.form.outer => {
                            format!("a borrow of {what} stays in {who} after the closure")
                        }
                        Root::Global(_) => {
                            format!("{who} borrows {what}, which each thread has for itself")
                        }
                        _ => format!("{who} borrows {what}, which ends with the function"),
                    };
                    self.error(at, m, x);
                }
            }
        }
    }

    /// Nothing may be changed through a `&T`.
    fn through_read(&mut self, at: (u32, u32), acc: Acc, p: &Place, w: &[Way]) {
        if !matches!(acc, Acc::LendMut | Acc::Write | Acc::Move | Acc::Drop) {
            return;
        }
        let Some(i) = w.iter().rposition(|w| *w != Way::In && *w != Way::Own) else {
            return;
        };
        if w[i] != Way::Read {
            return;
        }
        if acc == Acc::Move {
            let (_, t) = self.cx.ways(self.f, p);
            if !self.cx.facts(t).owned {
                return;
            }
        }
        let mut q = p.clone();
        q.proj.truncate(i);
        let (what, name) = (self.place_name(p), self.place_name(&q));
        let m = format!("{} {what} through {name}, which is only read", verb(acc));
        self.error(at, m, u32::MAX);
    }

    /// A closure mustn't change what it captured as `&T`. Its value says that it
    /// doesn't, and whoever has the closure may rely on that.
    fn through_fixed(&mut self, at: (u32, u32), acc: Acc, p: &Place, w: &[Way]) {
        if !matches!(acc, Acc::LendMut | Acc::Write | Acc::Move | Acc::Drop) {
            return;
        }
        let fixed = matches!(p.root, Root::Local(l) if self.form.fixed.contains(&l));
        if !fixed || !w.iter().all(|w| matches!(w, Way::In | Way::Own)) {
            return;
        }
        if acc == Acc::Move && !self.cx.facts(self.cx.ways(self.f, p).1).owned {
            return;
        }
        let m = format!(
            "{} {}, which the closure has only to read",
            verb(acc),
            self.place_name(p)
        );
        self.error(at, m, u32::MAX);
    }

    /// Looks for an alive loan that forbids doing `acc` to `p`.
    #[allow(clippy::too_many_arguments)]
    fn access(
        &mut self,
        at: (u32, u32),
        acc: Acc,
        p: &Place,
        w: &[Way],
        alive: &Set,
        st: &State,
        but: Option<u32>,
    ) {
        let Some(ids) = self.by_root.get(&key(p.root)) else {
            return;
        };
        pay(ids.len() / 8);
        let mut mine = Vec::new();
        if w.contains(&Way::Cell) {
            mine = match but {
                Some(x) => self.loans[x as usize].guards.clone(),
                None => guards(self.form, &st.cells, p, w),
            };
        }
        let bad = ids.iter().copied().find(|x| {
            Some(*x) != but && alive.has(*x) && {
                let l = &self.loans[*x as usize];
                conflict(acc, p, w, &mine, l, st.begun.has(*x))
            }
        });
        if let Some(x) = bad {
            self.say(at, acc, &p.clone(), x);
        }
    }

    /// Checks what a step only reads, either directly or through a pointer created just
    /// for this step. Nothing the function itself does can interfere with that, but a
    /// task of a group may change the place at any time.
    fn beside_tasks(&mut self, step: &Step, at: (u32, u32), st: &State, after: &Set) {
        for op in step.ops.iter().filter(|o| o.acc == Acc::Look) {
            if !op.raw {
                self.access(at, Acc::Look, &op.place, &op.ways, after, st, None);
            }
            let through = op.ways.iter().any(|w| *w != Way::In);
            let Some(l) = op.place.root_local().filter(|_| through) else {
                continue;
            };
            for x in self.held(l, st).0 {
                if x < PARAM {
                    let l = &self.loans[x as usize];
                    let (p, w) = (l.place.clone(), l.ways.clone());
                    self.access(at, Acc::Look, &p, &w, after, st, Some(x));
                }
            }
        }
    }

    // ---- errors

    fn say(&mut self, at: (u32, u32), acc: Acc, p: &Place, x: u32) {
        let how = match self.loans[x as usize].kind {
            Kind::Mut => "borrowed to change it",
            _ => "borrowed",
        };
        let m = format!("{} {} while it is {how}", verb(acc), self.place_name(p));
        self.error(at, m, x);
    }

    fn what(&self, x: u32) -> String {
        match x >= PARAM {
            true => format!("what {} points to", self.local_name(LocalId(x - PARAM))),
            false => self.place_name(&self.loans[x as usize].place),
        }
    }

    fn local_name(&self, l: LocalId) -> String {
        self.form.local_name(l)
    }

    fn place_name(&self, p: &Place) -> String {
        self.cx.place_name(self.form, p)
    }

    fn error(&mut self, at: (u32, u32), m: String, x: u32) {
        let loan = self.loans.get(x as usize);
        let from = loan.map(|l| (l.at, format!("loan {x} {:?} {:?}", l.kind, l.place)));
        self.cx.wrong(self.id, at, m, from);
    }
}

impl Form {
    fn local_name(&self, l: LocalId) -> String {
        let f = &self.f;
        pay(1);
        if let Some(n) = &f.locals[l.ix()].name {
            return format!("`{n}`");
        }
        if l.ix() >= self.outer {
            return format!("the variable {} around the body", l.ix() - self.outer);
        }
        // For a temporary, use the name of the variable it's stored in.
        pay(f.weight());
        for b in &f.blocks {
            for s in &b.stmts {
                if let Stmt::Assign(p, Rvalue::Use(Operand::Move(q) | Operand::Copy(q))) = s {
                    if let (Some(p), Some(q)) = (p.as_local(), q.as_local()) {
                        if q == l {
                            if let Some(n) = &f.locals[p.ix()].name {
                                return format!("the value of `{n}`");
                            }
                        }
                    }
                }
            }
        }
        format!("a value without a name ({l})")
    }

    fn line_at(&self, b: usize, i: usize) -> (u32, u32) {
        entries::last_line(&self.f.blocks[b].stmts[..i]).unwrap_or(self.lines[b])
    }

    /// Line of the program at `at`. For inlined library code, that's the last
    /// program line before it.
    fn program_line(&self, m: &Module, at: (u32, u32)) -> Option<(u32, u32)> {
        let of = |stmts: &[Stmt]| {
            stmts.iter().rev().find_map(|s| match s {
                Stmt::Line(f, n) if !m.lib_files.contains(f) => Some((*f, *n)),
                _ => None,
            })
        };
        let first = at.0 as usize;
        if let Some(l) = of(&self.f.blocks[first].stmts[..at.1 as usize]) {
            return Some(l);
        }
        let mut before: Vec<Vec<usize>> = vec![Vec::new(); self.f.blocks.len()];
        for (b, blk) in self.f.blocks.iter().enumerate() {
            pay(1);
            for (to, _) in edges(&blk.term) {
                before[to.ix()].push(b);
            }
        }
        let mut seen = HashSet::new();
        let mut work = std::collections::VecDeque::from([first]);
        while let Some(b) = work.pop_front() {
            for p in &before[b] {
                pay(1);
                if seen.insert(*p) {
                    if let Some(l) = of(&self.f.blocks[*p].stmts) {
                        return Some(l);
                    }
                    work.push_back(*p);
                }
            }
        }
        None
    }
}

impl Cx<'_> {
    fn place_name(&self, form: &Form, p: &Place) -> String {
        let root = match p.root {
            Root::Local(l) => form.local_name(l),
            Root::Global(g) => format!("`{}`", self.m.globals[g.ix()].name),
        };
        if p.proj.is_empty() {
            return root;
        }
        let mut t = self.root_ty(&form.f, p.root);
        let mut variant = None;
        let mut s = String::new();
        for x in &p.proj {
            match (x, self.m.ty(t)) {
                (Proj::Field(i), Ty::Adt(a)) => {
                    let fs = match (&self.m.adts[a.ix()].kind, variant) {
                        (AdtKind::Record(fs), _) => Some(fs),
                        (AdtKind::Choice(vs), Some(v)) => vs.get(v as usize).map(|v| &v.fields),
                        _ => None,
                    };
                    let n = fs.and_then(|fs| fs.get(*i as usize));
                    s.push_str(&format!(".{}", n.map_or("?", |f| &f.name)));
                }
                (Proj::Field(i), Ty::Tuple(_)) => s.push_str(&format!(".{i}")),
                (Proj::Index(_) | Proj::ConstIndex(_), _) => s.push_str("[..]"),
                _ => {}
            }
            let Some((n, _)) = self.step(t, variant, x) else {
                break;
            };
            t = n;
            variant = match x {
                Proj::Variant(v) => Some(*v),
                _ => None,
            };
        }
        match (s.is_empty(), root.strip_suffix('`')) {
            (true, _) => root,
            (_, Some(r)) => format!("{r}{s}`"),
            _ => format!("`{s}` of {root}"),
        }
    }

    fn pos(&self, form: &Form, at: (u32, u32)) -> String {
        let (file, n) = form.line_at(at.0 as usize, at.1 as usize);
        match self.m.files.get(file as usize) {
            Some(f) => format!("{f}:{n}"),
            None if form.f.loc.is_empty() => "code made by the compiler".into(),
            None => form.f.loc.clone(),
        }
    }

    /// Records a violation in `id`, which may involve a borrow created
    /// at another step.
    fn wrong(&mut self, id: FuncId, at: (u32, u32), m: String, from: Option<((u32, u32), String)>) {
        let form = self.form(id);
        let mut said = m;
        if let Some((b, _)) = &from {
            said.push_str(&format!(" (borrowed at {})", self.pos(&form, *b)));
        }
        let text = format!("{}: {said}", self.pos(&form, at));
        #[cfg(feature = "internal-switches")]
        let text = match std::env::var_os("ZEX_ZIR_BORROW_AT") {
            Some(_) => format!("{text} [bb{}.{} {from:?}]", at.0, at.1),
            None => text,
        };
        let large = false;
        let line = form.line_at(at.0 as usize, at.1 as usize);
        self.errs.entry(id).or_default().insert(Wrong {
            at,
            text,
            large,
            line,
            said,
        });
    }

    /// Records that the analysis of `id` didn't finish.
    fn too_large(&mut self, id: FuncId, at: (u32, u32), what: &str) {
        let form = self.form(id);
        let text = format!("{}: {what}", self.pos(&form, at));
        let large = true;
        let line = form.line_at(at.0 as usize, at.1 as usize);
        let said = what.to_string();
        self.errs.entry(id).or_default().insert(Wrong {
            at,
            text,
            large,
            line,
            said,
        });
    }
}

/// For each `Cell` on the way to `p`: which borrow of its contents this belongs to.
fn guards(form: &Form, begun: &[u32], p: &Place, w: &[Way]) -> Vec<Option<u32>> {
    let at = w.iter().enumerate().filter(|x| *x.1 == Way::Cell);
    let of = |i: usize| {
        pay(1 + begun.len() / 4);
        let mut cell = p.clone();
        cell.proj.truncate(i);
        last_of(form, begun, &cell).map(|i| begun[i])
    };
    at.map(|x| of(x.0)).collect()
}

/// The innermost of the active borrows in `begun` of the contents of the cell `p`.
fn last_of(form: &Form, begun: &[u32], p: &Place) -> Option<usize> {
    begun
        .iter()
        .rposition(|b| form.cells.get(b).is_some_and(|c| c.1 == *p))
}

fn key(r: Root) -> u32 {
    match r {
        Root::Local(l) => l.0,
        Root::Global(g) => PARAM + g.0,
    }
}

fn verb(a: Acc) -> &'static str {
    match a {
        Acc::Look => "reads",
        Acc::Lend => "lends",
        Acc::LendMut => "lends (to change)",
        Acc::Write => "changes",
        Acc::Move => "moves",
        Acc::Drop => "drops",
    }
}

fn root(o: &Operand) -> Option<Root> {
    match o {
        Operand::Copy(p) | Operand::Move(p) => Some(p.root),
        Operand::Const(..) => None,
    }
}

/// The locals and globals that occur as the root of more than one operand.
fn roots_twice<'a>(os: impl Iterator<Item = &'a Operand>) -> HashSet<Root> {
    let mut seen = HashSet::new();
    os.filter_map(root).filter(|r| !seen.insert(*r)).collect()
}

/// Whether doing `acc` to `p` violates the loan `l`. `mine` are the `guards` of `p`.
fn conflict(acc: Acc, p: &Place, w: &[Way], mine: &[Option<u32>], l: &Loan, begun: bool) -> bool {
    let q = &l.place;
    for (a, b) in p.proj.iter().zip(&q.proj) {
        let apart = match (a, b) {
            (Proj::Field(i), Proj::Field(j)) => i != j,
            (Proj::Variant(i), Proj::Variant(j)) => i != j,
            (Proj::ConstIndex(i), Proj::ConstIndex(j)) => i != j,
            _ => false,
        };
        if apart {
            return false;
        }
    }
    let kills = matches!(acc, Acc::Move | Acc::Drop);
    // `p` is the lent place or lies inside it.
    let inside = p.proj.len() >= q.proj.len();
    let rest = match inside {
        true => &w[q.proj.len()..],
        false => &l.ways[p.proj.len()..],
    };
    if rest.contains(&Way::Read) || rest.contains(&Way::Raw) {
        return false;
    }
    // Two different borrows of a cell's contents are checked against each other at run
    // time. Within a single one, the contents are like any other place.
    let both = p.proj.len().min(q.proj.len());
    let cells = w[..both].iter().filter(|w| **w == Way::Cell).count();
    let mut both = mine.iter().zip(&l.guards).take(cells);
    if both.any(|(a, b)| a.is_some() && b.is_some() && a != b) {
        return false;
    }
    if !inside && rest.contains(&Way::Cell) && matches!(acc, Acc::Look | Acc::Lend) {
        return false;
    }
    if l.kind == Kind::Bytes {
        // Valid until the owner of the bytes ends.
        let owned = rest.iter().all(|w| matches!(w, Way::In | Way::Own));
        return owned && (kills || acc == Acc::LendMut);
    }
    if !begun && l.waits {
        // So far only the location of the place is known, and that has to stay valid.
        return match acc {
            Acc::Look | Acc::Lend => false,
            Acc::Write | Acc::LendMut => !l.still && !inside,
            Acc::Move | Acc::Drop => !inside && !rest.contains(&Way::Mut) || rest.is_empty(),
        };
    }
    let in_cell = inside && rest.contains(&Way::Cell);
    match acc {
        // Over before anything else happens, unless a task is running at the same time.
        Acc::Look => l.apart && l.kind == Kind::Mut && (inside || !rest.contains(&Way::Mut)),
        Acc::Lend => l.kind == Kind::Mut,
        Acc::Write => !(in_cell && l.kind == Kind::Read) && (inside || !rest.contains(&Way::Mut)),
        Acc::LendMut => !(in_cell && l.kind == Kind::Read),
        Acc::Move => !(in_cell && l.kind == Kind::Read),
        Acc::Drop => !(in_cell && l.kind == Kind::Read) && (inside || !rest.contains(&Way::Mut)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `fn f(_1: &str) { _2 = &mut _1.* }`, or the same with a `&mut str`. The checker
    /// rejects every program that would compile to the first.
    fn lends_parameter(mt: bool) -> Vec<String> {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let s = m.intern(Ty::Str);
        let (from, to) = (m.intern(Ty::Ptr(s, mt)), m.intern(Ty::Ptr(s, true)));
        let local = |ty, kind, name: &str| LocalDecl {
            ty,
            kind,
            name: Some(name.into()),
        };
        let p = Place::local(LocalId(1)).deref();
        m.funcs.push(Func {
            name: "f".into(),
            kind: FuncKind::User,
            params: 1,
            locals: vec![
                local(void, LocalKind::Ret, "r"),
                local(from, LocalKind::Plain, "a"),
                local(to, LocalKind::Plain, "b"),
            ],
            blocks: vec![Block {
                stmts: vec![
                    Stmt::Assign(Place::local(LocalId(2)), Rvalue::Ref(p, true)),
                    // Something has to use it.
                    Stmt::Assign(
                        Place::local(LocalId(2)).deref(),
                        Rvalue::Use(Operand::Copy(Place::local(LocalId(2)).deref())),
                    ),
                ],
                term: Terminator::Return,
                cleanup: false,
            }],
            loc: "f.zex:1".into(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        });
        check(&mut m).wrong
    }

    /// `fn f(_1: &List<int>) { _2 = move _1.*; drop _2 }`. In a real program
    /// `rights.rs` reports such a move first, so only this test covers the rule here.
    #[test]
    fn nothing_is_moved_out_through_a_pointer_to_read() {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let i = m.intern(Ty::Int(IntK::Int));
        let t = m.intern(Ty::List(i));
        let from = m.intern(Ty::Ptr(t, false));
        let local = |ty, kind| LocalDecl {
            ty,
            kind,
            name: Some("a".into()),
        };
        let to = Place::local(LocalId(2));
        let o = Operand::Move(Place::local(LocalId(1)).deref());
        let first = Block {
            stmts: vec![
                Stmt::Assign(to.clone(), Rvalue::Use(o)),
                Stmt::Init(LocalId(2)),
            ],
            term: Terminator::Drop {
                place: to,
                flag: None,
                target: BlockId(1),
                unwind: None,
            },
            cleanup: false,
        };
        let last = Block {
            stmts: Vec::new(),
            term: Terminator::Return,
            cleanup: false,
        };
        m.funcs.push(Func {
            name: "f".into(),
            kind: FuncKind::User,
            params: 1,
            locals: vec![
                local(void, LocalKind::Ret),
                local(from, LocalKind::Plain),
                local(t, LocalKind::Owner),
            ],
            blocks: vec![first, last],
            loc: "f.zex:1".into(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        });
        let errs = check(&mut m).wrong;
        let want = "moves `a` through `a`, which is only read";
        assert!(errs.iter().any(|e| e.contains(want)), "{errs:?}");
    }

    #[test]
    fn nothing_changes_through_a_pointer_to_read() {
        assert_eq!(lends_parameter(true), Vec::<String>::new());
        let errs = lends_parameter(false);
        assert!(
            errs.len() == 1 && errs[0].contains("which is only read"),
            "{errs:?}"
        );
    }

    /// `fn f(x: bool)`: fills an owner, then does `if x { c = 0 } else { c = 1 }` `k`
    /// times, each with its own `c`, and adds them all up at the end. Tracked together
    /// with the owner, that makes `2^k` paths.
    fn many_ways(k: usize) -> Found {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let b = m.intern(Ty::Bool);
        let s = m.intern(Ty::Str);
        let int = m.intern(Ty::Int(IntK::I32));
        let local = |ty, kind, name: Option<&str>| LocalDecl {
            ty,
            kind,
            name: name.map(Into::into),
        };
        let mut locals = vec![
            local(void, LocalKind::Ret, None),
            local(b, LocalKind::Plain, Some("x")),
            local(s, LocalKind::Owner, Some("s")),
            local(int, LocalKind::Plain, Some("t")),
        ];
        let code = |i: usize| Place::local(LocalId(4 + i as u32));
        let block = |stmts: Vec<Stmt>, term| Block {
            stmts,
            term,
            cleanup: false,
        };
        let set = |i: usize, v: i128| {
            let c = Operand::Const(Const::Int(v, IntK::I32), int);
            vec![Stmt::Assign(code(i), Rvalue::Use(c))]
        };
        let fill = Rvalue::Use(Operand::Const(Const::Str("a".into()), s));
        let s0 = LocalId(2);
        let first = vec![Stmt::Assign(Place::local(s0), fill), Stmt::Init(s0)];
        let mut blocks = vec![block(first, Terminator::Goto(BlockId(1)))];
        for i in 0..k {
            let at = 1 + 3 * i as u32;
            let x = Operand::Copy(Place::local(LocalId(1)));
            let (yes, no, next) = (BlockId(at + 1), BlockId(at + 2), BlockId(at + 3));
            blocks.push(block(Vec::new(), Terminator::Branch(x, yes, no)));
            blocks.push(block(set(i, 0), Terminator::Goto(next)));
            blocks.push(block(set(i, 1), Terminator::Goto(next)));
        }
        let t = Place::local(LocalId(3));
        let add = |i: usize| {
            let (a, c) = (Operand::Copy(t.clone()), Operand::Copy(code(i)));
            Stmt::Assign(t.clone(), Rvalue::BinOp(BinOp::Add, a, c))
        };
        blocks.push(block((0..k).map(add).collect(), Terminator::Return));
        locals.extend((0..k).map(|_| local(int, LocalKind::Plain, None)));
        m.funcs.push(Func {
            name: "f".into(),
            kind: FuncKind::User,
            params: 1,
            locals,
            blocks,
            loc: "f.zex:1".into(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        });
        check(&mut m)
    }

    /// The check rejects a function that it can't analyse completely.
    #[test]
    fn too_many_ways_is_refused() {
        let few = many_ways(4);
        assert!(few.wrong.is_empty(), "{:?}", few.wrong);
        assert!(few.large.is_empty(), "{:?}", few.large);
        let many = many_ways(18);
        assert!(many.wrong.is_empty(), "{:?}", many.wrong);
        let large = &many.large;
        let text = "`s` may be moved in too many ways";
        assert!(large.len() == 1 && large[0].contains(text), "{large:?}");
    }
}
