//! What becomes of a type once its value arguments are known.
//!
//! `zex build` refuses arrays with a negative length or more than 2^60 elements, and
//! values of 2^31 bytes or more. `zex check` has to refuse them as well, both where a
//! type is written with its values and where the values come from a call to a generic
//! function. For the latter it follows the call into the body with the arguments filled
//! in, and from there into further calls. That's also how it finds a `T?` where `T` is
//! `type R = int? where ...`, whether the argument was written or inferred (E0211).

use std::collections::{HashMap, HashSet};

use zex_syntax::ast::NodeId;
use zex_syntax::limits::{self, work};
use zex_syntax::Span;

use crate::checker::*;
use crate::program::*;
use crate::types::*;

mod grow;

/// What bodies use, recorded as the checker comes across it.
#[derive(Default)]
pub struct Sizes {
    /// Per function (`None`: outside of any): types used in its body that may be too
    /// large, or whose size depends on its generic parameters.
    tys: HashMap<Option<DefId>, Vec<(TyId, Span)>>,
    noted: HashSet<(Option<DefId>, TyId)>,
    /// Per function (`None`: outside of any): the calls it makes to generic functions,
    /// with their type arguments.
    calls: HashMap<Option<DefId>, Vec<Call>>,
    /// Types without parameters that are known to fit.
    fit: HashSet<TyId>,
    /// Results of `may_be_large`.
    large: HashMap<TyId, bool>,
    /// Result of `find_arrays`.
    arrays: HashSet<DefId>,
    /// Results of `adt_has_values`.
    adt_values: HashMap<DefId, bool>,
    /// Results of `has_values`.
    values: HashMap<TyId, bool>,
    /// Results of `has_opt_cond`.
    opt_cond: HashMap<TyId, bool>,
    /// Results of `size_of` for records and choices, i.e. lower bounds.
    sized: HashMap<TyId, (u128, u128)>,
    /// Method calls by name on a type that we've already looked at.
    named: HashSet<Named>,
    /// Makes `expand` return every function a call runs, even if it's not worth following.
    every: bool,
    /// Types whose shape has been checked, and whether that was in the library. After
    /// the first refusal (`shape_said`) we stay quiet: if a value is nested too deep,
    /// so is its type at every level.
    shaped: HashSet<(TyId, bool)>,
    /// Results of `inst_too_big`.
    insts: HashMap<(TyId, bool), Option<String>>,
    shape_said: bool,
    /// Nesting depth of the pattern being checked.
    pub pat_depth: usize,
    pub pat_deep_said: bool,
}

struct Call {
    callee: Callee,
    sub: Vec<(NodeId, TyId)>,
    self_ty: Option<TyId>,
    span: Span,
}

/// What a call runs.
#[derive(Clone)]
enum Callee {
    /// A function or method found by the checker.
    Def(DefId),
    /// The method of this name on a value of the type, looked up once the type
    /// is known. Used for calls through a bound and for everything the
    /// compiler inserts: operators from `core.ops`, `at`, `at_mut`, `len`,
    /// `contains`, the `each`, `each_mut` or `drain` of a loop, and the
    /// methods in `IMPLICIT`.
    On(String, TyId),
    /// A value of the type is turned into an interface value, whose table has every
    /// method of the interface.
    Boxed(DefId, TyId),
}

/// A function with its type arguments and `Self`.
type Inst = (DefId, Vec<(NodeId, TyId)>, Option<TyId>);
/// A method name, the type it's called on, and the type arguments.
type Named = (String, TyId, Vec<(NodeId, TyId)>);

/// Why a type can't exist.
enum Bad {
    Negative(TyId),
    Large,
    /// Records and choices nested more than `DEEP` levels. We wouldn't look at anything
    /// deeper, so refuse it.
    Deep,
    /// An array with more elements than `limits::ARRAY_LEN`.
    Long(TyId),
    /// An optional of a refined type whose base is optional.
    OptInOpt(TyId),
    /// An instance of this generic type has a type argument with more than
    /// `limits::arg_parts` parts. The lowering refuses those.
    Parts(DefId),
}

/// How many levels of nested records and choices we look into; anything deeper is
/// refused. Same as the depth limit for written types.
const DEEP: usize = limits::TYPE_DEPTH;

/// Methods that can run on a value without a call in the source. `zex_own`
/// uses this list too.
pub const IMPLICIT: [&str; 7] = [
    "drop", "clone", "eq", "compare", "hash", "to_str", "message",
];

/// Limit on how many generic functions, counted per set of type arguments, a program
/// can lead to here. Going over it is an error (E0439), so nothing is left unchecked.
const MOST: usize = 16384;

impl<'a> Checker<'a> {
    /// Records the type of an expression or binding in the current body.
    pub fn note_ty(&mut self, t: TyId, span: Span) {
        self.shape_fits(t, span);
        if self.is_err(t) || !self.may_be_large(t) {
            return;
        }
        let at = self.cx.fn_def;
        if self.sizes.noted.insert((at, t)) {
            self.sizes.tys.entry(at).or_default().push((t, span));
        }
    }

