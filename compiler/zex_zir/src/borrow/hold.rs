//! Rejects storing a value that holds a borrow in memory that
//! outlives what it borrows.
//!
//! `views.rs` decides from types alone where a view may be stored.
//! This is about what a type can't tell: a closure that borrows, or a
//! `Seq` or `Lend` that's still alive. Works on the types after
//! generics have been expanded.
//!
//! Memory that lives longer is memory reached through a pointer. There are three
//! ways for a value to get there that the rest of the check doesn't see:
//!
//! - A call may keep what it's given wherever a `&mut` argument leads, or a `&`
//!   that leads to a `Cell`, at any depth: `push`, `insert`, `m[k] = v`,
//!   `Cell.set`, `Deque.push_back`. That goes for callees whose body isn't checked
//!   for it (functions in `lib/`, which write through raw pointers, function
//!   values, interface methods, runtime operations), and for any callee when it
//!   comes to the borrows of a closure that's moved into the call.
//! - A write through a raw pointer that the compiler created into a local, as for
//!   the elements of a list literal. The local then holds what's written.
//! - A write behind a `shared`, a `weak` or raw memory, or a call that may store
//!   something there. As far as we know, others may own that memory forever, so any
//!   borrow in it is an error.
//!
//! From then on we track what the memory holds like any other loan. If the owner of
//! the borrowed value goes away first, the error is reported there.

use super::*;

/// What this part of the check caches about types.
#[derive(Default)]
pub(super) struct Hold {
    holds: HashMap<TyId, bool>,
    /// Types of the values in memory of a type (`Cx::vals`).
    vals: HashMap<(TyId, How), Rc<HashSet<TyId>>>,
    /// `Flow::raw_from` for each function.
    raw_from: HashMap<FuncId, Rc<HashMap<LocalId, Option<Place>>>>,
}

/// What code may do with memory it's given (`Cx::vals`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum How {
    See,
    Write,
    Shut,
    /// What's behind a pointer in it, i.e. memory that isn't part of the value itself.
    Behind,
    /// What's behind a `shared`, a `weak` or raw memory in it, i.e. memory that has
    /// other owners too, or whose owner we don't know.
    Shared,
}

