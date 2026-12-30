//! Determines which bodies a call may run, and how often. If a body isn't inlined
//! (because its generator is recursive or unknown), it's run by a call that only
//! gets a pointer to it. What the surrounding code relies on then has to be
//! checked at that call.

use super::*;

/// How often something is called before a function returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Count {
    /// At most once.
    pub once: bool,
    /// At least once, unless the function fails or panics.
    pub sure: bool,
}

const NOBODY_KNOWS: Count = Count {
    once: false,
    sure: false,
};

impl Count {
    fn and(self, o: Count) -> Count {
        Count {
            once: self.once && o.once,
            sure: self.sure && o.sure,
        }
    }
}

/// The bodies a call may run.
pub(super) type Runs = Rc<Vec<Run>>;

/// A body that a call may run.
#[derive(Clone, Copy, Debug)]
pub(super) struct Run {
    pub body: FuncId,
    pub env: LocalId,
    pub count: Count,
    /// The call calls the body directly and returns its exit code.
    pub here: bool,
}

impl Cx<'_> {
    /// How often a generator calls the function `k`, its last parameter. Starts by
    /// assuming the best for every generator and drops what doesn't hold until nothing
    /// changes. For recursive generators this works by induction: the answer for a call
    /// is right if it's right for all calls that are less deep.
    pub(super) fn count(&mut self, g: FuncId) -> Count {
        if self.counts.is_none() {
            let m = self.m;
            // Generators, plus the methods in vtables that take a function as their last
            // parameter, since those run a body for a `dyn` value.
            let shims = m.vtables.iter().flat_map(|v| v.methods.iter().copied());
            let shims: BTreeSet<FuncId> = shims.filter(|g| takes_fn(m, *g)).collect();
            let gens: Vec<FuncId> = (0..m.funcs.len() as u32)
                .map(FuncId)
                .filter(|g| {
                    let f = m.func(*g);
                    (f.kind == FuncKind::Generator || shims.contains(g))
                        && !f.blocks.is_empty()
                        && f.params > 0
                })
                .collect();
            let all = Count {
                once: true,
                sure: true,
            };
            self.counts = Some(gens.iter().map(|g| (*g, all)).collect());
            loop {
                pay(1 + gens.len());
                let mut changed = false;
                for g in &gens {
                    let k = LocalId(m.func(*g).params as u32);
                    let now = self.count_in(*g, &[k]);
                    let old = self.counts.as_mut().and_then(|c| c.insert(*g, now));
                    changed |= old != Some(now);
                }
                if !changed {
                    break;
                }
            }
        }
        let known = self.counts.as_ref().and_then(|c| c.get(&g));
        known.copied().unwrap_or(NOBODY_KNOWS)
    }

    /// How often the function `id` calls one of `ks`.
    fn count_in(&mut self, id: FuncId, ks: &[LocalId]) -> Count {
        let form = self.form(id);
        let f = &form.f;
        // For the calls and two walks over the blocks.
        pay(3 * f.weight());
        let from = reached_from(&form, ks);
        let mut calls: HashMap<usize, Count> = HashMap::new();
        for b in 0..f.blocks.len() {
            if let Some(c) = self.count_call(&form, b, ks, &from) {
                calls.insert(b, c);
            }
        }
        let mut out = Count {
            once: calls.values().all(|c| c.once),
            sure: true,
        };
        // Can one call be followed by another?
        let mut seen = vec![false; f.blocks.len()];
        let mut work: Vec<usize> = Vec::new();
        for b in calls.keys() {
            work.extend(edges(&f.blocks[*b].term).iter().map(|e| e.0.ix()));
        }
        while let Some(b) = work.pop() {
            if !std::mem::replace(&mut seen[b], true) {
                out.once &= !calls.contains_key(&b);
                work.extend(edges(&f.blocks[b].term).iter().map(|e| e.0.ix()));
            }
        }
        // Is there a path to the end without a call?
        let mut seen = vec![false; f.blocks.len()];
        let mut work = vec![0usize];
        while let Some(b) = work.pop() {
            if std::mem::replace(&mut seen[b], true) {
                continue;
            }
            let fails = f.blocks[b].stmts.iter().any(|s| {
                matches!(s, Stmt::Assign(p, Rvalue::Aggregate(AggKind::Res(true), _))
                    if p.as_local() == Some(LocalId(0)))
            });
            if fails || calls.get(&b).is_some_and(|c| c.sure) {
                continue;
            }
            out.sure &= !matches!(f.blocks[b].term, Terminator::Return);
            let on = edges(&f.blocks[b].term);
            work.extend(on.iter().filter(|e| !e.1).map(|e| e.0.ix()));
        }
        out
    }

    /// How often the call at the end of block `b` calls one of `ks`. `None` if it isn't
    /// passed anything made from them (`from`).
    fn count_call(
        &mut self,
        form: &Form,
        b: usize,
        ks: &[LocalId],
        from: &HashSet<LocalId>,
    ) -> Option<Count> {
        let Terminator::Call { callee, args, .. } = &form.f.blocks[b].term else {
            return None;
        };
        let given: Vec<usize> = (0..args.len())
            .filter(|i| match &args[*i] {
                Operand::Copy(p) | Operand::Move(p) => {
                    p.root_local().is_some_and(|l| from.contains(&l))
                }
                Operand::Const(..) => false,
            })
            .collect();
        let (first, last) = (given.first()?, given.last()?);
        if first != last {
            return Some(NOBODY_KNOWS);
        }
        let arg = match &args[*first] {
            Operand::Copy(p) => p.as_local(),
            _ => None,
        };
        let Some(arg) = arg else {
            return Some(NOBODY_KNOWS);
        };
        let one = Count {
            once: true,
            sure: true,
        };
        Some(match callee {
            Callee::Value if *first == 0 && is_one_of(form, arg, ks) => one,
            Callee::Func(g) if self.m.func(*g).kind == FuncKind::Body && *first == 0 => {
                match env_of(form, arg) {
                    Some(t) => self.count_body(form, t, *g, ks, from),
                    None => NOBODY_KNOWS,
                }
            }
            Callee::Func(g)
                if self.m.func(*g).kind == FuncKind::Generator && *first + 1 == args.len() =>
            {
                let here = self.count(*g);
                if is_one_of(form, arg, ks) {
                    return Some(here);
                }
                match made_fn(form, arg) {
                    Some((h, t)) if self.m.func(h).kind == FuncKind::Body => {
                        here.and(self.count_body(form, t, h, ks, from))
                    }
                    _ => NOBODY_KNOWS,
                }
            }
            // Through a `dyn` value: combine the methods of all types that implement it.
            Callee::Virtual(i, k) if *first + 1 == args.len() => {
                let mut here = one;
                for v in self.m.vtables.iter().filter(|v| v.iface == *i) {
                    pay(1);
                    match v.methods.get(*k as usize) {
                        Some(g) if takes_fn(self.m, *g) => here = here.and(self.count(*g)),
                        _ => return Some(NOBODY_KNOWS),
                    }
                }
                if is_one_of(form, arg, ks) {
                    return Some(here);
                }
                match made_fn(form, arg) {
                    Some((h, t)) if self.m.func(h).kind == FuncKind::Body => {
                        here.and(self.count_body(form, t, h, ks, from))
                    }
                    _ => NOBODY_KNOWS,
                }
            }
            _ => NOBODY_KNOWS,
        })
    }

    /// How often a body calls one of `ks` each time it runs.
    fn count_body(
        &mut self,
        form: &Form,
        t: LocalId,
        g: FuncId,
        ks: &[LocalId],
        from: &HashSet<LocalId>,
    ) -> Count {
        let first = self.m.func(g).locals.len() as u32;
        let mut inner = Vec::new();
        pay(1 + form.envs.get(&t).map_or(0, |e| e.len() / 4));
        for (i, (p, _)) in form.envs.get(&t).into_iter().flatten().enumerate() {
            let Some(l) = form.to.get(p).and_then(|q| q.root_local()) else {
                continue;
            };
            if !from.contains(&l) {
                continue;
            }
            if !form.to[p].proj.is_empty() || !is_one_of(form, l, ks) {
                return NOBODY_KNOWS;
            }
            inner.push(LocalId(first + i as u32));
        }
        self.count_in(g, &inner)
    }

    /// The bodies that the call at the end of block `b` may run when it's passed the
    /// environments `envs`.
    pub(super) fn runs(&mut self, form: &Form, b: usize, envs: &[LocalId]) -> Runs {
        let key = (b, envs.to_vec());
        if let Some(r) = form.runs_of.borrow().get(&key) {
            return r.clone();
        }
        let r = Rc::new(self.runs_now(form, b, envs));
        form.runs_of.borrow_mut().insert(key, r.clone());
        r
    }

    fn runs_now(&mut self, form: &Form, b: usize, envs: &[LocalId]) -> Vec<Run> {
        let Terminator::Call { callee, args, .. } = &form.f.blocks[b].term else {
            return Vec::new();
        };
        let mut out = Vec::new();
        pay(1 + envs.len());
        for t in envs {
            for g in form.bodies.get(t).into_iter().flatten() {
                pay(1);
                let here = matches!(callee, Callee::Func(h) if h == g);
                let env = match args.first() {
                    Some(Operand::Copy(p)) => p.as_local().and_then(|l| env_of(form, l)),
                    _ => None,
                };
                let here = here && env == Some(*t);
                let made = made_with(form, *t);
                let (ks, from) = (&made.0, &made.1);
                let count = if form.seqs.contains(t) {
                    // A `Seq` is walked at most once, otherwise the check reports it.
                    Count {
                        once: true,
                        sure: false,
                    }
                } else if here {
                    Count {
                        once: true,
                        sure: true,
                    }
                } else {
                    let c = self.count_call(form, b, ks, from);
                    c.unwrap_or(NOBODY_KNOWS)
                };
                out.push(Run {
                    body: *g,
                    env: *t,
                    count,
                    here,
                });
            }
        }
        out
    }
}