    /// Records a call to a generic function from the current body.
    pub fn note_call(
        &mut self,
        kind: &CallKind,
        sub: &HashMap<NodeId, TyId>,
        self_ty: Option<TyId>,
        span: Span,
    ) {
        let callee = match (kind, self_ty) {
            (CallKind::Fn(d) | CallKind::Method(d), _) if !sub.is_empty() => Callee::Def(*d),
            // A default method of an interface is generic in `Self`, the
            // type it's called on.
            (CallKind::Method(d), Some(_)) if self.iface_body(*d) => Callee::Def(*d),
            // Through a bound: calls the method of whatever type ends up there.
            (CallKind::Dyn(m), Some(t)) if self.has_params(t) => Callee::On(m.clone(), t),
            _ => return,
        };
        // A method of a generic type without `self`, `W.make(x)`. Here `Self` is `W<T>`
        // with the type's own parameters, which the call fills in.
        let self_ty = match (kind, self_ty) {
            (CallKind::Fn(_), Some(t)) if self.has_params(t) => {
                Some(self.types.subst(t, sub, None))
            }
            _ => self_ty,
        };
        let mut sub: Vec<(NodeId, TyId)> = sub.iter().map(|(k, v)| (*k, *v)).collect();
        sub.sort();
        let at = self.cx.fn_def;
        self.sizes.calls.entry(at).or_default().push(Call {
            callee,
            sub,
            self_ty,
            span,
        });
    }

    /// Whether `d` is a default method of an interface.
    fn iface_body(&self, d: DefId) -> bool {
        matches!(self.def(d).kind, DefKind::IfaceMethod { .. })
    }

    /// Records a call that the compiler inserts into the current body, to method `name`
    /// on a value of type `t`.
    pub fn note_inserted(&mut self, name: &str, t: TyId, span: Span) {
        self.may_copy_self(name, t, span);
        let t = self.decay(t);
        if self.is_err(t) || !self.may_be_large(t) {
            return;
        }
        let at = self.cx.fn_def;
        self.sizes.calls.entry(at).or_default().push(Call {
            callee: Callee::On(name.to_string(), t),
            sub: Vec::new(),
            self_ty: None,
            span,
        });
    }

    /// Records that a value of type `from` is converted to `to`, which contains an
    /// interface. The methods of that interface can then run on it.
    pub fn note_boxed(&mut self, from: TyId, to: TyId, span: Span) {
        match (self.ty(from), self.ty(to)) {
            (Ty::Never | Ty::Error | Ty::Iface(..), _) => {}
            (_, Ty::Iface(i, _)) => {
                let from = self.decay(from);
                if self.may_be_large(from) {
                    let at = self.cx.fn_def;
                    self.sizes.calls.entry(at).or_default().push(Call {
                        callee: Callee::Boxed(i, from),
                        sub: Vec::new(),
                        self_ty: None,
                        span,
                    });
                }
            }
            (Ty::Opt(a), Ty::Opt(b)) => self.note_boxed(a, b, span),
            (Ty::Res(a, x), Ty::Res(b, y)) => {
                self.note_boxed(a, b, span);
                self.note_boxed(x, y, span);
            }
            (_, Ty::Opt(b) | Ty::Res(b, _)) => self.note_boxed(from, b, span),
            _ => {}
        }
    }

    /// Runs after all bodies, and only if there have been no errors so far. Checks the
    /// types that are written with their values, then follows every call whose
    /// arguments are all known into the function it calls (E0433, E0439 at the call).
    /// Calls inserted by the compiler are followed just like written ones.
    pub fn check_sizes(&mut self) {
        if self.diags.has_errors() {
            return;
        }
        let from = self.types.len() as u32;
        self.check_sizes_here();
        self.sizes_made = from..self.types.len() as u32;
    }

    fn check_sizes_here(&mut self) {
        let mut keys: Vec<Option<DefId>> = self.sizes.tys.keys().copied().collect();
        keys.sort_by_key(|d| d.map(|d| d.0));
        for at in &keys {
            for (t, span) in self.sizes.tys[at].clone() {
                limits::at(span);
                if !self.has_params(t) && !self.type_fits(t, span, None) {
                    return;
                }
            }
        }
        self.find_arrays();
        let mut done = HashSet::new();
        // What runs on a value of a known type without a call.
        for at in &keys {
            for (t, span) in self.sizes.tys[at].clone() {
                if self.has_params(t) || !self.decides(t) {
                    continue;
                }
                // If the walk gives up, it should point to where it started in the program, not to
                // where it ended up in the library.
                limits::at(span);
                let mut first = Vec::new();
                for name in IMPLICIT {
                    self.expand(
                        Callee::On(name.to_string(), t),
                        Vec::new(),
                        None,
                        &mut first,
                    );
                }
                for inst in first {
                    if !self.follow(inst, span, &mut done) {
                        return;
                    }
                }
            }
        }
        let mut roots = Vec::new();
        for (at, cs) in &self.sizes.calls {
            for (i, _) in cs.iter().enumerate() {
                roots.push((*at, i));
            }
        }
        roots.sort_by_key(|(at, i)| (at.map(|d| d.0), *i));
        for (at, i) in roots {
            let c = &self.sizes.calls[&at][i];
            let (callee, sub, self_ty, span) = (c.callee.clone(), c.sub.clone(), c.self_ty, c.span);
            limits::at(span);
            if !self.args_fit(&sub, span, None) {
                return;
            }
            let mut first = Vec::new();
            self.expand(callee, sub, self_ty, &mut first);
            for inst in first {
                if !self.follow(inst, span, &mut done) {
                    return;
                }
            }
        }
    }

