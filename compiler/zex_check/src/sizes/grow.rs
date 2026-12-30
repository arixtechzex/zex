//! Which generic functions might end up with a type that's too large.
//!
//! `check_sizes` follows calls to generic functions with their type arguments filled
//! in. That costs one walk of the body per instance, so it only follows functions
//! whose types might be too large. With a fixed array or a value argument that's
//! obvious (`find_arrays`), but types made only of records, tuples and choices can
//! get too large too. If `f<T>` has a local of type `(T, T)` and calls `g<(T, T)>`,
//! and so on, the size doubles with every call and goes from a `bool` to more than
//! 2^31 bytes in 31 calls. A type argument can even be a record of 2^60 bytes.
//!
//! So we compute an upper bound for what the type parameters of each generic function can stand
//! for, across the whole program and without creating instances. We start with calls whose
//! arguments are known, then go through each body using the bounds of its own parameters, until
//! nothing grows anymore. If a type in a body could reach the limits with these bounds, the
//! function is followed, like one with a fixed array, and its instances are checked one by one.

use super::*;

/// Upper bound for the types that a type parameter stands for: number of parts,
/// bytes of the largest value inside (even behind pointers), and depth. All
/// parameters of a function and its `Self` share one bound.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
struct Most {
    parts: u64,
    bytes: u128,
    depth: u64,
}

/// Depth beyond the limit. The function is followed anyway.
const TOO_DEEP: u64 = u64::MAX;

/// Sizes beyond the limits end up here. The function is followed anyway.
const ENDLESS: u128 = u128::MAX >> 8;
/// How many times the bound of one function can grow before we treat it as
/// endless. If a function calls itself with a larger type, the number of parts
/// grows each round until it hits the limit (`raise`), so this is only a safety
/// net to keep the walk finite.
const ROUNDS: u32 = 1024;

/// Upper bound for the bytes of a pointer and whatever is next to it in a value.
const HANDLE: u128 = 32;

struct Grow {
    most: HashMap<DefId, Most>,
    rounds: HashMap<DefId, u32>,
    todo: Vec<DefId>,
    /// Generic methods by name. A call by name on an unknown type could
    /// run any of them.
    by_name: HashMap<String, Vec<DefId>>,
    /// Default methods of interfaces, where `Self` is the whole type that the method is
    /// called on. In a method of a type, `Self` is that type with the method's
    /// parameters, so the bounds of the type's arguments are enough.
    iface_bodies: HashSet<DefId>,
    /// Upper bound for a type, given the bound of its parameters.
    memo: HashMap<(TyId, Most), (u128, u128)>,
    /// How often a parameter or `Self` appears in a type.
    params_in: HashMap<TyId, u64>,
    /// Depth of a type, given the depth of its parameters.
    deep: HashMap<(TyId, u64), u64>,
    /// Upper bound for the padding next to one part of a value.
    pad: u128,
}

