//! Module-level lowering: types, interfaces, vtables, and the queue of function
//! instances (monomorphization).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

use zex_check::program::{DefKind, Program, Shape};
use zex_check::types::{DefId, Ty as CT, TyId as CTy, Types, CV};
use zex_own::OwnFacts;
use zex_syntax::ast::{ConstDecl, Expr, Mode, NodeId};
use zex_syntax::limits::{self, work};

use crate::ir::*;

/// Maximum size of a `static` stored as data even though the source doesn't spell
/// out its contents (`[1; 1000000]`).
const BIG_DATA: u64 = 1 << 16;

/// Type arguments of an instance, as concrete types, sorted by node id.
pub type Subs = Vec<(NodeId, CTy)>;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct InstKey {
    pub def: DefId,
    pub subs: Subs,
    pub self_ty: Option<CTy>,
}

/// What a function instance is generated from.
#[derive(Clone, Debug)]
pub enum Job {
    /// A user-defined function or method
    Inst(InstKey, FuncId),
    /// A `test` block: module, item
    Test(usize, usize, FuncId),
    /// Initializer of all statics, in declaration order
    StaticInit(FuncId),
    /// `Module::keep`, for these statics
    Keep(FuncId, Vec<GlobalId>),
    /// Runs a test or a `main` that can fail: this function, the function it runs, and
    /// whether that's a test
    Start(FuncId, FuncId, bool),
    /// Checks the `where` conditions on the parameters of an instance, then calls it:
    /// `func`, the instance
    Checked(InstKey, FuncId, FuncId),
    /// Panics because a value violates its `where` condition: this function, the name
    /// and type of the value, and the condition as written
    Broken(FuncId, String, CTy, String),
    /// A closure literal found while lowering an instance
    Closure(ClosureJob),
    /// Vtable shim for method `index` of `iface`, for the type `ty`
    Shim {
        func: FuncId,
        ty: CTy,
        iface: CTy,
        name: String,
    },
    /// Vtable entry for the type `ty` that turns its data into an interface
    /// value of type `to`
    Up { func: FuncId, ty: CTy, to: CTy },
    /// A function used as a value: `fn(env, args) { f(args) }`
    Thunk {
        func: FuncId,
        target: ThunkTarget,
        /// Whether each parameter after the environment is `own`.
        owns: Vec<bool>,
    },
    /// Compiler-generated glue of a type
    Glue(TyId, GlueKind, FuncId),
}

/// A vtable entry that isn't a method. Tables only contain these if the
/// program needs them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extra {
    /// Makes a value of this type, which the interface extends,
    /// from the same data.
    Up(CTy),
    /// Formats a value whose type has its own way of displaying itself. Quoted if it's
    /// part of another value.
    Show,
}

#[derive(Clone, Debug)]
pub enum ThunkTarget {
    Func(FuncId),
    Intrinsic(String, Vec<TyId>),
}

#[derive(Clone, Debug)]
pub struct ClosureJob {
    pub func: FuncId,
    pub expr: NodeId,
    pub frame: Frame,
    /// Captured locals, in environment order.
    pub caps: Vec<NodeId>,
    /// Checker types of the captures, in the creating frame.
    pub cap_tys: Vec<CTy>,
    /// For a borrowing closure, whether each capture is borrowed as `mut`.
    pub muts: Vec<bool>,
    pub env_ty: TyId,
    pub own: bool,
    /// Runs at most once and consumes its environment.
    pub once: bool,
    /// Captures borrowed even though the closure is `own`; happens for tasks of a `group`.
    pub lent: Vec<Option<bool>>,
    /// Index in the environment of the flag that says the closure is running.
    pub busy: Option<u32>,
}

/// Type arguments in effect for the code being lowered.
#[derive(Clone, Debug, Default)]
pub struct Frame {
    pub subs: HashMap<NodeId, CTy>,
    pub self_ty: Option<CTy>,
}

/// How a function instance takes its parameters and returns.
#[derive(Clone, Debug)]
pub struct Sig {
    pub params: Vec<(Mode, CTy)>,
    pub ret: CTy,
    /// Set for generators, with the item mode of the `Seq` or `Lend`.
    pub gen: Option<Gen>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Gen {
    pub item: CTy,
    pub mode: ItemMode,
    pub lend: bool,
    /// The error type of a `Lend<T> ! E`.
    pub err: Option<CTy>,
}

pub struct L<'p> {
    pub p: &'p Program,
    pub facts: &'p OwnFacts,
    pub tys: Types,
    pub m: Module,
    /// Index of each source file in `Module::files`.
    pub(crate) files: HashMap<zex_syntax::span::FileId, u32>,
    ty_cache: HashMap<CTy, TyId>,
    /// A checker type for each ZIR type that came from one. Used as type arguments for
    /// the `lib/` functions that the compiler calls itself.
    pub ct_of: HashMap<TyId, CTy>,
    /// Functions with a body that `lib/` marks with `@lang`.
    lib_fns: HashMap<String, DefId>,
    adt_cache: HashMap<(DefId, Vec<CTy>), AdtId>,
    pub adt_src: Vec<(DefId, Vec<CTy>)>,
    in_progress: HashSet<(DefId, Vec<CTy>)>,
    /// Maps and sets whose fields haven't been determined yet.
    later_colls: Vec<(CTy, TyId)>,
    /// Fields stored behind a box, as (adt, variant, field).
    pub boxed: HashSet<(AdtId, Option<u32>, u32)>,
    iface_cache: HashMap<CTy, IfaceId>,
    pub iface_src: Vec<CTy>,
    /// The checker's definition of each interface method.
    pub iface_defs: Vec<Vec<DefId>>,
    vt_cache: HashMap<(CTy, IfaceId), VtableId>,
    /// Vtable entries that aren't methods, by position.
    extras: BTreeMap<(IfaceId, usize), Extra>,
    pub insts: HashMap<InstKey, FuncId>,
    pub queue: VecDeque<Job>,
    /// Number of instances with large types, per function or type.
    large: HashMap<DefId, usize>,
    /// For each function or type, which functions caused new instances of it while
    /// being lowered. If there are too many, this tells if one needs itself.
    pub asked: HashMap<DefId, HashSet<DefId>>,
    /// The function whose instance is currently being lowered.
    pub lowering: Option<DefId>,
    /// Functions in `lib/` that never overflow (`@no_overflow`).
    pub sure: Vec<FuncId>,
    pub errors: Vec<String>,
    pub exprs: HashMap<NodeId, &'p Expr>,
    names: HashSet<String>,
    /// Next suffix to try for a name that's taken.
    same_name: HashMap<String, u32>,
    thunks: HashMap<String, FuncId>,
    /// For each instance, the function that checks its `where` conditions first.
    checked: HashMap<FuncId, FuncId>,
    /// The function that reports a violation, by `where` condition and type.
    pub broken: HashMap<(NodeId, CTy), FuncId>,
    /// `value.rooted`, if the program uses it.
    pub rooted: Option<FuncId>,
    /// `ctx.at`, holding the program line that's executing. Only in debug builds of
    /// programs that can have allocators of their own.
    pub at: Option<GlobalId>,
    /// Whether the program contains a `with allocator(...)`.
    pub regions: bool,
    /// Whether interface values and closures have to be movable.
    pub moves: bool,
    /// Types of the environments of `own` closures.
    pub envs: Vec<TyId>,
    cfuncs: HashMap<DefId, CFuncId>,
    pub statics: HashMap<DefId, GlobalId>,
    /// Functions in `lib/` that start a task or thread (`send.rs`).
    pub starts: HashSet<FuncId>,
    /// Those in `starts` that wait for the closure, so it may borrow: `rt.blocking`.
    pub blocking: HashSet<FuncId>,
    /// Those that run one function value in several tasks at once.
    pub side_by_side: HashSet<FuncId>,
    /// Default values of parameters and fields, by node id.
    defaults: HashMap<NodeId, &'p Expr>,
    /// Constants declared inside bodies.
    pub local_consts: HashMap<NodeId, &'p ConstDecl>,
}

/// The table `t` belongs to: the program's, or `tys` for types created by lowering.
fn types_of<'a>(p: &'a Program, tys: &'a Types, t: CTy) -> &'a Types {
    match (t.0 as usize) < p.types.len() {
        true => &p.types,
        false => tys,
    }
}

/// Formats a ZIR type for a message, the way the program would write it. If it doesn't
/// come from a type in the program (a box, for example), its ZIR name has to do.
pub fn written(
    p: &Program,
    tys: &Types,
    ct_of: &HashMap<TyId, CTy>,
    m: &Module,
    t: TyId,
) -> String {
    match ct_of.get(&t) {
        Some(c) => zex_check::program::ty_name(types_of(p, tys, *c), &p.defs, *c),
        None => m.ty_name(t),
    }
}

