//! Pointers into a table that library functions return as `*T`. The code generated
//! for `m[k]`, and whatever the library lends with `yield`, uses such a pointer as
//! a place. The check therefore treats it as a `&mut T` that borrows the table,
//! mutably if something is changed through it.

use super::*;

impl Cx<'_> {
    /// Gives such pointers the type of a borrow. Returns which ones they are, and which
    /// values are made from them, i.e. strings whose bytes belong to something else.
    pub(super) fn entries(
        &self,
        f: &mut Func,
        lines: &[(u32, u32)],
    ) -> (HashSet<LocalId>, HashSet<LocalId>) {
        let m = self.m;
        let mut out = HashSet::new();
        // Check `is_lib` as well: programs may have a module called `alloc.map` too.
        if f.is_lib() && f.name.starts_with("alloc.map.") {
            // These functions own the entries.
            return (out, HashSet::new());
        }
        // Code that owns the memory can do whatever it wants with its pointers. But what
        // it lends with `yield` is used by others.
        let owner = f.is_lib() && !matches!(f.kind, FuncKind::Generator | FuncKind::Body);
        let of_lib = |line: (u32, u32)| match m.files.get(line.0 as usize) {
            Some(_) => m.lib_files.contains(&line.0),
            None => f.is_lib(),
        };
        // Where each pointer comes from, if that's another pointer. The flag says whether
        // that one is a borrow, in which case it always counts.
        let raw = |l: LocalId| matches!(m.ty(f.locals[l.ix()].ty), Ty::Raw(_)) && l.ix() > f.params;
        let mut from: HashMap<LocalId, Vec<(LocalId, bool)>> = HashMap::new();
        let mut not: HashSet<LocalId> = HashSet::new();
        let mut views: Vec<(LocalId, LocalId)> = Vec::new();
        pay(2 * f.weight());
        for (b, blk) in f.blocks.iter().enumerate() {
            let mut mine = !owner && of_lib(lines[b]);
            for s in &blk.stmts {
                if let Stmt::Line(file, n) = s {
                    mine = !owner && of_lib((*file, *n));
                }
                let Stmt::Assign(p, r) = s else { continue };
                let Some(l) = p.as_local() else { continue };
                let q = match r {
                    Rvalue::Use(Operand::Copy(q) | Operand::Move(q)) => q.as_local(),
                    Rvalue::Cast(Operand::Copy(q), _) if mine => q.as_local(),
                    _ => None,
                };
                let Some(q) = q else {
                    not.insert(l);
                    continue;
                };
                let borrow = matches!(m.ty(f.locals[q.ix()].ty), Ty::Ptr(..));
                if raw(l) && (raw(q) || borrow) {
                    from.entry(l).or_default().push((q, borrow));
                } else if m.needs_drop(f.locals[l.ix()].ty) {
                    views.push((l, q));
                } else {
                    not.insert(l);
                }
            }
            let Terminator::Call {
                callee, args, dest, ..
            } = &blk.term
            else {
                continue;
            };
            let Some(l) = dest.as_local() else { continue };
            let q = match args.first() {
                Some(Operand::Copy(p)) => p.as_local(),
                _ => None,
            };
            let Some(q) = q else {
                not.insert(l);
                continue;
            };
            let of = match m.ty(f.locals[q.ix()].ty) {
                Ty::Ptr(t, _) => Some(m.ty(*t)),
                _ => None,
            };
            let table = matches!(of, Some(Ty::Map(..) | Ty::Set(_)));
            let lib = match callee {
                Callee::Func(g) => m.func(*g).is_lib(),
                Callee::Intrinsic(..) => true,
                _ => false,
            };
            if raw(l) && (table || mine && lib && (of.is_some() || raw(q))) {
                from.entry(l).or_default().push((q, of.is_some()));
            } else {
                not.insert(l);
                if mine && lib && raw(q) && m.needs_drop(f.locals[l.ix()].ty) {
                    views.push((l, q));
                }
            }
        }
        // All of them, except those that also get a value from somewhere else.
        let mut is: HashSet<LocalId> = from.keys().copied().filter(|l| !not.contains(l)).collect();
        loop {
            pay(1 + is.len() / 4 + from.len() / 4);
            let n = is.len();
            let gone: Vec<LocalId> = is
                .iter()
                .copied()
                .filter(|l| from[l].iter().any(|(q, borrow)| !borrow && !is.contains(q)))
                .collect();
            gone.iter().for_each(|l| {
                is.remove(l);
            });
            if is.len() == n {
                break;
            }
        }
        let mut seen: HashSet<LocalId> = HashSet::new();
        loop {
            pay(1 + views.len() / 4);
            let n = seen.len();
            for (l, q) in &views {
                if is.contains(q) || seen.contains(q) {
                    seen.insert(*l);
                }
            }
            if seen.len() == n {
                break;
            }
        }
        for l in is {
            if let Ty::Raw(t) = m.ty(f.locals[l.ix()].ty) {
                f.locals[l.ix()].ty = m.ty_map[&Ty::Ptr(*t, true)];
                out.insert(l);
            }
        }
        if !out.is_empty() {
            self.borrow_to_change(f, &out);
        }
        (out, seen)
    }

    /// Turns `&table` into `&mut table` for calls that return a pointer through which
    /// something is changed.
    fn borrow_to_change(&self, f: &mut Func, entries: &HashSet<LocalId>) {
        let m = self.m;
        let quiet = quiet(f);
        // Three passes over the function here, and one more for each round of the loop below.
        pay(6 * f.weight());
        let mut hot: HashSet<LocalId> = HashSet::new();
        let mut copies: Vec<(LocalId, LocalId)> = Vec::new();
        let mut change = |p: &Place| {
            if p.proj.contains(&Proj::Deref) {
                hot.extend(p.root_local());
            }
        };
        for b in &f.blocks {
            for s in &b.stmts {
                let Stmt::Assign(p, r) = s else { continue };
                change(p);
                match r {
                    Rvalue::Ref(q, true) if !p.as_local().is_some_and(|l| quiet.contains(&l)) => {
                        change(q)
                    }
                    Rvalue::Use(Operand::Copy(q)) | Rvalue::Cast(Operand::Copy(q), _) => {
                        copies.extend(p.as_local().zip(q.as_local()));
                    }
                    _ => {}
                }
                for o in flow::rvalue_operands(r) {
                    if let Operand::Move(q) = o {
                        change(q);
                    }
                }
            }
            for o in flow::term_operands(&b.term) {
                if let Operand::Move(q) = o {
                    change(q);
                }
            }
            match &b.term {
                Terminator::Call { dest, .. } => change(dest),
                Terminator::Drop { place, .. } => change(place),
                _ => {}
            }
        }
        // For each entry, the pointer to its table, and which half of the table it's in.
        let mut table: Vec<(LocalId, LocalId)> = Vec::new();
        let mut half: HashMap<LocalId, bool> = HashMap::new();
        let mut both: HashSet<LocalId> = HashSet::new();
        for b in &f.blocks {
            if let Terminator::Call { args, dest, .. } = &b.term {
                let e = dest.as_local().filter(|l| entries.contains(l));
                let from = match args.first() {
                    Some(Operand::Copy(p)) => p.as_local(),
                    _ => None,
                };
                table.extend(e.zip(from));
                let Terminator::Call { callee, .. } = &b.term else {
                    continue;
                };
                if let (Some(t), Some(_), Callee::Func(g)) = (from, e, callee) {
                    let of = match m.ty(f.locals[t.ix()].ty) {
                        Ty::Ptr(t, _) => m.ty(*t),
                        _ => continue,
                    };
                    let is_key = m.func(*g).name.ends_with(".key");
                    let h = half.entry(t).or_insert(is_key);
                    if !matches!(of, Ty::Map(..)) || *h != is_key {
                        both.insert(t);
                    }
                }
            }
        }
        // If a pointer is used for anything else as well, it refers to the entire table.
        let mut uses: HashMap<LocalId, usize> = HashMap::new();
        let mut used = |p: &Place| {
            *uses.entry(p.root_local().unwrap_or(SOME)).or_default() += 1;
        };
        for b in &f.blocks {
            for s in &b.stmts {
                let Stmt::Assign(p, r) = s else { continue };
                if !p.proj.is_empty() {
                    used(p);
                }
                flow::rvalue_places(r).into_iter().for_each(&mut used);
                for o in flow::rvalue_operands(r) {
                    if let Operand::Copy(q) | Operand::Move(q) = o {
                        used(q);
                    }
                }
            }
            for o in flow::term_operands(&b.term) {
                if let Operand::Copy(q) | Operand::Move(q) = o {
                    used(q);
                }
            }
        }
        both.extend(half.keys().filter(|l| uses.get(l) != Some(&1)));
        let mut flip: HashSet<LocalId> = HashSet::new();
        loop {
            pay(f.weight() + (copies.len() + table.len()) / 4);
            let before = (hot.len(), flip.len());
            for (to, from) in &copies {
                if hot.contains(to) {
                    hot.insert(*from);
                }
            }
            for (e, t) in &table {
                if hot.contains(e) {
                    flip.insert(*t);
                }
            }
            for s in f.blocks.iter().flat_map(|b| &b.stmts) {
                if let Stmt::Assign(p, Rvalue::Ref(q, _)) = s {
                    if p.as_local().is_some_and(|l| flip.contains(&l))
                        && q.proj.contains(&Proj::Deref)
                    {
                        hot.extend(q.root_local());
                    }
                }
            }
            if before == (hot.len(), flip.len()) {
                break;
            }
        }
        for b in &mut f.blocks {
            for s in &mut b.stmts {
                if let Stmt::Assign(p, Rvalue::Ref(q, mt)) = s {
                    let Some(l) = p.as_local() else { continue };
                    if let Some(key) = half.get(&l).filter(|_| !both.contains(&l)) {
                        q.proj.push(Proj::ConstIndex(!*key as _));
                    }
                    if !flip.contains(&l) {
                        continue;
                    }
                    *mt = true;
                    if let Ty::Ptr(t, _) = m.ty(f.locals[l.ix()].ty) {
                        f.locals[l.ix()].ty = m.ty_map[&Ty::Ptr(*t, true)];
                    }
                }
            }
        }
    }
}

pub(super) fn last_line(stmts: &[Stmt]) -> Option<(u32, u32)> {
    stmts.iter().rev().find_map(|s| match s {
        Stmt::Line(f, n) => Some((*f, *n)),
        _ => None,
    })
}

/// Source line at the start of each block, taken from the block that control comes from.
pub(super) fn lines(f: &Func) -> Vec<(u32, u32)> {
    // Functions without a place in the source have no lines.
    let none = (u32::MAX, 0);
    let mut out = vec![none; f.blocks.len()];
    let mut seen = vec![false; f.blocks.len()];
    seen[0] = true;
    let mut work = std::collections::VecDeque::from([0usize]);
    pay(f.weight());
    while let Some(b) = work.pop_front() {
        let end = last_line(&f.blocks[b].stmts).unwrap_or(out[b]);
        for (to, _) in edges(&f.blocks[b].term) {
            if !seen[to.ix()] {
                seen[to.ix()] = true;
                out[to.ix()] = end;
                work.push_back(to.ix());
            }
        }
    }
    out
}