    /// Finds the functions that have, in their own body or in one they call, a fixed
    /// array or a value argument, so that a type argument decides the size. Also those
    /// with a refined type over an optional that has a parameter, where a type argument
    /// decides whether we get an optional of it (E0211). A method call by name could
    /// run any method of that name.
    fn find_arrays(&mut self) {
        // Those whose types can grow too large even without an array (`grow.rs`).
        let mut arrays = self.may_grow();
        let tys: Vec<(DefId, Vec<TyId>)> = (self.sizes.tys.iter())
            .filter_map(|(at, ts)| Some(((*at)?, ts.iter().map(|x| x.0).collect())))
            .collect();
        let mut open = HashSet::new();
        for (d, ts) in tys {
            // If the type arguments don't affect the size of an array, it was already
            // checked where it's written.
            if ts.iter().any(|t| self.decides(*t) && self.has_params(*t)) {
                arrays.insert(d);
            }
            // `IMPLICIT` methods can run on a value whose type isn't known yet.
            if ts.iter().any(|t| self.has_params(*t)) {
                open.insert(d);
            }
        }
        // A call that gets a refined type over an optional, while its callee depends on
        // the function's own type arguments (`x.g(r)` with `x: X`). We only find it by
        // following the function with those arguments.
        let calls: Vec<(DefId, Vec<TyId>)> = (self.sizes.calls.iter())
            .filter_map(|(at, cs)| Some(((*at)?, cs)))
            .flat_map(|(d, cs)| {
                cs.iter().map(move |c| {
                    let on = match c.callee {
                        Callee::Def(_) => None,
                        Callee::On(_, t) | Callee::Boxed(_, t) => Some(t),
                    };
                    let ts = c.sub.iter().map(|x| x.1).chain(c.self_ty).chain(on);
                    (d, ts.collect())
                })
            })
            .collect();
        for (d, ts) in calls {
            let cond = ts.iter().any(|t| self.has_opt_cond(*t));
            if cond && ts.iter().any(|t| self.has_params(*t)) {
                arrays.insert(d);
            }
        }
        loop {
            work(1 + self.sizes.calls.len() / 8, &limits::TYPES);
            let n = arrays.len();
            let names: HashSet<String> = arrays
                .iter()
                .filter(|d| {
                    matches!(
                        self.def(**d).kind,
                        DefKind::Method { .. } | DefKind::IfaceMethod { .. }
                    )
                })
                .map(|d| self.def(*d).name.clone())
                .collect();
            let implicit = IMPLICIT.iter().any(|n| names.contains(*n));
            let mut more = Vec::new();
            for (at, cs) in &self.sizes.calls {
                let Some(d) = at else { continue };
                if arrays.contains(d) {
                    continue;
                }
                let reaches = |c: &Call| match &c.callee {
                    Callee::Def(x) => arrays.contains(x),
                    Callee::On(name, _) => names.contains(name),
                    Callee::Boxed(i, _) => (self.iface_info.get(i))
                        .is_some_and(|ii| ii.methods.iter().any(|(m, _)| names.contains(m))),
                };
                if cs.iter().any(reaches) || implicit && open.contains(d) {
                    more.push(*d);
                }
            }
            for d in &open {
                if implicit && !arrays.contains(d) {
                    more.push(*d);
                }
            }
            arrays.extend(more);
            if arrays.len() == n {
                break;
            }
        }
        self.sizes.arrays = arrays;
    }

    /// Whether a call with these arguments could lead to a type that can't exist,
    /// either because it's too large or because it's an optional in an optional.
    fn worth(&mut self, callee: DefId, sub: &[(NodeId, TyId)]) -> bool {
        self.sizes.arrays.contains(&callee) || sub.iter().any(|(_, t)| self.decides(*t))
    }

