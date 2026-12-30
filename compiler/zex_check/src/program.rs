//! The checked program: the AST of every module plus the tables the checker filled
//! in. The interpreter reads these and never re-derives them.

use std::collections::{HashMap, HashSet};
use zex_syntax::ast::*;
use zex_syntax::build::Tier;
use zex_syntax::span::{SourceMap, Span};

use crate::types::{DefId, IntK, Ty, TyId, Types};

pub struct ModInfo {
    /// Display name used by `zex test` (`main`, `models.user`, or the file stem).
    pub name: String,
    /// Name used in messages: `app.geo` for a module of this package, `geo@1.shapes` for one
    /// of another package, plain `name` for the library and for files outside any package.
    pub shown: String,
    pub ast: Module,
    pub is_prelude: bool,
    /// Part of the standard library (`lib/`).
    pub is_lib: bool,
    /// Path of the source file on disk.
    pub path: std::path::PathBuf,
    /// The tier declared by the package, or `std` if there's nothing to check.
    pub tier: Tier,
    /// Test-only code, where the tier doesn't matter.
    pub only_tests: Vec<Span>,
}

impl ModInfo {
    /// Whether this is the library module `name`. Comparing names isn't enough,
    /// since a user module can be called `alloc.list` too. Only the loader's
    /// `is_lib` flag tells them apart.
    pub fn lib_named(&self, name: &str) -> bool {
        self.is_lib && self.name == name
    }
}

#[derive(Clone, Debug)]
pub enum DefKind {
    Fn {
        item: usize,
    },
    /// A method written in a `type` body.
    Method {
        owner: DefId,
        item: usize,
        member: usize,
    },
    /// A method declared in an `interface` (with or without default body).
    IfaceMethod {
        owner: DefId,
        item: usize,
        index: usize,
    },
    Type {
        item: usize,
    },
    Interface {
        item: usize,
    },
    Const {
        item: usize,
    },
    /// `static NAME: T = value` (spec §25.2).
    Static {
        item: usize,
    },
    Variant {
        owner: DefId,
        index: usize,
    },
}

#[derive(Clone, Debug)]
pub struct Def {
    pub name: String,
    pub module: usize,
    pub kind: DefKind,
    pub span: Span,
    pub is_pub: bool,
}

#[derive(Clone, Debug)]
pub struct FieldInfo {
    pub name: String,
    pub ty: TyId,
    pub id: NodeId,
    pub is_pub: bool,
    pub has_default: bool,
    pub has_where: bool,
    /// `mut` or `own` for such fields of a `view type` (spec §19), otherwise `Read`.
    pub mode: Mode,
}

#[derive(Clone, Debug)]
pub struct VariantInfo {
    pub name: String,
    pub def: DefId,
    pub fields: Option<Vec<FieldInfo>>,
    pub value: i128,
}

#[derive(Clone, Debug)]
pub enum Shape {
    Record(Vec<FieldInfo>),
    Choice(Vec<VariantInfo>),
    /// A C type declared by name only (spec §23).
    Opaque,
    /// `type A = B where cond`
    Refined(TyId),
    /// Not resolved yet, or resolving it failed.
    Pending,
}

#[derive(Clone, Debug)]
pub struct TypeInfo {
    pub generics: Vec<NodeId>,
    pub shape: Shape,
    /// Every callable method by name, including default methods of interfaces.
    pub methods: HashMap<String, DefId>,
    /// Interfaces implemented, including super-interfaces.
    pub impls: Vec<DefId>,
    pub is_copy: bool,
    /// Set if the type or any of its fields has a `where` condition.
    pub has_where: bool,
    /// A `view type` (spec §19).
    pub is_view: bool,
    pub layout: Layout,
}

impl TypeInfo {
    /// The first `mut` field of a view, i.e. an exclusive borrow.
    pub fn mut_field(&self) -> Option<&FieldInfo> {
        let by_mut = |f: &&FieldInfo| f.mode == Mode::Mut;
        match &self.shape {
            Shape::Record(fs) => fs.iter().find(by_mut),
            Shape::Choice(vs) => vs
                .iter()
                .flat_map(|v| v.fields.iter().flatten())
                .find(by_mut),
            Shape::Refined(_) | Shape::Opaque | Shape::Pending => None,
        }
    }
}

/// Layout annotations: `@repr`, `@packed` and `@align` (spec §25.1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    /// `@repr(c)`: fields in declaration order with C padding.
    pub c: bool,
    /// `@repr(u8)`: the integer type representing a choice without data.
    pub int: Option<IntK>,
    pub packed: bool,
    pub align: Option<u32>,
}

