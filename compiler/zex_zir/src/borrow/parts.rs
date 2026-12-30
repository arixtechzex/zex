//! Tracks what a step relies on about a place: that a value is still the variant it
//! was when it was tested, that a list is still as long as when an index was
//! checked, and that nothing has been taken out of memory owned by someone else.
//! Names bound by a pattern aren't pointers in ZIR but places like `_3@1.0`, so no
//! loan keeps `_3` from changing.

use super::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum What {
    /// The place is this variant.
    Variant(u32),
    /// The place is a list element, `_3.0[_4]`, whose index has been checked
    /// against the length of the list. Checking some other index says
    /// nothing about this one.
    Len,
    /// The place is a list indexed by a local, `_3.0[_5]`, meaning that this local
    /// holds the list's length. Comparing an index with the local checks that index.
    Counted,
    /// The value in the place was moved out or dropped.
    Taken,
}

struct Item {
    place: Place,
    what: What,
}

/// Something a body relies on about a captured variable when it starts.
pub(super) struct Need {
    /// Index of the variable.
    outer: usize,
    proj: Vec<Proj>,
    what: What,
    /// Where it's used, and what it's called there.
    at: (u32, u32),
    name: String,
}

/// What a step does to the items, given by their numbers.
#[derive(Default)]
struct Does {
    needs: Vec<u32>,
    /// `Taken` items that it mustn't touch.
    avoids: Vec<u32>,
    /// Tested again, or filled with exactly what's needed.
    sure: Vec<u32>,
    unsure: Vec<u32>,
    /// For `P = move Q`: the first is as sure as the second.
    like: Vec<(u32, u32)>,
    /// An index compared with a length: the first becomes sure if the second is.
    gains: Vec<(u32, u32)>,
    call: bool,
    ends: bool,
}

#[derive(Default)]
pub(super) struct Parts {
    items: Vec<Item>,
    by_root: HashMap<u32, Vec<u32>>,
    // Indexes for finding items without going through all items of a root, whose
    // number grows with the length of the function: one by what the item is, and one
    // for the `Taken` items of each root.
    by_item: HashMap<(Place, What), u32>,
    taken: HashMap<u32, Vec<u32>>,
    does: Vec<Vec<Does>>,
    /// What each local always points to.
    behind: Vec<Option<Place>>,
    /// Indexes that are copies of another number wherever they're used.
    same: HashMap<LocalId, LocalId>,
    /// Places of the loans, normalized by `plain`.
    of_loan: HashMap<u32, Rc<Place>>,
    /// Items that any function may change, i.e. parts of a `static var`.
    vars: Vec<u32>,
    /// For each body with each environment, the items it needs, each with the
    /// number of the `Need`.
    of_body: HashMap<(LocalId, FuncId), Vec<(u32, usize)>>,
    /// In a body: what may have changed by the time it returns to continue.
    ended: Set,
}

/// A step's block and number, the places it uses, the place it fills, and with
/// which variant if that's evident.
type Later = (usize, usize, Vec<Place>, Option<Place>, Option<u32>);

/// Whether two places may be the same memory, or one may be part of the other.
pub(super) fn overlap(a: &[Proj], b: &[Proj]) -> bool {
    !a.iter().zip(b).any(|(a, b)| match (a, b) {
        (Proj::Field(i), Proj::Field(j)) => i != j,
        (Proj::Variant(i), Proj::Variant(j)) => i != j,
        (Proj::ConstIndex(i), Proj::ConstIndex(j)) => i != j,
        _ => false,
    })
}

impl Flow<'_, '_> {
    /// Resolves pointers in a place that are always made from the same other place.
    pub(super) fn plain(&self, p: &Place) -> Place {
        let behind = match (p.root, p.proj.first()) {
            (Root::Local(l), Some(Proj::Deref)) => self.parts.behind.get(l.ix()),
            _ => None,
        };
        let mut q = match behind {
            Some(Some(q)) => {
                let mut q = q.clone();
                q.proj.extend(p.proj[1..].iter().cloned());
                q
            }
            _ => p.clone(),
        };
        for x in &mut q.proj {
            if let Proj::Index(l) = x {
                *l = self.parts.same.get(l).copied().unwrap_or(*l);
            }
        }
        q
    }