    /// The functions a call runs, with their arguments, if those are known and could
    /// make a type too large. A method called by name is the one of that type. If the
    /// compiler generates the method (`IMPLICIT`), it runs the methods of the parts.
    fn expand(
        &mut self,
        callee: Callee,
        sub: Vec<(NodeId, TyId)>,
        self_ty: Option<TyId>,
        out: &mut Vec<Inst>,
    ) {
        let mut todo = vec![(callee, sub, self_ty)];
        while let Some((callee, mut sub, self_ty)) = todo.pop() {
            work(1, &limits::TYPES);
            let t = match callee {
                Callee::Def(d) => {
                    let known = sub.iter().all(|(_, t)| !self.has_params(*t))
                        && self_ty.is_none_or(|t| !self.has_params(t));
                    // Arguments with too many parts are refused when we follow the call (`follow`),
                    // just like in the lowering.
                    if known && (self.sizes.every || self.worth(d, &sub)) {
                        sub.sort();
                        out.push((d, sub, self_ty));
                    }
                    continue;
                }
                Callee::Boxed(i, t) => {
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
                    for name in all {
                        todo.push((Callee::On(name, t), Vec::new(), None));
                    }
                    continue;
                }
                Callee::On(ref name, t) => {
                    let t = self.decay(t);
                    sub.sort();
                    // Walk large types too, since their parts can be small and still run something
                    // that's wrong (`(W<3>, Big)?`). `named` makes sure that we look at each name
                    // and type only once, which bounds the work.
                    if self.has_params(t)
                        || !self.sizes.named.insert((name.clone(), t, sub.clone()))
                    {
                        continue;
                    }
                    t
                }
            };
            let Callee::On(name, _) = callee else {
                continue;
            };
            let made = IMPLICIT.contains(&name.as_str());
            let parts: Vec<TyId> = match self.ty(t) {
                Ty::Adt(d, args) => {
                    let own = self
                        .type_info
                        .get(&d)
                        .and_then(|ti| ti.methods.get(&name).copied());
                    // The parts of a value are dropped after its own `drop` has run.
                    if name == "drop" {
                        let parts = self.made_parts(d, &args, t);
                        for p in parts {
                            if self.decides(p) {
                                todo.push((Callee::On(name.clone(), p), Vec::new(), None));
                            }
                        }
                    }
                    if let Some(m) = own {
                        let mut map = self.adt_subst(d, &args);
                        // The type inherits this body from an interface.
                        if let DefKind::IfaceMethod { owner, .. } = self.def(m).kind {
                            map.extend(self.iface_subst(t, owner));
                        }
                        // The call's arguments for the method's own parameters, matched by position
                        // with the interface it was called through.
                        map.extend(self.method_args(d, &name, m, &sub));
                        let sub: Vec<(NodeId, TyId)> = map.into_iter().collect();
                        todo.push((Callee::Def(m), sub, Some(t)));
                        continue;
                    }
                    if !made || name == "drop" {
                        continue;
                    }
                    self.made_parts(d, &args, t)
                }
                _ if !made => continue,
                // The generated versions of these run the methods of each part.
                Ty::List(a)
                | Ty::Set(a)
                | Ty::Seq(a, _)
                | Ty::Lend(a, _)
                | Ty::Opt(a)
                | Ty::Shared(a)
                | Ty::Weak(a)
                | Ty::Cell(a)
                | Ty::Range(a)
                | Ty::Array(a, _) => vec![a],
                Ty::Map(a, b) | Ty::Res(a, b) => vec![a, b],
                Ty::Tuple(ts) => ts,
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
                | Ty::Fn(..)
                | Ty::Iface(..)
                | Ty::Param(_)
                | Ty::SelfTy
                | Ty::Raw(_)
                | Ty::CFn(..)
                | Ty::Val(_)
                | Ty::Poly(_) => Vec::new(),
            };
            for p in parts {
                if self.decides(p) {
                    todo.push((Callee::On(name.clone(), p), Vec::new(), None));
                }
            }
        }
    }

    /// Types of the fields of `t`, which is the record or choice `d` with `args`.
    fn made_parts(&mut self, d: DefId, args: &[TyId], t: TyId) -> Vec<TyId> {
        let Some(ti) = self.type_info.get(&d) else {
            return Vec::new();
        };
        let fs: Vec<TyId> = match &ti.shape {
            Shape::Record(fs) => fs.iter().map(|f| f.ty).collect(),
            Shape::Choice(vs) => vs
                .iter()
                .flat_map(|v| v.fields.iter().flatten().map(|f| f.ty))
                .collect(),
            Shape::Refined(b) => vec![*b],
            Shape::Opaque | Shape::Pending => Vec::new(),
        };
        let map = self.adt_subst(d, args);
        fs.into_iter()
            .map(|f| self.types.subst(f, &map, Some(t)))
            .collect()
    }

    /// Arguments for the own type parameters of `m`, the method `name` of type `d`. The
    /// call passed them to the method of that name in one of the type's interfaces, so
    /// match them up by position.
    fn method_args(
        &self,
        d: DefId,
        name: &str,
        m: DefId,
        sub: &[(NodeId, TyId)],
    ) -> Vec<(NodeId, TyId)> {
        let Some(mine) = self.fn_sigs.get(&m).map(|s| &s.generics) else {
            return Vec::new();
        };
        if mine.is_empty() || sub.is_empty() {
            return Vec::new();
        }
        let given: HashMap<NodeId, TyId> = sub.iter().copied().collect();
        let impls = self
            .type_info
            .get(&d)
            .map(|ti| ti.impls.clone())
            .unwrap_or_default();
        for i in impls {
            let Some((decl, _)) = self.iface_method(i, name) else {
                continue;
            };
            let Some(theirs) = self.fn_sigs.get(&decl).map(|s| &s.generics) else {
                continue;
            };
            if theirs.len() != mine.len() {
                continue;
            }
            let args: Option<Vec<(NodeId, TyId)>> = (theirs.iter().zip(mine))
                .map(|((g, _), (h, _))| given.get(g).map(|t| (*h, *t)))
                .collect();
            if let Some(args) = args {
                return args;
            }
        }
        Vec::new()
    }

