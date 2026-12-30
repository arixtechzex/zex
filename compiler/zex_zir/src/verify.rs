//! The ZIR verifier: types match, edges lead to existing blocks, nothing
//! reads a value that's gone, and every owner is dropped or moved exactly
//! once on every path.

use std::collections::{HashMap, HashSet};

use crate::flow::*;
use crate::ir::*;
use crate::pay;

pub fn verify(m: &Module) -> Result<(), Vec<String>> {
    let mut errs = Vec::new();
    let cells: Vec<bool> = (0..m.tys.len())
        .map(|t| m.holds_cell(TyId(t as u32)))
        .collect();
    for (i, f) in m.funcs.iter().enumerate() {
        m.at(i);
        pay(2 * f.weight());
        let mut v = V {
            m,
            f,
            cells: &cells,
            errs: Vec::new(),
            block: 0,
            owners: owner_words(f),
            rets: (0..f.locals.len())
                .filter(|&i| f.locals[i].kind == LocalKind::Ret)
                .collect(),
        };
        v.func();
        for e in v.errs {
            errs.push(format!("in `{}`: {e}", f.name));
        }
    }
    for t in &m.tests {
        if m.funcs.get(t.func.ix()).is_none() {
            errs.push(format!("test `{}` names no function", t.name));
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(errs)
    }
}

/// What a statement does to an owner with a drop flag, or to the flag.
#[derive(Clone, Copy)]
enum Step {
    Holds(bool),
    Says(bool),
}

struct V<'m> {
    m: &'m Module,
    f: &'m Func,
    /// Which types contain a `Cell`.
    cells: &'m [bool],
    errs: Vec<String>,
    block: usize,
    /// For `no_owner_left`: the words of a state that contain owners, each with a mask
    /// of their presence bits.
    owners: Vec<(usize, u64)>,
    /// Locals holding the result. That's `_0`, unless the function is malformed.
    rets: Vec<usize>,
}

/// Computes `V::owners`. A function made from a long `main` has lots of locals, and
/// a panic edge after every statement, but few owners.
fn owner_words(f: &Func) -> Vec<(usize, u64)> {
    pay(1 + f.locals.len() / 16);
    let mut out: Vec<(usize, u64)> = Vec::new();
    for (i, d) in f.locals.iter().enumerate() {
        if d.kind != LocalKind::Owner {
            continue;
        }
        let bit = u64::from(INIT) << (i % 32 * 2);
        match out.last_mut() {
            Some((w, m)) if *w == i / 32 => *m |= bit,
            _ => out.push((i / 32, bit)),
        }
    }
    out
}