/// Results for lending functions and views (spec §18, §19), among others.
#[derive(Clone, Debug, Default)]
pub struct LendTables {
    /// Calls of lending functions (`-> Lend<T>`), by call expression id, with
    /// the mode of the loan.
    pub lend_calls: HashMap<NodeId, Mode>,
    /// The subset of those calls that lend the error along with the value (`-> Lend<T !
    /// E>`). With `Lend<T> ! E` the error is a fresh value.
    pub lent_errors: HashSet<NodeId>,
    /// `loop x in e` over a value of a user type: the method that returns the
    /// sequence (`each`, `each_mut` or `drain`) and the mode in which it takes the
    /// value. Keyed by the id of `e`.
    pub loop_methods: HashMap<NodeId, (DefId, Mode)>,
    /// Builtin views created by slicing, `.view()` and `.cursor()`, by expression
    /// id, with the view type.
    pub views: HashMap<NodeId, DefId>,
    /// The method called for an operator on a user type (spec §26), keyed by the
    /// operator expression, or by the target for a compound assignment.
    pub ops: HashMap<NodeId, OpCall>,
    /// `a[i]` on a user type (spec §26), by the id of the index expression. It's a
    /// lending call of `at`, or of `at_mut` if the element is modified, so each one is
    /// in `lend_calls` as well.
    pub index_calls: HashMap<NodeId, IndexCall>,
    /// `"{a} and {b}"` passed to `Format.put` (spec §37.3): the pieces are written one
    /// by one without building a string.
    pub format_puts: HashSet<NodeId>,
    /// Types of generic value parameters (spec §24.2), by declaration id.
    pub value_params: HashMap<NodeId, TyId>,
    /// Calls of functions with value parameters (spec §24.2), by call expression id.
    /// Pairs each value parameter of the callee (and of its type) with its argument: a
    /// `Val`, a `Param` of the caller, or a `Poly` over those.
    pub val_args: HashMap<NodeId, Vec<(NodeId, TyId)>>,
    /// Names that refer to a value parameter and are used as a value.
    pub value_param_uses: HashSet<NodeId>,
    /// `loop x in own xs` where `xs` isn't a `var`: the loop consumes `xs`.
    pub moved_loops: HashSet<NodeId>,
    /// `try x` and `fail v` where a concrete error type is converted to `Error` (spec
    /// §10): the type before the conversion, by the id of the `try` or `fail`
    /// expression. The value carries every method of `Error`.
    pub into_error: HashMap<NodeId, TyId>,
    /// Expressions used by value without `own`. If the value would stay behind where it
    /// is, that takes `own` or a copy (E0508).
    pub takes: HashSet<NodeId>,
    /// Type arguments inferred for the callee's generics (and those of its type) in
    /// calls checked against a signature, by call expression id and sorted by parameter
    /// id. ZIR monomorphizes with these.
    pub call_subs: HashMap<NodeId, Vec<(NodeId, TyId)>>,
    /// The `Self` type of such a call, if any.
    pub call_self: HashMap<NodeId, TyId>,
    /// Parameter modes of such a call, in parameter order.
    pub call_modes: HashMap<NodeId, Vec<Mode>>,
}

/// `a[i]` on a user type: a call of `Index.at` or `IndexMut.at_mut` (spec §26).
#[derive(Clone, Debug)]
pub struct IndexCall {
    pub method: DefId,
    /// The `len` method that supplies the open end of `a[k..]`.
    pub len: Option<DefId>,
    /// The type of `a`.
    pub base_ty: TyId,
    /// The element type that `at` lends.
    pub elem: TyId,
}

/// An operator written on a user type: a call of a `core.ops` method (spec §26).
#[derive(Clone, Debug)]
pub struct OpCall {
    pub method: String,
    /// `a += b` through `AddAssign`: the method modifies the target in place.
    pub in_place: bool,
    /// The method being called. Look at its signature to see how it takes the
    /// receiver and the arguments.
    pub def: DefId,
}

#[derive(Clone, Debug)]
pub struct ParamInfo {
    pub name: String,
    pub id: NodeId,
    pub mode: Mode,
    pub ty: TyId,
    pub has_default: bool,
    pub has_where: bool,
}

#[derive(Clone, Debug)]
pub struct FnSig {
    pub generics: Vec<(NodeId, Vec<DefId>)>,
    /// `Some(mode)` if the first parameter is `self`.
    pub self_mode: Option<Mode>,
    pub params: Vec<ParamInfo>,
    pub ret: TyId,
}

#[derive(Clone, Debug)]
pub struct IfaceInfo {
    pub generics: Vec<NodeId>,
    pub supers: Vec<DefId>,
    pub methods: Vec<(String, DefId)>,
    /// Can only be used as a bound: mentions `Self` outside `self`, or has generic methods.
    pub bound_only: bool,
}

/// Visiting order for [`walk_supers`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Order {
    Listed,
    LastFirst,
}