    /// Fills the arguments into everything `d` uses. `span` is the call in the
    /// program that led here.
    fn follow(&mut self, first: Inst, span: Span, done: &mut HashSet<Inst>) -> bool {
        let mut todo = vec![first];
        while let Some((d, sub, self_ty)) = todo.pop() {
            if !done.insert((d, sub.clone(), self_ty)) {
                continue;
            }
            // Same limit on the parts of the arguments as in the lowering (`ends`).
            let most = limits::arg_parts(self.is_lib(d));
            if sub.iter().any(|(_, t)| self.types.size(*t) > most) {
                let msg = format!(
                    "`{}` is wanted here for a type of more than {most} parts",
                    self.def(d).name
                );
                let help = "each list of type arguments makes another copy of a generic \
                            function or type; give a part of the type a name: a `type` with \
                            fields is one part, however large";
                self.err_help("E0439", span, msg, help);
                return false;
            }
            // Beyond the cap the rest would go unchecked, and a type with a negative array
            // length could make it into the C code. Refuse it instead.
            if done.len() > MOST {
                let msg = format!(
                    "the sizes of types here lead to more than {MOST} generic functions \
                     with their type arguments"
                );
                let help = "use fewer different values as type arguments";
                self.err_help("E0439", span, msg, help);
                return false;
            }
            if !self.args_fit(&sub, span, Some(d)) {
                return false;
            }
            let lib = self.is_lib(d);
            for &(_, t) in &sub {
                if !self.inst_fits(t, lib, span, d) {
                    return false;
                }
            }
            work(1 + sub.len(), &limits::TYPES);
            let map: HashMap<NodeId, TyId> = sub.iter().copied().collect();
            let tys = self.sizes.tys.get(&Some(d)).cloned().unwrap_or_default();
            for (t, _) in tys {
                let t = self.types.subst(t, &map, self_ty);
                if self.has_params(t) {
                    continue;
                }
                if !self.inst_fits(t, lib, span, d) || !self.type_fits(t, span, Some(d)) {
                    return false;
                }
                if self.decides(t) {
                    for name in IMPLICIT {
                        let c = Callee::On(name.to_string(), t);
                        self.expand(c, Vec::new(), None, &mut todo);
                    }
                }
            }
            let n = self.sizes.calls.get(&Some(d)).map_or(0, |cs| cs.len());
            for i in 0..n {
                let c = &self.sizes.calls[&Some(d)][i];
                let (callee, inner, st) = (c.callee.clone(), c.sub.clone(), c.self_ty);
                let callee = match callee {
                    Callee::Def(x) => Callee::Def(x),
                    Callee::On(m, t) => Callee::On(m, self.types.subst(t, &map, self_ty)),
                    Callee::Boxed(x, t) => Callee::Boxed(x, self.types.subst(t, &map, self_ty)),
                };
                let next: Vec<(NodeId, TyId)> = inner
                    .into_iter()
                    .map(|(g, t)| (g, self.types.subst(t, &map, self_ty)))
                    .collect();
                let st = st.map(|t| self.types.subst(t, &map, self_ty));
                self.expand(callee, next, st, &mut todo);
            }
        }
        true
    }

    /// Checks a type that came up while following the instance `d`. It gets the same
    /// limits as a type written in the program, both on depth and on the parts of type
    /// arguments. If it fails, E0439 is reported at `span`, the call in the program
    /// that led here. The library wraps what it's given (`(K, V)`), so its bodies get
    /// the lowering's larger limit on parts and no limit on depth.
    fn inst_fits(&mut self, t: TyId, lib: bool, span: Span, d: DefId) -> bool {
        let deep = !lib && self.types.depth(t) > limits::TYPE_DEPTH;
        let big = match deep {
            true => None,
            false => self.inst_too_big(t, lib),
        };
        if !deep && big.is_none() {
            return true;
        }
        // Don't print the type itself, it can be too long.
        let name = self.def(d).name.clone();
        let msg = match big {
            Some(b) => format!("a type of `{name}` with these type arguments has {b}"),
            None => format!(
                "a type of `{name}` with these type arguments is nested more than {} levels deep",
                limits::TYPE_DEPTH
            ),
        };
        let help =
            "give a part of the type a name: a `type` with fields is one part, however large";
        self.err_help("E0439", span, msg, help);
        false
    }

    /// Finds the first instance of a generic type in `t` with a type argument that has
    /// too many parts for the lowering. `List`, `Set`, `Map`, `shared`, `weak`, `Seq`
    /// and raw pointers are instances of library types or created by generic library
    /// functions. Those can put two arguments in one tuple, so the program can only
    /// give them up to `VALUE_PARTS` parts.
    fn inst_too_big(&mut self, t: TyId, lib: bool) -> Option<String> {
        if let Some(r) = self.sizes.insts.get(&(t, lib)) {
            return r.clone();
        }
        work(1, &limits::TYPES);
        let most = |c: &Self, d: Option<DefId>| match (lib, d) {
            (true, _) => limits::arg_parts(true),
            (false, Some(d)) if !c.is_lib(d) => limits::arg_parts(false),
            (false, _) => limits::VALUE_PARTS,
        };
        let (name, args, m) = match self.types.get(t).clone() {
            Ty::Adt(d, args) => (self.def(d).name.clone(), args, most(self, Some(d))),
            Ty::List(a) => ("List".to_string(), vec![a], most(self, None)),
            Ty::Set(a) => ("Set".to_string(), vec![a], most(self, None)),
            Ty::Map(a, b) => ("Map".to_string(), vec![a, b], most(self, None)),
            Ty::Shared(a) => ("shared".to_string(), vec![a], most(self, None)),
            Ty::Weak(a) => ("weak".to_string(), vec![a], most(self, None)),
            Ty::Seq(a, _) => ("Seq".to_string(), vec![a], most(self, None)),
            Ty::Raw(a) => ("a raw pointer".to_string(), vec![a], most(self, None)),
            _ => (String::new(), Vec::new(), 0),
        };
        let mut r = (args.iter().any(|a| self.types.size(*a) > m))
            .then(|| format!("`{name}` with a type argument of more than {m} parts"));
        if r.is_none() {
            let mut ps = Vec::new();
            self.types.parts(t, &mut ps);
            r = ps.into_iter().find_map(|p| self.inst_too_big(p, lib));
        }
        self.sizes.insts.insert((t, lib), r.clone());
        r
    }