impl V<'_> {
    fn err(&mut self, msg: String) {
        self.errs.push(format!("bb{}: {msg}", self.block));
    }

    fn func(&mut self) {
        let f = self.f;
        if f.locals.is_empty() || f.locals[0].kind != LocalKind::Ret {
            self.errs.push("local _0 is not the return value".into());
            return;
        }
        if f.params >= f.locals.len() {
            self.errs.push("more parameters than locals".into());
            return;
        }
        if f.blocks.is_empty() {
            self.errs.push("no blocks".into());
            return;
        }
        let n = f.blocks.len();
        for (b, blk) in f.blocks.iter().enumerate() {
            self.block = b;
            for s in blk.term.successors() {
                if s.ix() >= n {
                    self.err(format!("jump to missing block {s}"));
                }
            }
            if let Some(u) = unwind_of(&blk.term) {
                if u.ix() < n && !f.blocks[u.ix()].cleanup {
                    self.err(format!("unwind edge to {u}, which is not a cleanup block"));
                }
                if u.ix() < n && matches!(f.blocks[u.ix()].term, Terminator::Unreachable) {
                    self.err(format!("unwind edge to {u}, which goes nowhere"));
                }
                if blk.cleanup {
                    self.err("a cleanup block that unwinds again".into());
                }
            }
            if !blk.cleanup {
                for s in normal_succ(&blk.term) {
                    if s.ix() < n && f.blocks[s.ix()].cleanup {
                        self.err(format!("normal edge into cleanup block {s}"));
                    }
                }
            }
            if blk.cleanup && matches!(blk.term, Terminator::Return) {
                self.err("return from a cleanup block".into());
            }
            if !blk.cleanup && matches!(blk.term, Terminator::Resume) {
                self.err("resume outside a cleanup block".into());
            }
        }
        if !self.errs.is_empty() {
            return;
        }
        let ins = analyze(f);
        for (b, e) in ins.iter().enumerate() {
            let Some(e) = e else {
                continue;
            };
            self.block = b;
            // Copies of a state share its pages (`flow::State`).
            pay(1 + e.size() / 8);
            self.block_rules(b, e.clone());
        }
        self.parts_gone();
        let mut seen = HashSet::new();
        let mut pairs = Vec::new();
        for blk in &f.blocks {
            if let Terminator::Drop {
                place,
                flag: Some(fl),
                ..
            } = &blk.term
            {
                if let Some(l) = place.as_local() {
                    if seen.insert((l, *fl)) {
                        pairs.push((l, *fl));
                    }
                }
            }
        }
        if pairs.is_empty() {
            return;
        }
        self.flags_agree(&pairs);
    }

    /// If part of an owner has been moved out, the owner as a whole can only be
    /// dropped, moved or returned after it's been forgotten and refilled. Until then,
    /// the part has another owner.
    fn parts_gone(&mut self) {
        let f = self.f;
        let part = |o: &Operand| match o {
            Operand::Move(p) if !p.proj.is_empty() => {
                let Root::Local(l) = p.root else {
                    return None;
                };
                let here = p
                    .proj
                    .iter()
                    .all(|x| matches!(x, Proj::Variant(_) | Proj::Field(_)));
                let owner = self.kind(l) == LocalKind::Owner || l.0 == 0;
                let drops = self.m.place_ty(f, p).is_ok_and(|t| self.m.needs_drop(t));
                (here && owner && drops).then_some(l)
            }
            _ => None,
        };
        if !f.blocks.iter().any(|b| {
            b.stmts.iter().any(|s| match s {
                Stmt::Assign(_, r) => rvalue_operands(r).into_iter().any(|o| part(o).is_some()),
                _ => false,
            }) || term_operands(&b.term)
                .into_iter()
                .any(|o| part(o).is_some())
        }) {
            return;
        }
        type Gone = Vec<(LocalId, Vec<Proj>)>;
        let full = |p: &Place, st: &mut Gone| {
            if let Root::Local(l) = p.root {
                st.retain(|(x, q)| *x != l || !q.starts_with(&p.proj));
            }
        };
        let mut bad: Vec<(usize, LocalId)> = Vec::new();
        let mut ins: Vec<Option<Gone>> = vec![None; f.blocks.len()];
        ins[0] = Some(Vec::new());
        let mut work = vec![0];
        while let Some(b) = work.pop() {
            let Some(mut st) = ins[b].clone() else {
                continue;
            };
            let blk = &f.blocks[b];
            pay(1 + st.len() + (1 + st.len() / 8) * blk.stmts.len());
            let mut take = |os: Vec<&Operand>, st: &mut Gone| {
                for l in os.iter().filter_map(|o| moved(o)) {
                    if st.iter().any(|(x, _)| *x == l) {
                        bad.push((b, l));
                    }
                }
                for o in os {
                    if let (Some(l), Operand::Move(p)) = (part(o), o) {
                        if !st.iter().any(|(x, q)| *x == l && *q == p.proj) {
                            st.push((l, p.proj.clone()));
                        }
                    }
                }
            };
            for s in &blk.stmts {
                match s {
                    Stmt::Assign(p, r) => {
                        take(rvalue_operands(r), &mut st);
                        full(p, &mut st);
                    }
                    Stmt::Forget(l) | Stmt::Init(l) => st.retain(|(x, _)| x != l),
                    Stmt::Line(..) | Stmt::Tidy(_) => {}
                }
            }
            take(term_operands(&blk.term), &mut st);
            let has = |l: LocalId, st: &Gone| st.iter().any(|(x, _)| *x == l);
            match &blk.term {
                Terminator::Drop { place, .. } => {
                    if let Some(l) = place.as_local().filter(|l| has(*l, &st)) {
                        bad.push((b, l));
                    }
                }
                Terminator::Return if has(LocalId(0), &st) => bad.push((b, LocalId(0))),
                _ => {}
            }
            for (to, unwind) in edges(&blk.term) {
                let mut out = st.clone();
                match &blk.term {
                    Terminator::Call { dest, .. } if !unwind => full(dest, &mut out),
                    _ => {}
                }
                let mut new = ins[to.ix()].clone().unwrap_or_default();
                pay(1 + new.len() * (1 + out.len() / 8));
                for x in out {
                    if !new.contains(&x) {
                        new.push(x);
                    }
                }
                if ins[to.ix()].as_ref() != Some(&new) {
                    ins[to.ix()] = Some(new);
                    work.push(to.ix());
                }
            }
        }
        bad.sort();
        bad.dedup();
        for (b, l) in bad {
            self.block = b;
            self.err(format!("{l} is used up whole after a part was moved out"));
        }
    }

    /// Wherever an owner with a flag is dropped, the flag must say exactly whether it
    /// holds a value. For each (owner, flag) pair we track which combinations of (has
    /// value, flag) can occur, as bit `h + 2 * f` of a 4-bit group, sixteen pairs to a
    /// word. All pairs are handled in one pass: with one pass per pair, we'd walk the
    /// entire function once for each owner with a flag.
    fn flags_agree(&mut self, pairs: &[(LocalId, LocalId)]) {
        /// Sets the owner half of each pair in `set` to `h`.
        fn holds(set: u64, h: bool) -> u64 {
            let (f0, f1) = (set & 0b0011 != 0, set & 0b1100 != 0);
            let h = u64::from(h);
            (u64::from(f0) << h) | (u64::from(f1) << (h + 2))
        }
        /// Sets the flag half of each pair in `set` to `v`.
        fn says(set: u64, v: bool) -> u64 {
            let (h0, h1) = (set & 0b0101 != 0, set & 0b1010 != 0);
            let v = 2 * u64::from(v);
            (u64::from(h0) << v) | (u64::from(h1) << (v + 1))
        }
        let f = self.f;
        let n = f.blocks.len();
        let words = pairs.len().div_ceil(16);
        let get = |s: &[u64], p: usize| s[p / 16] >> (p % 16 * 4) & 0xF;
        let put = |s: &mut [u64], p: usize, v: u64| {
            let at = p % 16 * 4;
            s[p / 16] = s[p / 16] & !(0xF << at) | v << at;
        };
        // For each local, the pairs where it's the owner or the flag.
        let mut roles: HashMap<LocalId, Vec<(usize, bool)>> = HashMap::new();
        for (i, (l, fl)) in pairs.iter().enumerate() {
            roles.entry(*l).or_default().push((i, false));
            roles.entry(*fl).or_default().push((i, true));
        }
        // What the statements of each block do to the pairs, in order.
        // For the flag only its value matters, and for the owner only
        // if it's present.
        pay(2 * f.weight());
        let mut steps: Vec<Vec<(usize, Step)>> = vec![Vec::new(); n];
        for (b, blk) in f.blocks.iter().enumerate() {
            let mut add = |l: LocalId, s: Step| {
                for (p, flag) in roles.get(&l).into_iter().flatten() {
                    if matches!(s, Step::Says(_)) == *flag {
                        steps[b].push((*p, s));
                    }
                }
            };
            for s in &blk.stmts {
                match s {
                    Stmt::Assign(p, r) => {
                        for o in rvalue_operands(r) {
                            moved(o)
                                .into_iter()
                                .for_each(|l| add(l, Step::Holds(false)));
                        }
                        let Some(d) = p.as_local() else { continue };
                        add(d, Step::Holds(true));
                        if let Rvalue::Use(Operand::Const(Const::Bool(v), _)) = r {
                            add(d, Step::Says(*v));
                        }
                    }
                    Stmt::Forget(l) => add(*l, Step::Holds(false)),
                    Stmt::Init(l) => add(*l, Step::Holds(true)),
                    Stmt::Line(..) | Stmt::Tidy(_) => {}
                }
            }
            for o in term_operands(&blk.term) {
                moved(o)
                    .into_iter()
                    .for_each(|l| add(l, Step::Holds(false)));
            }
        }
        let owner_of = |l: Option<LocalId>| -> &[(usize, bool)] {
            match l.and_then(|l| roles.get(&l)) {
                Some(v) => v,
                None => &[],
            }
        };
        let mut ins: Vec<Option<Vec<u64>>> = vec![None; n];
        // Flags start out with an arbitrary value, so the entry block has to set them.
        let mut first = vec![0u64; words];
        for (i, (l, _)) in pairs.iter().enumerate() {
            put(
                &mut first,
                i,
                if l.ix() <= f.params { 0b1010 } else { 0b0101 },
            );
        }
        ins[0] = Some(first);
        let order = crate::range::order(n, |b| edges(&f.blocks[b].term));
        let mut at = vec![0; n];
        for (i, b) in order.iter().enumerate() {
            at[*b] = i;
        }
        let mut told = vec![false; pairs.len()];
        let mut work = std::collections::BTreeSet::from([0usize]);
        while let Some(i) = work.pop_first() {
            let b = order[i];
            let Some(mut set) = ins[b].clone() else {
                continue;
            };
            pay(1 + steps[b].len() + words / 8);
            for (p, step) in &steps[b] {
                let v = get(&set, *p);
                let v = match step {
                    Step::Holds(h) => holds(v, *h),
                    Step::Says(x) => says(v, *x),
                };
                put(&mut set, *p, v);
            }
            let term = &f.blocks[b].term;
            // The pairs whose owner is dropped here, with the value of the
            // flag afterwards.
            let mut cleared: Vec<(usize, Option<bool>)> = Vec::new();
            if let Terminator::Drop { place, flag, .. } = term {
                for (p, is_flag) in owner_of(place.as_local()) {
                    if *is_flag {
                        continue;
                    }
                    let bad = match flag {
                        Some(_) => get(&set, *p) & 0b0110,
                        None => get(&set, *p) & 0b0101,
                    };
                    if bad != 0 && !told[*p] {
                        told[*p] = true;
                        let (l, fl) = pairs[*p];
                        self.block = b;
                        self.err(format!(
                            "drop of {l}: {fl} does not say whether it is there"
                        ));
                    }
                    cleared.push((*p, flag.map(|_| false)));
                }
            }
            for (to, unwind) in edges(term) {
                pay(1 + words / 16);
                let mut out = set.clone();
                if let Some((x, v)) = edge_effect(term, unwind) {
                    for (p, is_flag) in owner_of(Some(x)) {
                        if !*is_flag {
                            let x = holds(get(&out, *p), v == INIT);
                            put(&mut out, *p, x);
                        }
                    }
                }
                for (p, c) in &cleared {
                    if let Some(c) = c {
                        let x = says(get(&out, *p), *c);
                        put(&mut out, *p, x);
                    }
                }
                let changed = match &mut ins[to.ix()] {
                    Some(cur) => {
                        let mut new = 0;
                        for (x, y) in cur.iter_mut().zip(&out) {
                            new |= y & !*x;
                            *x |= y;
                        }
                        new != 0
                    }
                    slot @ None => {
                        *slot = Some(out);
                        true
                    }
                };
                if changed {
                    work.insert(at[to.ix()]);
                }
            }
        }
    }

    fn kind(&self, l: LocalId) -> LocalKind {
        self.f.locals[l.ix()].kind
    }

    fn lty(&self, l: LocalId) -> TyId {
        self.f.locals[l.ix()].ty
    }

    fn name(&self, t: TyId) -> String {
        self.m.ty_name(t)
    }

    fn block_rules(&mut self, b: usize, mut st: State) {
        let blk = &self.f.blocks[b];
        for s in &blk.stmts {
            match s {
                Stmt::Assign(p, r) => {
                    self.place_ok(p, &st, true);
                    for q in rvalue_places(r) {
                        // Taking a pointer to an entire local is fine before it holds a value,
                        // because outlined code stores through it.
                        let whole_ref = matches!(r, Rvalue::Ref(..)) && q.proj.is_empty();
                        self.place_ok(q, &st, whole_ref);
                    }
                    for o in rvalue_operands(r) {
                        self.operand(o, &st);
                    }
                    if let Some(l) = p.as_local() {
                        if self.kind(l) == LocalKind::Owner && st[l.ix()] & INIT != 0 {
                            self.err(format!("{l} is assigned while it may still own a value"));
                        }
                    }
                    let pt = self.place_ty(p);
                    if let Some(pt) = pt {
                        self.rvalue_ty(r, pt);
                    }
                    // A value that gets dropped later owns its contents. One that doesn't may
                    // contain bitwise copies.
                    let plain = p.as_local().is_some_and(|l| {
                        matches!(self.kind(l), LocalKind::Plain | LocalKind::Flag)
                    });
                    if !plain && !matches!(r, Rvalue::BinOp(..) | Rvalue::MakeDyn(..)) {
                        for o in rvalue_operands(r) {
                            self.owned_arg(o, true, "a value that owns its parts");
                        }
                    }
                }
                Stmt::Forget(l) => {
                    if self.kind(*l) != LocalKind::Owner {
                        self.err(format!("forget of {l}, which is not an owner"));
                    } else if st[l.ix()] != INIT {
                        self.err(format!("forget of {l}, which may be gone"));
                    }
                }
                Stmt::Init(l) => {
                    if st[l.ix()] & INIT != 0 && self.kind(*l) == LocalKind::Owner {
                        self.err(format!("init of {l}, which may still own a value"));
                    }
                }
                Stmt::Tidy(_) => self.err("a mark of a defer is left".into()),
                Stmt::Line(f, n) => {
                    if *f as usize >= self.m.files.len() || *n == 0 {
                        self.err(format!("line {n} of file {f}, which is not there"));
                    }
                }
            }
            stmt_effect(s, &mut st);
        }
        let t = &blk.term;
        for o in term_operands(t) {
            self.operand(o, &st);
        }
        self.term_ty(t);
        self.ownership(t);
        match t {
            Terminator::Drop { place, flag, .. } => match place.as_local() {
                // A panic on the way out destroys the result.
                Some(l) if self.kind(l) == LocalKind::Owner || (l.0 == 0 && blk.cleanup) => {
                    let s = st[l.ix()];
                    match flag {
                        None if s != INIT => {
                            self.err(format!("drop of {l}, which may be gone"));
                        }
                        Some(fl) if self.kind(*fl) != LocalKind::Flag => {
                            self.err(format!("drop flag {fl} is not a flag"));
                        }
                        _ => {}
                    }
                }
                Some(l) => self.err(format!("drop of {l}, which is not an owner")),
                // Drop glue drops the parts of the value it's given.
                None if self.f.kind == FuncKind::Glue
                    && matches!(place.root, Root::Local(l) if l.ix() >= 1 && l.ix() <= self.f.params)
                    && matches!(place.proj.first(), Some(Proj::Deref)) => {}
                // `value.destroy` destroys what a raw pointer points to.
                None if matches!(place.proj.as_slice(), [Proj::Deref])
                    && matches!(place.root, Root::Local(l)
                        if matches!(self.m.ty(self.f.locals[l.ix()].ty), Ty::Raw(_))) => {}
                None => self.err("drop of a place that is not a local".into()),
            },
            Terminator::Call { dest, .. } => {
                self.place_ok(dest, &st, true);
                match dest.as_local() {
                    Some(l) if self.kind(l) == LocalKind::Owner && st[l.ix()] & INIT != 0 => {
                        self.err(format!("call result into {l}, which may still own a value"));
                    }
                    Some(_) => {}
                    // The callee might write the result before it has finished
                    // reading its arguments.
                    None => self.err("call result into a part of a value".into()),
                }
            }
            Terminator::Return => {
                if st[0] != INIT {
                    self.err("return before _0 holds the result".into());
                }
                self.no_owner_left(&st, "return");
            }
            Terminator::Resume => self.no_owner_left(&st, "resume"),
            _ => {}
        }
        term_pre(t, &mut st);
        // An edge out of the function: a panic, or a call with nothing to clean up.
        let cleanup = self.f.blocks[b].cleanup;
        if !cleanup && unwind_of(t).is_none() && self.m.can_panic(self.f, t) {
            let mut out = st.clone();
            term_edge(t, true, &mut out);
            self.no_owner_left(&out, "a panic without clean-up");
        }
    }

    /// The callee must own the result it gives away, and an argument is handed over if
    /// and only if the callee drops it.
    fn ownership(&mut self, t: &Terminator) {
        let Terminator::Call { callee, args, .. } = t else {
            return;
        };
        match callee {
            Callee::Func(f) => {
                let g = self.m.func(*f);
                for (i, a) in args.iter().enumerate() {
                    let owned = g.locals.get(i + 1).map(|l| l.kind) == Some(LocalKind::Owner);
                    self.owned_arg(a, owned, &format!("argument {} of `{}`", i + 1, g.name));
                }
            }
            Callee::Intrinsic(n, _) => {
                for (i, a) in args.iter().enumerate() {
                    let owned = takes(n).contains(&i);
                    self.owned_arg(a, owned, &format!("argument {} of `{n}`", i + 1));
                }
            }
            Callee::C(_) | Callee::CValue => {
                for a in args {
                    self.owned_arg(a, false, "argument of a C function");
                }
            }
            Callee::Value | Callee::Known(_) | Callee::Virtual(..) => {}
        }
    }

    fn owned_arg(&mut self, a: &Operand, owned: bool, what: &str) {
        let (p, moved) = match a {
            Operand::Copy(p) => (p, false),
            Operand::Move(p) => (p, true),
            Operand::Const(..) => return,
        };
        let Some(t) = self.place_ty(p) else { return };
        if owned && !moved && self.m.needs_drop(t) {
            self.err(format!(
                "{what}: a copy of a {} that has an owner",
                self.name(t)
            ));
        }
        if !owned && moved {
            self.err(format!("{what}: a value moved into a borrow"));
        }
    }

    /// Whether the result is also accessed through its address: a body stores it, or a
    /// flag says if it's present.
    fn result_by_address(&self) -> bool {
        self.f.blocks.iter().flat_map(|b| &b.stmts).any(|s| {
            matches!(s, Stmt::Assign(_, Rvalue::Ref(p, true)) if p.as_local() == Some(LocalId(0)))
        })
    }

    fn no_owner_left(&mut self, st: &State, at: &str) {
        if self.f.cleaning && at != "return" {
            return;
        }
        pay(1 + self.owners.len() / 16);
        // The owners, going by the words of the state they're in.
        let mut live: Vec<LocalId> = Vec::new();
        for &(w, m) in &self.owners {
            let mut hit = st.word_of(w) & m;
            while hit != 0 {
                let i = w * 32 + hit.trailing_zeros() as usize / 2;
                live.push(LocalId(i as u32));
                hit &= hit - 1;
            }
        }
        let ret = self.rets.iter().copied().filter(|&i| {
            at != "return"
                && st[i] & INIT != 0
                && self.m.needs_drop(self.f.locals[i].ty)
                && !self.result_by_address()
        });
        let ret: Vec<LocalId> = ret.map(|i| LocalId(i as u32)).collect();
        live.splice(0..0, ret);
        for l in live {
            self.err(format!("{l} may still own a value at {at}"));
        }
    }

    /// Checks a place used as a value (or assigned, with `write`) against the state of its root.
    fn place_ok(&mut self, p: &Place, st: &State, write: bool) {
        if let Root::Local(l) = p.root {
            if l.ix() >= self.f.locals.len() {
                self.err(format!("no local {l}"));
                return;
            }
            let whole_write = write && p.proj.is_empty();
            if !whole_write && st[l.ix()] != INIT {
                self.err(format!("use of {l}, which may not hold a value"));
            }
        }
        if let Err(e) = self.m.place_ty(self.f, p) {
            self.err(e);
        }
        for pr in &p.proj {
            if let Proj::Index(i) = pr {
                if st.get(i.ix()) != Some(INIT) {
                    self.err(format!("index {i} may not hold a value"));
                }
                // Checks about what a place names only look at its root local. That's enough,
                // because an index can't contain anything owned or borrowed.
                let t = self.f.locals.get(i.ix()).map(|l| l.ty);
                if let Some(t) = t.filter(|t| !matches!(self.m.ty(*t), Ty::Int(IntK::Int))) {
                    self.err(format!("index {i} is a {}, not an int", self.name(t)));
                }
            }
        }
    }

    /// Whether the place holds a value with an owner and is accessed through a read
    /// borrow or is a global.
    fn through_read(&self, p: &Place) -> bool {
        let drops = |p: &Place| {
            let t = self.m.place_ty(self.f, p);
            t.is_ok_and(|t| self.m.needs_drop(t))
        };
        let read = |k: usize| {
            let before = Place {
                root: p.root,
                proj: p.proj[..k].to_vec(),
            };
            let t = self.m.place_ty(self.f, &before);
            t.is_ok_and(|t| matches!(self.m.ty(t), Ty::Ptr(_, false)))
        };
        let last = p.proj.iter().rposition(|x| matches!(x, Proj::Deref));
        let read = last.map_or(
            matches!(p.root, Root::Global(g) if !self.m.globals[g.ix()].mutable),
            read,
        );
        read && drops(p)
    }

    fn operand(&mut self, o: &Operand, st: &State) {
        match o {
            Operand::Copy(p) | Operand::Move(p) => {
                self.place_ok(p, st, false);
                self.one_cell(o, p);
                if matches!(o, Operand::Move(_)) && self.through_read(p) {
                    self.err("move out of a read borrow".to_string());
                }
                if let (Operand::Move(_), Some(l)) = (o, p.as_local()) {
                    if self.kind(l) == LocalKind::Plain && self.m.needs_drop(self.lty(l)) {
                        self.err(format!("move out of {l}, which does not own its value"));
                    }
                }
                if let (Operand::Move(_), Root::Global(g)) = (o, &p.root) {
                    let d = &self.m.globals[g.ix()];
                    if !d.mutable && self.m.needs_drop(d.ty) {
                        self.err(format!("move out of global {g}"));
                    }
                }
            }
            Operand::Const(..) => {}
        }
    }

    /// A `Cell` exists in exactly one place; anyone reading it elsewhere would see an
    /// outdated value, or one that's gone. So a value with a `Cell` inside is moved or
    /// cloned but never copied bitwise, not even for reading.
    fn one_cell(&mut self, o: &Operand, p: &Place) {
        if !matches!(o, Operand::Copy(_)) {
            return;
        }
        if let Some(t) = self.place_ty(p).filter(|t| self.cells[t.ix()]) {
            self.err(format!(
                "a copy of the bytes of a {}, which holds a `Cell`",
                self.name(t)
            ));
        }
    }

    fn place_ty(&mut self, p: &Place) -> Option<TyId> {
        self.m.place_ty(self.f, p).ok()
    }

    /// The memory a box is created in.
    fn block_op(&mut self, o: &Operand) {
        if let Some(t) = self.op_ty(o) {
            if !matches!(self.m.ty(t), Ty::Raw(_)) {
                self.err(format!("a block of type {}", self.name(t)));
            }
        }
    }

    fn op_ty(&mut self, o: &Operand) -> Option<TyId> {
        match o {
            Operand::Copy(p) | Operand::Move(p) => self.place_ty(p),
            Operand::Const(c, t) => {
                let ok = match (c, self.m.ty(*t)) {
                    (Const::Void, Ty::Void)
                    | (Const::Bool(_), Ty::Bool)
                    | (Const::Char(_), Ty::Char)
                    | (Const::Str(_), Ty::Str)
                    | (Const::Bytes(_), Ty::Bytes)
                    | (Const::Duration(_), Ty::Duration)
                    | (Const::Size(_), Ty::Size)
                    | (Const::Func(_), Ty::FnPtr(..))
                    | (Const::CStr(_), Ty::Raw(_)) => true,
                    (Const::CFunc(c), Ty::CFn(ps, r)) => self
                        .m
                        .cfuncs
                        .get(c.ix())
                        .is_some_and(|c| c.params == *ps && c.ret == *r),
                    (Const::Int(_, k), Ty::Int(k2)) => k == k2,
                    (Const::Float(_, w), Ty::F64) => !*w,
                    (Const::Float(_, w), Ty::F32) => *w,
                    _ => false,
                };
                if !ok {
                    self.err(format!("constant {c:?} of type {}", self.name(*t)));
                }
                Some(*t)
            }
        }
    }

    fn expect(&mut self, what: &str, got: TyId, want: TyId) {
        if got != want {
            let (g, w) = (self.name(got), self.name(want));
            self.err(format!("{what}: {g} where {w} is expected"));
        }
    }

    fn rvalue_ty(&mut self, r: &Rvalue, dest: TyId) {
        let m = self.m;
        let dt = m.ty(dest).clone();
        match r {
            Rvalue::Use(o) => {
                if let Some(t) = self.op_ty(o) {
                    self.expect("assignment", t, dest);
                }
            }
            Rvalue::Retain(p) => {
                if let Some(t) = self.place_ty(p) {
                    self.expect("retain", t, dest);
                }
            }
            Rvalue::Ref(p, mt) => {
                if self.m.misaligned(&self.f.locals, p) {
                    self.err("a borrow of a part of a packed record".into());
                }
                if let Some(t) = self.place_ty(p) {
                    if dt != Ty::Ptr(t, *mt) {
                        let want = format!("&{}{}", if *mt { "mut " } else { "" }, self.name(t));
                        self.err(format!(
                            "reference: {} where {want} is expected",
                            self.name(dest)
                        ));
                    }
                }
            }
            Rvalue::BinOp(op, a, b) => {
                let (ta, tb) = (self.op_ty(a), self.op_ty(b));
                if let (Some(ta), Some(tb)) = (ta, tb) {
                    let shift = matches!(op, BinOp::Shl | BinOp::Shr);
                    if !shift {
                        self.expect("operands", tb, ta);
                    }
                    if op.is_cmp() {
                        if dt != Ty::Bool {
                            self.err(format!("comparison into {}", self.name(dest)));
                        }
                    } else {
                        self.expect("operation", ta, dest);
                    }
                }
            }
            Rvalue::CheckedBinOp(_, a, b) => {
                let (ta, tb) = (self.op_ty(a), self.op_ty(b));
                if let (Some(ta), Some(tb)) = (ta, tb) {
                    self.expect("operands", tb, ta);
                    let ok = matches!(&dt, Ty::Tuple(ts) if ts.len() == 2 && ts[0] == ta
                        && matches!(m.ty(ts[1]), Ty::Bool));
                    if !ok {
                        self.err(format!("checked operation into {}", self.name(dest)));
                    }
                }
            }
            Rvalue::UnOp(op, a) => {
                if let Some(t) = self.op_ty(a) {
                    self.expect(&format!("{op:?}"), t, dest);
                }
            }
            Rvalue::Cast(a, t) => {
                self.op_ty(a);
                self.expect("cast", *t, dest);
            }
            Rvalue::Aggregate(k, os) => {
                let ts: Vec<Option<TyId>> = os.iter().map(|o| self.op_ty(o)).collect();
                let want: Option<Vec<TyId>> = match (k, &dt) {
                    (AggKind::Tuple, Ty::Tuple(xs)) => Some(xs.clone()),
                    (AggKind::Adt(a, v), Ty::Adt(b)) if a == b => match (&m.adts[a.ix()].kind, v) {
                        (AdtKind::Record(fs), None) => Some(fs.iter().map(|f| f.ty).collect()),
                        (AdtKind::Choice(vs), Some(v)) => vs
                            .get(*v as usize)
                            .map(|vd| vd.fields.iter().map(|f| f.ty).collect()),
                        _ => None,
                    },
                    (AggKind::Opt, Ty::Opt(a)) => {
                        Some(if os.is_empty() { vec![] } else { vec![*a] })
                    }
                    (AggKind::Res(false), Ty::Res(a, _)) => Some(vec![*a]),
                    (AggKind::Res(true), Ty::Res(_, b)) => Some(vec![*b]),
                    (AggKind::Range, Ty::Range(a)) => Some(vec![*a, *a, m.ty_map[&Ty::Bool]]),
                    // Don't build a list of `n` types first, `n` can be as large as 2^60.
                    (AggKind::Array, Ty::Array(a, n)) => {
                        (u64::try_from(os.len()) == Ok(*n)).then(|| vec![*a; os.len()])
                    }
                    (AggKind::Coll, Ty::List(_) | Ty::Map(..) | Ty::Set(_)) => m
                        .colls
                        .get(&dest)
                        .map(|fs| fs.iter().map(|f| f.ty).collect()),
                    _ => None,
                };
                match want {
                    None => self.err(format!("aggregate {k:?} into {}", self.name(dest))),
                    Some(w) => {
                        if w.len() != ts.len() {
                            self.err(format!(
                                "aggregate {k:?}: {} parts where {} are expected",
                                ts.len(),
                                w.len()
                            ));
                        }
                        for (i, (g, w)) in ts.iter().zip(w).enumerate() {
                            if let Some(g) = g {
                                self.expect(&format!("part {i}"), *g, w);
                            }
                        }
                    }
                }
            }
            Rvalue::Discriminant(p) | Rvalue::Len(p) => {
                self.place_ty(p);
                if !matches!(dt, Ty::Int(_)) {
                    self.err(format!("discriminant or length into {}", self.name(dest)));
                }
            }
            Rvalue::BoxNew(b, o) => {
                self.block_op(b);
                if let Some(t) = self.op_ty(o) {
                    if dt != Ty::Box(t) {
                        self.err(format!("box of {} into {}", self.name(t), self.name(dest)));
                    }
                }
            }
            Rvalue::MakeDyn(o, vt) => {
                let vtab = &m.vtables[vt.ix()];
                if let Some(t) = self.op_ty(o) {
                    // A box makes an owned interface value. A pointer makes one that only reads or
                    // changes the data, for as long as that's borrowed.
                    let ok = match *m.ty(t) {
                        Ty::Box(x) | Ty::Ptr(x, _) => x == vtab.ty,
                        _ => false,
                    };
                    if vtab.lent && matches!(m.ty(t), Ty::Box(_)) {
                        self.err(format!(
                            "an interface value that owns a view: {}",
                            self.name(t)
                        ));
                    }
                    if !ok {
                        self.err(format!(
                            "dyn data {} for {}",
                            self.name(t),
                            self.name(vtab.ty)
                        ));
                    }
                }
                if dt != Ty::Dyn(vtab.iface) {
                    self.err(format!("dyn value into {}", self.name(dest)));
                }
            }
            Rvalue::DynIs(p, vt) | Rvalue::DynData(p, vt) => {
                let vtab = &m.vtables[vt.ix()];
                if let Some(t) = self.place_ty(p) {
                    if *m.ty(t) != Ty::Dyn(vtab.iface) {
                        self.err(format!("the type in {}", self.name(t)));
                    }
                }
                let ok = match (r, &dt) {
                    (Rvalue::DynIs(..), t) => *t == Ty::Bool,
                    (_, t) => *t == Ty::Ptr(vtab.ty, false),
                };
                if !ok {
                    self.err(format!("interface data into {}", self.name(dest)));
                }
            }
            Rvalue::MakeFn(a, b, _) => {
                self.op_ty(a);
                self.op_ty(b);
                if !matches!(dt, Ty::Fn(..) | Ty::Seq(..)) {
                    self.err(format!("function value into {}", self.name(dest)));
                }
            }
            Rvalue::SharedNew(b, o) => {
                self.block_op(b);
                if let Some(t) = self.op_ty(o) {
                    if dt != Ty::Shared(t) {
                        self.err(format!(
                            "shared of {} into {}",
                            self.name(t),
                            self.name(dest)
                        ));
                    }
                }
            }
        }
    }

    /// Iterates a `Seq<x>` value: `value(&seq, k) -> i32`, where `k` takes the items as
    /// `x` or as a pointer to it.
    fn seq_call(&mut self, x: TyId, args: &[Operand], dt: Option<TyId>) {
        let kt = args.get(1).and_then(|a| self.op_ty(a));
        let ok = args.len() == 2
            && kt.is_some_and(|t| match self.m.ty(t) {
                Ty::Fn(ps, r) => {
                    let item = match ps.as_slice() {
                        [p] => *p == x || matches!(self.m.ty(*p), Ty::Ptr(q, _) if *q == x),
                        _ => false,
                    };
                    item && matches!(self.m.ty(*r), Ty::Int(IntK::I32))
                }
                _ => false,
            });
        if !ok {
            self.err("walk of a sequence without a continuation of its items".into());
        }
        if let Some(dt) = dt {
            if !matches!(self.m.ty(dt), Ty::Int(IntK::I32)) {
                self.err("result of a walk of a sequence that is not i32".into());
            }
        }
    }

    fn c_call(&mut self, ps: &[TyId], r: TyId, args: &[Operand], dt: Option<TyId>, ends: bool) {
        for (i, a) in args.iter().enumerate() {
            if let (Some(at), Some(p)) = (self.op_ty(a), ps.get(i)) {
                self.expect("argument of a C function", at, *p);
            }
        }
        if let Some(dt) = dt {
            self.expect("result of a C function", r, dt);
        }
        if matches!(self.m.ty(r), Ty::Never) != ends {
            self.err("call of a C function: a target exactly when it returns".into());
        }
    }

    fn term_ty(&mut self, t: &Terminator) {
        match t {
            Terminator::Branch(c, ..) => {
                if let Some(ct) = self.op_ty(c) {
                    if !matches!(self.m.ty(ct), Ty::Bool) {
                        self.err(format!("branch on {}", self.name(ct)));
                    }
                }
            }
            Terminator::Switch(c, ..) => {
                if let Some(ct) = self.op_ty(c) {
                    if !matches!(self.m.ty(ct), Ty::Int(_) | Ty::Char) {
                        self.err(format!("switch on {}", self.name(ct)));
                    }
                }
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                ..
            } => {
                let dt = self.place_ty(dest);
                match callee {
                    Callee::Func(fid) => {
                        let Some(g) = self.m.funcs.get(fid.ix()) else {
                            self.err(format!("call of missing function {fid}"));
                            return;
                        };
                        if g.locals.is_empty() {
                            return;
                        }
                        if args.len() != g.params {
                            self.err(format!(
                                "call of `{}` with {} arguments for {} parameters",
                                g.name,
                                args.len(),
                                g.params
                            ));
                            return;
                        }
                        for (i, a) in args.iter().enumerate() {
                            if let Some(at) = self.op_ty(a) {
                                let pt = g.locals[i + 1].ty;
                                self.expect(&format!("argument {} of `{}`", i + 1, g.name), at, pt);
                            }
                        }
                        if let Some(dt) = dt {
                            let rt = g.ret_ty();
                            self.expect(&format!("result of `{}`", g.name), rt, dt);
                        }
                        let never = matches!(self.m.ty(g.ret_ty()), Ty::Never);
                        if never != target.is_none() {
                            self.err(format!(
                                "call of `{}`: a target exactly when it returns",
                                g.name
                            ));
                        }
                    }
                    Callee::Virtual(i, k) => {
                        let Some(md) = self
                            .m
                            .ifaces
                            .get(i.ix())
                            .and_then(|d| d.methods.get(*k as usize))
                        else {
                            self.err(format!("virtual call of missing method {k} of {i}"));
                            return;
                        };
                        if args.len() != md.params.len() + 1 {
                            self.err(format!("virtual call of `{}`: argument count", md.name));
                            return;
                        }
                        let ps = md.params.clone();
                        let own = md.recv == ItemMode::Own;
                        if let Some(t) = self.op_ty(&args[0]) {
                            // The value whose data it destroys, or a pointer to it.
                            let ok = match *self.m.ty(t) {
                                Ty::Dyn(x) => x == *i && (own || md.up),
                                Ty::Ptr(x, _) => !own && *self.m.ty(x) == Ty::Dyn(*i),
                                _ => false,
                            };
                            if !ok {
                                self.err(format!("virtual call of `{}`: what on", md.name));
                            }
                        }
                        for (a, p) in args[1..].iter().zip(ps) {
                            if let Some(at) = self.op_ty(a) {
                                self.expect(&format!("argument of `{}`", md.name), at, p);
                            }
                        }
                        if let Some(dt) = dt {
                            self.expect(&format!("result of `{}`", md.name), md.ret, dt);
                        }
                    }
                    Callee::Value | Callee::Known(_) => {
                        let ft = args.first().and_then(|a| self.op_ty(a));
                        let seq = ft.and_then(|t| match self.m.ty(t) {
                            Ty::Ptr(f, false) => match self.m.ty(*f) {
                                Ty::Seq(x, _) => Some(*x),
                                _ => None,
                            },
                            _ => None,
                        });
                        if let Some(x) = seq {
                            self.seq_call(x, args, dt);
                            return;
                        }
                        let sig = ft.and_then(|t| match self.m.ty(t) {
                            Ty::Ptr(f, false) => match self.m.ty(*f) {
                                Ty::Fn(ps, r) => Some((ps.clone(), *r)),
                                _ => None,
                            },
                            _ => None,
                        });
                        let Some((ps, r)) = sig else {
                            self.err("call of a value not through `&fn`".into());
                            return;
                        };
                        if args.len() != ps.len() + 1 {
                            self.err("call of a value: argument count".into());
                            return;
                        }
                        for (a, p) in args[1..].iter().zip(&ps) {
                            if let Some(at) = self.op_ty(a) {
                                self.expect("argument of a function value", at, *p);
                            }
                        }
                        if let Some(dt) = dt {
                            self.expect("result of a function value", r, dt);
                        }
                        let Callee::Known(g) = callee else {
                            return;
                        };
                        let Some(g) = self.m.funcs.get(g.ix()) else {
                            self.err(format!("call of missing function {g}"));
                            return;
                        };
                        let own = g.locals[1..=g.params].iter().skip(1).map(|l| l.ty);
                        if g.ret_ty() != r || !own.eq(ps) {
                            self.err(format!("`{}` is not the code of this value", g.name));
                        }
                    }
                    Callee::C(c) => {
                        let Some(c) = self.m.cfuncs.get(c.ix()) else {
                            self.err(format!("call of missing C function {c}"));
                            return;
                        };
                        let more = args.len() > c.params.len();
                        if args.len() < c.params.len() || more && !c.variadic {
                            self.err(format!("call of `{}`: argument count", c.name));
                            return;
                        }
                        self.c_call(&c.params, c.ret, args, dt, target.is_none());
                    }
                    Callee::CValue => {
                        let f = args.first().and_then(|a| self.op_ty(a));
                        let Some(Ty::CFn(ps, r)) = f.map(|t| self.m.ty(t)) else {
                            self.err("call of a value that is not an `extern fn`".into());
                            return;
                        };
                        if args.len() != ps.len() + 1 {
                            self.err("call of an `extern fn` value: argument count".into());
                            return;
                        }
                        self.c_call(ps, *r, &args[1..], dt, target.is_none());
                    }
                    Callee::Intrinsic(..) => {
                        for a in args {
                            self.op_ty(a);
                        }
                    }
                }
            }
            Terminator::Panic { msg, .. } => {
                if let Some(t) = self.op_ty(msg) {
                    if !matches!(self.m.ty(t), Ty::Str) {
                        self.err(format!("panic with a {} message", self.name(t)));
                    }
                }
            }
            _ => {}
        }
    }
}