impl<'p> L<'p> {
    pub fn new(p: &'p Program, facts: &'p OwnFacts) -> L<'p> {
        let mut m = Module::default();
        for t in [Ty::Void, Ty::Never, Ty::Bool] {
            m.intern(t);
        }
        // Parts of holders are looked up by id when lowering them (lend.rs).
        let mut want: HashSet<NodeId> = HashSet::new();
        for st in facts.lend_holders.values().flatten() {
            want.insert(st.call);
            want.extend(st.pre.iter().copied());
        }
        want.extend(facts.early.values().flatten().copied());
        want.extend(facts.early_safe.values().flatten().copied());
        let exprs = zex_own::exprs_by_id(p, &want);
        L {
            p,
            facts,
            tys: p.types.clone(),
            m,
            ty_cache: HashMap::new(),
            ct_of: HashMap::new(),
            lib_fns: lib_fns(p),
            adt_cache: HashMap::new(),
            adt_src: Vec::new(),
            in_progress: HashSet::new(),
            later_colls: Vec::new(),
            boxed: HashSet::new(),
            iface_cache: HashMap::new(),
            iface_src: Vec::new(),
            iface_defs: Vec::new(),
            vt_cache: HashMap::new(),
            extras: BTreeMap::new(),
            insts: HashMap::new(),
            queue: VecDeque::new(),
            sure: Vec::new(),
            large: HashMap::new(),
            asked: HashMap::new(),
            lowering: None,
            errors: Vec::new(),
            exprs,
            names: HashSet::new(),
            same_name: HashMap::new(),
            thunks: HashMap::new(),
            files: HashMap::new(),
            checked: HashMap::new(),
            broken: HashMap::new(),
            rooted: None,
            at: None,
            regions: p.calls.values().any(|c| is_allocator(p, &c.kind)),
            moves: false,
            envs: Vec::new(),
            cfuncs: HashMap::new(),
            statics: HashMap::new(),
            starts: HashSet::new(),
            blocking: HashSet::new(),
            side_by_side: HashSet::new(),
            defaults: collect_defaults(p),
            local_consts: HashMap::new(),
        }
    }

    /// The name of a function implemented by the compiler, i.e. one in `lib/` that has
    /// `@lang` but no body.
    pub fn lang_fn(&self, d: DefId) -> Option<String> {
        if !matches!(
            self.p.def(d).kind,
            DefKind::Fn { .. } | DefKind::Method { .. }
        ) {
            return None;
        }
        let f = self.p.fn_decl(d);
        if f.body.is_some() {
            return None;
        }
        let lib = self.p.modules[self.p.def(d).module].is_lib;
        zex_check::collect::lang_name(&f.annotations, lib)
    }

    /// Default value of a parameter or field.
    pub fn default_value(&self, id: NodeId) -> Option<&'p Expr> {
        self.defaults.get(&id).copied()
    }

    pub fn err(&mut self, msg: impl Into<String>) {
        let s = msg.into();
        if !self.errors.contains(&s) {
            self.errors.push(s);
        }
    }

    pub fn ct(&self, t: CTy) -> &CT {
        self.tys.get(t)
    }

    pub fn subst(&mut self, t: CTy, fr: &Frame) -> CTy {
        if fr.subs.is_empty() && fr.self_ty.is_none() {
            return t;
        }
        self.tys.subst(t, &fr.subs, fr.self_ty)
    }

    pub fn void(&mut self) -> TyId {
        self.m.intern(Ty::Void)
    }
    pub fn bool_t(&mut self) -> TyId {
        self.m.intern(Ty::Bool)
    }
    pub fn int_t(&mut self) -> TyId {
        self.m.intern(Ty::Int(IntK::Int))
    }
    pub fn i32_t(&mut self) -> TyId {
        self.m.intern(Ty::Int(IntK::I32))
    }
    pub fn str_t(&mut self) -> TyId {
        self.m.intern(Ty::Str)
    }

    /// Type for the address of a string in the program file: the source location shown
    /// by a panic, or the environment of a named function.
    pub fn at_t(&mut self) -> TyId {
        let c = self.m.intern(Ty::Int(IntK::I8));
        self.m.intern(Ty::Raw(c))
    }

    /// `loc` as an argument
    pub fn at(&mut self, loc: String) -> Operand {
        let t = self.at_t();
        Operand::Const(Const::CStr(loc), t)
    }

    /// Whether a value of the type can contain or lead to a function value, so that
    /// whoever has it may call code we don't know.
    pub fn reaches_fn(&self, t: CTy, seen: &mut Vec<zex_check::types::DefId>) -> bool {
        // Refined types are followed through their shape, after `seen`.
        match self.ct(t) {
            CT::Fn(..) | CT::Iface(..) | CT::Seq(..) | CT::Raw(_) | CT::CFn(..) => true,
            CT::Param(_) | CT::SelfTy => true,
            CT::Opt(a)
            | CT::Array(a, _)
            | CT::Range(a)
            | CT::List(a)
            | CT::Set(a)
            | CT::Cell(a)
            | CT::Shared(a)
            | CT::Weak(a)
            | CT::Lend(a, _) => self.reaches_fn(*a, seen),
            CT::Res(a, b) | CT::Map(a, b) => self.reaches_fn(*a, seen) || self.reaches_fn(*b, seen),
            CT::Tuple(ts) => ts.iter().any(|t| self.reaches_fn(*t, seen)),
            CT::Adt(d, args) => {
                if args.iter().any(|t| self.reaches_fn(*t, seen)) {
                    return true;
                }
                if seen.contains(d) {
                    return false;
                }
                seen.push(*d);
                // Type parameters in the fields refer to the arguments.
                let mut of =
                    |t: CTy| !matches!(self.ct(t), CT::Param(_)) && self.reaches_fn(t, seen);
                match self.p.type_info.get(d).map(|i| &i.shape) {
                    Some(Shape::Record(fs)) => fs.iter().any(|f| of(f.ty)),
                    Some(Shape::Choice(vs)) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().flatten())
                        .any(|f| of(f.ty)),
                    Some(Shape::Refined(a)) => of(*a),
                    Some(Shape::Opaque | Shape::Pending) | None => true,
                }
            }
            CT::Error
            | CT::Void
            | CT::Never
            | CT::Bool
            | CT::Char
            | CT::Str
            | CT::Bytes
            | CT::Duration
            | CT::Size
            | CT::F32
            | CT::F64
            | CT::Int(_)
            | CT::Val(_)
            | CT::Poly(_) => false,
        }
    }

    /// Whether `e` is a variable or part of one. Has to agree with what the ownership
    /// check considers a place (`syn_place`).
    pub fn is_var_place(&self, e: &zex_syntax::ast::Expr) -> bool {
        use zex_check::program::Res;
        use zex_syntax::ast::ExprKind as E;
        match &e.kind {
            E::Name(_) | E::SelfValue => matches!(self.p.res.get(&e.id), Some(Res::Local(_))),
            E::Field { base, .. } | E::SafeField { base, .. } => self.is_var_place(base),
            E::Index { base, .. } => {
                !self.p.lend.index_calls.contains_key(&e.id) && self.is_var_place(base)
            }
            _ => false,
        }
    }

    /// Whether assigning a value of this concrete type copies it (spec §12).
    pub fn is_copy(&self, t: CTy) -> bool {
        if self.p.is_copy(t) {
            return true;
        }
        match self.ct(t) {
            CT::Int(_)
            | CT::F32
            | CT::F64
            | CT::Bool
            | CT::Char
            | CT::Str
            | CT::Bytes
            | CT::Duration
            | CT::Size
            | CT::Error
            | CT::Never
            | CT::Void
            | CT::Raw(_)
            | CT::CFn(..)
            | CT::Val(_) => true,
            CT::Tuple(ts) => ts.iter().all(|x| self.is_copy(*x)),
            CT::Range(a) | CT::Opt(a) | CT::Array(a, _) | CT::Lend(a, _) => self.is_copy(*a),
            CT::Shared(_) | CT::Weak(_) => true,
            CT::Adt(d, _) => {
                // A refined type counts as its base.
                let b = self.tys.base(t);
                if b != t {
                    return self.is_copy(b);
                }
                self.p.type_info.get(d).is_some_and(|ti| ti.is_copy)
            }
            _ => false,
        }
    }

    // ---- types

    /// Converts a concrete checker type to a ZIR type.
    pub fn ty(&mut self, t: CTy) -> TyId {
        if let Some(&x) = self.ty_cache.get(&t) {
            return x;
        }
        let r = self.ty_uncached(t);
        // Don't cache anything while ADTs are still being laid out.
        self.ty_cache.insert(t, r);
        self.ct_of.entry(r).or_insert(t);
        match self.m.ty(r) {
            Ty::List(_) if !self.m.colls.contains_key(&r) => self.coll_fields(t, r),
            Ty::Map(..) | Ty::Set(_) if !self.m.colls.contains_key(&r) => {
                self.later_colls.push((t, r));
            }
            _ => {}
        }
        // Map entries store values in place, so their layout has to wait until all types
        // around the map are known.
        while self.in_progress.is_empty() {
            let Some((t, r)) = self.later_colls.pop() else {
                break;
            };
            if !self.m.colls.contains_key(&r) {
                self.coll_fields(t, r);
            }
        }
        if self.in_progress.is_empty() {
            self.m.layout(r);
        }
        r
    }

    /// Finds the fields of a collection, going by its declaration in `lib/`.
    fn coll_fields(&mut self, t: CTy, zt: TyId) {
        let Some((d, args)) = self.tys.decl_of(t) else {
            self.err("a collection that `lib/` does not declare");
            return;
        };
        let map = self.adt_map(d, &args);
        let mut out = Vec::new();
        if let Some(Shape::Record(fs)) = self.p.type_info.get(&d).map(|ti| ti.shape.clone()) {
            for f in fs {
                let ft = self.tys.subst(f.ty, &map, None);
                let ty = self.ty(ft);
                out.push(FieldDef { name: f.name, ty });
            }
        }
        self.m.colls.insert(zt, out);
    }

    /// The type `List<e>`
    pub fn list_ty(&mut self, e: TyId) -> TyId {
        match self.ct_of.get(&e).copied() {
            Some(c) => {
                let l = self.tys.intern(CT::List(c));
                self.ty(l)
            }
            None => {
                let n = self.m.ty_name(e);
                self.err(format!(
                    "a list of `{n}`, which is not a type of the program"
                ));
                self.m.intern(Ty::List(e))
            }
        }
    }

    /// Finds the function (with a body) that `lib/` marks as `@lang("name")`.
    pub fn lib_fn(&self, name: &str) -> Option<DefId> {
        self.lib_fns.get(name).copied()
    }

    /// Instantiates a library function for the element types `tys`: first the
    /// parameters of the type it belongs to, then its own.
    pub fn lib_inst(&mut self, d: DefId, tys: &[TyId]) -> Option<FuncId> {
        let mut gs = match self.p.def(d).kind {
            DefKind::Method { owner, .. } => self.adt_generics(owner),
            _ => Vec::new(),
        };
        gs.extend(self.p.fn_sigs.get(&d)?.generics.iter().map(|g| g.0));
        // Methods of non-generic types also get called with
        // the type itself.
        let tys = if gs.is_empty() { &[][..] } else { tys };
        if gs.len() != tys.len() {
            return None;
        }
        let mut subs = Subs::new();
        for (g, t) in gs.into_iter().zip(tys) {
            subs.push((g, *self.ct_of.get(t)?));
        }
        subs.sort();
        Some(self.inst(d, subs, None))
    }

    /// Return type of a library function for the element types `tys`.
    pub fn lib_ret(&mut self, name: &str, tys: &[TyId]) -> Option<TyId> {
        let d = self.lib_fn(name)?;
        let f = self.lib_inst(d, tys)?;
        Some(self.m.func(f).ret_ty())
    }

    /// The declaration of a user type or library collection, with
    /// its type arguments.
    pub fn decl_of(&self, t: TyId) -> Option<(DefId, Vec<CTy>)> {
        match self.m.ty(t) {
            Ty::Adt(id) => Some(self.adt_src[id.ix()].clone()),
            Ty::List(_) | Ty::Map(..) | Ty::Set(_) => self.tys.decl_of(*self.ct_of.get(&t)?),
            _ => None,
        }
    }

    /// Whether panics in `d` are reported at the caller (`@at_caller`, `lib/` only). If
    /// so, the location is a hidden last parameter.
    pub fn at_caller(&self, d: DefId) -> bool {
        self.marked(d, "at_caller")
    }

    /// Whether `d` is marked `@name`. Annotations reserved to `lib/` only count on
    /// library declarations. The parser rejects them anywhere else, and we check the
    /// module's flag again here.
    fn marked(&self, d: DefId, name: &str) -> bool {
        let lib = self.p.modules[self.p.def(d).module].is_lib;
        let anns = &self.p.fn_decl(d).annotations;
        anns.iter().any(|a| a.is(name)) && (lib || !zex_syntax::annots::lib_only(name))
    }

    fn ty_uncached(&mut self, t: CTy) -> TyId {
        let ct = self.ct(t).clone();
        let zt = match ct {
            CT::Error => {
                self.err("lowering a type error");
                Ty::Void
            }
            CT::Void => Ty::Void,
            CT::Never => Ty::Never,
            CT::Bool => Ty::Bool,
            CT::Char => Ty::Char,
            CT::Str => Ty::Str,
            CT::Bytes => Ty::Bytes,
            CT::Duration => Ty::Duration,
            CT::Size => Ty::Size,
            CT::F32 => Ty::F32,
            CT::F64 => Ty::F64,
            CT::Int(k) => Ty::Int(k),
            CT::List(a) => Ty::List(self.ty(a)),
            CT::Map(a, b) => {
                let a = self.ty(a);
                let b = self.ty(b);
                Ty::Map(a, b)
            }
            CT::Set(a) => Ty::Set(self.ty(a)),
            CT::Range(a) => Ty::Range(self.ty(a)),
            CT::Seq(a, m) => Ty::Seq(self.ty(a), item_mode(m)),
            CT::Lend(a, _) => return self.ty(a),
            CT::Tuple(ts) => Ty::Tuple(ts.iter().map(|x| self.ty(*x)).collect()),
            CT::Fn(ps, r) => {
                let ps = ps.iter().map(|(m, x)| self.pass_ty(*m, *x)).collect();
                Ty::Fn(ps, self.ty(r))
            }
            CT::Opt(a) => {
                // `R?` with `type R = int? where ...`, reached through a type argument. We can't
                // represent an optional inside an optional.
                let a = self.ty(a);
                if matches!(self.m.ty(a), Ty::Opt(_)) {
                    let n = self.said_name(t);
                    self.err(format!(
                        "internal error: `{n}` is an optional in an optional, which the \
                         checker should have refused"
                    ));
                }
                Ty::Opt(a)
            }
            CT::Res(a, b) => {
                let a = self.ty(a);
                let b = self.ty(b);
                Ty::Res(a, b)
            }
            CT::Adt(d, args) => return self.adt_ty(d, args),
            CT::Iface(..) => Ty::Dyn(self.iface(t)),
            CT::Param(n) => {
                let name = self.tys.param_names.get(&n).cloned().unwrap_or_default();
                self.err(format!(
                    "generic parameter `{name}` left after monomorphization"
                ));
                Ty::Void
            }
            CT::SelfTy => {
                self.err("`Self` left after monomorphization");
                Ty::Void
            }
            CT::Raw(a) => Ty::Raw(self.ty(a)),
            CT::CFn(ps, r) => {
                let ps = ps.iter().map(|x| self.ty(*x)).collect();
                Ty::CFn(ps, self.ty(r))
            }
            CT::Shared(a) => Ty::Shared(self.ty(a)),
            CT::Weak(a) => Ty::Weak(self.ty(a)),
            CT::Cell(a) => Ty::Cell(self.ty(a)),
            CT::Array(a, n) => {
                // The checker rejects all other lengths (E0433, E0439). If one does get here,
                // that's a bug, but it must not wrap around.
                let n = match self.ct(n) {
                    CT::Val(CV::Int(v)) => match u64::try_from(*v) {
                        Ok(v) if v <= limits::ARRAY_LEN => v,
                        _ => {
                            let n = self.said_name(t);
                            self.err(format!(
                                "internal error: `{n}`: the length of an array is not between \
                                 0 and 2^60, which the checker should have refused"
                            ));
                            0
                        }
                    },
                    _ => {
                        self.err("array length is not a constant after monomorphization");
                        0
                    }
                };
                Ty::Array(self.ty(a), n)
            }
            CT::Val(_) | CT::Poly(_) => {
                self.err("a value parameter used as a type");
                Ty::Void
            }
        };
        self.m.intern(zt)
    }

    /// How to pass a parameter of mode `m` and type `t`.
    pub fn pass_ty(&mut self, m: Mode, t: CTy) -> TyId {
        let zt = self.ty(t);
        match m {
            Mode::Mut => self.m.intern(Ty::Ptr(zt, true)),
            Mode::Read if !self.is_copy(t) => self.m.intern(Ty::Ptr(zt, false)),
            _ => zt,
        }
    }

    pub fn adt_generics(&self, d: DefId) -> Vec<NodeId> {
        self.p
            .type_info
            .get(&d)
            .map(|ti| ti.generics.clone())
            .unwrap_or_default()
    }

    pub fn adt_map(&self, d: DefId, args: &[CTy]) -> HashMap<NodeId, CTy> {
        self.adt_generics(d)
            .into_iter()
            .zip(args.iter().copied())
            .collect()
    }

    /// The base if it's a refined type, otherwise `None`.
    pub fn refined_base(&mut self, t: CTy) -> Option<CTy> {
        let CT::Adt(d, args) = self.ct(t).clone() else {
            return None;
        };
        let ti = self.p.type_info.get(&d)?;
        let Shape::Refined(b) = ti.shape else {
            return None;
        };
        let map = self.adt_map(d, &args);
        Some(self.tys.subst(b, &map, None))
    }

    /// Replaces every refined type inside `t` by its base. They have the same
    /// layout, so they can share instances: `Entry<str, Age>` is the same instance
    /// as `Entry<str, int>`.
    pub fn no_where(&mut self, t: CTy) -> CTy {
        work(1, &limits::LOWER);
        if let Some(b) = self.refined_base(t) {
            return self.no_where(b);
        }
        let all =
            |l: &mut Self, ts: &[CTy]| -> Vec<CTy> { ts.iter().map(|&x| l.no_where(x)).collect() };
        let c = match self.ct(t).clone() {
            CT::List(a) => CT::List(self.no_where(a)),
            CT::Set(a) => CT::Set(self.no_where(a)),
            CT::Range(a) => CT::Range(self.no_where(a)),
            CT::Opt(a) => CT::Opt(self.no_where(a)),
            CT::Shared(a) => CT::Shared(self.no_where(a)),
            CT::Weak(a) => CT::Weak(self.no_where(a)),
            CT::Cell(a) => CT::Cell(self.no_where(a)),
            CT::Raw(a) => CT::Raw(self.no_where(a)),
            CT::Seq(a, m) => CT::Seq(self.no_where(a), m),
            CT::Lend(a, m) => CT::Lend(self.no_where(a), m),
            CT::Array(a, n) => CT::Array(self.no_where(a), n),
            CT::Map(a, b) => CT::Map(self.no_where(a), self.no_where(b)),
            CT::Res(a, b) => CT::Res(self.no_where(a), self.no_where(b)),
            CT::Tuple(ts) => CT::Tuple(all(self, &ts)),
            CT::Adt(d, args) => CT::Adt(d, all(self, &args)),
            CT::Iface(d, args) => CT::Iface(d, all(self, &args)),
            CT::Fn(ps, r) => CT::Fn(
                ps.iter().map(|&(m, x)| (m, self.no_where(x))).collect(),
                self.no_where(r),
            ),
            CT::CFn(ps, r) => CT::CFn(all(self, &ps), self.no_where(r)),
            CT::Error
            | CT::Void
            | CT::Never
            | CT::Bool
            | CT::Char
            | CT::Str
            | CT::Bytes
            | CT::Duration
            | CT::Size
            | CT::F32
            | CT::F64
            | CT::Int(_)
            | CT::Param(_)
            | CT::SelfTy
            | CT::Val(_)
            | CT::Poly(_) => return t,
        };
        self.tys.intern(c)
    }

    /// Checks that value arguments are in range for the type of their parameter. The
    /// checker only sees `N + 1`; its value isn't known until an actual call.
    fn values_fit(&mut self, d: DefId, subs: &Subs) {
        for (g, t) in subs {
            let (Some(&pt), CT::Val(CV::Int(v))) = (self.p.lend.value_params.get(g), self.ct(*t))
            else {
                continue;
            };
            let v = *v;
            if let CT::Int(k) = self.p.types.get(pt) {
                if !k.fits(v) {
                    let loc = self.p.location(self.p.def(d).span);
                    let name = &self.p.def(d).name;
                    let of = self.p.types.param_names.get(g).map_or("", |n| n);
                    self.err(format!(
                        "{loc}: `{name}` is used with `{of}` = {v}, which is no `{}`",
                        k.name()
                    ));
                }
            }
        }
    }

    /// Gives up if `d` gets instantiated with types that are too large, or too often.
    /// An `f<T>` calling `f<List<T>>`, or a type `R<T>` with a field of type
    /// `R<List<T>>?`, never ends. Generic functions that each call one another twice
    /// with larger types do end, but too late. The first limit applies to a single such
    /// instance, the second to how many there may be.
    fn ends(&mut self, d: DefId, args: &[CTy]) {
        if let Some(by) = self.lowering {
            self.asked.entry(d).or_default().insert(by);
        }
        // Count parts the same way as `zex check` (`Types::size`), so that both reject
        // the same instances.
        let sizes: Vec<usize> = args.iter().map(|&t| self.tys.size(t)).collect();
        let n = sizes.iter().fold(0, |n: usize, &s| n.saturating_add(s));
        if n <= 8 {
            return;
        }
        let many = self.large.entry(d).or_default();
        *many += 1;
        let many = *many;
        // Blame the code that uses the library, not the library itself.
        let lib = self.p.modules[self.p.def(d).module].is_lib;
        let more = if lib { 2 } else { 1 };
        // `zex check` limits each argument separately (`sizes.rs`). Anything it accepted
        // has to pass here too.
        let most = sizes.into_iter().max().unwrap_or(0);
        let parts = limits::arg_parts(lib);
        let (large, too_many) = (most > parts, many > 5000 * more);
        if !large && !too_many {
            return;
        }
        limits::at(self.p.def(d).span);
        let name = self.p.def(d).name.clone();
        if self.needs_itself(d) {
            limits::stop(
                format!("`{name}` needs itself for ever larger types, without an end"),
                "let it call itself, or hold itself, with the type parameters it has",
            );
        }
        let what = match large {
            true => format!("`{name}` is wanted for a type of more than {parts} parts"),
            false => format!("`{name}` is wanted for more than {} types", 5000 * more),
        };
        limits::stop(
            what,
            "each list of type arguments makes another copy of a generic function or type; \
             make fewer generic functions pass larger types on to each other",
        );
    }

    /// Whether a new instance of `d` was caused by lowering `d` itself,
    /// directly or through a chain of functions whose instances it asked for,
    /// or by the fields of `d`.
    fn needs_itself(&self, d: DefId) -> bool {
        if self.in_progress.iter().any(|(x, _)| *x == d) {
            return true;
        }
        let mut seen = HashSet::new();
        let mut work: Vec<DefId> = self.asked.get(&d).into_iter().flatten().copied().collect();
        while let Some(x) = work.pop() {
            if x == d {
                return true;
            }
            if seen.insert(x) {
                work.extend(self.asked.get(&x).into_iter().flatten().copied());
            }
        }
        false
    }

    fn adt_ty(&mut self, d: DefId, args: Vec<CTy>) -> TyId {
        let t = self.tys.intern(CT::Adt(d, args.clone()));
        if let Some(b) = self.refined_base(t) {
            return self.ty(b);
        }
        // Create one instance per layout, with refined types resolved. It's named after
        // whichever arguments came first.
        let written = args;
        let args: Vec<CTy> = written.iter().map(|&a| self.no_where(a)).collect();
        let key = (d, args.clone());
        if let Some(&a) = self.adt_cache.get(&key) {
            return self.m.intern(Ty::Adt(a));
        }
        // The parts of the arguments as written, which is what `zex check` counts.
        self.ends(d, &written);
        self.values_fit(d, &self.subs_for(d, &args));
        let id = AdtId(self.m.adts.len() as u32);
        let name = self.cty_name(t);
        let is_view = self.p.type_info.get(&d).is_some_and(|ti| ti.is_view);
        self.m.adts.push(AdtDef {
            name,
            kind: AdtKind::Record(Vec::new()),
            layout: self
                .p
                .type_info
                .get(&d)
                .map(|i| i.layout)
                .unwrap_or_default(),
            user_drop: None,
            own_clone: self.p.own_clone(d).is_some(),
            lib: self.p.modules[self.p.def(d).module].is_lib,
            view: is_view,
        });
        self.adt_src.push(key.clone());
        self.adt_cache.insert(key.clone(), id);
        let zt = self.m.intern(Ty::Adt(id));
        self.ty_cache.insert(t, zt);
        let plain = self.tys.intern(CT::Adt(d, args.clone()));
        self.ty_cache.insert(plain, zt);
        self.ct_of.entry(zt).or_insert(plain);
        self.in_progress.insert(key.clone());
        let map = self.adt_map(d, &args);
        let shape = self.p.type_info.get(&d).map(|ti| ti.shape.clone());
        let kind = match shape {
            Some(Shape::Record(fs)) => {
                let mut out = Vec::new();
                for (i, f) in fs.iter().enumerate() {
                    let ft = self.tys.subst(f.ty, &map, None);
                    let ty = self.field_ty(id, None, i as u32, ft, is_view, f.mode);
                    out.push(FieldDef {
                        name: f.name.clone(),
                        ty,
                    });
                }
                AdtKind::Record(out)
            }
            Some(Shape::Choice(vs)) => {
                let mut out = Vec::new();
                for (vi, v) in vs.iter().enumerate() {
                    let mut fields = Vec::new();
                    for (i, f) in v.fields.iter().flatten().enumerate() {
                        let ft = self.tys.subst(f.ty, &map, None);
                        let ty = self.field_ty(id, Some(vi as u32), i as u32, ft, false, f.mode);
                        fields.push(FieldDef {
                            name: f.name.clone(),
                            ty,
                        });
                    }
                    out.push(VariantDef {
                        name: v.name.clone(),
                        value: v.value,
                        fields,
                    });
                }
                AdtKind::Choice(out)
            }
            // Only used behind pointers.
            Some(Shape::Opaque) => AdtKind::Record(Vec::new()),
            _ => {
                self.err(format!("type `{}` has no shape", self.p.def(d).name));
                AdtKind::Record(Vec::new())
            }
        };
        self.m.adts[id.ix()].kind = kind;
        self.m.known.forget();
        self.in_progress.remove(&key);
        // The user's `drop` method (spec §17).
        if let Some(ti) = self.p.type_info.get(&d) {
            if ti.impls.contains(&self.p.wk.drop) {
                if let Some(&md) = ti.methods.get("drop") {
                    let subs = self.subs_for(d, &args);
                    let f = self.inst(md, subs, None);
                    self.m.adts[id.ix()].user_drop = Some(f);
                    self.m.known.forget();
                }
            }
        }
        zt
    }

    /// Types declared `unsafe Send` (spec §31.1), with their type arguments. Only
    /// needed if the program starts threads or tasks.
    pub fn promised(&mut self) -> HashMap<AdtId, Vec<TyId>> {
        let mut out = HashMap::new();
        if self.starts.is_empty() {
            return out;
        }
        for (i, (d, args)) in self.adt_src.clone().into_iter().enumerate() {
            let says = self
                .p
                .type_info
                .get(&d)
                .is_some_and(|ti| ti.impls.contains(&self.p.wk.send));
            if says {
                let args = args.iter().map(|&a| self.ty(a)).collect();
                out.insert(AdtId(i as u32), args);
            }
        }
        out
    }

    /// Readable name of a concrete checker type in ZIR terms, for naming functions and
    /// types. In messages, use `said_name` instead.
    pub fn cty_name(&self, t: CTy) -> String {
        zex_check::program::zir_ty_name(self.types_of(t), &self.p.defs, t)
    }

    /// The type as the program writes it, for messages.
    pub fn said_name(&self, t: CTy) -> String {
        zex_check::program::ty_name(self.types_of(t), &self.p.defs, t)
    }

    /// Same for a ZIR type (see `written`).
    pub fn written_name(&self, t: TyId) -> String {
        written(self.p, &self.tys, &self.ct_of, &self.m, t)
    }

    fn types_of(&self, t: CTy) -> &zex_check::types::Types {
        types_of(self.p, &self.tys, t)
    }

    fn field_ty(
        &mut self,
        id: AdtId,
        variant: Option<u32>,
        index: u32,
        ft: CTy,
        is_view: bool,
        mode: Mode,
    ) -> TyId {
        if self.inline_holds_open(ft) {
            self.boxed.insert((id, variant, index));
            let inner = self.ty(ft);
            return self.m.intern(Ty::Box(inner));
        }
        let zt = self.ty(ft);
        if is_view && (mode == Mode::Mut || mode == Mode::Read && !self.is_copy(ft)) {
            return self.m.intern(Ty::Ptr(zt, mode == Mode::Mut));
        }
        zt
    }

    /// Whether a field of this type directly contains a type that's still being laid
    /// out, with no pointer in between, i.e. is recursive.
    fn inline_holds_open(&mut self, t: CTy) -> bool {
        work(1, &limits::LOWER);
        // A refined type has the layout of its base.
        if let Some(b) = self.refined_base(t) {
            return self.inline_holds_open(b);
        }
        match self.ct(t).clone() {
            // Instances are keyed by arguments with refined types resolved (see `adt_ty`). If
            // `R` is a refined `int`, then inside `G<int>`, `G<R>` is that same instance, so
            // the type contains itself.
            CT::Adt(d, args) => {
                let args: Vec<CTy> = args.iter().map(|&a| self.no_where(a)).collect();
                self.in_progress.contains(&(d, args))
            }
            CT::Tuple(ts) => ts.iter().any(|x| self.inline_holds_open(*x)),
            // Laid out in place, matching `ty_uncached`.
            CT::Opt(a) | CT::Array(a, _) | CT::Range(a) | CT::Cell(a) | CT::Lend(a, _) => {
                self.inline_holds_open(a)
            }
            CT::Res(a, b) => self.inline_holds_open(a) || self.inline_holds_open(b),
            // Behind a pointer, or has no parts.
            CT::List(_)
            | CT::Map(..)
            | CT::Set(_)
            | CT::Seq(..)
            | CT::Fn(..)
            | CT::CFn(..)
            | CT::Iface(..)
            | CT::Shared(_)
            | CT::Weak(_)
            | CT::Raw(_)
            | CT::Error
            | CT::Void
            | CT::Never
            | CT::Bool
            | CT::Char
            | CT::Str
            | CT::Bytes
            | CT::Duration
            | CT::Size
            | CT::F32
            | CT::F64
            | CT::Int(_)
            | CT::Val(_)
            | CT::Poly(_) => false,
            // Left over after monomorphization; `ty` rejects these.
            CT::Param(_) | CT::SelfTy => false,
        }
    }

    pub fn is_boxed(&self, a: AdtId, variant: Option<u32>, field: u32) -> bool {
        self.boxed.contains(&(a, variant, field))
    }

    /// Type arguments for the methods of a type: maps its generics to `args`.
    pub fn subs_for(&self, d: DefId, args: &[CTy]) -> Subs {
        let mut s: Subs = self
            .adt_generics(d)
            .into_iter()
            .zip(args.iter().copied())
            .collect();
        s.sort();
        s
    }

    /// For the method `m` of the type `t`, which is `d<args>`, the arguments to
    /// instantiate it with. It's either the type's own method, or a default method of
    /// an interface with the type as its `Self`.
    pub fn of_type(&mut self, m: DefId, d: DefId, args: &[CTy], t: CTy) -> (Subs, Option<CTy>) {
        let p = self.p;
        let DefKind::IfaceMethod { owner, .. } = p.def(m).kind else {
            return (self.subs_for(d, args), None);
        };
        let mut s = Subs::new();
        if let (Some(ii), Some(given)) = (p.iface_info.get(&owner), p.iface_args.get(&(d, owner))) {
            let map = self.adt_map(d, args);
            for (&g, &a) in ii.generics.iter().zip(given) {
                s.push((g, self.tys.subst(a, &map, Some(t))));
            }
            s.sort();
        }
        (s, Some(t))
    }

    // ---- interfaces

    /// All methods of an interface and its superinterfaces, by name.
    pub fn iface_methods(&self, d: DefId) -> Vec<(String, DefId)> {
        let mut out: Vec<(String, DefId)> = Vec::new();
        // `all_ifaces` is the only traversal of superinterfaces.
        for x in zex_check::program::all_ifaces(&self.p.iface_info, d) {
            if let Some(ii) = self.p.iface_info.get(&x) {
                for (n, m) in &ii.methods {
                    if !out.iter().any(|(o, _)| o == n) {
                        out.push((n.clone(), *m));
                    }
                }
            }
        }
        out
    }

    pub fn iface(&mut self, t: CTy) -> IfaceId {
        if let Some(&i) = self.iface_cache.get(&t) {
            return i;
        }
        let CT::Iface(d, args) = self.ct(t).clone() else {
            self.err("not an interface type");
            return IfaceId(0);
        };
        let id = IfaceId(self.m.ifaces.len() as u32);
        self.m.ifaces.push(IfaceDef {
            name: self.cty_name(t),
            methods: Vec::new(),
        });
        self.iface_src.push(t);
        self.iface_defs.push(Vec::new());
        self.iface_cache.insert(t, id);
        let map: HashMap<NodeId, CTy> = self
            .p
            .iface_info
            .get(&d)
            .map(|ii| {
                ii.generics
                    .iter()
                    .copied()
                    .zip(args.iter().copied())
                    .collect()
            })
            .unwrap_or_default();
        // Type arguments that `d` passes to its superinterfaces: `interface J: Get<str>`.
        let mut all = map.clone();
        for ((_, s), given) in self.p.iface_args.iter().filter(|(k, _)| k.0 == d) {
            let gs = self.p.iface_info.get(s).map(|i| i.generics.clone());
            for (g, &a) in gs.unwrap_or_default().into_iter().zip(given) {
                all.insert(g, self.tys.subst(a, &map, Some(t)));
            }
        }
        let map = all;
        let mut methods = Vec::new();
        let mut defs = Vec::new();
        for (name, md) in self.iface_methods(d) {
            let Some(sig) = self.p.fn_sigs.get(&md).cloned() else {
                continue;
            };
            if !sig.generics.is_empty() {
                continue;
            }
            let mut params = Vec::new();
            let mut ok = true;
            for pi in &sig.params {
                if self.tys.mentions_self(pi.ty) {
                    ok = false;
                }
                let pt = self.tys.subst(pi.ty, &map, Some(t));
                params.push(self.pass_ty(pi.mode, pt));
            }
            let rt = self.tys.subst(sig.ret, &map, Some(t));
            if !ok {
                // Can't be called through `dyn` (spec §13.4), so it's not in the table.
                continue;
            }
            // A method that lends or yields takes a continuation, just like any other
            // function of that kind.
            let ret = match self.gen_of(rt) {
                Some(g) => {
                    params.push(self.k_ty(g));
                    self.gen_ret_ty(g)
                }
                None => self.ty(rt),
            };
            let recv = match sig.self_mode {
                Some(Mode::Mut) => ItemMode::Mut,
                Some(Mode::Own) => ItemMode::Own,
                _ => ItemMode::Read,
            };
            methods.push(IfaceMethod {
                name,
                params,
                ret,
                recv,
                up: false,
            });
            defs.push(md);
        }
        self.m.ifaces[id.ix()].methods = methods;
        self.iface_defs[id.ix()] = defs;
        id
    }

    /// Vtable for the concrete type `ty` as a value of the interface type `it`.
    pub fn vtable(&mut self, ty: CTy, it: CTy) -> VtableId {
        let iface = self.iface(it);
        if let Some(&v) = self.vt_cache.get(&(ty, iface)) {
            return v;
        }
        let id = VtableId(self.m.vtables.len() as u32);
        let zt = self.ty(ty);
        let free = self.glue(zt, GlueKind::Free);
        self.m.vtables.push(Vtable {
            iface,
            ty: zt,
            methods: Vec::new(),
            free,
            lent: false,
        });
        self.vt_cache.insert((ty, iface), id);
        for k in 0..self.m.ifaces[iface.ix()].methods.len() {
            let f = self.table_entry(id, ty, it, k);
            self.m.vtables[id.ix()].methods.push(f);
        }
        id
    }

    /// The function at index `k` of the vtable `vt`, for `ty` as the interface type `it`.
    fn table_entry(&mut self, vt: VtableId, ty: CTy, it: CTy, k: usize) -> FuncId {
        let (iface, zt) = (self.m.vtables[vt.ix()].iface, self.m.vtables[vt.ix()].ty);
        let extra = self.extras.get(&(iface, k)).copied();
        if extra == Some(Extra::Show) {
            return self.glue(zt, GlueKind::ToStr);
        }
        let im = self.m.ifaces[iface.ix()].methods[k].clone();
        // With `own self`, it gets a pointer to the data and destroys it.
        let recv = self.m.intern(Ty::Ptr(zt, im.recv != ItemMode::Read));
        let mut params = vec![recv];
        params.extend(im.params.iter().copied());
        let name = format!(
            "{}.{}${}",
            self.cty_name(ty),
            im.name,
            self.m.ifaces[iface.ix()].name
        );
        let func = self.new_func(name, FuncKind::Glue, &params, im.ret, String::new());
        self.queue.push_back(match extra {
            Some(Extra::Up(to)) => Job::Up { func, ty, to },
            _ => Job::Shim {
                func,
                ty,
                iface: it,
                name: im.name,
            },
        });
        func
    }

    /// Position of `what` in the vtable for the interface type `it`.
    pub fn extra(&mut self, it: CTy, what: Extra) -> (IfaceId, u32) {
        let id = self.iface(it);
        if let Some((at, _)) = self.extras.iter().find(|x| x.0 .0 == id && *x.1 == what) {
            return (id, at.1 as u32);
        }
        let k = self.m.ifaces[id.ix()].methods.len();
        // Contains a space, so it can't clash with a method.
        let (name, params, ret) = match what {
            Extra::Up(to) => (format!("as {}", self.cty_name(to)), Vec::new(), self.ty(to)),
            Extra::Show => ("as text".into(), vec![self.bool_t()], self.str_t()),
        };
        self.m.ifaces[id.ix()].methods.push(IfaceMethod {
            name,
            params,
            ret,
            recv: ItemMode::Read,
            up: matches!(what, Extra::Up(_)),
        });
        self.extras.insert((id, k), what);
        // Existing tables, in a deterministic order.
        let mut there: Vec<(VtableId, CTy)> = self
            .vt_cache
            .iter()
            .filter(|x| x.0 .1 == id)
            .map(|x| (*x.1, x.0 .0))
            .collect();
        there.sort();
        for (vt, ty) in there {
            let f = self.table_entry(vt, ty, it, k);
            self.m.vtables[vt.ix()].methods.push(f);
        }
        (id, k as u32)
    }

    /// The type representing an allocator: `*Record` from lib/alloc/block.zex.
    pub fn record_t(&mut self) -> TyId {
        self.result_of("block.current")
    }

    /// `Hasher` from lib/std/hash.zex.
    pub fn hasher_t(&mut self) -> TyId {
        self.result_of("hash.start")
    }

    /// Return type of the library function with this `@lang` name.
    pub fn result_of(&mut self, name: &str) -> TyId {
        let d = self.lib_fn(name);
        match d.and_then(|d| self.p.fn_sigs.get(&d)).map(|s| s.ret) {
            Some(t) => self.ty(t),
            None => self.void(),
        }
    }

    /// The glue of kind `kind` for type `t`, created on first use.
    pub fn glue(&mut self, t: TyId, kind: GlueKind) -> FuncId {
        if let Some(&f) = self.m.glue.get(&(t, kind)) {
            return f;
        }
        let tn = self.m.ty_name(t);
        let ends = matches!(
            kind,
            GlueKind::Drop | GlueKind::Parts | GlueKind::Free | GlueKind::Rehome
        );
        let pt = self.m.intern(Ty::Ptr(t, ends));
        let b = self.bool_t();
        let s = self.str_t();
        let i = self.int_t();
        let (name, params, ret) = match kind {
            GlueKind::Drop => (format!("drop${tn}"), vec![pt], self.void()),
            GlueKind::Parts => (format!("parts${tn}"), vec![pt], self.void()),
            GlueKind::Free => (format!("free${tn}"), vec![pt], self.void()),
            GlueKind::ToStr => (format!("to_str${tn}"), vec![pt, b], s),
            GlueKind::Eq => (format!("eq${tn}"), vec![pt, pt], b),
            GlueKind::Cmp => (format!("cmp${tn}"), vec![pt, pt], i),
            GlueKind::Hash => {
                let h = self.hasher_t();
                let h = self.m.intern(Ty::Ptr(h, true));
                (format!("hash${tn}"), vec![pt, h], self.void())
            }
            GlueKind::Clone => (format!("clone${tn}"), vec![pt], t),
            GlueKind::Rehome => {
                let to = self.record_t();
                (format!("rehome${tn}"), vec![pt, to], self.void())
            }
            GlueKind::Move => {
                // Has to match `zx_vt`, where `to` and the result are `*u8`.
                let byte = self.m.intern(Ty::Int(IntK::U8));
                let (p, b) = (self.m.intern(Ty::Raw(t)), self.m.intern(Ty::Raw(byte)));
                (format!("move${tn}"), vec![p, b], b)
            }
        };
        let f = self.new_func(name, FuncKind::Glue, &params, ret, String::new());
        self.m.glue.insert((t, kind), f);
        self.queue.push_back(Job::Glue(t, kind, f));
        f
    }

    // ---- functions

    pub fn unique_name(&mut self, base: String) -> String {
        if self.names.insert(base.clone()) {
            return base;
        }
        // Smaller suffixes were already taken last time.
        let mut i = self.same_name.get(&base).copied().unwrap_or(2);
        loop {
            let n = format!("{base}#{i}");
            i += 1;
            if self.names.insert(n.clone()) {
                self.same_name.insert(base, i);
                return n;
            }
        }
    }

    /// Adds a function with its parameters but no blocks yet.
    pub fn new_func(
        &mut self,
        name: String,
        kind: FuncKind,
        params: &[TyId],
        ret: TyId,
        loc: String,
    ) -> FuncId {
        let name = self.unique_name(name);
        let mut locals = vec![LocalDecl {
            ty: ret,
            kind: LocalKind::Ret,
            name: None,
        }];
        for &p in params {
            locals.push(LocalDecl {
                ty: p,
                kind: LocalKind::Plain,
                name: None,
            });
        }
        work(20, &limits::LOWER);
        self.m.spans.push(limits::here());
        let id = FuncId(self.m.funcs.len() as u32);
        self.m.funcs.push(Func {
            name,
            kind,
            params: params.len(),
            locals,
            blocks: Vec::new(),
            loc,
            lib: false,
            fresh: false,
            cleaning: false,
            grouped: false,
            pure: false,
            hint: Hint::None,
        });
        id
    }

    /// If the return type makes it a generator, what kind.
    pub fn gen_of(&mut self, rt: CTy) -> Option<Gen> {
        match self.ct(rt).clone() {
            CT::Seq(a, m) => Some(Gen {
                item: a,
                mode: item_mode(m),
                lend: false,
                err: None,
            }),
            CT::Lend(a, m) => Some(Gen {
                item: a,
                mode: item_mode(m),
                lend: true,
                err: None,
            }),
            CT::Res(x, e) => match self.ct(x).clone() {
                CT::Lend(a, m) => Some(Gen {
                    item: a,
                    mode: item_mode(m),
                    lend: true,
                    err: Some(e),
                }),
                _ => None,
            },
            _ => None,
        }
    }

    /// The signature of a function instance.
    pub fn sig(&mut self, d: DefId, fr: &Frame) -> Sig {
        let Some(s) = self.p.fn_sigs.get(&d).cloned() else {
            self.err(format!("no signature for `{}`", self.p.def(d).name));
            return Sig {
                params: Vec::new(),
                ret: zex_check::types::VOID,
                gen: None,
            };
        };
        let mut params = Vec::new();
        if let Some(m) = s.self_mode {
            let st = self.self_param_ty(d, fr);
            params.push((m, st));
        }
        for pi in &s.params {
            let t = self.subst(pi.ty, fr);
            params.push((pi.mode, t));
        }
        let ret = self.subst(s.ret, fr);
        let gen = self.gen_of(ret);
        Sig { params, ret, gen }
    }

    /// The type of `self` in a method instance.
    pub fn self_param_ty(&mut self, d: DefId, fr: &Frame) -> CTy {
        if let Some(t) = fr.self_ty {
            return t;
        }
        match self.p.def(d).kind {
            DefKind::Method { owner, .. } => {
                let args: Vec<CTy> = self
                    .adt_generics(owner)
                    .iter()
                    .map(|g| {
                        fr.subs
                            .get(g)
                            .copied()
                            .unwrap_or_else(|| self.tys.intern(CT::Param(*g)))
                    })
                    .collect();
                self.tys.intern(CT::Adt(owner, args))
            }
            _ => {
                self.err("`self` outside a method");
                zex_check::types::VOID
            }
        }
    }

    /// Parameter and result types of a signature in ZIR.
    pub fn zsig(&mut self, s: &Sig) -> (Vec<TyId>, TyId) {
        let mut ps: Vec<TyId> = s.params.iter().map(|(m, t)| self.pass_ty(*m, *t)).collect();
        let ret = match s.gen {
            Some(g) => {
                ps.push(self.k_ty(g));
                self.gen_ret_ty(g)
            }
            None => self.ty(s.ret),
        };
        (ps, ret)
    }

    /// How a generator passes an item to its body.
    pub fn item_ty(&mut self, g: Gen) -> TyId {
        let t = self.ty(g.item);
        match g.mode {
            ItemMode::Read => {
                if self.is_copy(g.item) && !g.lend {
                    t
                } else {
                    self.m.intern(Ty::Ptr(t, false))
                }
            }
            ItemMode::Mut => self.m.intern(Ty::Ptr(t, true)),
            ItemMode::Own => t,
        }
    }

    /// Type of the continuation: `fn(item) -> i32`.
    pub fn k_ty(&mut self, g: Gen) -> TyId {
        let it = self.item_ty(g);
        let i = self.i32_t();
        self.m.intern(Ty::Fn(vec![it], i))
    }

    pub fn gen_ret_ty(&mut self, g: Gen) -> TyId {
        let i = self.i32_t();
        match g.err {
            Some(e) => {
                let e = self.ty(e);
                self.m.intern(Ty::Res(i, e))
            }
            None => i,
        }
    }

    pub fn fn_name(&self, d: DefId, subs: &Subs, self_ty: Option<CTy>) -> String {
        let def = self.p.def(d);
        let mut s = match def.kind {
            DefKind::Method { owner, .. } | DefKind::IfaceMethod { owner, .. } => {
                let o = match self_ty {
                    Some(t) => self.cty_name(t),
                    None => {
                        let gs = self.adt_generics(owner);
                        let args: Vec<String> = gs
                            .iter()
                            .filter_map(|g| subs.iter().find(|(n, _)| n == g))
                            .map(|(_, t)| self.cty_name(*t))
                            .collect();
                        if args.is_empty() {
                            self.p.def(owner).name.clone()
                        } else {
                            format!("{}<{}>", self.p.def(owner).name, args.join(", "))
                        }
                    }
                };
                format!("{o}.{}", def.name)
            }
            _ => def.name.clone(),
        };
        let m = &self.p.modules[def.module];
        if m.is_prelude {
            s = format!("prelude.{s}");
        } else if def.module != self.p.root_module {
            s = format!("{}.{s}", m.name);
        }
        let own_generics: Vec<NodeId> = self
            .p
            .fn_sigs
            .get(&d)
            .map(|sg| sg.generics.iter().map(|g| g.0).collect())
            .unwrap_or_default();
        let args: Vec<String> = subs
            .iter()
            .filter(|(n, _)| own_generics.contains(n))
            .map(|(_, t)| self.cty_name(*t))
            .collect();
        if !args.is_empty() {
            s = format!("{s}<{}>", args.join(", "));
        }
        s
    }

    /// Instantiates the user function `d` with the type arguments `subs`.
    pub fn inst(&mut self, d: DefId, subs: Subs, self_ty: Option<CTy>) -> FuncId {
        // A method has a single instance per set of type arguments, no matter
        // how it gets called.
        let self_ty = match self.p.def(d).kind {
            DefKind::Method { .. } => None,
            _ => self_ty,
        };
        let key = InstKey {
            def: d,
            subs,
            self_ty,
        };
        if let Some(&f) = self.insts.get(&key) {
            return f;
        }
        let args: Vec<CTy> = key.subs.iter().map(|s| s.1).collect();
        self.ends(d, &args);
        self.values_fit(d, &key.subs);
        let fr = Frame {
            subs: key.subs.iter().copied().collect(),
            self_ty: key.self_ty,
        };
        let s = self.sig(d, &fr);
        let (mut ps, ret) = self.zsig(&s);
        if self.at_caller(d) {
            // A generator's continuation must remain last.
            let i = ps.len() - usize::from(s.gen.is_some());
            let at = self.at_t();
            ps.insert(i, at);
        }
        // Lowering the types of the signature can reach a `drop` method, which may be
        // this very function.
        if let Some(&f) = self.insts.get(&key) {
            return f;
        }
        let name = self.fn_name(d, &key.subs, key.self_ty);
        let kind = if s.gen.is_some() {
            FuncKind::Generator
        } else {
            FuncKind::User
        };
        let loc = self.p.location(self.p.def(d).span);
        let outer = limits::at(self.p.def(d).span);
        let f = self.new_func(name, kind, &ps, ret, loc);
        limits::at(outer);
        self.m.funcs[f.ix()].lib = self.p.modules[self.p.def(d).module].is_lib;
        self.m.funcs[f.ix()].fresh = self.marked(d, "fresh");
        let starts = [
            "task.spawn",
            "task.spawn_in",
            "task.loose",
            "thread.spawn",
            "thread.spawn_fallible",
            "thread.spawn_in",
            "thread.spawn_in_fallible",
            "thread.loose",
        ];
        if starts.iter().any(|n| self.lib_fn(n) == Some(d)) {
            self.starts.insert(f);
        }
        if self.p.is_blocking(d) {
            self.starts.insert(f);
            self.blocking.insert(f);
        }
        let side = zex_check::program::SIDE_BY_SIDE;
        if side.iter().any(|n| self.lib_fn(n) == Some(d)) {
            self.side_by_side.insert(f);
        }
        let grouped = [
            "task.spawn_in",
            "task.loose",
            "thread.spawn_in",
            "thread.spawn_in_fallible",
            "thread.loose",
        ];
        self.m.funcs[f.ix()].grouped = grouped.iter().any(|n| self.lib_fn(n) == Some(d));
        if self.marked(d, "no_overflow") {
            self.sure.push(f);
        }
        self.m.funcs[f.ix()].pure = self.marked(d, "pure")
            && key
                .subs
                .first()
                .is_some_and(|(_, t)| matches!(self.ct(*t), CT::Str | CT::Bytes));
        self.m.funcs[f.ix()].hint = if self.marked(d, "cold") {
            Hint::Cold
        } else if self.marked(d, "noinline") {
            Hint::Noinline
        } else if self.marked(d, "inline") {
            Hint::Inline
        } else {
            Hint::None
        };
        self.insts.insert(key.clone(), f);
        self.queue.push_back(Job::Inst(key, f));
        f
    }

    /// The C function for `d`, which is declared `extern "C"`: either the external one,
    /// or the one through which C calls a body written in Zex.
    pub fn c_func(&mut self, d: DefId) -> CFuncId {
        if let Some(&c) = self.cfuncs.get(&d) {
            return c;
        }
        let p = self.p;
        let decl = p.fn_decl(d);
        let name = p.def(d).name.clone();
        let sig = self.sig(d, &Frame::default());
        let params = sig.params.iter().map(|x| self.ty(x.1)).collect();
        let ret = self.ty(sig.ret);
        let body = decl.body.as_ref().map(|_| self.inst(d, Vec::new(), None));
        let link = match body {
            None => Some(name.clone()),
            Some(_) => {
                let a = decl.annotations.iter().find(|a| a.is("export"));
                a.and_then(|a| a.text())
            }
        };
        let c = CFunc {
            link,
            name,
            params,
            variadic: decl.variadic,
            ret,
            body,
            lib: true,
        };
        // Two modules may declare the same C function.
        let cs = &mut self.m.cfuncs;
        let same = |x: &CFunc| {
            CFunc {
                lib: true,
                ..x.clone()
            } == c
        };
        let i = cs.iter().position(same).unwrap_or_else(|| {
            cs.push(c);
            cs.len() - 1
        });
        cs[i].lib &= p.modules[p.def(d).module].is_lib;
        let id = CFuncId(i as u32);
        self.cfuncs.insert(d, id);
        id
    }

    /// A statement that marks the line where `sp` starts.
    pub fn line_mark(&mut self, sp: zex_syntax::span::Span) -> Stmt {
        let file = self.p.sm.file(sp.file);
        let files = &mut self.m.files;
        let lib_files = &mut self.m.lib_files;
        let f = *self.files.entry(sp.file).or_insert_with(|| {
            files.push(file.name.clone());
            if file.lib {
                lib_files.insert(files.len() as u32 - 1);
            }
            files.len() as u32 - 1
        });
        Stmt::Line(f, file.line_col(sp.lo).0 as u32)
    }

    /// Like `inst`, for users that can't check the `where` conditions on the parameters
    /// themselves: function values and vtables.
    pub fn inst_checked(&mut self, d: DefId, subs: Subs, self_ty: Option<CTy>) -> FuncId {
        let f = self.inst(d, subs.clone(), self_ty);
        let p = self.p;
        if p.fn_decl(d).params.iter().all(|q| q.where_clause.is_none()) {
            return f;
        }
        if let Some(&g) = self.checked.get(&f) {
            return g;
        }
        let self_ty = match p.def(d).kind {
            DefKind::Method { .. } => None,
            _ => self_ty,
        };
        let key = InstKey {
            def: d,
            subs,
            self_ty,
        };
        let fr = Frame {
            subs: key.subs.iter().copied().collect(),
            self_ty,
        };
        let s = self.sig(d, &fr);
        let (ps, ret) = self.zsig(&s);
        let name = format!("{}$checked", self.m.funcs[f.ix()].name);
        let g = self.new_func(name, FuncKind::Glue, &ps, ret, String::new());
        self.checked.insert(f, g);
        self.queue.push_back(Job::Checked(key, g, f));
        g
    }

    /// A function value for `target`, whose code takes an environment it doesn't use.
    pub fn thunk(
        &mut self,
        key: String,
        target: ThunkTarget,
        params: &[TyId],
        owns: Vec<bool>,
        ret: TyId,
    ) -> FuncId {
        if let Some(&f) = self.thunks.get(&key) {
            return f;
        }
        // The unused environment.
        let mut ps = vec![self.at_t()];
        ps.extend(params.iter().copied());
        let f = self.new_func(
            format!("thunk${key}"),
            FuncKind::Glue,
            &ps,
            ret,
            String::new(),
        );
        self.thunks.insert(key, f);
        self.queue.push_back(Job::Thunk {
            func: f,
            target,
            owns,
        });
        f
    }

    pub fn global(&mut self, d: DefId) -> GlobalId {
        if let Some(&g) = self.statics.get(&d) {
            return g;
        }
        let t = self
            .p
            .const_tys
            .get(&d)
            .copied()
            .unwrap_or(zex_check::types::VOID);
        let zt = self.ty(t);
        let p = self.p;
        let def = p.def(d);
        let anns = match def.kind {
            DefKind::Static { item } => p.item(def.module, item).annotations.as_slice(),
            _ => &[],
        };
        let per_thread = anns.iter().any(|a| a.is("thread_local"));
        let value = &p.static_decl(d).value;
        let mut data = self.data(value, zt);
        // If it's large but not spelled out in the source, fill it in with code to keep
        // the program file small. Per-thread statics always need that.
        let written = matches!(value.kind, zex_syntax::ast::ExprKind::List(_));
        if !per_thread && !written && self.m.layout(zt).0 > BIG_DATA {
            data = data.filter(Data::is_zero);
        }
        let g = GlobalId(self.m.globals.len() as u32);
        self.m.globals.push(Global {
            data,
            lib: p.modules[def.module].is_lib,
            name: def.name.clone(),
            ty: zt,
            mutable: p.static_decl(d).is_var,
            per_thread,
            ctx: zex_check::collect::lang_name(anns, p.modules[def.module].is_lib)
                .and_then(|n| n.strip_prefix("ctx.").map(str::to_string)),
            align: anns
                .iter()
                .find(|a| a.is("align"))
                .and_then(zex_check::ffi::align_arg),
        });
        self.statics.insert(d, g);
        g
    }
}

