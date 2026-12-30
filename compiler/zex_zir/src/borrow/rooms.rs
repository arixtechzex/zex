//! Checks owners that a region may take (`carry.rs`), called rooms here. For
//! `verify` they're plain memory with a `bool` next to each that says whether the
//! value is there. So uses after a move have to be found here, on every path through
//! the function. We track exactly what the compiler keeps in those `bool`s and in
//! the exit codes of regions, so that only paths remain that the program really has.
//!
//! This looks at one owner at a time. Knowing something about another owner tells
//! us nothing about this one, and all of them together have too many states to
//! enumerate. A body that isn't inlined gets analysed at the call that runs it, as
//! many times as that call may run it.

use super::*;

/// What we know about the value in a room.
const MAY: i64 = 0;
const THERE: i64 = 1;
const GONE: i64 = 2;
/// From here on: some parts were moved out individually. The offset is the index of
/// the list of those parts.
const PARTS: i64 = 3;

/// An unknown exit code or flag.
const ANY: i64 = i64::MIN;
/// Used instead of an exit code when a generator that can fail did so.
const FAILED: i64 = i64::MIN + 1;

/// Limit on the number of states for one owner, where a state is a block and what's known
/// at its start. The limit grows a little with each block, and we give up beyond it.
const MOST: usize = 100_000;
const MOST_FOR_A_BLOCK: usize = 100;

/// An owner: a local, or the target of a pointer in a local.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Room {
    root: LocalId,
    deref: bool,
}

impl Room {
    /// The rest of the path if `p` is in this room.
    fn rest<'p>(&self, p: &'p Place) -> Option<&'p [Proj]> {
        match (p.root == Root::Local(self.root), self.deref, &p.proj[..]) {
            (true, false, rest) => Some(rest),
            (true, true, [Proj::Deref, rest @ ..]) => Some(rest),
            _ => None,
        }
    }
}

/// What's known at some point: first the room, then each code.
type Now = Vec<i64>;

/// The state a body leaves behind.
#[derive(Default)]
struct Ends {
    /// The last element is the exit code.
    returns: Vec<(i64, Vec<i64>, i64)>,
    panics: Vec<(i64, Vec<i64>)>,
    /// The first place where it ends without a value in the room, if any.
    empty: Option<(u32, u32)>,
    /// Whether it calls something while the room is empty. That could be
    /// another body that uses it.
    away: bool,
}

/// The `bool`s and exit codes of a function that we can track.
struct Codes {
    num: HashMap<LocalId, usize>,
    /// Codes still needed later, at the start of each block.
    live: Vec<Bits>,
    /// `.0` is computed from `.1`.
    from: Vec<(LocalId, LocalId)>,
}

#[derive(Clone, PartialEq, Eq, Hash)]
struct Key {
    id: FuncId,
    room: Room,
    start: i64,
    given: Vec<(LocalId, i64)>,
}

#[derive(Default)]
pub(super) struct Ways {
    codes: HashMap<FuncId, Rc<Codes>>,
    ends: HashMap<Key, Rc<Ends>>,
    /// Captured owners that a body moves, itself or through a body inside it.
    moved: HashMap<FuncId, Rc<BTreeSet<Room>>>,
    /// The `bool`s set next to whatever fills or takes a room.
    flags: HashMap<(FuncId, Room), Rc<BTreeSet<LocalId>>>,
    /// Lists of parts that were moved out.
    parts: Vec<Vec<Vec<Proj>>>,
    /// The highest number of states needed for an owner, and the number of blocks in that function.
    pub most: (usize, usize),
}

impl Ways {
    fn list(&mut self, mut v: Vec<Vec<Proj>>) -> i64 {
        if v.is_empty() {
            return THERE;
        }
        pay(1 + v.len() + self.parts.len() / 16);
        v.sort_by_cached_key(|p| format!("{p:?}"));
        v.dedup();
        let i = self.parts.iter().position(|x| *x == v);
        let i = i.unwrap_or_else(|| {
            self.parts.push(v);
            self.parts.len() - 1
        });
        PARTS + i as i64
    }
}

fn apart(a: &[Proj], b: &[Proj]) -> bool {
    a.iter().zip(b).any(|(a, b)| match (a, b) {
        (Proj::Field(i), Proj::Field(j)) => i != j,
        (Proj::Variant(i), Proj::Variant(j)) => i != j,
        (Proj::ConstIndex(i), Proj::ConstIndex(j)) => i != j,
        _ => false,
    })
}