impl Checker<'_> {
    /// The generic functions whose types might be too large given the bounds of their
    /// parameters (see the module docs).
    pub(super) fn may_grow(&mut self) -> HashSet<DefId> {
        let mut bodies: Vec<DefId> = (self.sizes.tys.keys().chain(self.sizes.calls.keys()))
            .filter_map(|d| *d)
            .collect();
        bodies.sort_by_key(|d| d.0);
        bodies.dedup();
        let mut by_name: HashMap<String, Vec<DefId>> = HashMap::new();
        let mut iface_bodies = HashSet::new();
        for &d in &bodies {
            if matches!(self.def(d).kind, DefKind::IfaceMethod { .. }) {
                iface_bodies.insert(d);
            }
            if matches!(
                self.def(d).kind,
                DefKind::Method { .. } | DefKind::IfaceMethod { .. }
            ) {
                by_name.entry(self.def(d).name.clone()).or_default().push(d);
            }
        }
        let align = (self.type_info.values())
            .filter_map(|ti| ti.layout.align)
            .max()
            .unwrap_or(0);
        let mut g = Grow {
            most: HashMap::new(),
            rounds: HashMap::new(),
            todo: Vec::new(),
            by_name,
            iface_bodies,
            memo: HashMap::new(),
            params_in: HashMap::new(),
            deep: HashMap::new(),
            pad: u128::from(align).max(16),
        };
        // `expand` walks a method name only once per type. That's meant for `check_sizes`,
        // whose walk comes after this one.
        let named = std::mem::take(&mut self.sizes.named);
        self.grow_from_known(&mut g);
        self.sizes.named = named;
        while let Some(d) = g.todo.pop() {
            work(1, &limits::TYPES);
            let m = g.most.get(&d).copied().unwrap_or_default();
            self.grow_body(&mut g, d, m);
        }
        // Include every function that has a bound, even if we recorded no types or calls
        // in its body, since the arguments of its instances can be too deep.
        let mut given: Vec<(DefId, Most)> = g.most.iter().map(|(d, m)| (*d, *m)).collect();
        given.sort_by_key(|(d, _)| d.0);
        let mut out = HashSet::new();
        for (d, m) in given {
            if self.grows_too_much(&mut g, d, m) {
                out.insert(d);
            }
        }
        out
    }

    /// The starting points for the bounds: calls whose type arguments are known, and
    /// whatever runs on values of known types without a call.
    fn grow_from_known(&mut self, g: &mut Grow) {
        let mut ats: Vec<Option<DefId>> = self.sizes.calls.keys().copied().collect();
        ats.sort_by_key(|d| d.map(|d| d.0));
        for at in ats {
            let n = self.sizes.calls.get(&at).map_or(0, |cs| cs.len());
            for i in 0..n {
                let c = &self.sizes.calls[&at][i];
                let (callee, sub, self_ty) = (c.callee.clone(), c.sub.clone(), c.self_ty);
                let known = sub.iter().all(|(_, t)| !self.has_params(*t))
                    && self_ty.is_none_or(|t| !self.has_params(t))
                    && match &callee {
                        Callee::Def(_) => true,
                        Callee::On(_, t) | Callee::Boxed(_, t) => !self.has_params(*t),
                    };
                if known {
                    self.grow_known(g, callee, sub, self_ty);
                }
            }
        }
        let mut ats: Vec<Option<DefId>> = self.sizes.tys.keys().copied().collect();
        ats.sort_by_key(|d| d.map(|d| d.0));
        for at in ats {
            for (t, _) in self.sizes.tys[&at].clone() {
                if self.has_params(t) {
                    continue;
                }
                for name in IMPLICIT {
                    self.grow_known(g, Callee::On(name.to_string(), t), Vec::new(), None);
                }
            }
        }
    }

    /// Raises the bounds of the functions run by a call with known arguments to
    /// cover those arguments.
    fn grow_known(
        &mut self,
        g: &mut Grow,
        callee: Callee,
        sub: Vec<(NodeId, TyId)>,
        self_ty: Option<TyId>,
    ) {
        let mut insts = Vec::new();
        self.expand_all(callee, sub, self_ty, &mut insts);
        for (d, sub, self_ty) in insts {
            let mut m = Most::default();
            for t in sub.iter().map(|x| x.1).chain(self_ty) {
                m = join(m, self.most_of(g, t, Most::default()));
            }
            raise(g, d, m);
        }
    }

    /// Raises the bounds of the functions called by the body of `d`, assuming its own
    /// type parameters are at most `m`.
    fn grow_body(&mut self, g: &mut Grow, d: DefId, m: Most) {
        let n = self.sizes.calls.get(&Some(d)).map_or(0, |cs| cs.len());
        for i in 0..n {
            let c = &self.sizes.calls[&Some(d)][i];
            let (callee, sub, self_ty) = (c.callee.clone(), c.sub.clone(), c.self_ty);
            match callee {
                Callee::Def(x) => {
                    let mut given = Most::default();
                    for t in sub.iter().map(|x| x.1) {
                        given = join(given, self.most_of(g, t, m));
                    }
                    if let Some(t) = self_ty {
                        let on = self.on_bounds(g, t, m);
                        given = join(given, on.pick(g, x));
                    }
                    raise(g, x, given);
                }
                // A method on an unknown type: could be any method of that name.
                Callee::On(name, t) => {
                    let mut given = Most::default();
                    for t in sub.iter().map(|x| x.1) {
                        given = join(given, self.most_of(g, t, m));
                    }
                    let on = self.on_bounds(g, t, m);
                    raise_named(g, &name, on.with(given));
                }
                Callee::Boxed(i, t) => {
                    let on = self.on_bounds(g, t, m);
                    for name in self.iface_methods(i) {
                        raise_named(g, &name, on);
                    }
                }
            }
        }
        // What runs on a value without a call.
        for (t, _) in self.sizes.tys.get(&Some(d)).cloned().unwrap_or_default() {
            if !self.has_params(t) {
                continue;
            }
            let on = self.on_bounds(g, t, m);
            for name in IMPLICIT {
                raise_named(g, name, on);
            }
        }
    }

    /// Whether `d` could be an instance that the lowering refuses (`ends`), or have a value in its
    /// body that's too large, if its type parameters are at most `m`. A type argument that's only
    /// used as a type doesn't count as a value: a `Pool` of arrays of 2^60 bytes can exist without
    /// any such array. The library only creates values of types that the program has values of.
    ///
    /// A type in a program's function can also be nested too deep, or contain an
    /// instance whose argument has too many parts (`inst_fits`). To catch those, we
    /// follow the function if any type in its body could have more parts than an
    /// argument is allowed to, which is more than strictly necessary.
    fn grows_too_much(&mut self, g: &mut Grow, d: DefId, m: Most) -> bool {
        let lib = self.is_lib(d);
        if m.parts > limits::arg_parts(lib) as u64 {
            return true;
        }
        if lib {
            return false;
        }
        if m.depth > limits::TYPE_DEPTH as u64 {
            return true;
        }
        let mut tys: Vec<TyId> = (self.sizes.tys.get(&Some(d)).into_iter().flatten())
            .map(|x| x.0)
            .collect();
        tys.retain(|t| self.has_params(*t) && !matches!(self.ty(*t), Ty::Param(_) | Ty::SelfTy));
        tys.into_iter().any(|t| {
            let x = self.most_of(g, t, m);
            x.bytes >= u128::from(limits::VALUE_BYTES)
                || x.depth > limits::TYPE_DEPTH as u64
                || x.parts > limits::VALUE_PARTS as u64
        })
    }

    /// Names of the methods of an interface and of all interfaces it extends.
    fn iface_methods(&self, i: DefId) -> Vec<String> {
        let mut all = Vec::new();
        let mut seen = HashSet::new();
        let mut is = vec![i];
        while let Some(i) = is.pop() {
            let Some(ii) = self.iface_info.get(&i) else {
                continue;
            };
            if !seen.insert(i) {
                continue;
            }
            all.extend(ii.methods.iter().map(|m| m.0.clone()));
            is.extend(ii.supers.iter().copied());
        }
        all
    }

    /// Number of parts of `t` and bytes of the largest value inside, given that its
    /// type parameters and `Self` are at most `m`.
    fn most_of(&mut self, g: &mut Grow, t: TyId, m: Most) -> Most {
        let n = self.params_in(g, t);
        let parts =
            (self.types.size(t) as u64).saturating_add(n.saturating_mul(m.parts.saturating_sub(1)));
        let (_, bytes) = self.bytes_of(g, t, m, &mut Vec::new());
        let depth = self.depth_of(g, t, m.depth);
        Most {
            parts,
            bytes,
            depth,
        }
    }

    /// Depth of `t` if its type parameters and `Self` have depth `depth`.
    fn depth_of(&mut self, g: &mut Grow, t: TyId, depth: u64) -> u64 {
        if !self.has_params(t) {
            return self.types.depth(t) as u64;
        }
        if let Some(&n) = g.deep.get(&(t, depth)) {
            return n;
        }
        work(1, &limits::TYPES);
        let n = match self.ty(t) {
            Ty::Param(_) | Ty::SelfTy => depth,
            _ => {
                let mut ps = Vec::new();
                self.types.parts(t, &mut ps);
                let inner = ps.into_iter().map(|p| self.depth_of(g, p, depth)).max();
                inner.map_or(1, |x| x.saturating_add(1))
            }
        };
        g.deep.insert((t, depth), n);
        n
    }

    /// What a method called on a value of type `t` could be given, if the parameters
    /// are at most `m`. See [`On`].
    fn on_bounds(&mut self, g: &mut Grow, t: TyId, m: Most) -> On {
        On {
            whole: self.most_of(g, t, m),
            args: self.args_bound(g, t, m, 0),
        }
    }

    /// Upper bound for the parameters of a method of a type in `t`. That's the
    /// arguments of each type in it, or `m` for a parameter or `Self` (whose own
    /// methods have parameters smaller than it). A method of `List<T>` gets whatever
    /// `T` is and no more. Otherwise two methods that call each other on `self` would
    /// keep raising each other's bound.
    fn args_bound(&mut self, g: &mut Grow, t: TyId, m: Most, depth: usize) -> Most {
        work(1, &limits::TYPES);
        if depth > limits::TYPE_DEPTH {
            return self.most_of(g, t, m);
        }
        match self.ty(t) {
            Ty::Param(_) | Ty::SelfTy => m,
            Ty::Adt(_, args) => {
                let mut out = Most::default();
                for a in args {
                    out = join(out, self.most_of(g, a, m));
                }
                out
            }
            _ => {
                let mut ps = Vec::new();
                self.types.parts(t, &mut ps);
                let mut out = Most::default();
                for p in ps {
                    out = join(out, self.args_bound(g, p, m, depth + 1));
                }
                out
            }
        }
    }

    /// How often a type parameter or `Self` appears in `t`.
    fn params_in(&mut self, g: &mut Grow, t: TyId) -> u64 {
        if let Some(&n) = g.params_in.get(&t) {
            return n;
        }
        work(1, &limits::TYPES);
        let n = match self.types.get(t).clone() {
            Ty::Param(_) | Ty::SelfTy => 1,
            _ if !self.has_params(t) => 0,
            _ => {
                let mut ps = Vec::new();
                self.types.parts(t, &mut ps);
                ps.into_iter()
                    .fold(0u64, |n, p| n.saturating_add(self.params_in(g, p)))
            }
        };
        g.params_in.insert(t, n);
        n
    }

    /// Upper bounds for the bytes of a `t` and of the largest value inside it, even
    /// behind pointers, if its parameters are at most `m`. Same as `size_of`, but with
    /// room for padding next to every part.
    fn bytes_of(&mut self, g: &mut Grow, t: TyId, m: Most, busy: &mut Vec<TyId>) -> (u128, u128) {
        if let Some(&r) = g.memo.get(&(t, m)) {
            return r;
        }
        work(1, &limits::TYPES);
        let pad = g.pad;
        let add = |a: u128, b: u128| a.saturating_add(b).min(ENDLESS);
        let both = |x: u128, inner: u128| (x, x.max(inner));
        let r = match self.ty(t) {
            Ty::Error | Ty::Void | Ty::Never | Ty::Val(_) | Ty::Poly(_) => (0, 0),
            Ty::Param(_) | Ty::SelfTy => (m.bytes, m.bytes),
            Ty::Bool => (1, 1),
            Ty::Char | Ty::F32 => (4, 4),
            Ty::Int(k) => both(u128::from(k.bits() / 8), 0),
            Ty::F64 | Ty::Duration | Ty::Size => (8, 8),
            Ty::Str | Ty::Bytes | Ty::CFn(..) => (HANDLE, HANDLE),
            // Whatever is inside a closure or an interface value was a value where that was
            // created, and was checked there.
            Ty::Fn(..) | Ty::Iface(..) => (HANDLE, HANDLE),
            Ty::Lend(a, _) => {
                let (_, x) = self.bytes_of(g, a, m, busy);
                (0, x)
            }
            Ty::List(a) | Ty::Set(a) | Ty::Seq(a, _) | Ty::Shared(a) | Ty::Weak(a) | Ty::Raw(a) => {
                let (_, x) = self.bytes_of(g, a, m, busy);
                both(HANDLE, x)
            }
            Ty::Map(a, b) => {
                let (_, x) = self.bytes_of(g, a, m, busy);
                let (_, y) = self.bytes_of(g, b, m, busy);
                both(HANDLE, x.max(y))
            }
            Ty::Opt(a) | Ty::Cell(a) => {
                let (s, x) = self.bytes_of(g, a, m, busy);
                both(add(s, pad), x)
            }
            Ty::Range(a) => {
                let (s, x) = self.bytes_of(g, a, m, busy);
                both(add(add(s, s), pad), x)
            }
            Ty::Res(a, b) => {
                let (s, x) = self.bytes_of(g, a, m, busy);
                let (u, y) = self.bytes_of(g, b, m, busy);
                both(add(s.max(u), pad), x.max(y))
            }
            Ty::Tuple(ts) => {
                let (mut n, mut big) = (pad, 0);
                for x in ts {
                    let (s, y) = self.bytes_of(g, x, m, busy);
                    n = add(n, add(s, pad));
                    big = big.max(y);
                }
                both(n, big)
            }
            Ty::Array(a, len) => {
                let (s, x) = self.bytes_of(g, a, m, busy);
                let n = match self.ty(len) {
                    Ty::Val(CV::Int(v)) => u128::try_from(v).unwrap_or(0),
                    // The length depends on a parameter. The function is followed because of the
                    // array (`find_arrays`).
                    _ => ENDLESS,
                };
                both(s.saturating_mul(n).min(ENDLESS), x)
            }
            Ty::Adt(d, args) => self.adt_bytes(g, t, d, &args, m, busy),
        };
        g.memo.insert((t, m), r);
        r
    }

    fn adt_bytes(
        &mut self,
        g: &mut Grow,
        t: TyId,
        d: DefId,
        args: &[TyId],
        m: Most,
        busy: &mut Vec<TyId>,
    ) -> (u128, u128) {
        let pad = g.pad;
        let add = |a: u128, b: u128| a.saturating_add(b).min(ENDLESS);
        // Whatever its arguments contain is in it, even if not in a field.
        let mut big = 0;
        for &a in args {
            big = big.max(self.bytes_of(g, a, m, busy).1);
        }
        // Contained in itself, i.e. behind a pointer. If the arguments get larger each
        // time it's endless, which the lowering refuses. We follow it in that case.
        if busy.contains(&t) {
            return (0, big);
        }
        if busy.len() > DEEP {
            return (ENDLESS, ENDLESS);
        }
        let Some(ti) = self.type_info.get(&d) else {
            return (0, big);
        };
        let shape = ti.shape.clone();
        let map = self.adt_subst(d, args);
        busy.push(t);
        let fields = |c: &mut Self, g: &mut Grow, fs: &[FieldInfo], busy: &mut Vec<TyId>| {
            let (mut n, mut big) = (pad, 0);
            for f in fs {
                let ft = c.types.subst(f.ty, &map, Some(t));
                let (s, y) = c.bytes_of(g, ft, m, busy);
                n = add(n, add(s, pad));
                big = big.max(y);
            }
            (n, big)
        };
        let (n, inner) = match &shape {
            Shape::Record(fs) => fields(self, g, fs, busy),
            Shape::Choice(vs) => {
                let (mut n, mut big) = (0, 0);
                for v in vs {
                    let (s, y) = fields(self, g, v.fields.as_deref().unwrap_or(&[]), busy);
                    n = n.max(s);
                    big = big.max(y);
                }
                (add(n, pad), big)
            }
            Shape::Refined(b) => {
                let b = self.types.subst(*b, &map, Some(t));
                self.bytes_of(g, b, m, busy)
            }
            Shape::Opaque | Shape::Pending => (0, 0),
        };
        busy.pop();
        (n, n.max(inner).max(big))
    }

    /// `expand`, but without checking whether a call is worth following.
    fn expand_all(
        &mut self,
        callee: Callee,
        sub: Vec<(NodeId, TyId)>,
        self_ty: Option<TyId>,
        out: &mut Vec<Inst>,
    ) {
        self.sizes.every = true;
        self.expand(callee, sub, self_ty, out);
        self.sizes.every = false;
    }
}