impl Cx<'_> {
    /// Whether a value of type `t` can hold a borrow. The match lists every type, and
    /// unknown ones count as holding one.
    pub(super) fn holds(&mut self, t: TyId) -> bool {
        if let Some(h) = self.hold.holds.get(&t) {
            return *h;
        }
        let m = self.m;
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        let mut out = false;
        while let Some(x) = work.pop() {
            pay(1);
            let next: Vec<TyId> = match m.ty(x) {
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
                // Just code, without an environment.
                | Ty::FnPtr(..)
                | Ty::CFn(..) => Vec::new(),
                // A borrow, a closure or sequence that may borrow what it uses, or an interface
                // value, whose type doesn't say.
                Ty::Ptr(..) | Ty::Seq(..) | Ty::Fn(..) | Ty::Dyn(_) => {
                    out = true;
                    break;
                }
                // Memory of a `lib/` type, such as the elements of a `Deque`. It
                // contains values of type `a`. The pointer itself is something this
                // check doesn't track.
                Ty::Raw(a) => vec![*a],
                Ty::Tuple(ts) => ts.clone(),
                Ty::Adt(a) => match &m.adts[a.ix()].kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    AdtKind::Choice(vs) => {
                        vs.iter().flat_map(|v| v.fields.iter().map(|f| f.ty)).collect()
                    }
                },
                Ty::Opt(a)
                | Ty::List(a)
                | Ty::Set(a)
                | Ty::Range(a)
                | Ty::Array(a, _)
                | Ty::Cell(a)
                | Ty::Box(a) => vec![*a],
                // With `lenient`, nothing in there holds a borrow (`check_with`).
                Ty::Shared(_) | Ty::Weak(_) if self.lenient => Vec::new(),
                Ty::Shared(a) | Ty::Weak(a) => vec![*a],
                Ty::Res(a, b) | Ty::Map(a, b) => vec![*a, *b],
            };
            work.extend(next.into_iter().filter(|p| seen.insert(*p)));
        }
        self.hold.holds.insert(t, out);
        out
    }

    /// Types of the values found in memory of type `t`, going through owned parts,
    /// raw memory and borrows. `See` gives everything that code can read once it has
    /// such a value. `Write` and `Shut` give what it can write there, if it may
    /// change the value itself or only read it, respectively: whatever is behind a
    /// `&mut`, inside a `Cell` or in raw memory. `Behind` gives what's behind a
    /// pointer, a `shared` or raw memory in it, because raw memory may belong to
    /// someone else. `Shared` gives what can be written behind a `shared`, a `weak`
    /// or raw memory in it (`others_vals`).
    pub(super) fn vals(&mut self, t: TyId, how: How) -> Rc<HashSet<TyId>> {
        if let Some(v) = self.hold.vals.get(&(t, how)) {
            return v.clone();
        }
        if how == How::Shared {
            let r = Rc::new(self.others_vals(t));
            self.hold.vals.insert((t, how), r.clone());
            return r;
        }
        let m = self.m;
        // The flag says whether what's there can be written or, with `Behind`, whether
        // it's behind a pointer.
        let see = how == How::See;
        let start = (t, see || how == How::Write);
        let behind = how == How::Behind;
        let mut seen = HashSet::from([start]);
        let mut work = vec![start];
        let mut out = HashSet::new();
        while let Some((x, open)) = work.pop() {
            pay(1);
            if open || see {
                out.insert(x);
            }
            let next: Vec<(TyId, bool)> = match m.ty(x) {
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
                | Ty::FnPtr(..)
                | Ty::CFn(..)
                // What's inside a closure, sequence or interface value isn't memory
                // that a call can name.
                | Ty::Fn(..)
                | Ty::Seq(..)
                | Ty::Dyn(_) => Vec::new(),
                Ty::Ptr(a, mt) => vec![(*a, behind || open && *mt)],
                // Memory of a `lib/` type, which the type's own code writes to.
                Ty::Raw(a) => vec![(*a, true)],
                Ty::Cell(a) => vec![(*a, open || !behind)],
                Ty::Tuple(ts) => ts.iter().map(|p| (*p, open)).collect(),
                Ty::Adt(a) => match &m.adts[a.ix()].kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| (f.ty, open)).collect(),
                    AdtKind::Choice(vs) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| (f.ty, open)))
                        .collect(),
                },
                Ty::Opt(a)
                | Ty::List(a)
                | Ty::Set(a)
                | Ty::Range(a)
                | Ty::Array(a, _)
                | Ty::Box(a) => vec![(*a, open)],
                // There are other owners, so only what's in a `Cell` can change.
                Ty::Shared(a) | Ty::Weak(a) => vec![(*a, behind)],
                Ty::Res(a, b) | Ty::Map(a, b) => vec![(*a, open), (*b, open)],
            };
            for p in next {
                // Seen as writable already covers seen as read-only.
                if !p.1 && seen.contains(&(p.0, true)) {
                    continue;
                }
                if seen.insert(p) {
                    work.push(p);
                }
            }
        }
        let r = Rc::new(out);
        self.hold.vals.insert((t, how), r.clone());
        r
    }

    /// Implements `vals` for `Shared`: types of the values that can be written in
    /// memory that may have other owners, starting from memory of type `t`. What's
    /// behind a `shared` or `weak` is read-only (spec §20.2). Code can only change it
    /// inside a `Cell` in there (`edit`, `set`), through a `&mut` stored there, or in
    /// raw memory there, which is how `lib/` code writes. A `Lend<mut T>` of something
    /// in there is one of these cases as well, since it's lent by `edit` or by code
    /// that was given a `&mut` or raw memory. So we don't count what's behind a
    /// `shared` unless one of these is on the way, but then we count everything that
    /// the `Cell`, `&mut` or raw memory leads to. Raw memory always counts as having an
    /// unknown owner, wherever it is.
    fn others_vals(&mut self, t: TyId) -> HashSet<TyId> {
        // Where a value is: in the value we started from (which the callee is given to
        // own, so it isn't anyone else's memory), behind a `shared` or `weak` where it's
        // read-only, or somewhere in other owners' memory where it can be written.
        #[derive(Clone, Copy, PartialEq, Eq, Hash)]
        enum At {
            Own,
            Read,
            Open,
        }
        let m = self.m;
        let mut seen = HashSet::from([(t, At::Own)]);
        let mut work = vec![(t, At::Own)];
        let mut out = HashSet::new();
        while let Some((x, at)) = work.pop() {
            pay(1);
            // We don't know the type of what's inside an interface value, and it may well
            // contain a `Cell` or raw memory.
            let hides = at == At::Read && matches!(m.ty(x), Ty::Dyn(_));
            if at == At::Open || hides {
                out.insert(x);
            }
            let next: Vec<(TyId, At)> = match m.ty(x) {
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
                | Ty::FnPtr(..)
                | Ty::CFn(..)
                // As in `vals`, not memory that a call can name.
                | Ty::Fn(..)
                | Ty::Seq(..)
                | Ty::Dyn(_) => Vec::new(),
                Ty::Ptr(a, mt) => {
                    let to = match at {
                        At::Read if *mt => At::Open,
                        at => at,
                    };
                    vec![(*a, to)]
                }
                Ty::Raw(a) => vec![(*a, At::Open)],
                Ty::Cell(a) => {
                    let to = match at {
                        At::Own => At::Own,
                        At::Read | At::Open => At::Open,
                    };
                    vec![(*a, to)]
                }
                Ty::Shared(a) | Ty::Weak(a) => {
                    let to = match at {
                        At::Own | At::Read => At::Read,
                        // A handle that gets written there may have been created by the code
                        // from anything it has.
                        At::Open => At::Open,
                    };
                    vec![(*a, to)]
                }
                Ty::Tuple(ts) => ts.iter().map(|p| (*p, at)).collect(),
                Ty::Adt(a) => match &m.adts[a.ix()].kind {
                    AdtKind::Record(fs) => fs.iter().map(|f| (f.ty, at)).collect(),
                    AdtKind::Choice(vs) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().map(|f| (f.ty, at)))
                        .collect(),
                },
                Ty::Opt(a)
                | Ty::List(a)
                | Ty::Set(a)
                | Ty::Range(a)
                | Ty::Array(a, _)
                | Ty::Box(a) => vec![(*a, at)],
                Ty::Res(a, b) | Ty::Map(a, b) => vec![(*a, at), (*b, at)],
            };
            for p in next {
                if seen.insert(p) {
                    work.push(p);
                }
            }
        }
        out
    }
}