/// Walks the interfaces that `start` extends, directly or not, `start` included.
/// Every question about which interfaces a type or an interface has goes through
/// here. Depth first, each interface once and before the ones it extends, in
/// declaration order (`Order::Listed`) or from the last of each list to the first
/// (`Order::LastFirst`). `edge` computes what an interface inherits from the one
/// extending it, namely its type arguments with those of the extending interface
/// substituted in. `again` is called when an interface is reached a second time,
/// with what it already has and what it would have got this time.
pub fn walk_supers<T>(
    info: &HashMap<DefId, IfaceInfo>,
    order: Order,
    start: Vec<(DefId, T)>,
    mut edge: impl FnMut(DefId, &T, DefId) -> T,
    mut again: impl FnMut(DefId, &T, &T),
) -> Vec<(DefId, T)> {
    let mut out: Vec<(DefId, T)> = Vec::new();
    let mut at: HashMap<DefId, usize> = HashMap::new();
    // It's a stack, so whatever is pushed last gets visited first.
    let listed = order == Order::Listed;
    let mut todo: Vec<(DefId, T)> = match listed {
        true => start.into_iter().rev().collect(),
        false => start,
    };
    while let Some((d, t)) = todo.pop() {
        if let Some(&k) = at.get(&d) {
            again(d, &out[k].1, &t);
            continue;
        }
        if let Some(i) = info.get(&d) {
            let next: Vec<(DefId, T)> = i.supers.iter().map(|s| (*s, edge(d, &t, *s))).collect();
            match listed {
                true => todo.extend(next.into_iter().rev()),
                false => todo.extend(next),
            }
        }
        at.insert(d, out.len());
        out.push((d, t));
    }
    out
}

/// `d` and every interface it extends, transitively.
pub fn all_ifaces(info: &HashMap<DefId, IfaceInfo>, d: DefId) -> Vec<DefId> {
    let all = walk_supers(
        info,
        Order::Listed,
        vec![(d, ())],
        |_, _, _| (),
        |_, _, _| (),
    );
    all.into_iter().map(|(d, _)| d).collect()
}