    /// Checks that all type arguments of a call can exist, even if there's never
    /// a value of them. The lowering computes the layout of each one, if only
    /// for `mem.size_of<T>`.
    fn args_fit(&mut self, sub: &[(NodeId, TyId)], span: Span, from: Option<DefId>) -> bool {
        (sub.iter()).all(|&(_, t)| {
            self.has_params(t) || self.is_value_ty(t) || self.type_fits(t, span, from)
        })
    }

    /// Whether a type without parameters can exist. Reports E0433 or E0439 at
    /// `span` if it can't. `from` is the function whose body contains the type, if
    /// `span` is somewhere else.
    pub fn type_fits(&mut self, t: TyId, span: Span, from: Option<DefId>) -> bool {
        if self.sizes.fit.contains(&t) {
            return true;
        }
        let mut busy = Vec::new();
        let bad = match self.size_of(t, &mut busy) {
            Ok((n, _)) if n >= u128::from(limits::VALUE_BYTES) => Some(Bad::Large),
            Ok(_) => None,
            Err(b) => Some(b),
        };
        let Some(bad) = bad else {
            self.sizes.fit.insert(t);
            return true;
        };
        let what = self.tn(t);
        let by = match from {
            Some(d) => format!(" in `{}` with these type arguments", self.def(d).name),
            None => String::new(),
        };
        match bad {
            Bad::Negative(n) => {
                let part = match n == t {
                    true => String::new(),
                    false => format!(" would have the array {}", self.tn(n)),
                };
                let msg = format!(
                    "{what}{by}{part}: the length of a fixed array must be a non-negative integer"
                );
                self.err("E0433", span, msg);
            }
            Bad::Large => self.err_help(
                "E0439",
                span,
                format!("a value of {what}{by} would have 2^31 bytes or more"),
                "use smaller arrays, or a `List`, which is as large as what is in it",
            ),
            Bad::Parts(d) => {
                let most = limits::arg_parts(self.is_lib(d));
                let name = self.def(d).name.clone();
                self.err_help(
                    "E0439",
                    span,
                    format!("{what}{by} has `{name}` with a type argument of more than {most} parts"),
                    "give a part of the type a name: a `type` with fields is one part, however large",
                )
            }
            Bad::Deep => self.err_help(
                "E0439",
                span,
                format!("{what}{by} has records or choices in each other more than {DEEP} deep"),
                "hold the inner ones in a `List` or an optional, or use fewer types in each other",
            ),
            Bad::OptInOpt(o) => {
                let part = match o == t {
                    true => String::new(),
                    false => format!(" would have {}", self.tn(o)),
                };
                let msg = format!("{what}{by}{part}: an optional in an optional is not a type");
                self.err("E0211", span, msg);
            }
            Bad::Long(a) => {
                let part = match a == t {
                    true => String::new(),
                    false => format!(" would have the array {}", self.tn(a)),
                };
                self.too_long(format!("{what}{by}{part}"), span);
            }
        }
        false
    }

    /// E0439 for an array longer than `limits::ARRAY_LEN`. `what` names it.
    pub fn too_long(&mut self, what: String, span: Span) {
        self.err_help(
            "E0439",
            span,
            format!("{what}: a fixed array has at most 2^60 elements"),
            "use a smaller length, or a `List`",
        );
    }