impl Flow<'_, '_> {
    /// Whether the callee may store its arguments wherever they lead, because its body
    /// isn't checked for doing so.
    pub(super) fn open_call(&self, c: &Callee) -> bool {
        match c {
            Callee::Func(g) | Callee::Known(g) => self.cx.m.func(*g).is_lib(),
            Callee::C(_) | Callee::CValue => false,
            Callee::Intrinsic(..) | Callee::Value | Callee::Virtual(..) => true,
        }
    }

    /// Whether a value of type `e` may hold the loan `x`. That includes whatever is
    /// behind a `shared` or `weak` in it, since we don't know better.
    fn holds_loan(&mut self, e: TyId, x: u32) -> bool {
        if !self.cx.holds(e) {
            return false;
        }
        self.can(e, x)
    }

    /// Handles what a call may keep. An open callee (`open_call`) may keep whatever its
    /// arguments hold. Any callee may keep what's held by a value that contains a
    /// function or interface value and is moved into the call. It goes into the memory
    /// that each `&mut` argument, or a `&` to a `Cell` or to raw memory, leads to at
    /// any depth, provided that a value in there can be one that the argument has.
    /// That's an error if a parameter leads to that memory, or if it has other owners
    /// too (`keep_behind`).
    pub(super) fn kept_by_open_call(
        &mut self,
        step: &Step,
        at: (u32, u32),
        st: &mut State,
        brought: &[Set],
        look: bool,
    ) {
        if !step.call {
            return;
        }
        // The function that passes a task to a group doesn't call anything it's given, and
        // doesn't keep it beyond the lifetime of the group, which holds it (see below).
        if look && !step.grouped {
            self.given_to_code(step, at, brought);
        }
        let m = self.cx.m;
        // Where it may go: the pointer, and the types of values that may be written there.
        // The pointer is `None` for a value that leads to memory others may own, i.e. a
        // `shared` or `weak` handle or raw memory.
        let mut to: Vec<(usize, Option<LocalId>, Rc<HashSet<TyId>>)> = Vec::new();
        for (i, op) in step.ops.iter().enumerate() {
            let (Some(l), Ty::Ptr(..)) = (op.place.as_local(), m.ty(op.ty)) else {
                let w = self.cx.vals(op.ty, How::Shared);
                pay(1 + w.len() / 8);
                let w: HashSet<TyId> = w.iter().copied().filter(|e| self.cx.holds(*e)).collect();
                if !w.is_empty() {
                    to.push((i, None, Rc::new(w)));
                }
                continue;
            };
            let w = self.cx.vals(op.ty, How::Write);
            pay(1 + w.len() / 8);
            // Only values that can hold a borrow matter here.
            let w: HashSet<TyId> = w
                .iter()
                .copied()
                .filter(|e| *e != op.ty && self.cx.holds(*e))
                .collect();
            if !w.is_empty() {
                to.push((i, Some(l), Rc::new(w)));
            }
            // The callee may also write a `shared` or `weak` there that it creates from its
            // arguments, as with the result below. For bodies in `lib/` that's checked
            // where they are called.
            if let (&Ty::Ptr(a, mt), false) = (m.ty(op.ty), self.f.is_lib()) {
                if mt || self.cx.has_cell(a) {
                    let w = self.behind_shared(a);
                    if !w.is_empty() {
                        to.push((i, None, Rc::new(w)));
                    }
                }
            }
        }
        // Now the result. If the callee creates a `shared` from its arguments,
        // that's memory others may own as well. Bodies in `lib/` are left to the
        // callers' checks, as with the pointers above: what such a body creates
        // and keeps can only get out through its result or to where its
        // arguments lead (`List.at` and `Map.val` return a raw pointer into the
        // value's own memory).
        if let (Some(t), false) = (step.dest_ty, self.f.is_lib()) {
            let w = self.behind_shared(t);
            if !w.is_empty() {
                to.push((usize::MAX, None, Rc::new(w)));
            }
        }
        if to.is_empty() {
            return;
        }
        for (i, l, w) in to {
            // We don't know what's inside an interface value that may be written there,
            // so a closure may end up in it. A view can't, because no interface value
            // may own one (E0726).
            let dyn_w = w.iter().any(|e| matches!(m.ty(*e), Ty::Dyn(_)));
            let (mut h, mut h_dyn) = (Set::default(), Set::default());
            for (j, (op, b)) in step.ops.iter().zip(brought).enumerate() {
                // What the pointer itself brings is already in that memory.
                if j == i {
                    continue;
                }
                // A callee with a checked body only keeps what function and interface values hold.
                let any = self.cx.facts(op.ty).any;
                if !step.open && !(op.acc == Acc::Move && any) {
                    continue;
                }
                // The rest of a statement, passed to a generator. The generator's
                // code has no name for it and can only continue with it (`yield`),
                // see `given_back`.
                if self.goes_on(&op.place) {
                    continue;
                }
                let have = self.cx.vals(op.ty, How::See);
                pay(1 + have.len() / 8 + b.0.len() / 4);
                let both: Vec<TyId> = have
                    .iter()
                    .copied()
                    .filter(|e| w.contains(e) || dyn_w && any && self.cx.holds(*e))
                    .collect();
                // A function or interface value only holds what went into one (`fn_part`, see
                // `given`), and not what's borrowed by the value it was taken from. An `own fc`
                // field of a view, for example, brings none of the view's loans. A callee whose
                // body is checked can keep nothing but that part.
                let fp = self.fn_part(b);
                for x in &b.0 {
                    let in_fn = fp.has(*x);
                    if !step.open && !in_fn {
                        continue;
                    }
                    let through = |e: &TyId| in_fn || !matches!(m.ty(*e), Ty::Fn(..) | Ty::Dyn(_));
                    if both.iter().any(|e| through(e) && self.holds_loan(*e, *x)) {
                        h.add(*x);
                        // A closure in there can be stored anywhere it reaches.
                        if dyn_w && any {
                            h_dyn.add(*x);
                        }
                    }
                }
            }
            if h.0.is_empty() {
                continue;
            }
            let Some(l) = l else {
                if look {
                    self.goes_to_others(at, &w, &h);
                }
                continue;
            };
            let (params, others) = self.keep_behind(l, &w, &h, st);
            if look {
                self.goes_into_params(at, &w, &h, params);
                if others {
                    self.goes_to_others(at, &w, &h);
                } else if !h_dyn.0.is_empty() {
                    self.goes_to_others(at, &w, &h_dyn);
                }
            }
        }
    }