/// What a name or path expression refers to.
#[derive(Clone, Debug, PartialEq)]
pub enum Res {
    /// A local binding, identified by the node that introduced it.
    Local(NodeId),
    /// A `const` inside a body, identified by its declaration. Like a module-level one
    /// it isn't a place: each use yields a new value (spec §33.2).
    LocalConst(NodeId),
    Def(DefId),
    Module(ModRef),
    /// A builtin value such as `math.pi`.
    Builtin(&'static str),
}

#[derive(Clone, Debug, PartialEq)]
pub enum ModRef {
    User(usize),
    Std(&'static str),
}

#[derive(Clone, Debug)]
pub enum CallKind {
    /// Free function or static method, without a receiver.
    Fn(DefId),
    /// Statically resolved user method; the receiver is the base of the callee.
    Method(DefId),
    /// Method picked by the receiver's runtime value (interfaces, generic parameters,
    /// builtin types, automatic `to_str`/`clone`/`eq`).
    Dyn(String),
    /// Builtin free function: `print`, `panic`, `math.sqrt`, ...
    BuiltinFn(&'static str),
    Ctor(DefId),
    VariantCtor(DefId),
    /// `Age(n)`
    RefinedNew(DefId),
    /// `Age.check(n)`, `User.check(...)`
    Check(DefId),
    /// `Kind.from_int(n)`
    FromInt(DefId),
    /// `Map<K, V>()`, `List<T>()`, `Set<T>()`
    CollectionNew,
    /// Call of a function value.
    Value,
}

#[derive(Clone, Debug)]
pub enum ArgSrc {
    /// Index into the call's arguments.
    Arg(usize),
    /// Default value of the parameter or field with this node id.
    Default(NodeId),
}

#[derive(Clone, Debug)]
pub struct CallInfo {
    pub kind: CallKind,
    /// In declaration order of the parameters (or fields).
    pub args: Vec<ArgSrc>,
    /// `a?.m()`: evaluates to `none` if the receiver is `none`.
    pub safe: bool,
}

#[derive(Clone, Debug)]
pub struct TestInfo {
    pub module: usize,
    pub item: usize,
    pub name: String,
    pub skip: Option<String>,
}

pub struct Program {
    pub sm: SourceMap,
    pub modules: Vec<ModInfo>,
    pub defs: Vec<Def>,
    pub types: Types,
    pub type_info: HashMap<DefId, TypeInfo>,
    pub iface_info: HashMap<DefId, IfaceInfo>,
    /// Type arguments of each interface a type implements, by (type, interface), in
    /// terms of the type's own parameters.
    pub iface_args: HashMap<(DefId, DefId), Vec<TyId>>,
    pub fn_sigs: HashMap<DefId, FnSig>,
    /// Type of every checked expression, after narrowing but before lifting.
    pub expr_ty: HashMap<NodeId, TyId>,
    /// Name and path resolution.
    pub res: HashMap<NodeId, Res>,
    pub calls: HashMap<NodeId, CallInfo>,
    /// Variant selected by a pattern, or by a field access that names one.
    pub pat_variant: HashMap<NodeId, DefId>,
    /// `match` patterns whose scrutinee has an optional type as written, where the
    /// pattern is checked. They only match a value that is present, and look inside
    /// that value (spec §13.2). Names bound by a `fix`, or bound to a `T` that some
    /// call instantiates with an optional, aren't in here: those bind the whole value.
    /// Both the interpreter and the lowering must use this set rather than look at the
    /// type after substitution.
    pub pat_some: std::collections::HashSet<NodeId>,
    /// Type each pattern matches against; for a present `T?` that's `T`. Type arguments
    /// are filled in, whereas the field of a `V<T>` would only say `T`.
    pub pat_ty: HashMap<NodeId, TyId>,
    /// `where` conditions of type `Range`, short for `it in`.
    pub where_is_range: std::collections::HashSet<NodeId>,
    /// Conversions to a refined type whose `where` needs a runtime check (expression
    /// id -> refined type).
    pub refine_checks: HashMap<NodeId, DefId>,
    /// Locals captured by each closure literal, by expression id.
    pub captures: HashMap<NodeId, Vec<NodeId>>,
    /// Closures created by `spawn`. They're never called twice, so they may
    /// move their captures.
    pub once: HashSet<NodeId>,
    /// The closures in `once` that are spawned in a `group`, mapped to the variable
    /// that stands for the group. They borrow variables from outside it.
    pub lent_to_group: HashMap<NodeId, NodeId>,
    /// Closures passed to a `std.par` function. They run in several tasks at the same
    /// time, so they can't modify anything outside themselves.
    pub side_by_side: HashSet<NodeId>,
    /// Closures that move to another task or thread (`send_closure`). Everything
    /// they use is `Send`.
    pub sent: HashSet<NodeId>,
    /// `group`s where a task can fail with an error that nobody waits for.
    pub group_fails: HashSet<NodeId>,
    /// The variables that stand for groups. A group waits for its tasks when it ends,
    /// which counts as a use of everything they borrow.
    pub groups: HashSet<NodeId>,
    pub const_tys: HashMap<DefId, TyId>,
    /// Values of constants that are known at compile time and are the
    /// same at run time.
    pub const_vals: crate::consteval::KnownConsts,
    /// Type of every local, by binding id.
    pub local_tys: HashMap<NodeId, TyId>,
    pub wk: crate::checker::WellKnown,
    /// The `Error` interface type.
    pub error_ty: TyId,
    pub main: Option<DefId>,
    pub tests: Vec<TestInfo>,
    /// Every interned type that is a copy type (spec §12).
    pub copy_tys: std::collections::HashSet<TyId>,
    /// Mode of method calls that take `mut self` or `own self`, by call expression id.
    pub recv_modes: HashMap<NodeId, Mode>,
    /// Expression types before an implicit conversion, only where one happened.
    pub raw_tys: HashMap<NodeId, TyId>,
    /// Type parameters of view types that are instantiated with a view somewhere.
    pub view_params: HashSet<NodeId>,
    pub lend: LendTables,
    pub root_module: usize,
}

/// A type's user-defined `clone` (`fc clone(self): T`), which runs for
/// every copy of one of its values (spec §8, §17). Bitwise copied types
/// (`Copy`) don't have one.
pub fn own_clone(
    d: DefId,
    infos: &HashMap<DefId, TypeInfo>,
    sigs: &HashMap<DefId, FnSig>,
    defs: &[Def],
    types: &Types,
) -> Option<DefId> {
    let ti = infos.get(&d)?;
    let m = *ti.methods.get("clone")?;
    let s = sigs.get(&m)?;
    // The type applied to its own parameters; `X<str>` doesn't count.
    let me = |r: TyId| {
        types.decl_of(r).is_some_and(|(r, args)| {
            let mut gs = ti.generics.iter().zip(&args);
            r == d && gs.all(|(g, a)| matches!(types.get(*a), Ty::Param(p) if p == g))
        })
    };
    let same = match defs[m.0 as usize].kind {
        DefKind::Method { .. } => me(s.ret),
        // A default body inherited from an interface.
        DefKind::IfaceMethod { .. } => matches!(types.get(s.ret), Ty::SelfTy),
        _ => false,
    };
    (!ti.is_copy
        && s.self_mode == Some(Mode::Read)
        && s.generics.is_empty()
        && s.params.is_empty()
        && same)
        .then_some(m)
}

impl Program {
    /// See [`own_clone`].
    pub fn own_clone(&self, d: DefId) -> Option<DefId> {
        own_clone(d, &self.type_info, &self.fn_sigs, &self.defs, &self.types)
    }

    /// Pairs up the type parameters of `d`'s own method `m` with those of the
    /// same-named methods in the interfaces of `d`, by position. A call through an
    /// interface knows the first of each pair, the body knows the second.
    pub fn params_of_impl(&self, d: DefId, m: DefId) -> Vec<(NodeId, NodeId)> {
        let gs = |m: DefId| self.fn_sigs.get(&m).map_or(&[][..], |s| &s.generics);
        let mut out = Vec::new();
        if gs(m).is_empty() {
            return out;
        }
        let name = &self.def(m).name;
        let impls = self.type_info.get(&d).map_or(&[][..], |ti| &ti.impls);
        for i in impls.iter().filter_map(|i| self.iface_info.get(i)) {
            for (_, x) in i.methods.iter().filter(|(n, x)| n == name && *x != m) {
                let both = gs(*x).iter().zip(gs(m));
                out.extend(both.map(|(a, b)| (a.0, b.0)));
            }
        }
        out
    }