fn unwind_of(t: &Terminator) -> Option<BlockId> {
    match t {
        Terminator::Call { unwind, .. }
        | Terminator::Drop { unwind, .. }
        | Terminator::Panic { unwind, .. } => *unwind,
        _ => None,
    }
}

fn normal_succ(t: &Terminator) -> Vec<BlockId> {
    edges(t).into_iter().filter(|e| !e.1).map(|e| e.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `fn f(own _1: str) -> void` with the given blocks.
    fn module(blocks: Vec<Block>) -> Module {
        let mut m = Module::default();
        let void = m.intern(Ty::Void);
        let s = m.intern(Ty::Str);
        m.intern(Ty::Bool);
        m.funcs.push(Func {
            name: "f".into(),
            kind: FuncKind::User,
            params: 1,
            locals: vec![
                LocalDecl {
                    ty: void,
                    kind: LocalKind::Ret,
                    name: None,
                },
                LocalDecl {
                    ty: s,
                    kind: LocalKind::Owner,
                    name: Some("s".into()),
                },
            ],
            blocks,
            loc: String::new(),
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        });
        m
    }

    fn blk(stmts: Vec<Stmt>, term: Terminator) -> Block {
        Block {
            stmts,
            term,
            cleanup: false,
        }
    }

    fn ret() -> Stmt {
        Stmt::Assign(
            Place::local(LocalId(0)),
            Rvalue::Use(Operand::Const(Const::Void, TyId(0))),
        )
    }

    fn drop_to(t: u32) -> Terminator {
        Terminator::Drop {
            place: Place::local(LocalId(1)),
            flag: None,
            target: BlockId(t),
            unwind: None,
        }
    }

    #[test]
    fn accepts_one_drop() {
        let m = module(vec![
            blk(vec![], drop_to(1)),
            blk(vec![ret()], Terminator::Return),
        ]);
        assert_eq!(verify(&m), Ok(()));
    }

    #[test]
    fn rejects_double_drop() {
        let m = module(vec![
            blk(vec![], drop_to(1)),
            blk(vec![], drop_to(2)),
            blk(vec![ret()], Terminator::Return),
        ]);
        let e = verify(&m).unwrap_err();
        assert!(e[0].contains("drop of _1, which may be gone"), "{e:?}");
    }

    #[test]
    fn rejects_leak() {
        let m = module(vec![blk(vec![ret()], Terminator::Return)]);
        let e = verify(&m).unwrap_err();
        assert!(e[0].contains("_1 may still own a value at return"), "{e:?}");
    }

    /// `_4 = copy _3[_2]`, where the index `_2` has type `t`.
    fn indexed(t: Ty) -> Vec<String> {
        let mut m = module(Vec::new());
        let int = m.intern(Ty::Int(IntK::Int));
        let (t, xs) = (m.intern(t), m.intern(Ty::Array(int, 2)));
        let at = |i: u32| Place::local(LocalId(i));
        let x = Operand::Copy(at(3).with(Proj::Index(LocalId(2))));
        let f = &mut m.funcs[0];
        // `_1` to `_3` are parameters.
        f.params = 3;
        f.locals.extend([t, xs, int].map(|ty| LocalDecl {
            ty,
            kind: LocalKind::Plain,
            name: None,
        }));
        f.blocks = vec![
            blk(vec![Stmt::Assign(at(4), Rvalue::Use(x))], drop_to(1)),
            blk(vec![ret()], Terminator::Return),
        ];
        verify(&m).err().unwrap_or_default()
    }

    #[test]
    fn an_index_is_an_int() {
        assert_eq!(indexed(Ty::Int(IntK::Int)), Vec::<String>::new());
        for t in [Ty::Int(IntK::U64), Ty::Bool, Ty::Str] {
            let e = indexed(t);
            assert!(e.len() == 1 && e[0].contains("index _2 is a "), "{e:?}");
        }
    }

    #[test]
    fn rejects_use_after_move() {
        let m = module(vec![blk(
            vec![Stmt::Forget(LocalId(1))],
            Terminator::Panic {
                msg: Operand::Move(Place::local(LocalId(1))),
                loc: String::new(),
                never: false,
                unwind: None,
            },
        )]);
        let e = verify(&m).unwrap_err();
        assert!(e[0].contains("use of _1"), "{e:?}");
    }

    #[test]
    fn rejects_moves_out_of_a_read_borrow() {
        let mut m = module(vec![
            blk(vec![], drop_to(1)),
            blk(vec![ret()], Terminator::Return),
        ]);
        let owned = m.funcs[0].locals[1].ty;
        let p = m.intern(Ty::Ptr(owned, false));
        let l = |ty, kind| LocalDecl {
            ty,
            kind,
            name: None,
        };
        let f = &mut m.funcs[0];
        let n = f.locals.len() as u32;
        f.locals.push(l(p, LocalKind::Plain));
        f.locals.push(l(owned, LocalKind::Owner));
        let (a, b) = (Place::local(LocalId(n)), Place::local(LocalId(n + 1)));
        let take = Rvalue::Use(Operand::Move(a.clone().deref()));
        f.blocks[0].stmts = vec![
            Stmt::Assign(a, Rvalue::Ref(Place::local(LocalId(1)), false)),
            Stmt::Assign(b, take),
            Stmt::Forget(LocalId(n + 1)),
        ];
        let e = verify(&m).unwrap_err();
        assert!(
            e.iter().any(|x| x.contains("move out of a read borrow")),
            "{e:?}"
        );
    }

    /// Drops `_1` by flag, and once more if that drop panics.
    fn flagged(set: bool) -> Module {
        let drop = |t: u32, unwind: Option<u32>| Terminator::Drop {
            place: Place::local(LocalId(1)),
            flag: Some(LocalId(2)),
            target: BlockId(t),
            unwind: unwind.map(BlockId),
        };
        let start = Stmt::Assign(
            Place::local(LocalId(2)),
            Rvalue::Use(Operand::Const(Const::Bool(set), TyId(2))),
        );
        let mut clean = blk(vec![], drop(3, None));
        clean.cleanup = true;
        let mut end = blk(vec![], Terminator::Resume);
        end.cleanup = true;
        let mut m = module(vec![
            blk(vec![start], drop(1, Some(2))),
            blk(vec![ret()], Terminator::Return),
            clean,
            end,
        ]);
        m.funcs[0].locals.push(LocalDecl {
            ty: TyId(2),
            kind: LocalKind::Flag,
            name: None,
        });
        m
    }

    #[test]
    fn a_flagged_drop_clears_its_flag() {
        assert_eq!(verify(&flagged(true)), Ok(()));
    }

    #[test]
    fn rejects_a_wrong_flag() {
        let e = verify(&flagged(false)).unwrap_err();
        assert!(e[0].contains("does not say whether"), "{e:?}");
    }

    #[test]
    fn rejects_drop_on_one_path_only() {
        let b = Operand::Const(Const::Bool(true), TyId(2));
        let m = module(vec![
            blk(vec![], Terminator::Branch(b, BlockId(1), BlockId(2))),
            blk(vec![], drop_to(2)),
            blk(vec![ret()], Terminator::Return),
        ]);
        let e = verify(&m).unwrap_err();
        assert!(
            e.iter()
                .any(|x| x.contains("may still own a value at return")),
            "{e:?}"
        );
    }

    #[test]
    fn rejects_a_copied_cell() {
        let wrap = |o: fn(Place) -> Operand| {
            let mut m = module(Vec::new());
            let int = m.intern(Ty::Int(IntK::Int));
            let cell = m.intern(Ty::Cell(int));
            let t = m.intern(Ty::Tuple(vec![int, cell]));
            let opt = m.intern(Ty::Opt(t));
            let f = &mut m.funcs[0];
            f.locals[1].ty = t;
            f.locals.push(LocalDecl {
                ty: opt,
                kind: LocalKind::Owner,
                name: None,
            });
            let x = Rvalue::Aggregate(AggKind::Opt, vec![o(Place::local(LocalId(1)))]);
            let st = Stmt::Assign(Place::local(LocalId(2)), x);
            f.blocks = vec![blk(vec![ret(), st], Terminator::Return)];
            verify(&m).err().unwrap_or_default().join("\n")
        };
        let text = "a copy of the bytes of a (int, Cell<int>), which holds a `Cell`";
        assert!(
            wrap(Operand::Copy).contains(text),
            "{}",
            wrap(Operand::Copy)
        );
        assert!(!wrap(Operand::Move).contains(text));
    }
}