    /// Types that can hold a borrow behind a `shared` or `weak` owned by a value of
    /// type `t`, which a callee may have created. A pointer or raw memory in it leads
    /// to memory that existed before.
    fn behind_shared(&mut self, t: TyId) -> HashSet<TyId> {
        let m = self.cx.m;
        let mut out = HashSet::new();
        let mut seen = HashSet::from([t]);
        let mut work = vec![t];
        while let Some(x) = work.pop() {
            if let Ty::Shared(a) | Ty::Weak(a) = m.ty(x) {
                let v = self.cx.vals(*a, How::See);
                pay(1 + v.len() / 8);
                out.extend(v.iter().copied().filter(|e| self.cx.holds(*e)));
            }
            for p in self.cx.parts(x) {
                if seen.insert(p) {
                    work.push(p);
                }
            }
        }
        out
    }

    /// Checks calls in which something is or contains a function, sequence or interface
    /// value, even behind a `shared` or `weak`: the callee itself or one of the
    /// arguments. Its code may keep a function or interface value that it's given to
    /// own, and the check of its body doesn't take responsibility for what that one
    /// borrows (`lent`). We don't know where it's kept. For all this function can tell,
    /// it's memory that others may own as well.
    fn given_to_code(&mut self, step: &Step, at: (u32, u32), brought: &[Set]) {
        let m = self.cx.m;
        let opaque: Vec<usize> = (0..step.ops.len())
            .filter(|i| {
                let v = self.cx.vals(step.ops[*i].ty, How::See);
                pay(1 + v.len() / 8);
                v.iter()
                    .any(|e| matches!(m.ty(*e), Ty::Fn(..) | Ty::Seq(..) | Ty::Dyn(_)))
            })
            .collect();
        if opaque.is_empty() {
            return;
        }
        for (j, (op, b)) in step.ops.iter().zip(brought).enumerate() {
            if op.acc != Acc::Move || !opaque.iter().any(|i| *i != j) || !self.cx.facts(op.ty).any {
                continue;
            }
            if self.goes_on(&op.place) {
                continue;
            }
            let have = self.cx.vals(op.ty, How::See);
            let w: HashSet<TyId> = have
                .iter()
                .copied()
                .filter(|e| matches!(m.ty(*e), Ty::Fn(..) | Ty::Dyn(_)))
                .collect();
            let h = self.fn_part(b);
            if !h.0.is_empty() {
                self.goes_to_others(at, &w, &h);
            }
        }
    }