impl Cx<'_> {
    /// Checks the owners of a function, and those captured ones that no
    /// other function checks.
    pub(super) fn rooms(&mut self, id: FuncId) {
        let form = self.form(id);
        pay(1 + form.f.weight());
        let mut mine = self.rooms_of(&form);
        for (t, gs) in &form.bodies {
            for g in gs {
                for room in self.moved(*g).iter() {
                    match self.room_around(&form, *t, *g, *room) {
                        // The function around this one checks it.
                        Some(r) if r.root.ix() >= form.outer => {}
                        Some(r) => {
                            mine.insert(r);
                        }
                        None => self.must_stay(*g, *room, THERE),
                    }
                }
            }
        }
        let params = form.f.params;
        for room in mine {
            pay(1);
            let given = (1..=params).contains(&room.root.ix());
            match (given, room.deref) {
                // Something a caller lent mutably has to be there again for the caller.
                (true, true) => self.must_stay(id, room, THERE),
                (true, false) => drop(self.ends(id, room, THERE, Vec::new())),
                _ => drop(self.ends(id, room, GONE, Vec::new())),
            }
        }
        // A closure has to put back whatever it wasn't given to take.
        if form.f.kind == FuncKind::Closure {
            for room in self.moved(id).iter() {
                self.must_stay(id, *room, THERE);
            }
        }
        self.lent_empty(&form);
    }

    /// The owners of a function to analyse here: those in plain memory, those
    /// filled by a body, and those that are taken while a pointer to them
    /// exists for a body.
    fn rooms_of(&mut self, form: &Form) -> BTreeSet<Room> {
        let mut out: BTreeSet<LocalId> = form.rooms.keys().copied().collect();
        pay(1 + form.f.weight() + out.len() / 4);
        out.extend(self.taken_beside_body(form));
        for s in form.f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Stmt::Init(l) = s {
                if self.m.needs_drop(form.f.locals[l.ix()].ty) {
                    out.insert(*l);
                }
            }
        }
        let room = |root| Room { root, deref: false };
        out.into_iter().map(room).collect()
    }

    /// Owners that the function takes and that a body inlined into it reaches through a
    /// pointer. `verify` only tracks an owner by name, so it doesn't recognize a use
    /// through the pointer. Bodies that aren't inlined need nothing here, because the
    /// loan in their environment is alive for as long as the call runs, and
    /// `lent_empty` checks what they're given.
    fn taken_beside_body(&self, form: &Form) -> BTreeSet<LocalId> {
        if form.idle_ptrs.is_empty() {
            return BTreeSet::new();
        }
        let f = &form.f;
        pay(2 * f.weight());
        let mut lent = BTreeSet::new();
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Stmt::Assign(p, Rvalue::Ref(q, _)) = s {
                if p.as_local().is_some_and(|l| form.idle_ptrs.contains(&l)) {
                    lent.extend(q.root_local().filter(|l| {
                        let d = &f.locals[l.ix()];
                        l.ix() < form.outer && d.kind == LocalKind::Owner && self.m.needs_drop(d.ty)
                    }));
                }
            }
        }
        if lent.is_empty() {
            return lent;
        }
        let mut out = BTreeSet::new();
        let mut see = |o: &Operand| {
            if let Operand::Move(p) = o {
                out.extend(p.root_local().filter(|l| lent.contains(l)));
            }
        };
        for b in &f.blocks {
            for s in &b.stmts {
                if let Stmt::Assign(_, r) = s {
                    flow::rvalue_operands(r).into_iter().for_each(&mut see);
                }
            }
            flow::term_operands(&b.term).into_iter().for_each(&mut see);
        }
        out
    }

    /// Reports an error if `room` is empty when the function ends.
    fn must_stay(&mut self, id: FuncId, room: Room, start: i64) {
        let ends = self.ends(id, room, start, Vec::new());
        let Some(at) = ends.empty else { return };
        let form = self.form(id);
        let mut p = Place::local(room.root);
        if room.deref {
            p = p.deref();
        }
        let what = self.place_name(&form, &p);
        let m = format!("ends without a value in {what}, which was taken out");
        self.wrong(id, at, m, None);
    }

    /// If an owner has no value when it's lent to a body, the body mustn't use
    /// it before filling it.
    fn lent_empty(&mut self, form: &Form) {
        let f = &form.f;
        let mut lent: Vec<(LocalId, FuncId, LocalId)> = Vec::new();
        for (t, gs) in &form.bodies {
            for (p, c) in form.envs.get(t).into_iter().flatten() {
                let l = form.to.get(p).and_then(|q| q.as_local());
                let own = |l: &LocalId| {
                    l.ix() < form.outer
                        && f.locals[l.ix()].kind == LocalKind::Owner
                        && self.m.needs_drop(f.locals[l.ix()].ty)
                };
                if l.filter(own).is_some() && c.used {
                    lent.extend(gs.iter().map(|g| (*p, *g, *t)));
                }
            }
        }
        if lent.is_empty() {
            return;
        }
        pay(2 * f.weight());
        // We only need to know about owners lent through those pointers.
        let mut ptr = vec![false; f.locals.len()];
        lent.iter().for_each(|x| ptr[x.0.ix()] = true);
        let mut asked = vec![false; f.locals.len()];
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Stmt::Assign(p, Rvalue::Ref(q, _)) = s {
                let to_ptr = p.as_local().is_some_and(|p| ptr[p.ix()]);
                if let Some(l) = q.as_local().filter(|_| to_ptr) {
                    asked[l.ix()] = true;
                }
            }
        }
        let slots = flow::Slots::some(f.locals.len(), |l| asked[l.ix()]);
        for (b, st) in flow::analyze_some(f, &slots).into_iter().enumerate() {
            let Some(mut st) = st else { continue };
            pay(1 + f.blocks[b].stmts.len() * (1 + lent.len() / 8));
            for s in &f.blocks[b].stmts {
                if let Stmt::Assign(p, Rvalue::Ref(q, _)) = s {
                    let p = p.as_local();
                    for (_, g, t) in lent.iter().filter(|x| Some(x.0) == p) {
                        let Some(l) = q.as_local() else { continue };
                        let at = slots.of(l).expect("what is lent is followed");
                        let start = match st[at] {
                            flow::INIT => continue,
                            flow::UNINIT => GONE,
                            _ => MAY,
                        };
                        let room = Room {
                            root: l,
                            deref: false,
                        };
                        for r in self.rooms_in(form, *t, *g, room) {
                            self.ends(*g, r, start, Vec::new());
                        }
                    }
                }
                flow::stmt_effect_in(s, &mut st, &slots);
            }
        }
    }

    // ---- owners inside and outside of a body

    /// The rooms that stand for `room` inside the body `g` with the environment `t`.
    fn rooms_in(&mut self, form: &Form, t: LocalId, g: FuncId, room: Room) -> Vec<Room> {
        let inner = self.form(g);
        let mut out = Vec::new();
        pay(1 + form.envs.get(&t).map_or(0, |e| e.len() / 4));
        for (i, (p, _)) in form.envs.get(&t).into_iter().flatten().enumerate() {
            let l = LocalId((inner.outer + i) as u32);
            if form.to.get(p).and_then(|q| q.as_local()) != Some(room.root) {
                continue;
            }
            let Some(t) = inner.f.locals.get(l.ix()).map(|l| l.ty) else {
                continue;
            };
            let same = t == form.f.locals[room.root.ix()].ty;
            // Otherwise it's the pointer to the place that is carried.
            let deref = if same { room.deref } else { true };
            if same || !room.deref {
                out.push(Room { root: l, deref });
            }
        }
        out
    }

    /// The room that `room` of the body `g` corresponds to in the function around it.
    fn room_around(&mut self, form: &Form, t: LocalId, g: FuncId, room: Room) -> Option<Room> {
        let inner = self.form(g);
        let i = room.root.ix().checked_sub(inner.outer)?;
        let (p, _) = form.envs.get(&t)?.get(i)?;
        let root = form.to.get(p)?.as_local()?;
        let same = inner.f.locals[room.root.ix()].ty == form.f.locals[root.ix()].ty;
        match (same, room.deref) {
            (true, deref) => Some(Room { root, deref }),
            (false, true) => Some(Room { root, deref: false }),
            (false, false) => None,
        }
    }

    /// The captured owners that `id` takes, itself or through a body inside it.
    fn moved(&mut self, id: FuncId) -> Rc<BTreeSet<Room>> {
        if let Some(m) = self.ways.moved.get(&id) {
            return m.clone();
        }
        let form = self.form(id);
        let f = &form.f;
        pay(2 * f.weight());
        let mut out = BTreeSet::new();
        let mut see = |cx: &Self, p: &Place| {
            let Root::Local(root) = p.root else { return };
            if root.ix() < form.outer {
                return;
            }
            let (w, t) = cx.ways(f, p);
            let through = matches!(cx.m.ty(f.locals[root.ix()].ty), Ty::Ptr(_, true));
            let deref = through && !p.proj.is_empty();
            let rest = if deref { &w[1..] } else { &w[..] };
            if cx.m.needs_drop(t) && rest.iter().all(|w| *w == Way::In) {
                out.insert(Room { root, deref });
            }
        };
        for b in &f.blocks {
            let of_stmts = b.stmts.iter().filter_map(|s| match s {
                Stmt::Assign(_, r) => Some(flow::rvalue_operands(r)),
                _ => None,
            });
            for o in of_stmts.flatten().chain(flow::term_operands(&b.term)) {
                if let Operand::Move(p) = o {
                    see(self, p);
                }
            }
            if let Terminator::Drop { place, .. } = &b.term {
                see(self, place);
            }
        }
        for (t, gs) in &form.bodies {
            for g in gs {
                for room in self.moved(*g).iter() {
                    let r = self.room_around(&form, *t, *g, *room);
                    out.extend(r.filter(|r| r.root.ix() >= form.outer));
                }
            }
        }
        let out = Rc::new(out);
        self.ways.moved.insert(id, out.clone());
        out
    }

    // ---- codes

    /// Whether `l` holds a code kept there by the compiler.
    fn is_code(&self, form: &Form, l: LocalId) -> bool {
        let d = &form.f.locals[l.ix()];
        let param = l.0 != 0 && l.ix() <= form.f.params;
        let small = |t: TyId| matches!(self.m.ty(t), Ty::Int(IntK::I32));
        match self.m.ty(d.ty) {
            _ if param || d.name.is_some() => false,
            Ty::Bool => true,
            Ty::Res(a, _) => small(*a),
            _ => small(d.ty),
        }
    }

    fn codes(&mut self, id: FuncId) -> Rc<Codes> {
        if let Some(c) = self.ways.codes.get(&id) {
            return c.clone();
        }
        let form = self.form(id);
        let f = &form.f;
        pay(2 * f.weight());
        let mut is: Vec<bool> = (0..f.locals.len() as u32)
            .map(|l| self.is_code(&form, LocalId(l)))
            .collect();
        let mut from = Vec::new();
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            let Stmt::Assign(p, r) = s else { continue };
            // Skip any that could be changed without us noticing.
            if let Rvalue::Ref(q, _) = r {
                let to_body = p.as_local().is_some_and(|l| form.for_body(l));
                if let (Some(l), false) = (q.root_local(), to_body) {
                    is[l.ix()] = false;
                }
                continue;
            }
            let Some(l) = p.as_local() else { continue };
            if let Rvalue::Discriminant(q) = r {
                is[l.ix()] |= f.locals[l.ix()].name.is_none() && l.ix() > f.params;
                from.extend(q.as_local().map(|q| (l, q)));
            }
            for o in flow::rvalue_operands(r) {
                if let Operand::Copy(q) | Operand::Move(q) = o {
                    from.extend(q.root_local().map(|q| (l, q)));
                }
            }
        }
        let all = is.iter().enumerate().filter(|x| *x.1);
        let num: HashMap<LocalId, usize> = all
            .enumerate()
            .map(|(n, (l, _))| (LocalId(l as u32), n))
            .collect();
        pay(1 + from.len() / 4);
        from.retain(|(a, b)| num.contains_key(a) && num.contains_key(b));
        let live = self.live_codes(id, &form, &num);
        let c = Rc::new(Codes { num, live, from });
        self.ways.codes.insert(id, c.clone());
        c
    }

    /// There are few codes, and most of them aren't needed for long. Without liveness,
    /// we'd distinguish paths by values that nobody looks at any more.
    fn live_codes(&mut self, id: FuncId, form: &Form, num: &HashMap<LocalId, usize>) -> Vec<Bits> {
        let f = &form.f;
        let sum = self.sum(id);
        let outers: Vec<usize> = num
            .iter()
            .filter(|x| x.0.ix() >= form.outer || x.0 .0 == 0)
            .map(|x| *x.1)
            .collect();
        let mut live: Vec<Bits> = f.blocks.iter().map(|_| Bits::new(num.len())).collect();
        let used = |p: &Place, b: &mut Bits| {
            if let Some(n) = p.root_local().and_then(|l| num.get(&l)) {
                b.set(*n);
            }
        };
        let take = |o: &Operand, b: &mut Bits| {
            if let Operand::Copy(p) | Operand::Move(p) = o {
                used(p, b);
            }
        };
        loop {
            let mut more = false;
            for b in (0..f.blocks.len()).rev() {
                pay(1 + f.blocks[b].stmts.len() / 4 + num.len() / 512);
                let mut now = Bits::new(num.len());
                let t = &f.blocks[b].term;
                for (to, _) in edges(t) {
                    now.join(&live[to.ix()]);
                }
                if let Terminator::Call { dest, .. } = t {
                    if let Some(n) = dest.as_local().and_then(|l| num.get(&l)) {
                        now.clear(*n);
                    }
                }
                if matches!(t, Terminator::Return | Terminator::Resume) {
                    outers.iter().for_each(|n| now.set(*n));
                }
                flow::term_operands(t)
                    .into_iter()
                    .for_each(|o| take(o, &mut now));
                // `drop x if flag` reads the flag.
                if let Terminator::Drop { flag: Some(l), .. } = t {
                    used(&Place::local(*l), &mut now);
                }
                // A body uses what it's given.
                for r in sum.runs.get(&(b as u32)).into_iter().flatten() {
                    for (p, _) in form.envs.get(&r.env).into_iter().flatten() {
                        if let Some(q) = form.to.get(p) {
                            used(q, &mut now);
                        }
                    }
                }
                for s in f.blocks[b].stmts.iter().rev() {
                    let Stmt::Assign(p, v) = s else { continue };
                    if let Some(n) = p.as_local().and_then(|l| num.get(&l)) {
                        now.clear(*n);
                    }
                    if !matches!(v, Rvalue::Ref(..)) {
                        flow::rvalue_places(v)
                            .into_iter()
                            .for_each(|p| used(p, &mut now));
                    }
                    flow::rvalue_operands(v)
                        .into_iter()
                        .for_each(|o| take(o, &mut now));
                }
                more |= live[b].join(&now);
            }
            if !more {
                return live;
            }
        }
    }

    /// Finds the `bool`s that say whether `room` has a value. They're set right next to
    /// whatever fills or takes the room. Nothing depends on finding them, but if we
    /// miss one, we'll consider paths that the program doesn't have.
    fn flags(&mut self, id: FuncId, room: Room) -> Rc<BTreeSet<LocalId>> {
        if let Some(c) = self.ways.flags.get(&(id, room)) {
            return c.clone();
        }
        let form = self.form(id);
        let f = &form.f;
        let mut out = BTreeSet::new();
        let flag = |s: &Stmt| match s {
            Stmt::Assign(p, Rvalue::Use(Operand::Const(Const::Bool(_), _))) => {
                p.as_local().filter(|l| f.locals[l.ix()].name.is_none())
            }
            _ => None,
        };
        // Only look past such `bool`s and values that are passed on.
        let goes_on = |s: &Stmt| match s {
            Stmt::Assign(_, r) => matches!(r, Rvalue::Use(_)),
            _ => true,
        };
        let near = |stmts: &mut dyn Iterator<Item = &Stmt>, out: &mut BTreeSet<LocalId>| {
            out.extend(stmts.take_while(|s| goes_on(s)).filter_map(flag));
        };
        let is = |p: &Place| room.rest(p).is_some();
        pay(2 * f.weight());
        for b in &f.blocks {
            for (i, s) in b.stmts.iter().enumerate() {
                let Stmt::Assign(p, r) = s else { continue };
                let takes = flow::rvalue_operands(r)
                    .into_iter()
                    .any(|o| matches!(o, Operand::Move(q) if is(q)));
                if takes || is(p) {
                    near(&mut b.stmts[..i].iter().rev(), &mut out);
                    near(&mut b.stmts[i + 1..].iter(), &mut out);
                }
            }
            if let Terminator::Drop {
                place,
                flag: Some(l),
                ..
            } = &b.term
            {
                out.extend(is(place).then_some(*l));
            }
            let ends = match &b.term {
                Terminator::Drop { place, .. } => is(place),
                t => flow::term_operands(t)
                    .into_iter()
                    .any(|o| matches!(o, Operand::Move(q) if is(q))),
            };
            let fills = matches!(&b.term, Terminator::Call { dest, .. } if is(dest));
            if ends || fills {
                near(&mut b.stmts.iter().rev(), &mut out);
                for (to, _) in edges(&b.term) {
                    near(&mut f.blocks[to.ix()].stmts.iter(), &mut out);
                }
            }
        }
        for (t, gs) in &form.bodies {
            for g in gs {
                for r in self.rooms_in(&form, *t, *g, room) {
                    let inner = self.form(*g).outer;
                    for l in self.flags(*g, r).iter() {
                        let i = l.ix().checked_sub(inner);
                        let p = i.and_then(|i| form.envs.get(t)?.get(i));
                        out.extend(p.and_then(|p| form.to.get(&p.0)?.as_local()));
                    }
                }
            }
        }
        let out = Rc::new(out);
        self.ways.flags.insert((id, room), out.clone());
        out
    }

    /// The codes to track for `room`.
    fn codes_for(&mut self, id: FuncId, room: Room, given: &[(LocalId, i64)]) -> Vec<LocalId> {
        let form = self.form(id);
        let c = self.codes(id);
        let flags = self.flags(id, room);
        let mut out: BTreeSet<LocalId> = BTreeSet::new();
        pay(1 + c.num.len() / 4 + given.len() / 4);
        for l in c.num.keys() {
            let is = match self.m.ty(form.f.locals[l.ix()].ty) {
                Ty::Bool => flags.contains(l),
                _ => true,
            };
            if is && l.ix() < form.outer {
                out.insert(*l);
            }
        }
        let around = given.iter().map(|x| x.0);
        out.extend(around.filter(|l| c.num.contains_key(l)));
        loop {
            pay(1 + c.from.len() / 4);
            let n = out.len();
            for (to, of) in &c.from {
                if out.contains(of) && to.ix() < form.outer {
                    out.insert(*to);
                }
            }
            if out.len() == n {
                return out.into_iter().collect();
            }
        }
    }

    // ---- paths

    /// How `id` leaves `room` behind, if it's in the state `start` when `id` begins.
    fn ends(&mut self, id: FuncId, room: Room, start: i64, given: Vec<(LocalId, i64)>) -> Rc<Ends> {
        let key = Key {
            id,
            room,
            start,
            given,
        };
        if let Some(e) = self.ways.ends.get(&key) {
            return e.clone();
        }
        let form = self.form(id);
        let codes = self.codes(id);
        let mine = self.codes_for(id, room, &key.given);
        let w = Walk {
            id,
            room,
            form: &form,
            slot: mine.iter().enumerate().map(|(i, l)| (*l, i + 1)).collect(),
            given: key.given.iter().map(|x| x.0).collect(),
            sum: self.sum(id),
        };
        let mut st = vec![ANY; mine.len() + 1];
        st[0] = start;
        for (l, v) in &key.given {
            if let Some(s) = w.slot.get(l) {
                st[*s] = *v;
            }
        }
        let f = &form.f;
        let mut out = Ends::default();
        let mut seen: Vec<HashSet<Rc<[i64]>>> = vec![HashSet::new(); f.blocks.len()];
        let mut work = vec![(0usize, Rc::<[i64]>::from(st))];
        let most = MOST + MOST_FOR_A_BLOCK * f.blocks.len();
        let mut steps = 0;
        while let Some((b, st)) = work.pop() {
            steps += 1;
            if steps > most {
                let what = self.place_name(&form, &Place::local(room.root));
                self.too_large(id, (0, 0), &format!("{what} may be moved in too many ways"));
                break;
            }
            for (t, mut st) in self.block(&w, b, st.to_vec(), &mut out) {
                pay(2 + st.len() / 4);
                for (l, s) in &w.slot {
                    if !codes.live[t.ix()].has(codes.num[l]) {
                        st[*s] = ANY;
                    }
                }
                let st = Rc::<[i64]>::from(st);
                if seen[t.ix()].insert(st.clone()) {
                    work.push((t.ix(), st));
                }
            }
        }
        if steps > self.ways.most.0 {
            self.ways.most = (steps, f.blocks.len());
        }
        let out = Rc::new(out);
        self.ways.ends.insert(key, out.clone());
        out
    }

    /// Processes a block. Returns where execution continues, with the state for each.
    fn block(&mut self, w: &Walk, b: usize, mut st: Now, out: &mut Ends) -> Vec<(BlockId, Now)> {
        let blk = &w.form.f.blocks[b];
        pay(2 + blk.stmts.len() / 2);
        for (i, s) in blk.stmts.iter().enumerate() {
            let at = (b as u32, i as u32);
            let (p, v) = match s {
                Stmt::Assign(p, v) => (p, v),
                Stmt::Forget(l) if *l == w.room.root && !w.room.deref => {
                    st[0] = GONE;
                    continue;
                }
                Stmt::Init(l) if *l == w.room.root && !w.room.deref => {
                    if st[0] != THERE {
                        let what = self.place_name(w.form, &Place::local(*l));
                        let m = format!("goes on as if there was a value in {what}");
                        self.wrong(w.id, at, m, None);
                    }
                    continue;
                }
                _ => continue,
            };
            // Taking the address of a room, for the surrounding code or for a body.
            if let (Some(l), Rvalue::Ref(q, _)) = (p.as_local(), v) {
                let own = matches!(q.root, Root::Local(x) if w.form.rooms.get(&x) == Some(&l));
                if own || w.form.for_body(l) {
                    continue;
                }
            }
            for q in flow::rvalue_places(v) {
                let tag = matches!(v, Rvalue::Discriminant(_));
                self.use_room(w, &mut st, at, q, false, tag);
            }
            for o in flow::rvalue_operands(v) {
                self.take(w, &mut st, at, o);
            }
            match p.as_local().and_then(|l| w.slot.get(&l)) {
                Some(n) => st[*n] = w.value(&st, v),
                None => {
                    if let Some(n) = p.root_local().and_then(|l| w.slot.get(&l)) {
                        st[*n] = ANY;
                    }
                    self.fill(w, &mut st, at, p);
                }
            }
        }
        let at = (b as u32, blk.stmts.len() as u32);
        for o in flow::term_operands(&blk.term) {
            self.take(w, &mut st, at, o);
        }
        let mut to = Vec::new();
        match &blk.term {
            Terminator::Branch(o, yes, no) => {
                let c = w.code(&st, o);
                for (want, t) in [(1, yes), (0, no)] {
                    if c == ANY || c == want {
                        let mut st = st.clone();
                        w.is(&mut st, o, want);
                        to.push((*t, st));
                    }
                }
            }
            Terminator::Switch(o, cases, rest) => match w.code(&st, o) {
                ANY => {
                    for (v, t) in cases {
                        let mut st = st.clone();
                        w.is(&mut st, o, i64::try_from(*v).unwrap_or(ANY));
                        to.push((*t, st));
                    }
                    to.push((*rest, st));
                }
                c => {
                    let hit = cases.iter().find(|x| x.0 == c as i128);
                    to.push((hit.map_or(*rest, |x| x.1), st));
                }
            },
            Terminator::Call {
                dest,
                target,
                unwind,
                ..
            } => {
                if st[0] != THERE {
                    out.away = true;
                }
                let runs = w.sum.runs.get(&at.0);
                let (after, panics) = match runs.filter(|r| !r.is_empty()) {
                    Some(runs) => self.run(w, &st, runs, dest),
                    None => (vec![(st.clone(), ANY)], vec![st]),
                };
                for st in panics {
                    to.extend(unwind.map(|t| (t, st)));
                }
                for (mut st, code) in after {
                    let Some(t) = target else { break };
                    match dest.as_local().and_then(|l| w.slot.get(&l)) {
                        Some(n) => st[*n] = code,
                        _ => self.fill(w, &mut st, at, dest),
                    }
                    to.push((*t, st));
                }
            }
            Terminator::Drop { place, flag, .. } => {
                let flag = flag.map(|l| Operand::Copy(Place::local(l)));
                let ways = match flag.as_ref().map(|f| w.code(&st, f)) {
                    None => vec![None],
                    Some(ANY) => vec![Some(0), Some(1)],
                    Some(c) => vec![Some(c)],
                };
                for way in ways {
                    let mut st = st.clone();
                    if let (Some(f), Some(v)) = (&flag, way) {
                        w.is(&mut st, f, 0);
                        if v == 0 {
                            to.extend(edges(&blk.term).iter().map(|e| (e.0, st.clone())));
                            continue;
                        }
                    }
                    self.use_room(w, &mut st, at, place, true, false);
                    to.extend(edges(&blk.term).iter().map(|e| (e.0, st.clone())));
                }
            }
            Terminator::Return => {
                if st[0] != THERE {
                    out.empty.get_or_insert(at);
                }
                let code = w.slot.get(&LocalId(0)).map_or(ANY, |n| st[*n]);
                let end = (st[0], w.around(&st), code);
                if !out.returns.contains(&end) {
                    out.returns.push(end);
                }
            }
            Terminator::Resume => {
                if st[0] != THERE {
                    out.empty.get_or_insert(at);
                }
                let end = (st[0], w.around(&st));
                if !out.panics.contains(&end) {
                    out.panics.push(end);
                }
            }
            t @ (Terminator::Goto(_) | Terminator::Panic { .. } | Terminator::Unreachable) => {
                to.extend(edges(t).iter().map(|e| (e.0, st.clone())))
            }
        }
        to
    }

    /// A use of the room or part of it. `tag` means that it only reads which variant
    /// the value is, and that's still possible after its parts have been moved out.
    fn use_room(
        &mut self,
        w: &Walk,
        st: &mut Now,
        at: (u32, u32),
        p: &Place,
        moves: bool,
        tag: bool,
    ) {
        let Some(rest) = w.room.rest(p) else { return };
        let gone = match st[0] {
            THERE => false,
            MAY | GONE => true,
            n => {
                let parts = &self.ways.parts[(n - PARTS) as usize];
                pay(parts.len() / 4);
                let whole = |q: &Vec<Proj>| tag && q.len() > rest.len();
                parts.iter().any(|q| !whole(q) && !apart(q, rest))
            }
        };
        if gone {
            let m = format!(
                "uses {}, whose value was taken out",
                self.place_name(w.form, p)
            );
            self.wrong(w.id, at, m, None);
        }
        if !moves {
            return;
        }
        if rest.is_empty() {
            st[0] = GONE;
            return;
        }
        let (ways, t) = self.ways(&w.form.f, p);
        let ways = &ways[ways.len() - rest.len()..];
        // Moved out of memory that the value owns, which `parts.rs` deals with.
        if !ways.iter().all(|w| *w == Way::In) || !self.m.needs_drop(t) {
            return;
        }
        let mut parts = match st[0] {
            MAY | GONE => return,
            THERE => Vec::new(),
            n => self.ways.parts[(n - PARTS) as usize].clone(),
        };
        parts.push(rest.to_vec());
        st[0] = self.ways.list(parts);
    }

    fn take(&mut self, w: &Walk, st: &mut Now, at: (u32, u32), o: &Operand) {
        if let Operand::Copy(p) | Operand::Move(p) = o {
            self.use_room(w, st, at, p, matches!(o, Operand::Move(_)), false);
        }
    }

    fn fill(&mut self, w: &Walk, st: &mut Now, at: (u32, u32), p: &Place) {
        let Some(rest) = w.room.rest(p) else { return };
        if rest.is_empty() {
            st[0] = THERE;
            return;
        }
        // A part gets its value back.
        if st[0] >= PARTS {
            let parts = self.ways.parts[(st[0] - PARTS) as usize].clone();
            let in_it = |q: &Vec<Proj>| {
                q.starts_with(rest) && !rest.iter().any(|x| matches!(x, Proj::Index(_)))
            };
            if parts.iter().any(in_it) {
                st[0] = self
                    .ways
                    .list(parts.into_iter().filter(|q| !in_it(q)).collect());
                return;
            }
        }
        self.use_room(w, st, at, p, false, false);
    }

    /// A call that may run bodies. Returns the possible states after it, each with the
    /// call's exit code, and the possible states if it panics.
    fn run(
        &mut self,
        w: &Walk,
        st: &Now,
        runs: &[runs::Run],
        dest: &Place,
    ) -> (Vec<(Now, i64)>, Vec<Now>) {
        let form = w.form;
        let mut st = st.clone();
        let mut with: Vec<(runs::Run, Room)> = Vec::new();
        pay(1 + runs.len());
        for r in runs {
            let rooms = self.rooms_in(form, r.env, r.body, w.room);
            if rooms.is_empty() || runs.len() > 1 {
                // We don't track what it does to the codes.
                for (p, c) in form.envs.get(&r.env).into_iter().flatten() {
                    let l = form.to.get(p).and_then(|q| q.root_local());
                    if let Some(n) = l.and_then(|l| w.slot.get(&l)).filter(|_| c.changed) {
                        st[*n] = ANY;
                    }
                }
            }
            with.extend(rooms.into_iter().map(|x| (*r, x)));
        }
        if with.is_empty() {
            return (vec![(st.clone(), ANY)], vec![st]);
        }
        if with.len() > 1 || runs.len() > 1 {
            // One may run inside the other, or after it. If a body puts back what it took
            // before it calls anything or ends, it leaves the room unchanged.
            let mut takes: Vec<bool> = Vec::new();
            for (r, x) in &with {
                let e = self.ends(r.body, *x, st[0], Vec::new());
                let ret = e.returns.iter().map(|x| x.0);
                let mut left = ret.chain(e.panics.iter().map(|x| x.0));
                let moved = self.moved(r.body).contains(x);
                takes.push(moved && (e.away || left.any(|x| x != st[0])));
            }
            for (i, (r, x)) in with.iter().enumerate() {
                let others = takes.iter().enumerate().any(|(j, t)| *t && j != i);
                for start in [Some(st[0]), others.then_some(MAY)].into_iter().flatten() {
                    self.ends(r.body, *x, start, Vec::new());
                }
            }
            if takes.contains(&true) {
                st[0] = MAY;
            }
            return (vec![(st.clone(), ANY)], vec![st]);
        }
        let (r, room) = with[0];
        let outer = self.form(r.body).outer;
        let env = form.envs.get(&r.env).cloned().unwrap_or_default();
        // Codes that the body has as well, with what they are called there and here.
        let mut both: Vec<(LocalId, usize)> = Vec::new();
        for (i, (p, _)) in env.iter().enumerate() {
            let l = form.to.get(p).and_then(|q| q.as_local());
            if let Some(n) = l.and_then(|l| w.slot.get(&l)) {
                both.push((LocalId((outer + i) as u32), *n));
            }
        }
        // States in which the body may run, followed by those after it, separately for
        // when the generator continues and when it stops.
        let mut before = vec![st];
        let (mut on, mut stop, mut panics) = (Vec::new(), Vec::new(), Vec::new());
        let mut i = 0;
        while i < before.len() {
            let st = before[i].clone();
            pay(2 + st.len() / 4 + before.len() / 8);
            i += 1;
            let given = both.iter().map(|(l, n)| (*l, st[*n])).collect();
            let ends = self.ends(r.body, room, st[0], given);
            let back = |room: i64, codes: &[i64]| {
                let mut st = st.clone();
                st[0] = room;
                for ((_, n), v) in both.iter().zip(codes) {
                    st[*n] = *v;
                }
                st
            };
            pay(1 + (ends.returns.len() + ends.panics.len()) * (1 + (on.len() + stop.len()) / 8));
            for (x, codes, code) in &ends.returns {
                let st = back(*x, codes);
                if *code == 0 || *code == ANY || r.here {
                    if !r.here && !r.count.once && !before.contains(&st) {
                        before.push(st.clone());
                    }
                    let end = (st.clone(), if r.here { *code } else { 0 });
                    if !on.contains(&end) {
                        on.push(end);
                    }
                }
                if *code != 0 && !r.here && !stop.contains(&(st.clone(), *code)) {
                    stop.push((st, *code));
                }
            }
            for (x, codes) in &ends.panics {
                let st = back(*x, codes);
                if !panics.contains(&st) {
                    panics.push(st);
                }
            }
        }
        if !r.here && !r.count.sure {
            on.extend(before.iter().map(|st| (st.clone(), 0)));
        }
        let all = on.iter().chain(&stop).map(|x| x.0.clone());
        let mut all: Vec<Now> = all.chain(before).collect();
        pay(1 + all.len());
        all.sort_unstable();
        all.dedup();
        panics.extend(all.iter().cloned());
        on.extend(stop);
        match self.m.ty(self.ways(&form.f, dest).1) {
            Ty::Int(IntK::I32) => {}
            // It may also fail, no matter what the body did.
            Ty::Res(a, _) if matches!(self.m.ty(*a), Ty::Int(IntK::I32)) => {
                on.extend(all.into_iter().map(|st| (st, FAILED)));
            }
            // There's no code that tells how the body ended.
            _ => on = all.into_iter().map(|st| (st, ANY)).collect(),
        }
        (on, panics)
    }
}