    /// Code of inlined bodies uses copies of the original numbers as indexes.
    fn make_same(&mut self, d: &[Def]) {
        let mut uses: HashMap<LocalId, i32> = HashMap::new();
        let mut of: HashMap<LocalId, LocalId> = HashMap::new();
        let f = self.f;
        for b in &f.blocks {
            let mut now: Vec<(LocalId, LocalId)> = Vec::new();
            let mut see = |p: &Place, now: &[(LocalId, LocalId)]| {
                for x in &p.proj {
                    if let Proj::Index(l) = x {
                        let here = now.iter().any(|x| x.0 == *l);
                        let n = uses.entry(*l).or_default();
                        *n = n.saturating_add(if here { 1 } else { i32::MIN / 2 });
                    }
                }
            };
            for s in &b.stmts {
                let Stmt::Assign(p, r) = s else { continue };
                flow::rvalue_places(r)
                    .into_iter()
                    .for_each(|p| see(p, &now));
                for o in flow::rvalue_operands(r) {
                    if let Operand::Copy(p) | Operand::Move(p) = o {
                        see(p, &now);
                    }
                }
                see(p, &now);
                let Some(l) = p.as_local() else { continue };
                now.retain(|x| x.1 != l);
                if let (Def::One(_), Rvalue::Use(Operand::Copy(q))) = (&d[l.ix()], r) {
                    if let Some(q) = q.as_local() {
                        now.push((l, q));
                        of.insert(l, q);
                    }
                }
            }
            for o in flow::term_operands(&b.term) {
                if let Operand::Copy(p) | Operand::Move(p) = o {
                    see(p, &now);
                }
            }
            match &b.term {
                Terminator::Call { dest: p, .. } | Terminator::Drop { place: p, .. } => {
                    see(p, &now)
                }
                _ => {}
            }
        }
        of.retain(|l, _| uses.get(l).is_some_and(|n| *n > 0));
        self.parts.same = of;
    }

    /// Finds the target of each local that is always the same pointer.
    fn make_behind(&mut self) {
        let d = defs(self.f);
        let n = d.len();
        self.make_same(&d);
        self.parts.behind = vec![None; n];
        // Visited locals, so that a cycle of copies ends.
        let mut seen = vec![false; n];
        let first = |p: &Place| match (p.root, p.proj.first()) {
            (Root::Local(l), Some(Proj::Deref)) => Some(l.ix()),
            _ => None,
        };
        let made = |l: usize| match &d[l] {
            Def::One(Rvalue::Ref(q, _)) => Some(q.clone()),
            Def::One(Rvalue::Use(Operand::Copy(q))) => Some(q.clone().deref()),
            // The memory of a box that's being taken apart.
            Def::One(Rvalue::Cast(Operand::Move(q), t)) => {
                let t = matches!(self.cx.m.ty(*t), Ty::Raw(_));
                let boxed = matches!(self.cx.m.ty(self.cx.ways(self.f, q).1), Ty::Box(_));
                (t && boxed).then(|| q.clone().deref())
            }
            _ => None,
        };
        for l in 0..n {
            let mut walk = Vec::new();
            let mut at = Some(l);
            while let Some(x) = at.filter(|x| !seen[*x]) {
                seen[x] = true;
                let Some(q) = made(x) else { break };
                at = first(&q);
                walk.push((x, q));
            }
            for (x, q) in walk.into_iter().rev() {
                self.parts.behind[x] = Some(self.plain(&q));
            }
        }
    }

    pub(super) fn has_parts(&self) -> bool {
        !self.parts.items.is_empty()
    }

    fn item(&mut self, place: &Place, what: What) -> u32 {
        pay(2 + place.proj.len() / 4);
        let parts = &mut self.parts;
        if let Some(i) = parts.by_item.get(&(place.clone(), what)) {
            return *i;
        }
        let id = parts.items.len() as u32;
        parts.items.push(Item {
            place: place.clone(),
            what,
        });
        parts.by_item.insert((place.clone(), what), id);
        let root = key(place.root);
        parts.by_root.entry(root).or_default().push(id);
        if what == What::Taken {
            parts.taken.entry(root).or_default().push(id);
        }
        id
    }