    /// Whether memory of type `t` can contain a value of a type in `w`, looked at
    /// according to `how`.
    fn meets(&mut self, t: TyId, how: How, w: &HashSet<TyId>) -> bool {
        let v = self.cx.vals(t, how);
        pay(1 + v.len() / 8);
        v.iter().any(|e| w.contains(e))
    }

    /// Stores `h` in every local whose memory the pointer `l` leads to, at any depth.
    /// Follows every mutable loan, and every read-only loan of memory with a `Cell` or
    /// raw memory in it, as long as a value of a type in `w` can be written there.
    /// Returns the parameters that lead there, and whether any of that memory has other
    /// owners: it's behind a `shared` or `weak` (other handles to it have no loan we
    /// could follow) or in a global. Such memory lives for as long as any of its
    /// owners, and no loan here tells how long that is.
    fn keep_behind(
        &mut self,
        l: LocalId,
        w: &HashSet<TyId>,
        h: &Set,
        st: &mut State,
    ) -> (Vec<u32>, bool) {
        let mut seen = HashSet::from([l]);
        let mut work = vec![l];
        let mut params = Vec::new();
        let mut others = false;
        while let Some(x) = work.pop() {
            for y in self.held(x, st).0 {
                if y >= PARAM {
                    // What a parameter leads to doesn't belong to this function, but a value
                    // it's given to own does.
                    let of = self.f.locals[(y - PARAM) as usize].ty;
                    if !params.contains(&y) && self.meets(of, How::Behind, w) {
                        params.push(y);
                    }
                    continue;
                }
                let loan = &self.loans[y as usize];
                let (kind, ty, root) = (loan.kind, loan.ty, loan.place.root);
                // Through a read-only loan, only what's in a `Cell` or raw
                // memory can change.
                let write = match kind {
                    Kind::Mut => true,
                    Kind::Read => self.meets(ty, How::Shut, w),
                    Kind::Bytes => false,
                };
                if !write {
                    continue;
                }
                let Root::Local(r) = root else {
                    others = true;
                    continue;
                };
                let of = self.f.locals[r.ix()].ty;
                if self.meets(of, How::Shared, w) {
                    others = true;
                }
                if seen.insert(r) {
                    if self.meets(ty, How::See, w) {
                        self.keep_in(r, h, st);
                    }
                    work.push(r);
                }
            }
        }
        (params, others)
    }

    /// Makes local `r` hold `h` as well, except for loans of its own places.
    fn keep_in(&mut self, r: LocalId, h: &Set, st: &mut State) {
        let Some(n) = self.num[r.ix()] else { return };
        let mut add = Set::default();
        for x in &h.0 {
            let own = *x < PARAM && self.loans[*x as usize].place.root == Root::Local(r);
            if !own {
                add.add(*x);
            }
        }
        if !add.0.is_empty() {
            st.held.entry(n).or_default().join(&add);
        }
    }

    /// Whether this function is responsible for `x` when it goes into memory it doesn't
    /// own. It isn't for borrows of a parameter whose type contains no pointer: if
    /// there's a closure inside, that gets checked where it's created. It is, however,
    /// if the parameter's raw memory holds borrows.
    fn lent(&mut self, x: u32) -> bool {
        match x.checked_sub(PARAM) {
            None => true,
            Some(i) => {
                let of = self.f.locals[i as usize].ty;
                let facts = self.cx.facts(of);
                facts.refs || !facts.any && self.cx.holds(of)
            }
        }
    }