/// Analysis of one owner in one function.
struct Walk<'a> {
    id: FuncId,
    room: Room,
    form: &'a Form,
    /// Index of each code in a state.
    slot: HashMap<LocalId, usize>,
    /// The codes that belong to the function around it.
    given: Vec<LocalId>,
    sum: Rc<Sum>,
}

impl Walk<'_> {
    /// Value of an operand that is a code.
    fn code(&self, st: &Now, o: &Operand) -> i64 {
        match o {
            Operand::Const(Const::Bool(b), _) => *b as i64,
            Operand::Const(Const::Int(i, _), _) => match i64::try_from(*i) {
                Ok(i) if i > FAILED => i,
                _ => ANY,
            },
            Operand::Copy(p) | Operand::Move(p) => {
                let Some(n) = p.root_local().and_then(|l| self.slot.get(&l)) else {
                    return ANY;
                };
                match &p.proj[..] {
                    [] => st[*n],
                    // Exit code of a generator that didn't fail.
                    [Proj::Variant(0), Proj::Field(0)] if st[*n] != FAILED => st[*n],
                    _ => ANY,
                }
            }
            _ => ANY,
        }
    }

    fn value(&self, st: &Now, v: &Rvalue) -> i64 {
        let c = |o| self.code(st, o);
        let both = |a, b, f: fn(i64, i64) -> bool| match (c(a), c(b)) {
            (ANY | FAILED, _) | (_, ANY | FAILED) => ANY,
            (a, b) => f(a, b) as i64,
        };
        match v {
            Rvalue::Use(o) => c(o),
            Rvalue::Aggregate(AggKind::Res(true), _) => FAILED,
            Rvalue::Aggregate(AggKind::Res(false), os) => os.first().map_or(ANY, c),
            Rvalue::BinOp(BinOp::Eq, a, b) => both(a, b, |a, b| a == b),
            Rvalue::BinOp(BinOp::Ne, a, b) => both(a, b, |a, b| a != b),
            Rvalue::UnOp(UnOp::Not, o) if matches!(c(o), 0 | 1) => 1 - c(o),
            Rvalue::Discriminant(p) => match p.as_local().and_then(|l| self.slot.get(&l)) {
                Some(n) if st[*n] == FAILED => 1,
                Some(n) if st[*n] != ANY => 0,
                _ => ANY,
            },
            _ => ANY,
        }
    }

    /// Records that `o` turned out to be `v`.
    fn is(&self, st: &mut Now, o: &Operand, v: i64) {
        if let Operand::Copy(p) = o {
            if let Some(n) = p.as_local().and_then(|l| self.slot.get(&l)) {
                st[*n] = v;
            }
        }
    }

    /// What we know about the codes of the function around it.
    fn around(&self, st: &Now) -> Vec<i64> {
        let n = |l: &LocalId| self.slot.get(l).map_or(ANY, |n| st[*n]);
        self.given.iter().map(n).collect()
    }
}

impl Form {
    /// Whether a pointer only exists to give a body its environment.
    fn for_body(&self, l: LocalId) -> bool {
        self.env_ptrs.contains_key(&l) || self.idle_ptrs.contains(&l)
    }
}