/// Whether the last parameter of `g` is a function value.
fn takes_fn(m: &Module, g: FuncId) -> bool {
    let f = m.func(g);
    let last = f.locals.get(f.params).filter(|_| f.params > 0);
    last.is_some_and(|l| matches!(m.ty(l.ty), Ty::Fn(..)))
}

/// All locals containing something made from `ks`.
fn reached_from(form: &Form, ks: &[LocalId]) -> HashSet<LocalId> {
    let g = graph(form);
    let mut out: HashSet<LocalId> = ks.iter().copied().collect();
    let mut work: Vec<LocalId> = ks.to_vec();
    while let Some(l) = work.pop() {
        let next = g.into.get(&l).map_or(&[][..], |v| &v[..]);
        pay(1 + next.len() / 4);
        work.extend(next.iter().filter(|x| out.insert(**x)));
    }
    out
}

/// Which locals get something made from which others, and the function values
/// created with each environment. Computed once per function, since every call that
/// may run a body needs it.
#[derive(Default)]
pub(super) struct Graph {
    into: HashMap<LocalId, Vec<LocalId>>,
    made: HashMap<LocalId, Vec<LocalId>>,
}

fn graph(form: &Form) -> &Graph {
    form.graph.get_or_init(|| {
        let mut g = Graph::default();
        pay(2 * form.f.weight());
        for s in form.f.blocks.iter().flat_map(|b| &b.stmts) {
            let Stmt::Assign(p, r) = s else { continue };
            if let Rvalue::MakeFn(_, Operand::Copy(e) | Operand::Move(e), _) = r {
                if let Some(t) = e.as_local().and_then(|l| env_of(form, l)) {
                    g.made.entry(t).or_default().extend(p.as_local());
                }
            }
            if matches!(
                r,
                Rvalue::Discriminant(_) | Rvalue::Len(_) | Rvalue::BinOp(..)
            ) {
                continue;
            }
            let Some(to) = p.root_local() else { continue };
            let places = flow::rvalue_places(r).into_iter();
            let ops = flow::rvalue_operands(r)
                .into_iter()
                .filter_map(|o| match o {
                    Operand::Copy(q) | Operand::Move(q) => Some(q),
                    Operand::Const(..) => None,
                });
            for q in places.chain(ops) {
                if let Some(l) = q.root_local() {
                    g.into.entry(l).or_default().push(to);
                }
            }
        }
        g
    })
}