    /// Checks storing `h` in what the parameters `to` point to. That's an error unless
    /// it comes from the same parameter.
    fn goes_into_params(&mut self, at: (u32, u32), w: &HashSet<TyId>, h: &Set, to: Vec<u32>) {
        let w: Vec<TyId> = w.iter().copied().collect();
        for q in to {
            let param = LocalId(q - PARAM);
            for x in &h.0 {
                let same = *x == q
                    || *x < PARAM
                        && self.loans[*x as usize].place.root == Root::Local(param)
                        && self.loans[*x as usize].ways.contains(&Way::Mut);
                if same || !self.lent(*x) {
                    continue;
                }
                if w.iter().any(|e| self.holds_loan(*e, *x)) {
                    let what = self.what(*x);
                    let name = self.local_name(param);
                    let m = format!("a value that borrows {what} goes into what {name} points to");
                    self.error(at, m, *x);
                    return;
                }
            }
        }
    }

    /// Checks a write through a place. If the path goes behind a `shared`, a `weak` or
    /// raw memory, what's written may have other owners for longer than any loan here
    /// can tell. The same is true if a pointer on the path leads to such memory
    /// (`keep_behind`), like the one from `edit` on a `Cell` behind a `shared`. It's an
    /// error for every borrow that this function is responsible for.
    pub(super) fn written_for_others(
        &mut self,
        p: &Place,
        t: TyId,
        h: &Set,
        at: (u32, u32),
        st: &State,
    ) {
        let m = self.cx.m;
        let mut behind = false;
        for (k, pr) in p.proj.iter().enumerate() {
            if *pr != Proj::Deref {
                continue;
            }
            pay(1);
            let q = Place {
                root: p.root,
                proj: p.proj[..k].to_vec(),
            };
            // Unknown type, assume the worst.
            behind |= match m.place_ty(self.f, &q) {
                Ok(b) => matches!(m.ty(b), Ty::Shared(_) | Ty::Weak(_) | Ty::Raw(_)),
                Err(_) => true,
            };
        }
        if !self.cx.holds(t) {
            return;
        }
        let w = HashSet::from([t]);
        // Bodies in `lib/` write to their raw memory through such pointers. Where that
        // leads is checked at their callers, as in `kept_by_raw`.
        if !behind && !self.f.is_lib() && p.proj.contains(&Proj::Deref) {
            if let Root::Local(l) = p.root {
                let mut st = st.copy();
                behind = self.keep_behind(l, &w, h, &mut st).1;
            }
        }
        if behind {
            self.goes_to_others(at, &w, h);
        }
    }

    /// Checks the moment when memory that will have other owners is first filled, i.e.
    /// when a `shared` is made from a value (`Rvalue::SharedNew`). A `weak` only ever
    /// comes from a `shared`, and later writes go through `written_for_others`.
    pub(super) fn made_for_others(&mut self, step: &Step, h: &Set, at: (u32, u32)) {
        let Some(t) = step.dest_ty else { return };
        let t = match self.cx.m.ty(t) {
            Ty::Shared(a) => *a,
            _ => t,
        };
        // Not skipped for `lenient`: here the value holds the borrow because of what it's
        // made from, not because of what we assume about memory behind a `shared`.
        if self.cx.holds(t) {
            self.say_others(at, &HashSet::from([t]), h);
        }
    }

    /// Checks storing `h` in memory that has other owners too, which is an error for any borrow.
    fn goes_to_others(&mut self, at: (u32, u32), w: &HashSet<TyId>, h: &Set) {
        // The check with `lenient` skips this (`check_with`).
        if !self.cx.lenient {
            self.say_others(at, w, h);
        }
    }

    fn say_others(&mut self, at: (u32, u32), w: &HashSet<TyId>, h: &Set) {
        let w: Vec<TyId> = w.iter().copied().collect();
        for x in &h.0 {
            if !self.lent(*x) {
                continue;
            }
            if w.iter().any(|e| self.holds_loan(*e, *x)) {
                let what = self.what(*x);
                let m = format!(
                    "a value that borrows {what} goes into memory that others may own too (behind `shared`, `weak`, raw memory, an interface value or a global)"
                );
                self.error(at, m, *x);
                return;
            }
        }
    }

    /// Maps each raw pointer that's a local, but not a parameter, to the place it's
    /// copied from, provided it's assigned exactly once, as a whole, and by such a
    /// copy. `Form::d` can't tell us, as it counts a write through the pointer, which
    /// is a write to a part of the local, as another value.
    fn raw_from(&mut self) -> Rc<HashMap<LocalId, Option<Place>>> {
        if let Some(r) = self.cx.hold.raw_from.get(&self.id) {
            return r.clone();
        }
        let (m, f) = (self.cx.m, self.f);
        pay(f.weight());
        let mut out: HashMap<LocalId, Option<Place>> = HashMap::new();
        let raw = |l: LocalId| l.ix() > f.params && matches!(m.ty(f.locals[l.ix()].ty), Ty::Raw(_));
        for b in &f.blocks {
            for s in &b.stmts {
                let Stmt::Assign(p, r) = s else { continue };
                let Some(l) = p.as_local().filter(|l| raw(*l)) else {
                    continue;
                };
                let q = match r {
                    Rvalue::Use(Operand::Copy(q) | Operand::Move(q))
                    | Rvalue::Cast(Operand::Copy(q) | Operand::Move(q), _) => Some(q.clone()),
                    _ => None,
                };
                let once = !out.contains_key(&l);
                out.insert(l, q.filter(|_| once));
            }
            if let Terminator::Call { dest, .. } = &b.term {
                if let Some(l) = dest.as_local().filter(|l| raw(*l)) {
                    out.insert(l, None);
                }
            }
        }
        let r = Rc::new(out);
        self.cx.hold.raw_from.insert(self.id, r.clone());
        r
    }