fn join(a: Most, b: Most) -> Most {
    Most {
        parts: a.parts.max(b.parts),
        bytes: a.bytes.max(b.bytes),
        depth: a.depth.max(b.depth),
    }
}

/// `d` can be given types up to `m`, so raise its bound to include them.
fn raise(g: &mut Grow, d: DefId, m: Most) {
    let old = g.most.get(&d).copied().unwrap_or_default();
    // Round up so that it takes few steps to grow: bytes to a power of two, parts to a
    // multiple of eight. That can only make us follow more, never less.
    let m = Most {
        parts: m.parts.saturating_add(7) / 8 * 8,
        bytes: m.bytes.checked_next_power_of_two().unwrap_or(ENDLESS),
        depth: m.depth.saturating_add(7) / 8 * 8,
    };
    let mut new = join(old, m);
    if new == old && g.most.contains_key(&d) {
        return;
    }
    let rounds = g.rounds.entry(d).or_default();
    *rounds += 1;
    if *rounds > ROUNDS {
        new = Most {
            parts: u64::MAX,
            bytes: ENDLESS,
            depth: TOO_DEEP,
        };
    }
    // Beyond the limits it's followed anyway, so stop growing the bound.
    if new.bytes >= u128::from(limits::VALUE_BYTES) {
        new.bytes = ENDLESS;
    }
    if new.depth > limits::TYPE_DEPTH as u64 {
        new.depth = TOO_DEEP;
    }
    // No instance can have this many parts, so it will be followed. Don't let the
    // bytes creep up a little each round either.
    if new.parts > limits::arg_parts(true) as u64 {
        new = Most {
            parts: u64::MAX,
            bytes: ENDLESS,
            depth: TOO_DEEP,
        };
    }
    if g.most.get(&d) == Some(&new) {
        return;
    }
    g.most.insert(d, new);
    g.todo.push(d);
}

fn raise_named(g: &mut Grow, name: &str, on: On) {
    let ds = g.by_name.get(name).cloned().unwrap_or_default();
    for d in ds {
        let m = on.pick(g, d);
        raise(g, d, m);
    }
}

/// What a method called on a value could be given: the whole type (its `Self`) in
/// the case of a default method, or only the arguments of the types in it in the
/// case of a type's own method.
#[derive(Clone, Copy)]
struct On {
    whole: Most,
    args: Most,
}

impl On {
    fn pick(self, g: &Grow, d: DefId) -> Most {
        match g.iface_bodies.contains(&d) {
            true => self.whole,
            false => self.args,
        }
    }

    /// Adds what the call passes for the method's own parameters.
    fn with(self, m: Most) -> On {
        On {
            whole: join(self.whole, m),
            args: join(self.args, m),
        }
    }
}