    /// Lower bound on the bytes a value of the type takes in the generated C, and its
    /// alignment. It's never more than what `zex build` computes, so we don't refuse
    /// anything here that would build.
    fn size_of(&mut self, t: TyId, busy: &mut Vec<TyId>) -> Result<(u128, u128), Bad> {
        work(1, &limits::TYPES);
        let up = |n: u128, a: u128| n.div_ceil(a).saturating_mul(a);
        let ptr: (u128, u128) = (8, 8);
        match self.ty(t) {
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Val(_)
            | Ty::Poly(_)
            | Ty::Lend(..) => Ok((0, 1)),
            Ty::Bool => Ok((1, 1)),
            Ty::Char | Ty::F32 => Ok((4, 4)),
            Ty::Int(k) => {
                let n = u128::from(k.bits() / 8);
                Ok((n, n))
            }
            Ty::F64 | Ty::Duration | Ty::Size => Ok((8, 8)),
            Ty::Str | Ty::Bytes | Ty::Fn(..) | Ty::Iface(..) | Ty::CFn(..) => Ok(ptr),
            // Whatever is behind the pointer must be able to exist too.
            Ty::List(a) | Ty::Set(a) | Ty::Seq(a, _) | Ty::Shared(a) | Ty::Weak(a) | Ty::Raw(a) => {
                self.fits_alone(a, busy)?;
                Ok(ptr)
            }
            Ty::Map(a, b) => {
                self.fits_alone(a, busy)?;
                self.fits_alone(b, busy)?;
                Ok(ptr)
            }
            Ty::Range(a) => {
                let (n, al) = self.size_of(a, busy)?;
                Ok((n.saturating_mul(2), al))
            }
            // With `T` being `type R = int? where ...`, `T?` is an `int??`.
            Ty::Opt(a) if self.opt_in_opt(a) => Err(Bad::OptInOpt(t)),
            Ty::Opt(a) | Ty::Cell(a) => self.size_of(a, busy),
            Ty::Res(a, b) => {
                let (x, p) = self.size_of(a, busy)?;
                let (y, q) = self.size_of(b, busy)?;
                Ok((x.max(y), p.max(q)))
            }
            Ty::Tuple(ts) => {
                let (mut n, mut al) = (0u128, 1u128);
                for x in ts {
                    let (s, a) = self.size_of(x, busy)?;
                    n = n.saturating_add(s);
                    al = al.max(a);
                }
                Ok((up(n, al), al))
            }
            Ty::Array(a, n) => {
                let len = match self.ty(n) {
                    Ty::Val(CV::Int(v)) if v < 0 => return Err(Bad::Negative(t)),
                    Ty::Val(CV::Int(v)) if v > i128::from(limits::ARRAY_LEN) => {
                        return Err(Bad::Long(t))
                    }
                    Ty::Val(CV::Int(v)) => v as u128,
                    _ => 0,
                };
                let (s, al) = self.size_of(a, busy)?;
                Ok((s.saturating_mul(len), al))
            }
            Ty::Adt(d, args) => {
                // A type inside itself is behind a pointer, so it adds nothing here. The
                // same record with different arguments doesn't count as being inside
                // itself: `P<P<bool>>` contains a `P<bool>`. If a type contains ever larger
                // versions of itself (`R<(T, T)>`), the lowering refuses it as endless, and
                // we refuse it as too deep.
                if let Some(&r) = self.sizes.sized.get(&t) {
                    return Ok(r);
                }
                if busy.contains(&t) {
                    return Ok((0, 1));
                }
                // The lowering refuses such an instance (`ends`).
                let most = limits::arg_parts(self.is_lib(d));
                if args.iter().any(|a| self.types.size(*a) > most) {
                    return Err(Bad::Parts(d));
                }
                // The lowering computes the layout of every argument, if only for
                // `mem.size_of<T>`. So an argument can't have 2^31 bytes or more, even if there's
                // never a value of it.
                for &a in args.iter() {
                    if !self.has_params(a) && !self.is_value_ty(a) {
                        self.fits_alone(a, busy)?;
                    }
                }
                // We wouldn't check the parts beyond this depth, so refuse it.
                if busy.len() > DEEP {
                    return Err(Bad::Deep);
                }
                let Some(ti) = self.type_info.get(&d) else {
                    return Ok((0, 1));
                };
                let (shape, layout) = (ti.shape.clone(), ti.layout);
                let map = self.adt_subst(d, &args);
                busy.push(t);
                let parts = |c: &mut Self, fs: &[FieldInfo], busy: &mut Vec<TyId>| {
                    let (mut n, mut al) = (0u128, 1u128);
                    for f in fs {
                        let ft = c.types.subst(f.ty, &map, Some(t));
                        let (s, a) = c.size_of(ft, busy)?;
                        n = n.saturating_add(s);
                        al = al.max(a);
                    }
                    Ok::<_, Bad>((n, al))
                };
                let r = match &shape {
                    Shape::Record(fs) => parts(self, fs, busy),
                    Shape::Choice(vs) => {
                        let (mut n, mut al) = (0u128, 1u128);
                        for v in vs {
                            let (s, a) = parts(self, v.fields.as_deref().unwrap_or(&[]), busy)?;
                            n = n.max(s);
                            al = al.max(a);
                        }
                        Ok((n, al))
                    }
                    Shape::Refined(base) => {
                        let b = self.types.subst(*base, &map, Some(t));
                        self.size_of(b, busy)
                    }
                    Shape::Opaque | Shape::Pending => Ok((0, 1)),
                };
                busy.pop();
                let (n, al) = r?;
                let al = match layout.packed {
                    true => 1,
                    false => al.max(layout.align.map_or(1, u128::from)),
                };
                let r = (up(n, al), al);
                self.sizes.sized.insert(t, r);
                Ok(r)
            }
        }
    }

    /// Checks a type that has separate values somewhere. They must be
    /// smaller than 2^31 bytes.
    fn fits_alone(&mut self, t: TyId, busy: &mut Vec<TyId>) -> Result<(), Bad> {
        match self.size_of(t, busy)? {
            (n, _) if n >= u128::from(limits::VALUE_BYTES) => Err(Bad::Large),
            _ => Ok(()),
        }
    }

    /// Whether the type is written with a fixed array or a value argument, or
    /// with a record or choice that has one in its fields. Computed once per
    /// type from the results for its parts, so that a large type isn't walked
    /// again for each of them.
    fn has_values(&mut self, t: TyId) -> bool {
        if let Some(&b) = self.sizes.values.get(&t) {
            return b;
        }
        work(1, &limits::TYPES);
        let b = match self.types.get(t) {
            Ty::Array(..) | Ty::Val(_) | Ty::Poly(_) => true,
            Ty::Adt(d, _) => {
                let d = *d;
                self.adt_has_values(d) || self.parts_have_values(t)
            }
            _ => self.parts_have_values(t),
        };
        self.sizes.values.insert(t, b);
        b
    }