    /// Handles a write through a raw pointer. The local that the compiler created
    /// the pointer into then holds what's written. If we don't know where a
    /// pointer comes from, writing something that holds a borrow through it is an
    /// error in program code.
    pub(super) fn kept_by_raw(
        &mut self,
        p: &Place,
        h: &Set,
        st: &mut State,
        look: Option<(u32, u32)>,
    ) {
        if h.0.is_empty() || self.f.is_lib() {
            return;
        }
        let Root::Local(mut l) = p.root else { return };
        let from = self.raw_from();
        for _ in 0..=from.len() {
            pay(1);
            let Some(Some(q)) = from.get(&l) else { break };
            let Root::Local(r) = q.root else { break };
            if q.proj.is_empty() && from.contains_key(&r) {
                l = r;
                continue;
            }
            if q.proj.contains(&Proj::Deref) {
                break;
            }
            // Part of an owner, e.g. the header of a list.
            self.keep_in(r, h, st);
            return;
        }
        if let (Some(at), Some(x)) = (look, h.0.first().copied()) {
            let what = self.what(x);
            let m = format!("a value that borrows {what} is written where a raw pointer leads");
            self.error(at, m, x);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The types used below, and a library function for each thing
    /// the program does.
    struct Made {
        m: Module,
        list_v: TyId,
        v: TyId,
        ptr_list_int: TyId,
        void: TyId,
        /// `make_ints`, `make_views`, `push`, `look`.
        lib: [FuncId; 4],
    }

    fn lib_fn(m: &mut Module, name: &str, params: Vec<TyId>, ret: TyId) -> FuncId {
        let mut locals = vec![LocalDecl {
            ty: ret,
            kind: LocalKind::Ret,
            name: None,
        }];
        let n = params.len();
        locals.extend(params.into_iter().map(|ty| LocalDecl {
            ty,
            kind: LocalKind::Plain,
            name: None,
        }));
        m.funcs.push(Func {
            name: name.into(),
            kind: FuncKind::User,
            params: n,
            locals,
            // Not analysed, since it writes through raw pointers.
            blocks: Vec::new(),
            loc: "lib.zex:1".into(),
            lib: true,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        });
        FuncId(m.funcs.len() as u32 - 1)
    }

    /// `view type V { xs: List<int> }`, plus `List<V>` with the library
    /// functions for it.
    fn made() -> Made {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let int = m.intern(Ty::Int(IntK::I64));
        let list_int = m.intern(Ty::List(int));
        let ptr_list_int = m.intern(Ty::Ptr(list_int, false));
        m.adts.push(AdtDef {
            name: "V".into(),
            kind: AdtKind::Record(vec![FieldDef {
                name: "xs".into(),
                ty: ptr_list_int,
            }]),
            layout: Layout::default(),
            user_drop: None,
            own_clone: false,
            lib: false,
            view: true,
        });
        let v = m.intern(Ty::Adt(AdtId(0)));
        let list_v = m.intern(Ty::List(v));
        let (mut_list_v, ref_list_v) = (
            m.intern(Ty::Ptr(list_v, true)),
            m.intern(Ty::Ptr(list_v, false)),
        );
        let lib = [
            lib_fn(&mut m, "alloc.make_ints", Vec::new(), list_int),
            lib_fn(&mut m, "alloc.make_views", Vec::new(), list_v),
            lib_fn(&mut m, "alloc.push", vec![mut_list_v, v], void),
            lib_fn(&mut m, "alloc.look", vec![ref_list_v], void),
        ];
        Made {
            m,
            list_v,
            v,
            ptr_list_int,
            void,
            lib,
        }
    }

    fn call(f: FuncId, args: Vec<Operand>, dest: u32, to: u32) -> Terminator {
        Terminator::Call {
            callee: Callee::Func(f),
            args,
            dest: Place::local(LocalId(dest)),
            target: Some(BlockId(to)),
            unwind: None,
        }
    }

    fn block(stmts: Vec<Stmt>, term: Terminator) -> Block {
        Block {
            stmts,
            term,
            cleanup: false,
        }
    }

    fn drop(l: u32, to: u32) -> Terminator {
        Terminator::Drop {
            place: Place::local(LocalId(l)),
            flag: None,
            target: BlockId(to),
            unwind: None,
        }
    }

    fn copy(l: u32) -> Operand {
        Operand::Copy(Place::local(LocalId(l)))
    }

    /// `var keep: List<V> = []; fix l = [..]; keep.push(V(xs: l))`, dropping `l` before
    /// or after `keep` is looked at. With `literal`, the view is an element of a list
    /// literal instead, written through its raw pointer.
    fn program(drop_first: bool, literal: bool) -> Vec<String> {
        let Made {
            mut m,
            list_v,
            v,
            ptr_list_int,
            void,
            lib,
        } = made();
        let raw_v = m.intern(Ty::Raw(v));
        let int = m.ty_map[&Ty::Int(IntK::I64)];
        let list_int = m.ty_map[&Ty::List(int)];
        let field = |name: &str, ty| FieldDef {
            name: name.into(),
            ty,
        };
        let header = vec![field("data", raw_v), field("len", int), field("room", int)];
        m.colls.insert(list_v, header);
        let (mut_list_v, ref_list_v) = (
            m.ty_map[&Ty::Ptr(list_v, true)],
            m.ty_map[&Ty::Ptr(list_v, false)],
        );
        let local = |ty, kind, name: Option<&str>| LocalDecl {
            ty,
            kind,
            name: name.map(Into::into),
        };
        let locals = vec![
            local(void, LocalKind::Ret, None),
            local(list_v, LocalKind::Owner, Some("keep")),
            local(list_int, LocalKind::Owner, Some("l")),
            local(ptr_list_int, LocalKind::Plain, None),
            local(v, LocalKind::Plain, None),
            local(mut_list_v, LocalKind::Plain, None),
            local(void, LocalKind::Plain, None),
            local(ref_list_v, LocalKind::Plain, None),
            local(void, LocalKind::Plain, None),
            local(raw_v, LocalKind::Plain, None),
        ];
        let make_view = vec![
            Stmt::Assign(
                Place::local(LocalId(3)),
                Rvalue::Ref(Place::local(LocalId(2)), false),
            ),
            Stmt::Assign(
                Place::local(LocalId(4)),
                Rvalue::Aggregate(AggKind::Adt(AdtId(0), None), vec![copy(3)]),
            ),
        ];
        // bb2 stores the view in `keep` and continues at bb3.
        let put = if literal {
            let mut s = make_view;
            s.push(Stmt::Assign(
                Place::local(LocalId(9)),
                Rvalue::Use(Operand::Copy(Place::local(LocalId(1)).field(0))),
            ));
            s.push(Stmt::Assign(
                Place {
                    root: Root::Local(LocalId(9)),
                    proj: vec![Proj::ConstIndex(0)],
                },
                Rvalue::Use(copy(4)),
            ));
            block(s, Terminator::Goto(BlockId(3)))
        } else {
            let mut s = make_view;
            s.push(Stmt::Assign(
                Place::local(LocalId(5)),
                Rvalue::Ref(Place::local(LocalId(1)), true),
            ));
            block(s, call(lib[2], vec![copy(5), copy(4)], 6, 3))
        };
        let look = |to: u32| {
            let s = vec![Stmt::Assign(
                Place::local(LocalId(7)),
                Rvalue::Ref(Place::local(LocalId(1)), false),
            )];
            block(s, call(lib[3], vec![copy(7)], 8, to))
        };
        let (b3, b4) = match drop_first {
            true => (block(Vec::new(), drop(2, 4)), look(5)),
            false => (look(4), block(Vec::new(), drop(2, 5))),
        };
        let blocks = vec![
            block(Vec::new(), call(lib[1], Vec::new(), 1, 1)),
            block(Vec::new(), call(lib[0], Vec::new(), 2, 2)),
            put,
            b3,
            b4,
            block(Vec::new(), drop(1, 6)),
            block(Vec::new(), Terminator::Return),
        ];
        m.funcs.push(Func {
            name: "f".into(),
            kind: FuncKind::User,
            params: 0,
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
        check(&mut m).wrong
    }

    /// A view stored in a list by a library function lives as long as the list, and so
    /// does one written into a list literal.
    #[test]
    fn a_view_kept_in_a_list_is_followed() {
        for literal in [false, true] {
            assert_eq!(program(false, literal), Vec::<String>::new(), "{literal}");
            let errs = program(true, literal);
            let text = "drops `l` while it is borrowed";
            assert!(
                errs.len() == 1 && errs[0].contains(text),
                "{literal}: {errs:?}"
            );
        }
    }
}