/// Whether `l` is one of `ks`, a copy of one, or a pointer to one.
fn is_one_of(form: &Form, mut l: LocalId, ks: &[LocalId]) -> bool {
    for _ in 0..=form.d.len() {
        pay(1);
        if ks.contains(&l) {
            return true;
        }
        let next = match &form.d[l.ix()] {
            Def::One(Rvalue::Ref(q, _) | Rvalue::Use(Operand::Copy(q))) => q.as_local(),
            _ => None,
        };
        match next {
            Some(n) => l = n,
            None => return false,
        }
    }
    false
}

/// The environment that `l` points to, if it's one with known bodies.
pub(super) fn env_of(form: &Form, mut l: LocalId) -> Option<LocalId> {
    for _ in 0..=form.d.len() {
        pay(1);
        match &form.d[l.ix()] {
            Def::One(Rvalue::Ref(q, _)) => {
                return q.as_local().filter(|t| form.bodies.contains_key(t));
            }
            Def::One(Rvalue::Use(Operand::Copy(q))) => l = q.as_local()?,
            _ => return None,
        }
    }
    None
}

/// Code and environment of the function value in `l`, or of the one it points to.
fn made_fn(form: &Form, mut l: LocalId) -> Option<(FuncId, LocalId)> {
    for _ in 0..=form.d.len() {
        pay(1);
        match &form.d[l.ix()] {
            Def::One(Rvalue::MakeFn(
                Operand::Const(Const::Func(g), _),
                Operand::Copy(e) | Operand::Move(e),
                _,
            )) => {
                return Some((*g, env_of(form, e.as_local()?)?));
            }
            Def::One(Rvalue::Ref(q, _) | Rvalue::Use(Operand::Copy(q))) => l = q.as_local()?,
            _ => return None,
        }
    }
    None
}

/// If `l` is a `Seq`, the environment it was created with.
pub(super) fn seq_env(form: &Form, l: LocalId) -> Option<LocalId> {
    let (_, t) = made_fn(form, l)?;
    form.seqs.contains(&t).then_some(t)
}

/// The function values created with an environment, and the locals containing
/// something made from them.
pub(super) type Made = Rc<(Vec<LocalId>, HashSet<LocalId>)>;

/// Computes that for the environment `t`, once for each.
fn made_with(form: &Form, t: LocalId) -> Made {
    if let Some(m) = form.made_of.borrow().get(&t) {
        return m.clone();
    }
    let ks = graph(form).made.get(&t).cloned().unwrap_or_default();
    let from = reached_from(form, &ks);
    let m = Rc::new((ks, from));
    form.made_of.borrow_mut().insert(t, m.clone());
    m
}