    fn parts_have_values(&mut self, t: TyId) -> bool {
        let mut ps = Vec::new();
        self.types.parts(t, &mut ps);
        ps.into_iter().any(|p| self.has_values(p))
    }

    /// Whether the declared fields of a record or choice contain a fixed array
    /// or a value argument, directly or in another record or choice. We search
    /// everything reachable in one go, so types that contain each other all
    /// get the same answer.
    fn adt_has_values(&mut self, d: DefId) -> bool {
        if let Some(&b) = self.sizes.adt_values.get(&d) {
            return b;
        }
        let (mut seen, mut todo, mut b) = (HashSet::new(), vec![d], false);
        while let Some(e) = todo.pop() {
            if b {
                break;
            }
            if !seen.insert(e) {
                continue;
            }
            if let Some(&x) = self.sizes.adt_values.get(&e) {
                // Already known, including everything in its fields.
                b |= x;
                continue;
            }
            let fs: Vec<TyId> = match self.type_info.get(&e).map(|ti| &ti.shape) {
                Some(Shape::Record(fs)) => fs.iter().map(|f| f.ty).collect(),
                Some(Shape::Choice(vs)) => vs
                    .iter()
                    .flat_map(|v| v.fields.iter().flatten().map(|f| f.ty))
                    .collect(),
                Some(Shape::Refined(b)) => vec![*b],
                _ => Vec::new(),
            };
            for f in fs {
                self.types.walk(f, &mut |x| match x {
                    Ty::Array(..) | Ty::Val(_) | Ty::Poly(_) => b = true,
                    Ty::Adt(x, _) => todo.push(*x),
                    _ => {}
                });
            }
        }
        self.sizes.adt_values.insert(d, b);
        b
    }

    /// Whether `a?` is an optional in an optional, i.e. `a` is a refined type with an
    /// optional base. (`int??` itself is never created.)
    fn opt_in_opt(&self, a: TyId) -> bool {
        let b = self.types.base(a);
        b != a && matches!(self.ty(b), Ty::Opt(_))
    }

    /// Whether a type argument could make the difference between a type that can exist and
    /// one that can't. That's the case if it contains a fixed array or a value argument
    /// (size), or a refined type over an optional (`T?` would be `int??`, E0211). Calls
    /// with such an argument, written or inferred, are followed into their bodies.
    fn decides(&mut self, t: TyId) -> bool {
        self.has_values(t) || self.has_opt_cond(t)
    }

    /// Whether the type has a refined type over an optional among its parts. Only looks
    /// at the parts themselves: a record or choice without parameters was checked where
    /// its fields are written.
    fn has_opt_cond(&mut self, t: TyId) -> bool {
        if let Some(&b) = self.sizes.opt_cond.get(&t) {
            return b;
        }
        work(1, &limits::TYPES);
        let b = self.opt_in_opt(t) || {
            let mut ps = Vec::new();
            self.types.parts(t, &mut ps);
            ps.into_iter().any(|p| self.has_opt_cond(p))
        };
        self.sizes.opt_cond.insert(t, b);
        b
    }

    /// Whether the type contains a generic parameter, `Self`, or a sum of
    /// value parameters.
    fn has_params(&self, t: TyId) -> bool {
        self.types.has_params(t)
    }

    /// Whether the type contains a fixed array, a value argument, a record or choice,
    /// or a generic parameter. Nothing else can be too large for a value. Computed once
    /// per type, from its parts.
    fn may_be_large(&mut self, t: TyId) -> bool {
        if let Some(&b) = self.sizes.large.get(&t) {
            return b;
        }
        work(1, &limits::TYPES);
        let b = match self.types.get(t) {
            // In a default method, `Self` is the type the method is called on,
            // which can be large.
            Ty::Array(..) | Ty::Val(_) | Ty::Poly(_) | Ty::Param(_) | Ty::SelfTy | Ty::Adt(..) => {
                true
            }
            _ => {
                let mut ps = Vec::new();
                self.types.parts(t, &mut ps);
                ps.into_iter().any(|p| self.may_be_large(p))
            }
        };
        self.sizes.large.insert(t, b);
        b
    }
}

impl Checker<'_> {
    /// Makes sure that `zex build` won't refuse the shape of a type that `zex check`
    /// accepts. A type that's written or that a value has can be at most
    /// `limits::TYPE_DEPTH` levels deep. How many parts it has only matters when it's
    /// a type argument of an instance (see also `follow` and `grow.rs`), which
    /// matches the limit in the lowering (`ends`). Reports E0439 at `span`, but only
    /// for the first such type.
    pub fn shape_fits(&mut self, t: TyId, span: Span) -> bool {
        let lib = self.mods[self.cur_mod].is_lib;
        if self.sizes.shaped.contains(&(t, lib)) {
            return true;
        }
        let bad = if self.types.depth(t) > limits::TYPE_DEPTH {
            Some(format!(
                "the type here is nested more than {} levels deep",
                limits::TYPE_DEPTH
            ))
        } else {
            (self.inst_too_big(t, lib)).map(|b| format!("the type here has {b}"))
        };
        self.sizes.shaped.insert((t, lib));
        let Some(msg) = bad else {
            return true;
        };
        if self.is_err(t) || std::mem::replace(&mut self.sizes.shape_said, true) {
            return false;
        }
        self.err_help(
            "E0439",
            span,
            msg,
            "give a part of it a name: a `type` with fields is one part, however large",
        );
        false
    }
}