    /// What a place relies on.
    fn needs(&mut self, p: &Place, out: &mut Vec<u32>) {
        if !p
            .proj
            .iter()
            .any(|x| matches!(x, Proj::Variant(_) | Proj::Index(_) | Proj::ConstIndex(_)))
        {
            return;
        }
        let (w, _) = self.cx.ways(self.f, p);
        for (i, x) in p.proj.iter().enumerate() {
            if w[i] == Way::Raw {
                return;
            }
            // An element gets checked together with its index, so the item includes it.
            let (what, end) = match x {
                Proj::Variant(v) => (What::Variant(*v), i),
                Proj::Index(_) | Proj::ConstIndex(_) if w[i] == Way::Own => (What::Len, i + 1),
                _ => continue,
            };
            let at = Place {
                root: p.root,
                proj: p.proj[..end].to_vec(),
            };
            let id = self.item(&at, what);
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }

    /// Whether moving the value out of `p` leaves the owner of that
    /// memory without it.
    fn taken(&mut self, from: &Place, p: &Place) -> Option<u32> {
        let (w, _) = self.cx.ways(self.f, p);
        let (v, _) = self.cx.ways(self.f, from);
        // Glue that frees a value takes everything apart, including its memory.
        if self.f.kind == FuncKind::Glue || w.contains(&Way::Raw) {
            return None;
        }
        if w.iter().chain(&v).all(|w| *w == Way::In) {
            // `verify` tracks what belongs to the frame itself, and `rooms.rs` what's carried
            // into a body or is captured by one.
            return None;
        }
        if let Root::Local(l) = p.root {
            let t = self.cx.m.ty(self.f.locals[l.ix()].ty);
            if l.ix() >= self.form.outer && matches!(t, Ty::Ptr(_, true)) {
                return None;
            }
        }
        Some(self.item(p, What::Taken))
    }

    pub(super) fn make_parts(&mut self) {
        let f = self.f;
        self.make_behind();
        let mut all: Vec<Vec<Does>> = Vec::with_capacity(f.blocks.len());
        // Places of each step, and whatever can only be determined once all items exist.
        let mut later: Vec<Later> = Vec::new();
        // Comparisons of numbers, with what each side is equal to at that point.
        let mut compares: Vec<(usize, usize, Vec<Proj>, Vec<Proj>)> = Vec::new();
        for (b, blk) in f.blocks.iter().enumerate() {
            let mut v = Vec::with_capacity(blk.stmts.len() + 1);
            // Locals that are currently copies of another local, neither having changed since.
            let mut now: Vec<(LocalId, LocalId)> = Vec::new();
            for (i, s) in blk.stmts.iter().enumerate() {
                let mut does = Does::default();
                if let Some((x, y)) = self.numbers(s, &mut now) {
                    compares.push((b, i, x, y));
                }
                // `_5 = len(_3.0)`: `_5` is the length of `_3.0` until either of them changes.
                if let Stmt::Assign(p, Rvalue::Len(q)) = s {
                    if let Some(n) = p.as_local() {
                        let c = self.plain(&q.with(Proj::Index(n)));
                        does.sure.push(self.item(&c, What::Counted));
                    }
                }
                let (dest, r) = match s {
                    Stmt::Assign(p, r) => (self.plain(p), r),
                    Stmt::Forget(l) => {
                        later.push((b, i, Vec::new(), Some(Place::local(*l)), None));
                        v.push(does);
                        continue;
                    }
                    _ => {
                        v.push(does);
                        continue;
                    }
                };
                let mut used = Vec::new();
                for q in flow::rvalue_places(r) {
                    used.push(self.plain(q));
                }
                for o in flow::rvalue_operands(r) {
                    if let Operand::Copy(q) | Operand::Move(q) = o {
                        let from = q;
                        let q = self.plain(q);
                        if matches!(o, Operand::Move(_)) {
                            does.unsure.extend(self.taken(from, &q));
                        }
                        used.push(q);
                    }
                }
                for q in &used {
                    self.needs(q, &mut does.needs);
                }
                self.needs(&dest, &mut does.needs);
                let made = match r {
                    Rvalue::Aggregate(AggKind::Adt(_, v), _) => *v,
                    Rvalue::Aggregate(AggKind::Opt, os) => Some(!os.is_empty() as u32),
                    Rvalue::Aggregate(AggKind::Res(e), _) => Some(*e as u32),
                    _ => None,
                };
                later.push((b, i, used, Some(dest), made));
                v.push(does);
            }
            let mut does = Does::default();
            let mut used = Vec::new();
            for o in flow::term_operands(&blk.term) {
                if let Operand::Copy(q) | Operand::Move(q) = o {
                    let from = q;
                    let q = self.plain(q);
                    if matches!(o, Operand::Move(_)) {
                        does.unsure.extend(self.taken(from, &q));
                    }
                    used.push(q);
                }
            }
            let mut dest = None;
            match &blk.term {
                Terminator::Call { dest: p, .. } => {
                    does.call = true;
                    let p = self.plain(p);
                    self.needs(&p, &mut does.needs);
                    dest = Some(p);
                }
                Terminator::Drop { place, .. } => {
                    let q = self.plain(place);
                    does.unsure.extend(self.taken(place, &q));
                    used.push(q);
                }
                Terminator::Return | Terminator::Resume => does.ends = true,
                _ => {}
            }
            for q in &used {
                self.needs(q, &mut does.needs);
            }
            later.push((b, blk.stmts.len(), used, dest, None));
            v.push(does);
            all.push(v);
        }
        self.make_of_body();
        // After `P = move Q`, `P` is the variant that `Q` was. The same goes for `P =
        // retain Q`, a refcounted copy (names in a pattern on a `str?`).
        let mut whole = Vec::new();
        for (b, i, _, dest, _) in &later {
            if let Some(Stmt::Assign(
                _,
                Rvalue::Use(Operand::Copy(q) | Operand::Move(q)) | Rvalue::Retain(q),
            )) = f.blocks[*b].stmts.get(*i)
            {
                whole.extend(dest.clone().map(|p| (*b, *i, p, self.plain(q))));
            }
        }
        loop {
            let before = self.parts.items.len();
            for (b, i, p, q) in &whole {
                pay(1 + self
                    .parts
                    .by_root
                    .get(&key(p.root))
                    .map_or(0, |v| v.len() / 4));
                let ids = self.parts.by_root.get(&key(p.root)).cloned();
                for id in ids.unwrap_or_default() {
                    let it = &self.parts.items[id as usize];
                    if let (What::Variant(_), true) = (it.what, it.place == *p) {
                        let pair = (id, self.item(q, it.what));
                        let like = &mut all[*b][*i].like;
                        if !like.contains(&pair) {
                            like.push(pair);
                        }
                    }
                }
            }
            if self.parts.items.len() == before {
                break;
            }
        }
        let mut by_index: HashMap<LocalId, Vec<u32>> = HashMap::new();
        for (id, it) in self.parts.items.iter().enumerate() {
            for x in &it.place.proj {
                if let (Proj::Index(l), true) = (x, it.what != What::Taken) {
                    by_index.entry(*l).or_default().push(id as u32);
                }
            }
        }
        for (b, i, x, y) in compares {
            let gains = &mut all[b][i].gains;
            for pair in self.checks(&x, &y, &by_index) {
                if !gains.contains(&pair) {
                    gains.push(pair);
                }
            }
        }
        for (b, i, used, dest, made) in later {
            let does = &mut all[b][i];
            for q in &used {
                let taken = self.parts.taken.get(&key(q.root));
                pay(1 + taken.map_or(0, |v| v.len() / 4));
                for id in taken.into_iter().flatten() {
                    let it = &self.parts.items[*id as usize];
                    if it.what == What::Taken && overlap(&it.place.proj, &q.proj) {
                        does.avoids.push(*id);
                    }
                }
            }
            // Reading a length doesn't check any index yet. `numbers` and `checks` find out
            // which one gets checked.
            if let Some(Stmt::Assign(_, Rvalue::Discriminant(p))) = f.blocks[b].stmts.get(i) {
                let p = self.plain(p);
                for id in self.parts.by_root.get(&key(p.root)).into_iter().flatten() {
                    let it = &self.parts.items[*id as usize];
                    if matches!(it.what, What::Variant(_)) && it.place == p {
                        does.sure.push(*id);
                    }
                }
            }
            if let Some(l) = dest.as_ref().and_then(|p| p.as_local()) {
                does.unsure.extend(by_index.get(&l).into_iter().flatten());
            }
            if let Some(p) = dest {
                let forget = matches!(f.blocks[b].stmts.get(i), Some(Stmt::Forget(_)));
                for id in self.changes(&p) {
                    let it = &self.parts.items[id as usize];
                    match it.what {
                        What::Taken if it.place.proj.len() >= p.proj.len() => does.sure.push(id),
                        What::Taken => {}
                        _ if forget => {}
                        _ if does.like.iter().any(|x| x.0 == id) => {}
                        What::Variant(v) if made == Some(v) && it.place == p => does.sure.push(id),
                        _ => does.unsure.push(id),
                    }
                }
            }
        }
        self.parts.does = all;
        let var = |it: &Item| matches!(it.place.root, Root::Global(g) if self.cx.m.globals[g.ix()].mutable);
        let vars = self.parts.items.iter().enumerate();
        self.parts.vars = vars
            .filter(|(_, it)| var(it) && it.what != What::Taken)
            .map(|(id, _)| id as u32)
            .collect();
    }

    /// Creates the items that the bodies used here need.
    fn make_of_body(&mut self) {
        let form = self.form;
        let mut all: Vec<(LocalId, FuncId)> = Vec::new();
        for (t, gs) in &form.bodies {
            all.extend(gs.iter().map(|g| (*t, *g)));
        }
        all.sort_unstable();
        for (t, g) in all {
            let sum = self.cx.sum(g);
            let mut ids = Vec::new();
            for (n, need) in sum.needs.iter().enumerate() {
                pay(1 + need.proj.len());
                let Some(mut p) = self.around(t, need.outer) else {
                    continue;
                };
                for x in &need.proj {
                    p.proj.push(match x {
                        Proj::Index(l) if *l != SOME => {
                            match self.around(t, l.ix()).and_then(|q| q.as_local()) {
                                Some(l) => Proj::Index(l),
                                None => Proj::Index(SOME),
                            }
                        }
                        x => x.clone(),
                    });
                }
                let p = self.plain(&p);
                ids.push((self.item(&p, need.what), n));
            }
            self.parts.of_body.insert((t, g), ids);
        }
    }

    /// What the captured variable `i` of a body with the environment `t` is in this function.
    fn around(&self, t: LocalId, i: usize) -> Option<Place> {
        let (ptr, _) = self.form.envs.get(&t)?.get(i)?;
        self.form.to.get(ptr).cloned()
    }

    /// What the body relies on when it starts, i.e. what it uses before testing it
    /// itself. Also records if it mustn't run twice.
    pub(super) fn make_needs(&mut self) -> Vec<Need> {
        let f = self.f;
        let outer = self.form.outer;
        if f.kind != FuncKind::Body {
            return Vec::new();
        }
        let of_outer = |it: &Item| {
            it.what != What::Taken && matches!(it.place.root, Root::Local(l) if l.ix() >= outer)
        };
        let items = self.parts.items.iter().enumerate();
        let all = items.filter(|x| of_outer(x.1)).map(|x| x.0 as u32);
        let all = Set(all.collect());
        if all.0.is_empty() {
            return Vec::new();
        }
        let mut ins: Vec<Option<Set>> = vec![None; f.blocks.len()];
        ins[0] = Some(all);
        let mut work = vec![0usize];
        let mut first: BTreeMap<u32, (u32, u32)> = BTreeMap::new();
        while let Some(b) = work.pop() {
            let Some(mut st) = ins[b].clone() else {
                continue;
            };
            pay(2 + self.parts.does[b].len() * (1 + st.0.len() / 8));
            for (i, d) in self.parts.does[b].iter().enumerate() {
                let at = (b as u32, i as u32);
                for id in d.needs.iter().filter(|id| st.has(**id)) {
                    let x = first.entry(*id).or_insert(at);
                    *x = at.min(*x);
                }
                // The bodies run inside this one.
                for r in self.sum.runs.get(&at.0).into_iter().flatten() {
                    let ids = self.parts.of_body.get(&(r.env, r.body));
                    for (id, _) in ids.into_iter().flatten().filter(|_| d.call) {
                        if st.has(*id) {
                            first.entry(*id).or_insert(at);
                        }
                    }
                }
                for (to, from) in d.like.iter().chain(&d.gains) {
                    if !st.has(*from) {
                        st.0.retain(|x| x != to);
                    }
                }
                st.0.retain(|x| !d.sure.contains(x) && !d.unsure.contains(x));
            }
            for (to, _) in edges(&f.blocks[b].term) {
                let grew = match &mut ins[to.ix()] {
                    Some(s) => s.join(&st),
                    x @ None => {
                        *x = Some(st.clone());
                        true
                    }
                };
                if grew {
                    work.push(to.ix());
                }
            }
        }
        if let Some((id, at)) = first.iter().find(|x| self.parts.ended.has(*x.0)) {
            let m = self.unsure_text(*id, false);
            self.sum.again.get_or_insert((*at, m));
        }
        let mut out = Vec::new();
        for (id, at) in first {
            let it = &self.parts.items[id as usize];
            let Root::Local(l) = it.place.root else {
                continue;
            };
            let proj = it.place.proj.iter().map(|x| match x {
                Proj::Index(i) if i.ix() >= outer => Proj::Index(LocalId((i.ix() - outer) as u32)),
                Proj::Index(_) => Proj::Index(SOME),
                x => x.clone(),
            });
            out.push(Need {
                outer: l.ix() - outer,
                proj: proj.collect(),
                what: it.what,
                at,
                name: self.place_name(&shown(it)),
            });
        }
        out
    }

    /// The items that are no longer sure once `p` changes.
    fn changes(&self, p: &Place) -> Vec<u32> {
        let mut out = Vec::new();
        pay(1 + self
            .parts
            .by_root
            .get(&key(p.root))
            .map_or(0, |v| v.len() / 4));
        for id in self.parts.by_root.get(&key(p.root)).into_iter().flatten() {
            let it = &self.parts.items[*id as usize];
            let (q, n) = (&it.place.proj, p.proj.len());
            // For an element or a length, the list is the item without its index. Writing to
            // an element doesn't change the length.
            let list = matches!(it.what, What::Len | What::Counted);
            let k = q.len() - usize::from(list);
            let header = list && n == k + 1 && matches!(p.proj[n - 1], Proj::Field(_));
            if overlap(q, &p.proj) && (n <= k || header) {
                out.push(*id);
            }
        }
        out
    }

    /// Processes one statement of a block. Tracks which locals are copies of others and,
    /// for a comparison of two numbers, returns what each side is equal to, as indexes.
    fn numbers(
        &self,
        s: &Stmt,
        now: &mut Vec<(LocalId, LocalId)>,
    ) -> Option<(Vec<Proj>, Vec<Proj>)> {
        let side = |o: &Operand, now: &[(LocalId, LocalId)]| -> Vec<Proj> {
            let mut out = Vec::new();
            match o {
                Operand::Copy(q) | Operand::Move(q) => {
                    let mut at = q.as_local();
                    // Copies can't form a cycle, since each one was made after the one it copies.
                    while let Some(l) = at.filter(|_| out.len() <= now.len()) {
                        out.push(Proj::Index(self.parts.same.get(&l).copied().unwrap_or(l)));
                        at = now.iter().find(|x| x.0 == l).map(|x| x.1);
                    }
                }
                Operand::Const(Const::Int(i, _), _) => {
                    out.extend(u64::try_from(*i).ok().map(Proj::ConstIndex));
                }
                Operand::Const(..) => {}
            }
            out
        };
        let (p, r) = match s {
            Stmt::Assign(p, r) => (p, r),
            Stmt::Forget(l) => {
                now.retain(|x| x.0 != *l && x.1 != *l);
                return None;
            }
            _ => return None,
        };
        let cmp = match r {
            Rvalue::BinOp(BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge, a, b) => {
                Some((side(a, now), side(b, now)))
            }
            _ => None,
        };
        // A write through a pointer that's always the same changes its target. Through any
        // other pointer it could change any local.
        let q = self.plain(p);
        if q.proj.contains(&Proj::Deref) {
            now.clear();
        } else if let Some(l) = q.root_local() {
            now.retain(|x| x.0 != l && x.1 != l);
        }
        let Some(l) = p.root_local() else {
            return cmp;
        };
        now.retain(|x| x.0 != l && x.1 != l);
        let from = match r {
            Rvalue::Use(Operand::Copy(q)) => q.as_local(),
            Rvalue::Cast(Operand::Copy(q), t) if matches!(self.cx.m.ty(*t), Ty::Int(_)) => {
                q.as_local()
            }
            _ => None,
        };
        if let (Some(q), true) = (from, p.as_local() == Some(l)) {
            if q != l {
                now.push((l, q));
            }
        }
        cmp
    }

    /// What a comparison of the numbers `x` and `y` checks: elements of a list whose
    /// index is one of them, if the other is the list's length. Returns pairs of an
    /// element and the length that checks it.
    fn checks(
        &self,
        x: &[Proj],
        y: &[Proj],
        by_index: &HashMap<LocalId, Vec<u32>>,
    ) -> Vec<(u32, u32)> {
        let mut out = Vec::new();
        for (xs, ys) in [(x, y), (y, x)] {
            for n in ys {
                let Proj::Index(l) = n else { continue };
                for c in by_index.get(l).into_iter().flatten() {
                    let it = &self.parts.items[*c as usize];
                    if it.what != What::Counted || it.place.proj.last() != Some(n) {
                        continue;
                    }
                    let list = &it.place.proj[..it.place.proj.len() - 1];
                    // The `Len` items of the same list with an index from `xs`, in the order they
                    // were created. Looked up directly, because going through all items of the root
                    // gets too slow in long functions.
                    pay(1 + xs.len() * (1 + list.len() / 4));
                    let mut ids: Vec<u32> = Vec::new();
                    for i in xs {
                        let mut proj = list.to_vec();
                        proj.push(i.clone());
                        let p = Place {
                            root: it.place.root,
                            proj,
                        };
                        ids.extend(self.parts.by_item.get(&(p, What::Len)));
                    }
                    ids.sort_unstable();
                    ids.dedup();
                    out.extend(ids.into_iter().map(|id| (id, *c)));
                }
            }
        }
        out
    }

    /// The places that can be changed with a value that holds the borrows `h`. A
    /// pointer to part of a place holds the borrow of the whole as well, but
    /// doesn't lead to all of it.
    fn leads(&mut self, h: &Set) -> Vec<Rc<Place>> {
        let mut out: Vec<Rc<Place>> = Vec::new();
        for x in &h.0 {
            if *x >= PARAM || self.loans[*x as usize].kind != Kind::Mut {
                continue;
            }
            let p = match self.parts.of_loan.get(x) {
                Some(p) => p.clone(),
                None => {
                    let p = Rc::new(self.plain(&self.loans[*x as usize].place));
                    self.parts.of_loan.insert(*x, p.clone());
                    p
                }
            };
            if !out.contains(&p) {
                out.push(p);
            }
        }
        pay(1 + h.0.len() / 4 + out.len() * out.len() / 4);
        let all = out.clone();
        out.retain(|p| {
            let in_it = |q: &Rc<Place>| {
                q.root == p.root && q.proj.len() > p.proj.len() && q.proj.starts_with(&p.proj)
            };
            !all.iter().any(in_it)
        });
        out
    }

    /// Applies a step to the state and, with `look`, reports what's wrong with it.
    pub(super) fn parts_step(
        &mut self,
        step: &Step,
        at: (u32, u32),
        st: &mut State,
        brought: &[Set],
        runs: &[runs::Run],
        look: bool,
    ) {
        if self.parts.items.is_empty() {
            return;
        }
        let does = std::mem::take(&mut self.parts.does);
        let d = &does[at.0 as usize][at.1 as usize];
        if look {
            for id in d.needs.iter().chain(&d.avoids) {
                if st.unsure.has(*id) {
                    self.unsure(at, *id, false);
                }
            }
            self.bodies_need(st, runs);
            if step.ret && self.ends_with_zero(at.0) {
                self.parts.ended.join(&Set(st.unsure.ids()));
            }
            if d.ends {
                let ret = step.ret;
                let (outer, params) = (self.form.outer, self.f.params);
                // What the frame owns goes away with it, except for its result.
                let seen = |p: &Place| match p.root {
                    Root::Local(l) if l.0 == 0 => ret,
                    Root::Local(l) => {
                        l.ix() >= outer || l.ix() <= params && p.proj.first() == Some(&Proj::Deref)
                    }
                    Root::Global(_) => true,
                };
                for id in st.unsure.ids() {
                    let it = &self.parts.items[id as usize];
                    if it.what == What::Taken && seen(&it.place) {
                        self.unsure(at, id, true);
                    }
                }
            }
        }
        for (to, from) in &d.like {
            if st.unsure.has(*from) {
                st.unsure.add(*to);
            } else {
                st.unsure.remove(*to);
            }
        }
        for (to, from) in &d.gains {
            if !st.unsure.has(*from) {
                st.unsure.remove(*to);
            }
        }
        let before = match st.cells.len() {
            0 | 1 => None,
            _ => Some((self.twice(st), st.unsure.clone())),
        };
        if d.call {
            for h in brought {
                for p in self.leads(h) {
                    self.unsure_from(&p, st);
                }
            }
            pay(self.parts.vars.len() / 2);
            for id in &self.parts.vars {
                st.unsure.add(*id);
            }
        }
        // A write through a pointer that hasn't always been the same.
        if let (Some(p), true) = (&step.dest, step.dest_ways.contains(&Way::Mut)) {
            if let Root::Local(l) = p.root {
                let h = self.held(l, st);
                for q in self.leads(&h) {
                    let mut q = (*q).clone();
                    if p.proj.first() == Some(&Proj::Deref) {
                        q.proj.extend(p.proj[1..].iter().cloned());
                    }
                    self.unsure_from(&q, st);
                }
            }
        }
        for id in &d.unsure {
            st.unsure.add(*id);
        }
        if let Some((cells, old)) = before.filter(|x| !x.0.is_empty()) {
            let in_one = |id: &u32| {
                let p = &self.parts.items[*id as usize].place;
                cells
                    .iter()
                    .any(|c| c.root == p.root && p.proj.starts_with(&c.proj))
            };
            st.unsure.retain(|x| old.has(*x) || !in_one(x));
        }
        if !d.sure.is_empty() {
            pay(d.sure.len());
            d.sure.iter().for_each(|x| st.unsure.remove(*x));
        }
        self.parts.does = does;
    }

    /// The contents of cells that currently have more than one active borrow. The
    /// program only gets this far if all of those borrows are read-only.
    fn twice(&self, st: &State) -> Vec<Place> {
        let cells = st.cells.iter().filter_map(|b| self.form.cells.get(b));
        let mut all: Vec<Place> = cells.map(|c| self.plain(&c.1).deref()).collect();
        pay(1 + all.len() * all.len() / 8);
        let mut out = Vec::new();
        while let Some(p) = all.pop() {
            if all.contains(&p) && !out.contains(&p) {
                out.push(p);
            }
        }
        out
    }

    /// Whether a body may have returned the exit code for "continue".
    pub(super) fn ends_with_zero(&self, b: u32) -> bool {
        let code = self.f.blocks[b as usize]
            .stmts
            .iter()
            .rev()
            .find_map(|s| match s {
                Stmt::Assign(p, r) if p.as_local() == Some(LocalId(0)) => Some(r),
                _ => None,
            });
        !matches!(code, Some(Rvalue::Use(Operand::Const(Const::Int(i, _), _))) if *i != 0)
    }

    /// Checks that what the bodies run by this step rely on is still true.
    fn bodies_need(&mut self, st: &State, runs: &[runs::Run]) {
        for r in runs {
            let ids = self.parts.of_body.get(&(r.env, r.body)).cloned();
            let ids = ids.unwrap_or_default();
            pay(1 + ids.len() * runs.len());
            for (id, n) in &ids {
                let others = runs.iter().filter(|o| o.env != r.env);
                let changed = self.is_unsure(*id, st)
                    || others
                        .flat_map(|o| self.changed_by(o.env))
                        .any(|x| x == *id);
                if changed {
                    let need = &self.cx.sum(r.body).needs[*n];
                    let m = unsure_text(need.what, &need.name, false);
                    self.cx.wrong(r.body, need.at, m, None);
                }
            }
        }
    }

    /// An item with an unknown index stands for all indexes.
    fn is_unsure(&self, id: u32, st: &State) -> bool {
        let it = &self.parts.items[id as usize];
        if !it.place.proj.contains(&Proj::Index(SOME)) {
            return st.unsure.has(id);
        }
        let ids = st.unsure.ids();
        pay(1 + ids.len() / 4);
        ids.iter().any(|x| {
            let o = &self.parts.items[*x as usize];
            o.what == it.what && o.place.root == it.place.root && {
                let (a, b) = (&o.place.proj, &it.place.proj);
                a.len() == b.len() && overlap(a, b)
            }
        })
    }

    /// The items that a body with the environment `t` may change.
    fn changed_by(&self, t: LocalId) -> Vec<u32> {
        let mut out = Vec::new();
        for (p, c) in self.form.envs.get(&t).into_iter().flatten() {
            if let Some(q) = self.form.to.get(p).filter(|_| c.changed) {
                out.extend(self.changes(&self.plain(q)));
            }
        }
        out
    }

    /// A borrow of the cell `p` begins, and its contents may have changed since the last one.
    pub(super) fn cell_begins(&self, p: &Place, st: &mut State) {
        let p = self.plain(p).deref();
        if self.twice(st).contains(&p) {
            return;
        }
        pay(1 + self
            .parts
            .by_root
            .get(&key(p.root))
            .map_or(0, |v| v.len() / 4));
        for id in self.parts.by_root.get(&key(p.root)).into_iter().flatten() {
            let it = &self.parts.items[*id as usize];
            if it.what != What::Taken && it.place.proj.starts_with(&p.proj) {
                st.unsure.add(*id);
            }
        }
    }

    /// Something changes `p` through a pointer.
    fn unsure_from(&self, p: &Place, st: &mut State) {
        for id in self.changes(p) {
            if self.parts.items[id as usize].what != What::Taken {
                st.unsure.add(id);
            }
        }
    }

    fn unsure(&mut self, at: (u32, u32), id: u32, end: bool) {
        let m = self.unsure_text(id, end);
        self.error(at, m, u32::MAX);
    }

    fn unsure_text(&self, id: u32, end: bool) -> String {
        let it = &self.parts.items[id as usize];
        unsure_text(it.what, &self.place_name(&shown(it)), end)
    }
}

/// The place to name in an error about an item. For an element or a length, that's the list.
fn shown(it: &Item) -> Place {
    let mut p = it.place.clone();
    if matches!(it.what, What::Len | What::Counted) {
        p.proj.pop();
    }
    p
}

fn unsure_text(it: What, what: &str, end: bool) -> String {
    match it {
        What::Variant(_) => format!("uses a part of {what} as it was before {what} changed"),
        What::Len | What::Counted => {
            format!("uses an element of {what}, which changed after the index was checked")
        }
        What::Taken if end => format!("ends without a value in {what}, which was taken out"),
        What::Taken => format!("uses {what}, whose value was taken out"),
    }
}