pub fn item_mode(m: Mode) -> ItemMode {
    match m {
        Mode::Mut => ItemMode::Mut,
        Mode::Own => ItemMode::Own,
        _ => ItemMode::Read,
    }
}

fn lib_fns(p: &Program) -> HashMap<String, DefId> {
    let mut out = HashMap::new();
    for (i, def) in p.defs.iter().enumerate() {
        let d = DefId(i as u32);
        if !p.modules[def.module].is_lib
            || !matches!(def.kind, DefKind::Fn { .. } | DefKind::Method { .. })
        {
            continue;
        }
        let f = p.fn_decl(d);
        if f.body.is_some() {
            let lib = p.modules[def.module].is_lib;
            if let Some(n) = zex_check::collect::lang_name(&f.annotations, lib) {
                out.insert(n, d);
            }
        }
    }
    out
}

/// Whether the call is one of the `allocator` functions (spec §21.2).
pub fn is_allocator(p: &Program, k: &zex_check::program::CallKind) -> bool {
    let zex_check::program::CallKind::Fn(d) = k else {
        return false;
    };
    let def = p.def(*d);
    def.name == "allocator" && p.modules[def.module].lib_named("alloc.region")
}

fn collect_defaults(p: &Program) -> HashMap<NodeId, &Expr> {
    use zex_syntax::ast::{FnDecl, ItemKind, Member, TypeBody};
    let mut out = HashMap::new();
    for m in &p.modules {
        for it in &m.ast.items {
            let fns: Vec<&FnDecl> = match &it.kind {
                ItemKind::Fn(fd) => vec![fd],
                ItemKind::Interface(i) => i.methods.iter().collect(),
                ItemKind::Type(t) => {
                    let mut v = Vec::new();
                    if let TypeBody::Members(ms) = &t.body {
                        for mb in ms {
                            match mb {
                                Member::Method(fd) => v.push(fd),
                                Member::Field(fl) => {
                                    if let Some(d) = &fl.default {
                                        out.insert(fl.id, d);
                                    }
                                }
                                Member::Variant(vr) => {
                                    for fl in vr.fields.iter().flatten() {
                                        if let Some(d) = &fl.default {
                                            out.insert(fl.id, d);
                                        }
                                    }
                                }
                            }
                        }
                    }
                    v
                }
                _ => Vec::new(),
            };
            for fd in fns {
                for q in &fd.params {
                    if let Some(d) = &q.default {
                        out.insert(q.id, d);
                    }
                }
            }
        }
    }
    out
}