    /// Whether assigning or passing a `t` copies it (spec §12).
    pub fn is_copy(&self, t: TyId) -> bool {
        self.copy_tys.contains(&t)
    }

    pub fn def(&self, d: DefId) -> &Def {
        &self.defs[d.0 as usize]
    }

    pub fn item(&self, module: usize, item: usize) -> &Item {
        &self.modules[module].ast.items[item]
    }

    pub fn fn_decl(&self, d: DefId) -> &FnDecl {
        let def = self.def(d);
        match &def.kind {
            DefKind::Fn { item } => match &self.item(def.module, *item).kind {
                ItemKind::Fn(f) => f,
                _ => unreachable!(),
            },
            DefKind::Method { item, member, .. } => match &self.item(def.module, *item).kind {
                ItemKind::Type(t) => match &t.body {
                    TypeBody::Members(ms) => match &ms[*member] {
                        Member::Method(f) => f,
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            },
            DefKind::IfaceMethod { item, index, .. } => match &self.item(def.module, *item).kind {
                ItemKind::Interface(i) => &i.methods[*index],
                _ => unreachable!(),
            },
            _ => panic!("not a function"),
        }
    }

    pub fn type_decl(&self, d: DefId) -> &TypeDecl {
        let def = self.def(d);
        match &def.kind {
            DefKind::Type { item } => match &self.item(def.module, *item).kind {
                ItemKind::Type(t) => t,
                _ => unreachable!(),
            },
            _ => panic!("not a type"),
        }
    }

    pub fn const_decl(&self, d: DefId) -> &ConstDecl {
        let def = self.def(d);
        match &def.kind {
            DefKind::Const { item } => match &self.item(def.module, *item).kind {
                ItemKind::Const(c) => c,
                _ => unreachable!(),
            },
            _ => panic!("not a const"),
        }
    }

    /// Whether `d` is a `static` with a separate instance per thread
    /// (`@thread_local`, spec §25.2).
    pub fn per_thread(&self, d: DefId) -> bool {
        let def = self.def(d);
        match def.kind {
            DefKind::Static { item } => {
                let anns = &self.item(def.module, item).annotations;
                anns.iter().any(|a| a.is("thread_local"))
            }
            _ => false,
        }
    }

    /// Whether `d` is `rt.blocking` (spec §32.1), which runs its closure on another
    /// thread while the caller waits for it to finish.
    pub fn is_blocking(&self, d: DefId) -> bool {
        let def = self.def(d);
        def.name == BLOCKING.1 && self.modules[def.module].lib_named(BLOCKING.0)
    }

    pub fn static_decl(&self, d: DefId) -> &StaticDecl {
        let def = self.def(d);
        match &def.kind {
            DefKind::Static { item } => match &self.item(def.module, *item).kind {
                ItemKind::Static(c) => c,
                _ => unreachable!(),
            },
            _ => panic!("not a static"),
        }
    }

    /// The fields of a record type, in declaration order.
    pub fn record_fields(&self, d: DefId) -> Vec<&Field> {
        match &self.type_decl(d).body {
            TypeBody::Members(ms) => ms
                .iter()
                .filter_map(|m| match m {
                    Member::Field(f) => Some(f),
                    _ => None,
                })
                .collect(),
            _ => Vec::new(),
        }
    }

    pub fn variant_decl(&self, d: DefId) -> &Variant {
        let def = self.def(d);
        match &def.kind {
            DefKind::Variant { owner, index } => {
                let vs: Vec<&Variant> = match &self.type_decl(*owner).body {
                    TypeBody::Members(ms) => ms
                        .iter()
                        .filter_map(|m| match m {
                            Member::Variant(v) => Some(v),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                vs[*index]
            }
            _ => panic!("not a variant"),
        }
    }

    pub fn source_text(&self, span: Span) -> &str {
        self.sm.snippet(span)
    }

    pub fn location(&self, span: Span) -> String {
        self.sm.location(span)
    }

    /// Human-readable type, as used in messages.
    pub fn ty_name(&self, t: TyId) -> String {
        ty_name(&self.types, &self.defs, t)
    }
}

/// Type name in the notation of `zex fmt`: `[T]` and `{K: V}` for the library's lists
/// and maps. All messages and the language server get their type names from here.
pub fn ty_name(types: &Types, defs: &[Def], t: TyId) -> String {
    name_in(types, &plain(defs), t, Words::Zex)
}

/// Names of two types that appear in the same message. If two different declared types in
/// them share a name, both get their module in front, as given by `module`: `app.geo.Point`.
pub fn ty_names(
    types: &Types,
    defs: &[Def],
    module: &dyn Fn(usize) -> String,
    [a, b]: [TyId; 2],
) -> [String; 2] {
    let seen = std::cell::RefCell::new(Vec::new());
    let look = |d: DefId| {
        seen.borrow_mut().push(d);
        String::new()
    };
    for t in [a, b] {
        name_in(types, &look, t, Words::Zex);
    }
    let seen = seen.into_inner();
    let name = |d: DefId| {
        let def = &defs[d.0 as usize];
        let other = |x: &DefId| *x != d && defs[x.0 as usize].name == def.name;
        match seen.iter().any(other) {
            true => format!("{}.{}", module(def.module), def.name),
            false => def.name.clone(),
        }
    };
    [a, b].map(|t| name_in(types, &name, t, Words::Zex))
}

/// Just the declared name.
fn plain(defs: &[Def]) -> impl Fn(DefId) -> String + '_ {
    |d| defs[d.0 as usize].name.clone()
}

/// Type name in ZIR notation: `List<T>`, and `fn(A) -> R` for a function type.
/// Names in ZIR don't follow the syntax of the language.
pub fn zir_ty_name(types: &Types, defs: &[Def], t: TyId) -> String {
    name_in(types, &plain(defs), t, Words::Zir)
}

/// Whether the text of `t` ends in a function type (`fc()`, `shared fc()`, `*extern
/// fc()`), so that a `?` or `!` appended to it would bind to the function instead.
fn ends_in_fn(types: &Types, t: TyId) -> bool {
    use crate::types::Ty;
    match types.get(t) {
        Ty::Fn(..) | Ty::CFn(..) => true,
        Ty::Shared(a) | Ty::Weak(a) | Ty::Raw(a) => ends_in_fn(types, *a),
        _ => false,
    }
}

/// Notation used by [`name_in`].
#[derive(Clone, Copy, PartialEq)]
enum Words {
    Zex,
    /// Like `Zex`, but directly after a `!`, where a `{` would start a function body. A
    /// map in that position is written `Map<K, V>`.
    AfterBang,
    Zir,
}

/// `named` returns the name of a declared type.
fn name_in(types: &Types, named: &dyn Fn(DefId) -> String, t: TyId, words: Words) -> String {
    use crate::types::Ty;
    let zir = words == Words::Zir;
    let inside = if zir { Words::Zir } else { Words::Zex };
    let n = |x: TyId| name_in(types, named, x, inside);
    let error = |x: TyId| {
        let words = if zir { Words::Zir } else { Words::AfterBang };
        name_in(types, named, x, words)
    };
    // Keys that don't work in `{K: V}`: after a function type, `: V` would read as its return type.
    let long_key = |k: TyId| {
        ends_in_fn(types, k) || matches!(types.get(k), Ty::Res(_, e) if ends_in_fn(types, *e))
    };
    // What follows the `)` of a function type: `: R`, ` ! E`, ` !`, or nothing.
    let gives = |r: TyId| {
        let void = |x: TyId| matches!(types.get(x), Ty::Void);
        match types.get(r) {
            Ty::Void => String::new(),
            _ if zir => format!(" -> {}", n(r)),
            Ty::Res(a, e) if void(*a) => match error(*e).as_str() {
                "Error" => " !".into(),
                e => format!(" ! {e}"),
            },
            _ => format!(": {}", n(r)),
        }
    };
    let word = if zir { "fn" } else { "fc" };
    match types.get(t) {
        Ty::Error => "{unknown}".into(),
        Ty::Void => "void".into(),
        Ty::Never => "never".into(),
        Ty::Bool => "bool".into(),
        Ty::Char => "char".into(),
        Ty::Str => "str".into(),
        Ty::Bytes => "bytes".into(),
        Ty::Duration => "Duration".into(),
        Ty::Size => "Size".into(),
        Ty::F32 => "f32".into(),
        Ty::F64 => "f64".into(),
        Ty::Int(k) => k.name().into(),
        Ty::List(a) if !zir => format!("[{}]", n(*a)),
        Ty::List(a) => format!("List<{}>", n(*a)),
        Ty::Set(a) => format!("Set<{}>", n(*a)),
        Ty::Range(a) => format!("Range<{}>", n(*a)),
        Ty::Seq(a, m) => format!("Seq<{}{}>", mode_prefix(*m), n(*a)),
        Ty::Lend(a, m) => format!("Lend<{}{}>", mode_prefix(*m), n(*a)),
        Ty::Map(a, b) if words == Words::Zex && !long_key(*a) => {
            format!("{{{}: {}}}", n(*a), n(*b))
        }
        Ty::Map(a, b) => format!("Map<{}, {}>", n(*a), n(*b)),
        Ty::Tuple(ts) => format!(
            "({})",
            ts.iter().map(|&x| n(x)).collect::<Vec<_>>().join(", ")
        ),
        Ty::Fn(ps, r) => {
            let ps: Vec<String> = ps
                .iter()
                .map(|(m, x)| match m {
                    Mode::Mut => format!("mut {}", n(*x)),
                    Mode::Own => format!("own {}", n(*x)),
                    _ => n(*x),
                })
                .collect();
            format!("{word}({}){}", ps.join(", "), gives(*r))
        }
        Ty::Opt(a) => {
            if matches!(
                types.get(*a),
                Ty::Fn(..) | Ty::CFn(..) | Ty::Raw(_) | Ty::Res(..)
            ) || (!zir && ends_in_fn(types, *a))
            {
                format!("({})?", n(*a))
            } else {
                format!("{}?", name_in(types, named, *a, words))
            }
        }
        Ty::Res(a, e) => {
            let en = error(*e);
            // `fc(A)!` is a function that can fail; a function or an error is `(fc(A))!`.
            let an = if !zir && ends_in_fn(types, *a) {
                format!("({})", n(*a))
            } else {
                n(*a)
            };
            if en == "Error" {
                if matches!(types.get(*a), Ty::Void) {
                    "!".into()
                } else {
                    format!("{an}!")
                }
            } else {
                format!("{an} ! {en}")
            }
        }
        Ty::Adt(d, ts) | Ty::Iface(d, ts) => {
            let name = named(*d);
            if ts.is_empty() {
                name
            } else {
                format!(
                    "{}<{}>",
                    name,
                    ts.iter().map(|&x| n(x)).collect::<Vec<_>>().join(", ")
                )
            }
        }
        Ty::Param(p) => types
            .param_names
            .get(p)
            .cloned()
            .unwrap_or_else(|| "T".into()),
        Ty::SelfTy => "Self".into(),
        Ty::Shared(a) => format!("shared {}", n(*a)),
        Ty::Weak(a) => format!("weak {}", n(*a)),
        Ty::Cell(a) => format!("Cell<{}>", n(*a)),
        Ty::Raw(a) => format!("*{}", n(*a)),
        Ty::CFn(ps, r) => {
            let ps: Vec<String> = ps.iter().map(|&x| n(x)).collect();
            format!("extern {word}({}){}", ps.join(", "), gives(*r))
        }
        Ty::Array(a, l) => format!("[{}; {}]", n(*a), n(*l)),
        Ty::Val(v) => v.show(),
        Ty::Poly(ms) => {
            let mut out = String::new();
            let order = ms
                .iter()
                .filter(|(m, _)| !m.is_empty())
                .chain(ms.iter().filter(|(m, _)| m.is_empty()));
            for (i, (mono, c)) in order.enumerate() {
                let (neg, c) = if *c < 0 { (true, -c) } else { (false, *c) };
                if i > 0 {
                    out.push_str(if neg { " - " } else { " + " });
                } else if neg {
                    out.push('-');
                }
                let mut parts: Vec<String> = mono
                    .iter()
                    .map(|p| {
                        types
                            .param_names
                            .get(p)
                            .cloned()
                            .unwrap_or_else(|| "N".into())
                    })
                    .collect();
                if c != 1 || parts.is_empty() {
                    parts.insert(0, c.to_string());
                }
                out.push_str(&parts.join(" * "));
            }
            out
        }
    }
}

fn mode_prefix(m: Mode) -> &'static str {
    match m {
        Mode::Mut => "mut ",
        Mode::Own => "own ",
        _ => "",
    }
}

/// Module and name of `rt.blocking`.
pub const BLOCKING: (&str, &str) = ("std.rt", "blocking");

/// The `std.par` functions that take a function value and run it in several
/// tasks at the same time.
pub const SIDE_BY_SIDE: &[&str] = &[
    "par.map",
    "par.each",
    "par.sum",
    "par.reduce",
    "par.sort_by",
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{BOOL, INT, STR, VOID};

    /// Lists and maps in `zex fmt` notation and in ZIR notation.
    #[test]
    fn names_of_lists_and_maps() {
        let mut t = Types::new();
        let def = |name: &str| Def {
            name: name.into(),
            module: 0,
            kind: DefKind::Type { item: 0 },
            span: Span::default(),
            is_pub: false,
        };
        // This `List` is declared by the program, it isn't the library's.
        let defs = [def("Point"), def("Box"), def("List")];
        let ints = t.list(INT);
        let point = t.intern(Ty::Adt(DefId(0), Vec::new()));
        let points = t.list(point);
        let map = |t: &mut Types, k, v| t.intern(Ty::Map(k, v));
        let sizes = map(&mut t, STR, INT);
        let calls = t.intern(Ty::Fn(vec![(Mode::Read, INT)], VOID));
        let shared = t.intern(Ty::Shared(calls));
        let may = t.intern(Ty::Opt(calls));
        let pair = t.intern(Ty::Tuple(vec![INT, STR]));
        let sizes_or = t.res(sizes, STR);
        let (int_or_map, void_or_map) = (t.res(INT, sizes), t.res(VOID, sizes));
        let may_map = t.intern(Ty::Opt(sizes));
        let nested = t.list(sizes);
        let two = t.intern(Ty::Val(crate::types::CV::Int(2)));
        let all = [
            (ints, "[int]", "List<int>"),
            (t.list(ints), "[[int]]", "List<List<int>>"),
            (sizes, "{str: int}", "Map<str, int>"),
            (
                map(&mut t, STR, points),
                "{str: [Point]}",
                "Map<str, List<Point>>",
            ),
            (
                map(&mut t, pair, sizes),
                "{(int, str): {str: int}}",
                "Map<(int, str), Map<str, int>>",
            ),
            (
                t.intern(Ty::Adt(DefId(1), vec![ints])),
                "Box<[int]>",
                "Box<List<int>>",
            ),
            (
                t.intern(Ty::Adt(DefId(2), vec![ints])),
                "List<[int]>",
                "List<List<int>>",
            ),
            (t.intern(Ty::Set(ints)), "Set<[int]>", "Set<List<int>>"),
            (t.intern(Ty::Opt(ints)), "[int]?", "List<int>?"),
            (may_map, "{str: int}?", "Map<str, int>?"),
            (
                t.intern(Ty::Array(ints, two)),
                "[[int]; 2]",
                "[List<int>; 2]",
            ),
            (
                t.intern(Ty::Fn(vec![(Mode::Read, ints), (Mode::Mut, sizes)], sizes)),
                "fc([int], mut {str: int}): {str: int}",
                "fn(List<int>, mut Map<str, int>) -> Map<str, int>",
            ),
            // The key ends in a function type, so `: V` would read as its return type.
            (
                map(&mut t, calls, ints),
                "Map<fc(int), [int]>",
                "Map<fn(int), List<int>>",
            ),
            (
                map(&mut t, shared, INT),
                "Map<shared fc(int), int>",
                "Map<shared fn(int), int>",
            ),
            (
                map(&mut t, may, INT),
                "{(fc(int))?: int}",
                "Map<(fn(int))?, int>",
            ),
            // After a `!`, a `{` starts a function body.
            (sizes_or, "{str: int} ! str", "Map<str, int> ! str"),
            (int_or_map, "int ! Map<str, int>", "int ! Map<str, int>"),
            (
                t.res(INT, may_map),
                "int ! Map<str, int>?",
                "int ! Map<str, int>?",
            ),
            (
                t.res(INT, nested),
                "int ! [{str: int}]",
                "int ! List<Map<str, int>>",
            ),
            (
                t.intern(Ty::Fn(Vec::new(), int_or_map)),
                "fc(): int ! Map<str, int>",
                "fn() -> int ! Map<str, int>",
            ),
            (
                t.intern(Ty::Fn(Vec::new(), void_or_map)),
                "fc() ! Map<str, int>",
                "fn() -> void ! Map<str, int>",
            ),
        ];
        for (ty, message, zir) in all {
            assert_eq!(ty_name(&t, &defs, ty), message);
            assert_eq!(zir_ty_name(&t, &defs, ty), zir);
            // The names in messages are valid source, and `zex fmt` leaves them alone. The
            // exception is a user-defined `List<...>`, which it takes for the library's.
            if !message.starts_with("List<") {
                let program = format!("type T = {message}\n");
                let (text, _) = zex_syntax::migrate::canonical(&program).expect(message);
                assert_eq!(text, program);
            }
        }
    }

    /// Function types in messages (`fc`, `: R`, ` ! E`) and in ZIR.
    #[test]
    fn names_of_function_types() {
        let mut t = Types::new();
        let f = |t: &mut Types, ps: &[(Mode, TyId)], r| t.intern(Ty::Fn(ps.to_vec(), r));
        let plain = f(&mut t, &[(Mode::Read, INT), (Mode::Mut, STR)], VOID);
        let gives = f(&mut t, &[(Mode::Own, INT)], BOOL);
        let (void_or, int_or) = (t.res(VOID, STR), t.res(INT, STR));
        let fails = f(&mut t, &[], void_or);
        let both = f(&mut t, &[], int_or);
        let fn_or = t.res(gives, STR);
        let nested = f(&mut t, &[(Mode::Read, plain)], gives);
        let opt = t.intern(Ty::Opt(gives));
        let c = t.intern(Ty::CFn(vec![INT], INT));
        let list = t.list(gives);
        let shared = t.intern(Ty::Shared(gives));
        let (shared_opt, shared_or) = (t.intern(Ty::Opt(shared)), t.res(shared, STR));
        for (ty, message, zir) in [
            (plain, "fc(int, mut str)", "fn(int, mut str)"),
            (gives, "fc(own int): bool", "fn(own int) -> bool"),
            (fails, "fc() ! str", "fn() -> void ! str"),
            (both, "fc(): int ! str", "fn() -> int ! str"),
            (
                fn_or,
                "(fc(own int): bool) ! str",
                "fn(own int) -> bool ! str",
            ),
            (
                nested,
                "fc(fc(int, mut str)): fc(own int): bool",
                "fn(fn(int, mut str)) -> fn(own int) -> bool",
            ),
            (opt, "(fc(own int): bool)?", "(fn(own int) -> bool)?"),
            (c, "extern fc(int): int", "extern fn(int) -> int"),
            (list, "[fc(own int): bool]", "List<fn(own int) -> bool>"),
            (
                shared_opt,
                "(shared fc(own int): bool)?",
                "shared fn(own int) -> bool?",
            ),
            (
                shared_or,
                "(shared fc(own int): bool) ! str",
                "shared fn(own int) -> bool ! str",
            ),
        ] {
            assert_eq!(ty_name(&t, &[], ty), message);
            assert_eq!(zir_ty_name(&t, &[], ty), zir);
        }
    }
}
