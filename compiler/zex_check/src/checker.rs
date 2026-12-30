//! Checker state shared by all the passes.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::{Diagnostic, Diags, SourceMap, Span};

use crate::consteval::ConstVals;
use crate::program::*;
use crate::types::*;

/// Library definitions the checker has to recognize by identity.
#[derive(Clone, Copy, Debug)]
pub struct WellKnown {
    pub display: DefId,
    pub eq: DefId,
    pub ord: DefId,
    pub hash: DefId,
    pub clone: DefId,
    pub copy: DefId,
    pub send: DefId,
    pub error: DefId,
    pub invalid: DefId,
    pub drop: DefId,
    pub slice: DefId,
    pub slice_mut: DefId,
    pub cursor: DefId,
    pub str_cursor: DefId,
}

#[derive(Clone, Debug)]
pub struct Local {
    pub name: String,
    pub ty: TyId,
    pub mutable: bool,
    pub narrowable: bool,
    pub used: bool,
    pub span: Span,
    pub warn_unused: bool,
    /// Closure nesting depth where it's declared.
    pub depth: usize,
    /// Holds a closure that borrows, so it can't escape.
    pub borrow_closure: bool,
    /// For a name bound by a pattern: the view field through which it's borrowed for reading.
    pub read_by: Option<crate::pattern::ReadBy>,
    pub is_self: bool,
}

/// What the surrounding code wants from an expression.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Want {
    /// Infer the type, optionally guided by a hint.
    Hint(Option<TyId>),
    /// The value must have this type; `true` allows lifting to `T?` / `T!`.
    As(TyId, bool),
    /// The value isn't used.
    Discard,
}

impl Want {
    pub fn hint(self) -> Option<TyId> {
        match self {
            Want::Hint(h) => h,
            Want::As(t, _) => Some(t),
            Want::Discard => None,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Loop {
    pub label: Option<String>,
    pub closure_depth: usize,
    pub defer_depth: usize,
    /// Whether any `break` exits this loop.
    pub has_break: bool,
}

/// State for the function body being checked.
#[derive(Clone, Debug, Default)]
pub struct FnCx {
    pub scopes: Vec<Vec<(String, NodeId)>>,
    /// Locals by name, innermost last, each with the depth of the
    /// scope it belongs to.
    pub names: HashMap<String, Vec<(usize, NodeId)>>,
    pub narrowed: Vec<NodeId>,
    /// Return type of the innermost function or closure; `None` in a constant context.
    pub ret: Option<TyId>,
    /// Number of enclosing `defer`s within the innermost function.
    pub defer_depth: usize,
    pub loops: Vec<Loop>,
    pub self_ty: Option<TyId>,
    pub self_mode: Option<Mode>,
    pub closure_depth: usize,
    /// Enclosing closures, each with the locals it captures.
    pub closures: Vec<(NodeId, Vec<NodeId>)>,
    /// Inside a `where` condition; this is what `it` refers to.
    pub in_where: bool,
    /// The interface whose default method body is being checked.
    pub iface: Option<DefId>,
    /// Whether `Self` can be a view in that body.
    pub self_view: bool,
    /// Closure without a known return type: `return` and `try` are not allowed.
    pub ret_unknown: bool,
    /// Inside a `spawn` body (spec §28); true once we've seen an error leave it.
    pub spawn: Option<bool>,
    /// Groups open at this point, by the name of their variable. The flag says whether
    /// a task that nobody waits for can fail.
    pub groups: Vec<(&'static str, bool)>,
    /// Inside the `drop` method of a type with `Drop` (spec §17).
    pub in_drop: bool,
    /// The function this body belongs to.
    pub fn_def: Option<DefId>,
    /// Checking the pattern of `match own` or `fix ... = own`, which can't take apart a
    /// type with `Drop` (spec §16.4, E0731).
    pub own_pat: bool,
    /// Set if there's an error in the pattern being checked.
    pub pat_wrong: bool,
    /// Checking the pattern of `match mut`.
    pub mut_pat: bool,
    /// The view field through which the part matched by the current pattern is
    /// borrowed for reading.
    pub pat_read: Option<crate::pattern::ReadBy>,
    /// Inside a lending or sequence function (spec §18).
    pub gen: Option<GenCx>,
    /// Inside `unsafe { }` or the body of an `unsafe fc` (spec §22.1).
    pub in_unsafe: bool,
}

/// A function whose body may `yield` (spec §18).
#[derive(Clone, Copy, Debug)]
pub struct GenCx {
    pub elem: TyId,
    pub mode: Mode,
    /// `Lend<T>`, which yields exactly once, as opposed to `Seq<T>`.
    pub lend: bool,
    /// Loop nesting at the start of the body.
    pub loops: usize,
}

pub struct Checker<'a> {
    pub mods: &'a [ModInfo],
    pub imports: &'a [Vec<(usize, Option<ModRef>)>],
    pub sm: &'a SourceMap,
    /// Modules a program can start in.
    pub roots: Vec<usize>,
    pub test_modules: Vec<usize>,
    pub require_main: bool,

    pub diags: Diags,
    pub defs: Vec<Def>,
    pub types: Types,
    pub type_info: HashMap<DefId, TypeInfo>,
    pub iface_info: HashMap<DefId, IfaceInfo>,
    /// Type arguments for each interface that a type implements (`Iterable<T>`) or that
    /// another interface extends, transitively.
    pub iface_args: HashMap<(DefId, DefId), Vec<TyId>>,
    pub fn_sigs: HashMap<DefId, FnSig>,
    pub expr_ty: HashMap<NodeId, TyId>,
    pub res: HashMap<NodeId, Res>,
    pub calls: HashMap<NodeId, CallInfo>,
    pub pat_variant: HashMap<NodeId, DefId>,
    pub pat_some: HashSet<NodeId>,
    /// Fields (`a.f`, `a?.f`) and elements (`a[i]`) reached by opening a `shared`
    /// value `a`. Recorded at the point where it's opened, so nothing else has to
    /// guess from the form or the type of `a`. Whatever is in there, at any depth, is
    /// read-only (spec §20.2).
    pub opened: HashSet<NodeId>,
    pub pat_ty: HashMap<NodeId, TyId>,
    pub where_is_range: HashSet<NodeId>,
    pub refine_checks: HashMap<NodeId, DefId>,
    pub captures: HashMap<NodeId, Vec<NodeId>>,
    pub once: HashSet<NodeId>,
    pub lent_to_group: HashMap<NodeId, NodeId>,
    pub side_by_side: HashSet<NodeId>,
    /// `Program::sent`.
    pub sent: HashSet<NodeId>,
    pub group_fails: HashSet<NodeId>,
    /// The variables that stand for groups. A group waits for its tasks when it ends,
    /// which counts as a use of everything they borrow.
    pub groups: HashSet<NodeId>,
    /// Checking the initializer of a `static`, which may be a lock (spec §25.2).
    pub in_static: bool,
    pub const_tys: HashMap<DefId, TyId>,
    pub local_tys: HashMap<NodeId, TyId>,
    /// Mode of method calls that take `mut self` or `own self`, by call expression id.
    pub recv_modes: HashMap<NodeId, Mode>,
    pub lend: LendTables,
    /// Expression types before an implicit conversion, only where one happened.
    pub raw_tys: HashMap<NodeId, TyId>,
    /// Tells the next `check_closure` that this closure is a `spawn` body.
    pub spawn_body: Option<NodeId>,
    /// Calls generated for a `spawn` whose task can fail.
    pub spawn_fails: HashSet<NodeId>,
    /// Calls generated for a `spawn` inside a `group`, with the name they call.
    pub spawn_in: HashMap<NodeId, NodeId>,
    /// Closures passed to `thread.scope`.
    pub scope_bodies: HashSet<NodeId>,
    /// Whether an error can leave the `spawn` body checked last.
    pub spawn_failed: bool,
    pub tests: Vec<TestInfo>,
    pub main: Option<DefId>,

    /// Definitions of each module, by name.
    pub mod_defs: Vec<HashMap<String, DefId>>,
    /// Everything visible at the top level of each module: its definitions and imports.
    pub mscope: Vec<HashMap<String, Res>>,
    pub param_bounds: HashMap<NodeId, Vec<DefId>>,
    /// Type arguments of the interface in a bound: `T: Add<T, T>`.
    pub bound_args: HashMap<(NodeId, DefId), Vec<TyId>>,
    pub alias_cache: HashMap<DefId, TyId>,
    pub alias_busy: HashSet<DefId>,
    pub const_busy: HashSet<DefId>,
    pub wk: Option<WellKnown>,
    pub error_ty: TyId,

    pub cur_mod: usize,
    pub cur_type: Option<DefId>,
    pub in_iface: bool,
    /// The interface `Self` refers to in the current declaration. `Self` has what that
    /// interface declares and extends, and nothing else.
    pub self_iface: Option<DefId>,
    pub gen_scope: Vec<(String, NodeId)>,
    pub cx: FnCx,
    pub locals: HashMap<NodeId, Local>,
    /// False-facts of an `if` without `else`; they hold after it if its block diverges.
    pub if_false_facts: HashMap<NodeId, Vec<NodeId>>,
    /// Set once every `TypeInfo` exists. Until then, bound and key checks are deferred.
    pub infos_ready: bool,
    /// Each with the interface that `Self` refers to in it.
    pub deferred: Vec<(Option<DefId>, Deferred)>,
    /// Values of local `const`s, by binding id.
    pub local_consts: HashMap<NodeId, &'a Expr>,
    /// Fields that the condition of a later field mentions.
    pub named_in_where: HashSet<NodeId>,
    /// Names bound by `match mut` to parts of a `@packed` record (E0748).
    pub packed_binds: HashSet<NodeId>,
    /// `where` conditions that have been type-checked, by expression id.
    pub where_ready: HashSet<NodeId>,
    /// Things used in bodies whose size depends on value arguments (`sizes.rs`).
    pub sizes: crate::sizes::Sizes,
    /// Narrowing facts for boolean expressions: the names known to be non-`none` if the
    /// expression is true, and those if it's false (spec §5.2).
    pub facts: HashMap<NodeId, (Vec<NodeId>, Vec<NodeId>)>,
    /// Generic parameters being inferred for the current call.
    pub infer_vars: Vec<NodeId>,
    /// Whether the next expression may be a `Seq` (iteration, method receiver).
    pub allow_seq: bool,
    /// Explicit type arguments of the method about to be called:
    /// `x.method<T>()`.
    pub method_targs: Option<Vec<TyId>>,
    /// The method whose receiver is being checked (`mut_recv_check`).
    pub recv_of: Option<DefId>,
    /// Methods that might replace the value of `self`, or lend all of it `mut` to code
    /// we know nothing about (spec §17: `drop` runs once).
    pub gives_self: HashSet<DefId>,
    /// For each method, the methods it calls on its whole `self` as `mut`.
    pub self_calls: HashMap<DefId, Vec<DefId>>,
    /// Same, for calls inside `drop` bodies.
    pub drop_calls: Vec<(Span, DefId)>,
    /// Whether the next type to resolve may be a C type known only by name (spec §23).
    pub opaque_ok: bool,
    /// Whether `c_char` is unsigned on the target.
    pub c_char_unsigned: bool,
    /// The index expression of `mut xs[a..b]`, which yields a `SliceMut`.
    pub mut_view: Option<NodeId>,
    /// Borrowed arguments. An interface value created for one doesn't own anything.
    pub lent_args: HashSet<NodeId>,
    /// The call belongs to a `select`, so its `mut` argument may be something
    /// that can't be modified.
    pub lends_any: bool,
    /// Type parameters of view types that might be a view.
    pub view_params: HashSet<NodeId>,
    /// Types that exist only because `check_sizes` followed calls into generic
    /// functions. Whether a view type holds a view must depend on the types in the
    /// program, not on how far that walk got.
    pub sizes_made: std::ops::Range<u32>,
    /// A range directly inside index brackets, where either end can be omitted
    /// (`xs[..b]`, `xs[a..]`, `xs[..]`, spec §4).
    pub open_range: Option<NodeId>,
    /// The function body's block, whose scope the parameters live in too.
    pub body_block: Option<NodeId>,
    /// Sizes and alignments known so far (`fixed_layout`).
    pub layouts: RefCell<HashMap<TyId, (i128, i128)>>,
    pub const_vals: ConstVals,
    /// Library functions the compiler knows about, keyed by the name
    /// it uses for them.
    pub lang_fns: Option<HashMap<String, DefId>>,
    /// Field accesses on values: `a.b.c` where `a` is neither a module nor a type.
    pub values: HashSet<NodeId>,
}

/// Where a type appears at the C boundary (spec §23).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CPlace {
    Param,
    Ret,
    /// Inside a record or array.
    Inside,
}

/// Checks that have to wait for complete type information.
#[derive(Clone, Debug)]
pub enum Deferred {
    Bound(TyId, DefId, Span),
    /// The arguments must satisfy the bounds of these generic parameters.
    Bounds(Vec<NodeId>, Vec<TyId>, Span),
    Key(TyId, Span),
    /// The type crosses the C boundary (spec §23).
    CType(TyId, Span, CPlace),
}

pub const BUILTIN_TYPE_NAMES: &[&str] = &[
    "int", "i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64", "isize", "usize", "f32", "f64",
    "bool", "char", "str", "bytes", "Duration", "Size", "void", "never", "List", "Map", "Set",
    "Range", "Seq",
];

pub const BUILTIN_FNS: &[&str] = &["print", "eprint", "panic", "assert", "assert_eq"];

pub const STD_ITEMS: &[&str] = &[
    "math.pi",
    "math.e",
    "math.sqrt",
    "math.pow",
    "math.sin",
    "math.cos",
    "math.tan",
    "math.ln",
    "math.log10",
    "math.exp",
    "io.read_line",
    "io.read_file",
    "io.write_file",
    "env.args",
    "env.get",
    "time.now_ms",
    "time.sleep",
    "test.expect_fail",
    "test.fail",
    "mem.swap",
    "mem.replace",
    "mem.take",
    "mem.drop",
];

pub fn std_item(module: &str, name: &str) -> Option<&'static str> {
    STD_ITEMS.iter().copied().find(|s| {
        s.len() == module.len() + 1 + name.len()
            && s.starts_with(module)
            && s.ends_with(name)
            && s.as_bytes()[module.len()] == b'.'
    })
}

/// Why a value holds a `mut` borrow, or might (`Checker::holds_mut`).
pub struct ByMut {
    pub why: String,
    /// The type parameter that might stand for such a view, formatted as a type.
    param: Option<String>,
}

impl ByMut {
    /// Suggested fix. If a type parameter is to blame, that's to declare that it has a
    /// `clone`; otherwise it's `other`.
    pub fn help(&self, other: impl Into<String>) -> String {
        match &self.param {
            Some(p) => format!("write the bound `{p}: Clone`: then {p} is no such view"),
            None => other.into(),
        }
    }
}

impl<'a> Checker<'a> {
    pub fn new(
        mods: &'a [ModInfo],
        imports: &'a [Vec<(usize, Option<ModRef>)>],
        sm: &'a SourceMap,
        roots: Vec<usize>,
        test_modules: Vec<usize>,
    ) -> Checker<'a> {
        Checker {
            mods,
            imports,
            sm,
            roots,
            test_modules,
            require_main: true,
            diags: Diags::default(),
            defs: Vec::new(),
            types: Types::new(),
            type_info: HashMap::new(),
            iface_args: HashMap::new(),
            iface_info: HashMap::new(),
            fn_sigs: HashMap::new(),
            expr_ty: HashMap::new(),
            res: HashMap::new(),
            calls: HashMap::new(),
            pat_variant: HashMap::new(),
            pat_some: HashSet::new(),
            opened: HashSet::new(),
            pat_ty: HashMap::new(),
            where_is_range: HashSet::new(),
            refine_checks: HashMap::new(),
            captures: HashMap::new(),
            once: HashSet::new(),
            in_static: false,
            const_tys: HashMap::new(),
            local_tys: HashMap::new(),
            recv_modes: HashMap::new(),
            lend: LendTables::default(),
            raw_tys: HashMap::new(),
            spawn_body: None,
            spawn_fails: HashSet::new(),
            spawn_in: HashMap::new(),
            scope_bodies: HashSet::new(),
            lent_to_group: HashMap::new(),
            side_by_side: HashSet::new(),
            sent: HashSet::new(),
            group_fails: HashSet::new(),
            groups: HashSet::new(),
            spawn_failed: false,
            tests: Vec::new(),
            main: None,
            mod_defs: vec![HashMap::new(); mods.len()],
            mscope: vec![HashMap::new(); mods.len()],
            param_bounds: HashMap::new(),
            bound_args: HashMap::new(),
            alias_cache: HashMap::new(),
            alias_busy: HashSet::new(),
            const_busy: HashSet::new(),
            wk: None,
            error_ty: ERROR,
            cur_mod: 0,
            cur_type: None,
            in_iface: false,
            self_iface: None,
            gen_scope: Vec::new(),
            cx: FnCx::default(),
            locals: HashMap::new(),
            if_false_facts: HashMap::new(),
            infos_ready: false,
            deferred: Vec::new(),
            local_consts: HashMap::new(),
            where_ready: HashSet::new(),
            sizes: Default::default(),
            named_in_where: HashSet::new(),
            packed_binds: HashSet::new(),
            facts: HashMap::new(),
            infer_vars: Vec::new(),
            allow_seq: false,
            method_targs: None,
            recv_of: None,
            gives_self: HashSet::new(),
            self_calls: HashMap::new(),
            drop_calls: Vec::new(),
            opaque_ok: false,
            c_char_unsigned: false,
            mut_view: None,
            lent_args: HashSet::new(),
            lends_any: false,
            view_params: HashSet::new(),
            sizes_made: 0..0,
            open_range: None,
            body_block: None,
            layouts: RefCell::new(HashMap::new()),
            const_vals: ConstVals::default(),
            lang_fns: None,
            values: HashSet::new(),
        }
    }

    pub fn wk(&self) -> WellKnown {
        self.wk.expect("prelude collected")
    }

    // ------------------------------------------------------------ diagnostics

    pub fn err(&mut self, code: &'static str, span: Span, label: impl Into<String>) {
        self.diags.push(Diagnostic::error(code, span, label));
    }

    pub fn err_help(
        &mut self,
        code: &'static str,
        span: Span,
        label: impl Into<String>,
        help: impl Into<String>,
    ) {
        self.diags
            .push(Diagnostic::error(code, span, label).with_help(help));
    }

    pub fn warn(&mut self, code: &'static str, span: Span, label: impl Into<String>) {
        self.diags.push(Diagnostic::warning(code, span, label));
    }

    pub fn tn(&self, t: TyId) -> String {
        ty_name(&self.types, &self.defs, t)
    }

    /// Names of two types for the same message, qualified with their modules if two
    /// types would otherwise look the same.
    pub fn tn2(&self, a: TyId, b: TyId) -> [String; 2] {
        let module = |m: usize| self.mods[m].shown.clone();
        ty_names(&self.types, &self.defs, &module, [a, b])
    }

    pub fn def(&self, d: DefId) -> &Def {
        &self.defs[d.0 as usize]
    }

    pub fn item(&self, module: usize, item: usize) -> &'a Item {
        &self.mods[module].ast.items[item]
    }

    pub fn fn_decl(&self, d: DefId) -> &'a FnDecl {
        let def = &self.defs[d.0 as usize];
        let m = def.module;
        match def.kind {
            DefKind::Fn { item } => match &self.item(m, item).kind {
                ItemKind::Fn(f) => f,
                _ => unreachable!(),
            },
            DefKind::Method { item, member, .. } => match &self.item(m, item).kind {
                ItemKind::Type(t) => match &t.body {
                    TypeBody::Members(ms) => match &ms[member] {
                        Member::Method(f) => f,
                        _ => unreachable!(),
                    },
                    _ => unreachable!(),
                },
                _ => unreachable!(),
            },
            DefKind::IfaceMethod { item, index, .. } => match &self.item(m, item).kind {
                ItemKind::Interface(i) => &i.methods[index],
                _ => unreachable!(),
            },
            _ => panic!("not a function"),
        }
    }

    /// Whether a `t` is a view or contains one (spec §19).
    pub fn has_view(&self, t: TyId) -> bool {
        self.has_view_if(t, &self.view_params)
    }

    /// The view type that `t` is or contains, for use in a message. Falls back to `t`
    /// itself if we can't point at a part. A refined type holds a view through its base.
    pub fn view_part(&self, t: TyId) -> Option<TyId> {
        work(1, &limits::TYPES);
        if !self.has_view(t) {
            return None;
        }
        let parts: Vec<TyId> = match self.ty(t) {
            Ty::Adt(d, _) if self.is_view_def(d) => return Some(t),
            Ty::Adt(d, args) => match self.types.refined.get(&d) {
                Some(&b) => vec![b],
                None => args.to_vec(),
            },
            Ty::List(a)
            | Ty::Set(a)
            | Ty::Opt(a)
            | Ty::Array(a, _)
            | Ty::Range(a)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Cell(a) => vec![a],
            Ty::Map(a, b) | Ty::Res(a, b) => vec![a, b],
            Ty::Tuple(ts) => ts.to_vec(),
            // This only affects the wording: `has_view` said yes, so we'll name `t`.
            _ => Vec::new(),
        };
        Some(
            parts
                .into_iter()
                .find_map(|a| self.view_part(a))
                .unwrap_or(t),
        )
    }

    fn has_view_if(&self, t: TyId, params: &HashSet<NodeId>) -> bool {
        self.types.has_view(t, &|w| match w {
            Who::Type(d) => self.is_view_def(d),
            Who::Param(p) => params.contains(&p),
            Who::SelfTy => self.cx.self_view,
        })
    }

    /// Finds a view that would end up inside an owned interface value when `from`, or
    /// part of it, is converted to `to`. Nothing would know that it's borrowed.
    fn view_boxed(&self, from: TyId, to: TyId) -> Option<TyId> {
        match (self.ty(from), self.ty(to)) {
            (Ty::Iface(..), Ty::Iface(..)) => None,
            (Ty::Res(a, e1), Ty::Res(b, e2)) => {
                self.view_boxed(a, b).or_else(|| self.view_boxed(e1, e2))
            }
            (Ty::Opt(a), Ty::Opt(b)) => self.view_boxed(a, b),
            (_, Ty::Opt(b)) | (_, Ty::Res(b, _)) => self.view_boxed(from, b),
            (_, Ty::Iface(..)) if self.has_view(from) => Some(from),
            _ => None,
        }
    }

    /// Reports E0726 if `from` turns into the owned interface value `to`.
    pub fn no_boxed_view(&mut self, at: Span, from: TyId, to: TyId) {
        if let Some(v) = self.view_boxed(from, to) {
            self.err_help(
                "E0726",
                at,
                format!("an interface value cannot own a view ({})", self.tn(v)),
                "a parameter of an interface type without `own` borrows it",
            );
        }
    }

    /// Type parameters of view types that are a view somewhere in the program;
    /// the methods have to be correct for that case too. This runs after the
    /// passes, when the context of a body (`cx.self_view`) is gone, and a type
    /// `W<Self>` doesn't say which interface its `Self` belongs to. Inside a
    /// body, `Self` is only written in interface methods. So we treat it as a
    /// view if any interface that a view implements has a method with a body.
    /// The ZIR check asks the same question about the types after generics
    /// have been expanded.
    pub fn params_with_views(&self) -> HashSet<NodeId> {
        let mut out = self.view_params.clone();
        limits::scan(self.defs.len());
        let self_view = self.defs.iter().any(|d| match d.kind {
            DefKind::IfaceMethod { owner, item, index } => {
                let has_body = match &self.item(d.module, item).kind {
                    ItemKind::Interface(i) => {
                        i.methods.get(index).is_some_and(|f| f.body.is_some())
                    }
                    _ => true,
                };
                has_body && self.view_iface(owner)
            }
            _ => false,
        });
        let has = |t: TyId, params: &HashSet<NodeId>| {
            self.types.has_view(t, &|w| match w {
                Who::Type(d) => self.is_view_def(d),
                Who::Param(p) => params.contains(&p),
                Who::SelfTy => self_view,
            })
        };
        loop {
            let before = out.len();
            let all = 0..self.types.len() as u32;
            for t in all.filter(|t| !self.sizes_made.contains(t)).map(TyId) {
                let Ty::Adt(d, args) = self.types.get(t) else {
                    continue;
                };
                let Some(info) = self.type_info.get(d).filter(|i| i.is_view) else {
                    continue;
                };
                for (g, a) in info.generics.iter().zip(args) {
                    if !out.contains(g) && has(*a, &out) {
                        out.insert(*g);
                    }
                }
            }
            if out.len() == before {
                return out;
            }
        }
    }

    /// Whether a view implements interface `i`, i.e. whether its `Self` can be a view.
    pub fn view_iface(&self, i: DefId) -> bool {
        limits::scan(self.type_info.len());
        let mut all = self.type_info.values();
        all.any(|t| t.is_view && t.impls.contains(&i))
    }

    pub fn is_view_def(&self, d: DefId) -> bool {
        matches!(self.defs[d.0 as usize].kind, DefKind::Type { .. }) && self.type_decl(d).is_view
    }

    /// Finds a view type used as an argument of a type that can't hold one (spec §19).
    /// Views are allowed in `T?`, `T!`, tuples, `Lend`, `Seq`, function parameters and
    /// results, and other views.
    pub fn view_inside(&self, t: TyId) -> Option<TyId> {
        work(1, &limits::TYPES);
        // A refined type has no arguments, and its base was checked where it's declared.
        // For what it contains, use `has_view`.
        let none_of = |ts: &[TyId]| ts.iter().copied().find(|&a| self.has_view(a));
        let each = |ts: &[TyId]| ts.iter().find_map(|&a| self.view_inside(a));
        match self.types.get(t) {
            Ty::Opt(a) | Ty::Lend(a, _) | Ty::Seq(a, _) => self.view_inside(*a),
            Ty::Res(a, b) => each(&[*a, *b]),
            Ty::Tuple(ts) => each(ts),
            Ty::Adt(d, args) => {
                if self.is_view_def(*d) {
                    each(args)
                } else {
                    none_of(args)
                }
            }
            Ty::List(a)
            | Ty::Set(a)
            | Ty::Array(a, _)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Cell(a)
            | Ty::Range(a)
            | Ty::Raw(a) => none_of(&[*a]),
            Ty::Map(a, b) => none_of(&[*a, *b]),
            Ty::Iface(_, args) => none_of(args),
            // Parameters and results only exist for the duration of the call.
            Ty::Fn(..) | Ty::CFn(..) => None,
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
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Val(_)
            | Ty::Poly(_) => None,
        }
    }

    pub fn type_decl(&self, d: DefId) -> &'a TypeDecl {
        let def = &self.defs[d.0 as usize];
        match def.kind {
            DefKind::Type { item } => match &self.item(def.module, item).kind {
                ItemKind::Type(t) => t,
                _ => unreachable!(),
            },
            _ => panic!("not a type"),
        }
    }

    pub fn iface_decl(&self, d: DefId) -> &'a InterfaceDecl {
        let def = &self.defs[d.0 as usize];
        match def.kind {
            DefKind::Interface { item } => match &self.item(def.module, item).kind {
                ItemKind::Interface(t) => t,
                _ => unreachable!(),
            },
            _ => panic!("not an interface"),
        }
    }

    pub fn const_decl(&self, d: DefId) -> &'a ConstDecl {
        let def = &self.defs[d.0 as usize];
        match def.kind {
            DefKind::Const { item } => match &self.item(def.module, item).kind {
                ItemKind::Const(c) => c,
                _ => unreachable!(),
            },
            _ => panic!("not a const"),
        }
    }

    pub fn static_decl(&self, d: DefId) -> &'a StaticDecl {
        let def = &self.defs[d.0 as usize];
        match def.kind {
            DefKind::Static { item } => match &self.item(def.module, item).kind {
                ItemKind::Static(c) => c,
                _ => unreachable!(),
            },
            _ => panic!("not a static"),
        }
    }

    pub fn record_fields(&self, d: DefId) -> Vec<&'a Field> {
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

    pub fn variant_decl(&self, d: DefId) -> &'a Variant {
        let def = &self.defs[d.0 as usize];
        match def.kind {
            DefKind::Variant { owner, index } => {
                let vs: Vec<&'a Variant> = match &self.type_decl(owner).body {
                    TypeBody::Members(ms) => ms
                        .iter()
                        .filter_map(|m| match m {
                            Member::Variant(v) => Some(v),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                vs[index]
            }
            _ => panic!("not a variant"),
        }
    }

    // ------------------------------------------------------------ type helpers

    pub fn ty(&self, t: TyId) -> Ty {
        let t = self.types.get(t);
        limits::scan(match t {
            Ty::Tuple(ts) | Ty::Adt(_, ts) | Ty::Iface(_, ts) => ts.len(),
            Ty::Fn(ps, _) => ps.len(),
            _ => 0,
        });
        t.clone()
    }

    pub fn opt(&mut self, t: TyId) -> TyId {
        self.types.opt(t)
    }

    pub fn is_never(&self, t: TyId) -> bool {
        matches!(self.types.get(t), Ty::Never)
    }

    pub fn is_err(&self, t: TyId) -> bool {
        self.types.contains_error(t)
    }

    pub fn error_iface(&mut self) -> TyId {
        let d = self.wk().error;
        self.types.intern(Ty::Iface(d, Vec::new()))
    }

    /// The base of a refined type, all the way down; other types are returned
    /// unchanged. A single step isn't enough: given `type R2 = R1 where ...`, `R2`
    /// would miss the operations of `R1`'s base.
    pub fn decay(&self, t: TyId) -> TyId {
        self.types.base(t)
    }

    /// The type underneath all conditions: `int` for a refinement of a
    /// refinement of `int`.
    pub fn full_decay(&self, t: TyId) -> TyId {
        self.types.base(t)
    }

    pub fn is_refined(&self, t: TyId) -> Option<DefId> {
        if let Ty::Adt(d, _) = self.types.get(t) {
            if let Some(TypeInfo {
                shape: Shape::Refined(_),
                ..
            }) = self.type_info.get(d)
            {
                return Some(*d);
            }
        }
        None
    }

    /// Strips `?` and takes the success side of `!`. Used to guide the typing of literals.
    pub fn strip_hint(&self, t: TyId) -> TyId {
        match self.types.get(t) {
            Ty::Opt(a) => self.strip_hint(*a),
            Ty::Res(a, _) => self.strip_hint(*a),
            _ => self.decay(t),
        }
    }

    pub fn is_choice(&self, t: TyId) -> Option<DefId> {
        if let Ty::Adt(d, _) = self.types.get(t) {
            if let Some(TypeInfo {
                shape: Shape::Choice(_),
                ..
            }) = self.type_info.get(d)
            {
                return Some(*d);
            }
        }
        None
    }

    pub fn is_dataless_choice(&self, d: DefId) -> bool {
        matches!(self.type_info.get(&d), Some(TypeInfo { shape: Shape::Choice(vs), .. }) if vs.iter().all(|v| v.fields.is_none()))
    }

    /// Maps the generic parameters of `d` to the given arguments.
    pub fn adt_subst(&self, d: DefId, args: &[TyId]) -> HashMap<NodeId, TyId> {
        let mut m = HashMap::new();
        if let Some(ti) = self.type_info.get(&d) {
            for (g, a) in ti.generics.iter().zip(args) {
                m.insert(*g, *a);
            }
        }
        m
    }

    pub fn implements(&self, t: TyId, iface: DefId) -> bool {
        work(1, &limits::TYPES);
        let wk = self.wk();
        match self.ty(t) {
            Ty::Error | Ty::Never => true,
            Ty::Param(p) => {
                let bs = self.param_bounds.get(&p).cloned().unwrap_or_default();
                bs.iter()
                    .any(|b| *b == iface || self.iface_extends(*b, iface))
            }
            // An interface value is a box, which moves no matter what it contains. The
            // operations the compiler generates for a type (copy, clone, `==`, hash) aren't in
            // its method table, so it never satisfies a bound that asks for one of them.
            Ty::Iface(d, _) => {
                let made = [wk.copy, wk.clone, wk.eq, wk.hash];
                self.iface_extends(d, iface)
                    && !made
                        .iter()
                        .any(|&w| iface == w || self.iface_extends(iface, w))
            }
            // A default method body has to work for every type that implements the interface,
            // so that's all it can assume about `Self`.
            Ty::SelfTy => self
                .self_iface
                .is_some_and(|i| self.iface_extends(i, iface)),
            Ty::Adt(d, args) => {
                if let Some(b) = self.refined_base(d) {
                    if iface == wk.clone {
                        return self.auto_clone_ok(t);
                    }
                    if iface == wk.copy {
                        return self.is_copy(t);
                    }
                    return self.implements(b, iface) && self.keeps_conditions(iface);
                }
                // Built-in properties take precedence over the declared list: a type can say
                // `Copy` even though it can't be copied.
                if iface == wk.copy {
                    return self.is_copy(t);
                }
                if iface == wk.send {
                    return self.not_send(t).is_none();
                }
                // An error can leave its task, taking everything in it along.
                if (iface == wk.error || self.iface_extends(iface, wk.error))
                    && self.has_tasks()
                    && args.iter().any(|&a| self.not_send(a).is_some())
                {
                    return false;
                }
                let Some(ti) = self.type_info.get(&d) else {
                    return false;
                };
                // If a type lists `Clone`, `Eq` or `Hash` but doesn't define the method, it gets
                // the compiler-generated one. That one needs every field to support it, and
                // listing the interface doesn't change that.
                let made = |name: &str| !ti.methods.contains_key(name);
                let auto = (iface == wk.clone && made("clone"))
                    || (iface == wk.eq && made("eq"))
                    || (iface == wk.hash && made("hash"));
                if ti.impls.contains(&iface) && !auto && self.is_lib(d) && !args.is_empty() {
                    // The `eq`, `hash` and `compare` of library types are instantiated per type
                    // argument and use those of the argument.
                    let glue = [wk.eq, wk.hash, wk.ord];
                    let need = glue.iter().filter(|&&w| self.iface_extends(iface, w));
                    let need: Vec<DefId> = need.copied().collect();
                    if !need.is_empty() {
                        return args
                            .iter()
                            .all(|&a| need.iter().all(|&w| self.implements(a, w)));
                    }
                }
                // An interface that extends `Clone` promises copies as well.
                let copies = iface != wk.clone && self.iface_extends(iface, wk.clone);
                if copies && made("clone") && self.holds_mut(t).is_some() {
                    return false;
                }
                if (ti.impls.contains(&iface) && !auto) || iface == wk.display {
                    return true;
                }
                if iface == wk.clone {
                    // A type with `Drop` has no automatic `Clone` (spec §17).
                    return self.auto_clone_ok(t);
                }
                if iface == wk.eq {
                    return self.auto_eq(t);
                }
                iface == wk.hash && self.is_key_type(t)
            }
            Ty::Void
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
            | Ty::F32
            | Ty::F64
            | Ty::Int(_)
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Range(_)
            | Ty::Seq(..)
            | Ty::Lend(..)
            | Ty::Tuple(_)
            | Ty::Fn(..)
            | Ty::Opt(_)
            | Ty::Res(..)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Array(..)
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => {
                let decl = self.types.decl_of(t);
                let decl = decl.and_then(|(d, _)| self.type_info.get(&d));
                if decl.is_some_and(|ti| ti.impls.contains(&iface)) {
                    return true;
                }
                if iface == wk.display {
                    return self.shows(t);
                }
                if iface == wk.clone {
                    return !matches!(self.ty(t), Ty::Void) && self.auto_clone_ok(t);
                }
                if iface == wk.eq {
                    return self.auto_eq(t);
                }
                if iface == wk.ord {
                    return self.builtin_ord(t);
                }
                if iface == wk.hash {
                    return self.is_key_type(t);
                }
                if iface == wk.send {
                    return self.not_send(t).is_none();
                }
                if self.is_lib(iface) {
                    match self.def(iface).name.as_str() {
                        "AtomicInt" => return matches!(self.ty(t), Ty::Int(_)),
                        "AtomicValue" => return matches!(self.ty(t), Ty::Int(_) | Ty::Bool),
                        _ => {}
                    }
                }
                iface == wk.copy && self.is_copy(t)
            }
        }
    }

    /// Whether values of a language-level type can be shown as text.
    fn shows(&self, t: TyId) -> bool {
        match self.ty(t) {
            // `shared T` shows its contents; `weak T` and `Cell<T>` show nothing (spec §20).
            Ty::Shared(a) => self.implements(a, self.wk().display),
            Ty::Weak(_) | Ty::Cell(_) => false,
            Ty::Fn(..) | Ty::CFn(..) | Ty::Raw(_) | Ty::Seq(..) | Ty::Void | Ty::Bytes => false,
            Ty::Error
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Duration
            | Ty::Size
            | Ty::F32
            | Ty::F64
            | Ty::Int(_)
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Range(_)
            | Ty::Lend(..)
            | Ty::Tuple(_)
            | Ty::Opt(_)
            | Ty::Res(..)
            | Ty::Adt(..)
            | Ty::Array(..)
            | Ty::Val(_)
            | Ty::Poly(_) => true,
            Ty::Iface(..) | Ty::Param(_) | Ty::SelfTy => self.implements(t, self.wk().display),
        }
    }

    /// The type arguments with which `t` implements `iface`, if it
    /// declares that it does.
    pub fn impl_args(&mut self, t: TyId, iface: DefId) -> Option<Vec<TyId>> {
        match self.ty(t) {
            Ty::Iface(d, args) => self.parent_args(d, iface, &args, t),
            Ty::Param(p) => {
                if let Some(args) = self.bound_args.get(&(p, iface)) {
                    return Some(args.clone());
                }
                let bs = self.param_bounds.get(&p).cloned().unwrap_or_default();
                bs.into_iter().find_map(|b| {
                    let args = self.bound_args.get(&(p, b)).cloned().unwrap_or_default();
                    self.parent_args(b, iface, &args, t)
                })
            }
            Ty::SelfTy => {
                let i = self.self_iface?;
                let gs = self.iface_info.get(&i)?.generics.clone();
                let own: Vec<TyId> = gs
                    .into_iter()
                    .map(|g| self.types.intern(Ty::Param(g)))
                    .collect();
                self.parent_args(i, iface, &own, t)
            }
            Ty::Adt(d, _) if self.refined_base(d).is_some() => {
                self.impl_args(self.refined_base(d)?, iface)
            }
            _ => {
                let (d, targs) = self.types.decl_of(t)?;
                let args = self.iface_args.get(&(d, iface))?.clone();
                let sub = self.adt_subst(d, &targs);
                Some(self.subst_all(&args, &sub, t))
            }
        }
    }

    /// The type arguments of `iface` for a value that has `sub<args>`, where `sub` is
    /// `iface` or extends it.
    fn parent_args(
        &mut self,
        sub: DefId,
        iface: DefId,
        args: &[TyId],
        me: TyId,
    ) -> Option<Vec<TyId>> {
        if sub == iface {
            return Some(args.to_vec());
        }
        let given = self.iface_args.get(&(sub, iface))?.clone();
        let gs = self.iface_info.get(&sub)?.generics.iter().copied();
        let map = gs.zip(args.iter().copied()).collect();
        Some(self.subst_all(&given, &map, me))
    }

    pub fn subst_all(&mut self, ts: &[TyId], map: &HashMap<NodeId, TyId>, me: TyId) -> Vec<TyId> {
        ts.iter()
            .map(|&a| self.types.subst(a, map, Some(me)))
            .collect()
    }

    /// Whether `t` implements `iface<args>`.
    pub fn has_iface(&mut self, t: TyId, iface: DefId, args: &[TyId]) -> bool {
        self.implements(t, iface)
            && (args.is_empty()
                || matches!(self.ty(t), Ty::Error | Ty::Never)
                || args.iter().any(|a| self.types.contains_error(*a))
                || self.impl_args(t, iface).is_some_and(|have| have == args))
    }

    pub fn iface_extends(&self, sub: DefId, sup: DefId) -> bool {
        let all = crate::program::all_ifaces(&self.iface_info, sub);
        work(2 * all.len(), &limits::INTERFACES);
        all.contains(&sup)
    }

    pub fn builtin_ord(&self, t: TyId) -> bool {
        matches!(
            self.ty(self.full_decay(t)),
            Ty::Int(_) | Ty::F32 | Ty::F64 | Ty::Char | Ty::Str | Ty::Duration | Ty::Size
        )
    }

    /// Whether `d` is from the library, whose collections compare, hash and copy their contents.
    /// ([`Self::auto_eq`] is false for functions, interfaces, `Seq`, `weak` and `Cell`.)
    pub fn is_lib(&self, d: DefId) -> bool {
        self.mods[self.def(d).module].is_lib
    }

    pub fn auto_eq(&self, t: TyId) -> bool {
        self.eq_in(t, &HashMap::new(), &mut HashSet::new())
    }

    /// `of` says, for each type parameter of the type whose fields we're looking at,
    /// whether its argument is comparable.
    fn eq_in(
        &self,
        t: TyId,
        of: &HashMap<NodeId, bool>,
        seen: &mut HashSet<(DefId, Vec<bool>)>,
    ) -> bool {
        work(1, &limits::TYPES);
        match self.ty(t) {
            Ty::Fn(..) | Ty::Iface(..) | Ty::Seq(..) | Ty::Void => false,
            Ty::Weak(_) | Ty::Cell(_) => false,
            Ty::Param(p) => match of.get(&p) {
                Some(eq) => *eq,
                None => self.implements(t, self.wk().eq),
            },
            Ty::SelfTy => self.implements(t, self.wk().eq),
            Ty::List(a) | Ty::Set(a) | Ty::Opt(a) | Ty::Range(a) | Ty::Array(a, _) => {
                self.eq_in(a, of, seen)
            }
            Ty::Shared(a) | Ty::Lend(a, _) => self.eq_in(a, of, seen),
            Ty::Map(a, b) | Ty::Res(a, b) => self.eq_in(a, of, seen) && self.eq_in(b, of, seen),
            Ty::Tuple(ts) => ts.iter().all(|x| self.eq_in(*x, of, seen)),
            Ty::Adt(d, args) => {
                let Some(ti) = self.type_info.get(&d) else {
                    return false;
                };
                let args: Vec<bool> = args.iter().map(|&a| self.eq_in(a, of, seen)).collect();
                if ti.methods.contains_key("eq") {
                    return !self.is_lib(d) || args.iter().all(|&a| a);
                }
                let of = ti.generics.iter().copied().zip(args.clone()).collect();
                // Recursive type: this occurrence has whatever the rest of it has.
                if !seen.insert((d, args)) {
                    return true;
                }
                let fts: Vec<TyId> = match &ti.shape {
                    Shape::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    Shape::Choice(vs) => {
                        let fs = vs.iter().flat_map(|v| v.fields.iter().flatten());
                        fs.map(|f| f.ty).collect()
                    }
                    Shape::Refined(b) => vec![*b],
                    Shape::Pending | Shape::Opaque => Vec::new(),
                };
                fts.into_iter().all(|ft| self.eq_in(ft, &of, seen))
            }
            // Compares addresses, not what they point to.
            Ty::Raw(_) | Ty::CFn(..) => true,
            Ty::Error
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
            | Ty::Val(_)
            | Ty::Poly(_) => true,
        }
    }

    /// Substitution that never interns a new type. If the substituted type doesn't
    /// exist yet we return the original, so this is only good for queries.
    pub fn subst_ro(&self, t: TyId, sub: &HashMap<NodeId, TyId>) -> TyId {
        if let Ty::Param(p) = self.ty(t) {
            if let Some(x) = sub.get(&p) {
                return *x;
            }
        }
        t
    }

    pub fn refined_base(&self, d: DefId) -> Option<TyId> {
        match self.type_info.get(&d) {
            Some(TypeInfo {
                shape: Shape::Refined(b),
                ..
            }) => Some(*b),
            _ => None,
        }
    }

    /// Whether `t` has `Hash`, which is what `Map` keys and `Set` elements
    /// need (spec §15.9).
    pub fn is_key_type(&self, t: TyId) -> bool {
        self.hash_in(t, &mut HashSet::new())
    }

    /// A type has `Hash` if it defines its own `hash`, or if all its parts have it and
    /// equal parts mean equal values.
    fn hash_in(&self, t: TyId, seen: &mut HashSet<DefId>) -> bool {
        work(1, &limits::TYPES);
        match self.ty(self.full_decay(t)) {
            Ty::Int(_) | Ty::Bool | Ty::Char | Ty::Str | Ty::Bytes => true,
            Ty::Duration | Ty::Size | Ty::Error => true,
            Ty::Tuple(ts) => ts.iter().all(|x| self.hash_in(*x, seen)),
            Ty::Array(a, _) | Ty::List(a) | Ty::Opt(a) | Ty::Shared(a) | Ty::Lend(a, _) => {
                self.hash_in(a, seen)
            }
            Ty::Adt(d, args) => {
                let Some(ti) = self.type_info.get(&d) else {
                    return false;
                };
                // Its own method, or a default body from an interface.
                let own = |m: &str| ti.methods.contains_key(m);
                if own("hash") {
                    return ti.impls.contains(&self.wk().hash)
                        && (!self.is_lib(d) || args.iter().all(|&a| self.hash_in(a, seen)));
                }
                let fields: Vec<TyId> = match &ti.shape {
                    Shape::Record(fs) => fs.iter().map(|f| f.ty).collect(),
                    Shape::Choice(vs) => {
                        let fs = vs.iter().flat_map(|v| v.fields.iter().flatten());
                        fs.map(|f| f.ty).collect()
                    }
                    _ => return false,
                };
                if own("eq") || self.has_view(t) || !args.iter().all(|&a| self.hash_in(a, seen)) {
                    return false;
                }
                // Recursive type: this occurrence has whatever the rest of it has.
                !seen.insert(d)
                    || fields.into_iter().all(|f| match self.ty(f) {
                        Ty::Param(p) if ti.generics.contains(&p) => true,
                        _ => self.hash_in(f, seen),
                    })
            }
            Ty::Param(_) | Ty::SelfTy => self.implements(t, self.wk().hash),
            // `nan` isn't equal to itself.
            Ty::F32 | Ty::F64 => false,
            Ty::Map(..) | Ty::Set(_) | Ty::Range(_) | Ty::Res(..) | Ty::Seq(..) => false,
            Ty::Fn(..) | Ty::CFn(..) | Ty::Raw(_) | Ty::Iface(..) => false,
            Ty::Weak(_) | Ty::Cell(_) | Ty::Void | Ty::Never => false,
            Ty::Val(_) | Ty::Poly(_) => false,
        }
    }

    /// Whether the type `d` implements `Drop` (spec §17). Always false while the
    /// well-known interfaces haven't been resolved yet.
    pub fn has_drop(&self, d: DefId) -> bool {
        let Some(wk) = self.wk else { return false };
        self.type_info
            .get(&d)
            .is_some_and(|ti| ti.impls.contains(&wk.drop))
    }

    /// Whether `t` is a type with `Drop`, looking through `?`.
    pub fn is_drop_ty(&self, t: TyId) -> bool {
        // Refining a type with `Drop` doesn't take its `Drop` away.
        match self.ty(self.types.base(t)) {
            Ty::Opt(x) => self.is_drop_ty(x),
            Ty::Adt(d, _) => self.has_drop(d),
            // Neither a pattern nor a path moves anything out of these.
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
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Range(_)
            | Ty::Seq(..)
            | Ty::Lend(..)
            | Ty::Tuple(_)
            | Ty::Fn(..)
            | Ty::Res(..)
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Array(..)
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => false,
        }
    }

    /// Finds the field through which a `t` holds a `mut` borrow, or the type parameter
    /// through which it might. Such a borrow is exclusive, so nothing the compiler
    /// generates may copy the value: neither `Copy` nor the automatic `clone`.
    ///
    /// We look at what the value itself contains: fields, tuple elements, `T?` and
    /// `T!`, the base of a refined type. A field that a view only reads (`x: T`)
    /// doesn't count, since two readers are fine. A type with its own `clone` decides
    /// there what happens to its fields, and that method is checked like any other. The
    /// exception is the library, whose `clone` may copy whatever it's given.
    ///
    /// The question is asked about the type substituted for `T` or `Self` where it's
    /// used, so when we do meet a parameter there's no bound here to say what it is. It
    /// counts as holding a `mut` borrow if a view is passed for it anywhere
    /// (`view_params`), unless a bound says that it has a `clone`.
    pub fn holds_mut(&self, t: TyId) -> Option<ByMut> {
        self.holds_mut_in(t, false)
    }

    /// `decl`: `t` is part of a declaration, whose parameters say nothing yet.
    pub fn holds_mut_in(&self, t: TyId, decl: bool) -> Option<ByMut> {
        // Each type comes with whether it's part of a declaration. In that case its
        // parameters are skipped, and we look at the arguments instead.
        let (mut seen, mut todo) = (HashSet::from([(t, decl)]), vec![(t, decl)]);
        while let Some((t, decl)) = todo.pop() {
            work(1, &limits::TYPES);
            let mut parts = Vec::new();
            match self.ty(t) {
                Ty::Adt(d, args) => {
                    let Some(ti) = self.type_info.get(&d) else {
                        continue;
                    };
                    let (all, sigs) = (&self.type_info, &self.fn_sigs);
                    if own_clone(d, all, sigs, &self.defs, &self.types).is_some() {
                        if self.is_lib(d) {
                            parts.extend(args);
                        }
                        todo.extend(
                            parts
                                .into_iter()
                                .map(|x| (x, decl))
                                .filter(|&x| seen.insert(x)),
                        );
                        continue;
                    }
                    if let Some(f) = ti.mut_field() {
                        let (f, v) = (&f.name, &self.def(d).name);
                        let why = format!("field `{f}` of `{v}` is `mut`");
                        return Some(ByMut { why, param: None });
                    }
                    let fields: Vec<TyId> = match &ti.shape {
                        Shape::Record(fs) => {
                            let had = fs.iter().filter(|f| !ti.is_view || f.mode == Mode::Own);
                            had.map(|f| f.ty).collect()
                        }
                        Shape::Choice(vs) => {
                            let fs = vs.iter().flat_map(|v| v.fields.iter().flatten());
                            fs.map(|f| f.ty).collect()
                        }
                        Shape::Refined(b) => vec![*b],
                        Shape::Opaque | Shape::Pending => Vec::new(),
                    };
                    let hidden = matches!(ti.shape, Shape::Opaque | Shape::Pending);
                    for (&g, a) in ti.generics.iter().zip(args) {
                        let is = |w: Who| matches!(w, Who::Param(p) if p == g);
                        if hidden || fields.iter().any(|&f| self.types.has_view(f, &is)) {
                            parts.push(a);
                        }
                    }
                    let fields = fields.into_iter().map(|f| (f, true));
                    todo.extend(fields.filter(|&x| seen.insert(x)));
                }
                Ty::Param(p) if !decl && self.view_params.contains(&p) => {
                    let wk = self.wk();
                    let bounds = self.param_bounds.get(&p).cloned().unwrap_or_default();
                    let copied = |b: &DefId| {
                        self.iface_extends(*b, wk.clone) || self.iface_extends(*b, wk.copy)
                    };
                    if !bounds.iter().any(copied) {
                        let p = self.tn(t);
                        let why = format!("{p} may be a view with a `mut` field");
                        return Some(ByMut {
                            why,
                            param: Some(p),
                        });
                    }
                }
                // Another owner, or code. What these lead to doesn't get copied.
                Ty::Shared(_) | Ty::Weak(_) | Ty::Raw(_) | Ty::Fn(..) | Ty::CFn(..) => {}
                Ty::Iface(..) | Ty::Seq(..) => {}
                Ty::Lend(..)
                | Ty::List(_)
                | Ty::Map(..)
                | Ty::Set(_)
                | Ty::Range(_)
                | Ty::Tuple(_)
                | Ty::Opt(_)
                | Ty::Res(..)
                | Ty::Cell(_)
                | Ty::Array(..) => self.types.parts(t, &mut parts),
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
                | Ty::Param(_)
                | Ty::SelfTy
                | Ty::Val(_)
                | Ty::Poly(_) => {}
            }
            todo.extend(
                parts
                    .into_iter()
                    .map(|x| (x, decl))
                    .filter(|&x| seen.insert(x)),
            );
        }
        None
    }

    /// Checks a use of method `name` on a `t`, explicitly or through syntax (`==`, a
    /// loop, string conversion). A default method of an interface that extends `Clone`
    /// is free to copy `Self`, and its body is checked only once for all types. So we
    /// check the actual `Self` type here, along with the types inside it, since `==` on
    /// the whole calls their methods.
    pub fn may_copy_self(&mut self, name: &str, t: TyId, span: Span) {
        let clone = self.wk().clone;
        let (mut seen, mut todo) = (HashSet::from([t]), vec![t]);
        while let Some(t) = todo.pop() {
            work(1, &limits::TYPES);
            let mut parts = Vec::new();
            self.types.parts(t, &mut parts);
            todo.extend(parts.into_iter().filter(|&x| seen.insert(x)));
            let Ty::Adt(d, _) = self.ty(t) else {
                continue;
            };
            let Some(ti) = self.type_info.get(&d) else {
                continue;
            };
            let fields: Vec<TyId> = match &ti.shape {
                Shape::Record(fs) if ti.is_view => fs.iter().map(|f| f.ty).collect(),
                _ => Vec::new(),
            };
            let gives = |i: &&DefId| {
                let ms = self.iface_info.get(i).map(|i| &i.methods);
                ti.methods
                    .get(name)
                    .is_some_and(|m| ms.is_some_and(|ms| ms.iter().any(|x| x.1 == *m)))
            };
            let from = ti.impls.iter().find(gives).copied();
            todo.extend(fields.into_iter().filter(|&x| seen.insert(x)));
            let Some(i) = from.filter(|&i| self.iface_extends(i, clone)) else {
                continue;
            };
            let Some(by) = self.holds_mut(t) else {
                continue;
            };
            let why = &by.why;
            let (tn, iname) = (self.tn(t), self.def(i).name.clone());
            let tname = self.def(d).name.clone();
            self.err_help(
                "E0417",
                span,
                format!("{tn} cannot have `{name}` of `{iname}`, which extends `Clone`: {why}, and only one can borrow that"),
                by.help(format!("write `{name}` in `{tname}`")),
            );
            return;
        }
    }

    /// Whether the built-in `clone()` can copy every part of `t`. A part with `Drop`
    /// needs its own `clone` (spec §17), and a `mut` borrow can't be copied at all.
    pub fn auto_clone_ok(&self, t: TyId) -> bool {
        self.auto_clone_in(t, false, &mut HashSet::new()) && self.holds_mut(t).is_none()
    }

    /// Same, for a part of a type declaration. Its type parameters are ignored here;
    /// whoever uses the type checks the arguments.
    pub fn part_clones(&self, t: TyId) -> bool {
        self.auto_clone_in(t, true, &mut HashSet::new()) && self.holds_mut_in(t, true).is_none()
    }

    /// `decl`: `t` is part of a type declaration, whose parameters are covered by
    /// checking the arguments.
    fn auto_clone_in(&self, t: TyId, decl: bool, seen: &mut HashSet<DefId>) -> bool {
        work(1, &limits::TYPES);
        match self.ty(t) {
            // In `lib/`, this is checked where the function is called.
            Ty::Param(_) if decl || self.mods[self.cur_mod].is_lib => true,
            Ty::Param(_) | Ty::SelfTy => {
                let wk = self.wk();
                self.implements(t, wk.clone) || self.implements(t, wk.copy)
            }
            Ty::Adt(d, args) => {
                let (ti, sigs) = (&self.type_info, &self.fn_sigs);
                let own = own_clone(d, ti, sigs, &self.defs, &self.types).is_some();
                // A user-defined `clone` decides what happens to the fields, even a `Cell`.
                if own || self.has_drop(d) {
                    let lib = self.is_lib(d);
                    return own
                        && (!lib || args.iter().all(|&a| self.auto_clone_in(a, decl, seen)));
                }
                if !args.iter().all(|&a| self.auto_clone_in(a, decl, seen)) {
                    return false;
                }
                if !seen.insert(d) {
                    return true;
                }
                let fields: Vec<TyId> = match self.type_info.get(&d).map(|ti| &ti.shape) {
                    Some(Shape::Record(fs)) => fs.iter().map(|f| f.ty).collect(),
                    Some(Shape::Choice(vs)) => vs
                        .iter()
                        .flat_map(|v| v.fields.iter().flatten().map(|f| f.ty))
                        .collect(),
                    Some(Shape::Refined(b)) => vec![*b],
                    _ => Vec::new(),
                };
                // The `where` conditions aren't tested for a copy, so it must be the same value.
                if self.type_info.get(&d).is_some_and(|ti| ti.has_where) {
                    let args = args.iter().map(|&a| (a, decl));
                    let mut parts = args.chain(fields.iter().map(|&f| (f, true)));
                    if parts.any(|(x, decl)| self.clone_may_differ(x, decl, &mut HashSet::new())) {
                        return false;
                    }
                }
                fields
                    .into_iter()
                    .all(|f| self.auto_clone_in(f, true, seen))
            }
            Ty::List(x) | Ty::Set(x) | Ty::Opt(x) | Ty::Range(x) | Ty::Array(x, _) => {
                self.auto_clone_in(x, decl, seen)
            }
            // Closures have no `clone` (spec §16.5).
            Ty::Cell(_) | Ty::Fn(..) | Ty::Iface(..) | Ty::Seq(..) => false,
            Ty::Map(k, v) | Ty::Res(k, v) => {
                self.auto_clone_in(k, decl, seen) && self.auto_clone_in(v, decl, seen)
            }
            Ty::Tuple(ts) => ts.iter().all(|&a| self.auto_clone_in(a, decl, seen)),
            Ty::Lend(a, _) => self.auto_clone_in(a, decl, seen),
            // Adds an owner, or copies the address.
            Ty::Shared(_) | Ty::Weak(_) | Ty::Raw(_) | Ty::CFn(..) => true,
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
            | Ty::Val(_)
            | Ty::Poly(_) => true,
        }
    }

    /// Whether copying a `t` runs a user-defined `clone`. `decl` is as in
    /// [`Self::auto_clone_in`].
    fn clone_may_differ(&self, t: TyId, decl: bool, seen: &mut HashSet<DefId>) -> bool {
        work(2, &limits::TYPES);
        match self.ty(t) {
            Ty::Param(_) if decl || self.mods[self.cur_mod].is_lib => false,
            Ty::Param(_) | Ty::SelfTy => !self.is_copy(t),
            Ty::Adt(d, args) => {
                let (ti, sigs) = (&self.type_info, &self.fn_sigs);
                if args.iter().any(|&a| self.clone_may_differ(a, decl, seen))
                    || !self.is_lib(d) && own_clone(d, ti, sigs, &self.defs, &self.types).is_some()
                {
                    return true;
                }
                if self.is_lib(d) || !seen.insert(d) {
                    return false;
                }
                let fields: Vec<TyId> = match ti.get(&d).map(|ti| &ti.shape) {
                    Some(Shape::Record(fs)) => fs.iter().map(|f| f.ty).collect(),
                    Some(Shape::Choice(vs)) => {
                        let fs = vs.iter().flat_map(|v| v.fields.iter().flatten());
                        fs.map(|f| f.ty).collect()
                    }
                    Some(Shape::Refined(b)) => vec![*b],
                    _ => Vec::new(),
                };
                fields
                    .into_iter()
                    .any(|f| self.clone_may_differ(f, true, seen))
            }
            Ty::List(x) | Ty::Set(x) | Ty::Opt(x) | Ty::Range(x) | Ty::Array(x, _) => {
                self.clone_may_differ(x, decl, seen)
            }
            Ty::Map(k, v) | Ty::Res(k, v) => {
                self.clone_may_differ(k, decl, seen) || self.clone_may_differ(v, decl, seen)
            }
            Ty::Tuple(ts) => ts.iter().any(|&a| self.clone_may_differ(a, decl, seen)),
            Ty::Lend(a, _) => self.clone_may_differ(a, decl, seen),
            // Same object, one more owner.
            Ty::Shared(_) | Ty::Weak(_) | Ty::Raw(_) | Ty::CFn(..) => false,
            // No `clone`.
            Ty::Cell(_) | Ty::Fn(..) | Ty::Iface(..) | Ty::Seq(..) => false,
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
            | Ty::Val(_)
            | Ty::Poly(_) => false,
        }
    }

    /// Whether using a `t` copies it (spec §12). This is the single place that decides
    /// whether a type is `Copy`.
    pub fn is_copy(&self, t: TyId) -> bool {
        work(1, &limits::TYPES);
        let t = self.types.base(t);
        match self.ty(t) {
            Ty::Int(_)
            | Ty::F32
            | Ty::F64
            | Ty::Bool
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
            | Ty::Error
            | Ty::Never
            | Ty::Void => true,
            Ty::Tuple(ts) => ts.iter().all(|x| self.is_copy(*x)),
            Ty::Range(a) | Ty::Opt(a) | Ty::Array(a, _) => self.is_copy(a),
            Ty::Shared(_) | Ty::Weak(_) | Ty::Raw(_) | Ty::CFn(..) => true,
            Ty::Adt(d, _) => self.type_info.get(&d).is_some_and(|ti| ti.is_copy),
            Ty::Param(_) => self.implements(t, self.wk().copy),
            // Default methods also have to work for types that move.
            Ty::SelfTy => false,
            Ty::List(_) | Ty::Map(..) | Ty::Set(_) | Ty::Res(..) => false,
            Ty::Fn(..) | Ty::Iface(..) | Ty::Cell(_) => false,
            Ty::Seq(..) | Ty::Lend(..) => false,
            Ty::Val(_) | Ty::Poly(_) => false,
        }
    }

    // ------------------------------------------------------------ coercion

    /// Whether a `from` can be used where a `to` is expected.
    pub fn can_coerce(&mut self, from: TyId, to: TyId, lift: bool) -> bool {
        work(1, &limits::TYPES);
        if from == to || self.is_never(from) || self.types.is_error(from) || self.types.is_error(to)
        {
            return true;
        }
        if self.types.contains_error(from) || self.types.contains_error(to) {
            return true;
        }
        match (self.ty(from), self.ty(to)) {
            (Ty::Adt(d, _), Ty::Iface(..)) if self.refined_base(d).is_some() => {
                let b = self.refined_base(d).unwrap();
                self.can_coerce(b, to, lift)
            }
            // An interface value only has the methods of its own interface.
            (Ty::Iface(..), Ty::Iface(..)) => false,
            (_, Ty::Iface(d, args)) if !matches!(self.ty(from), Ty::Opt(_) | Ty::Res(..)) => {
                self.has_iface(from, d, &args)
            }
            // The contents keep their representation: an interface value is made from an
            // actual value, not from one that may be absent.
            (Ty::Res(a, e1), Ty::Res(b, e2)) => {
                (a == b || (self.can_coerce(a, b, false) && !self.boxes(a, b)))
                    // Converting to `Error` is up to `try`, not us.
                    && e1 == e2
            }
            (Ty::Opt(a), Ty::Opt(b)) => self.can_coerce(a, b, false) && !self.boxes(a, b),
            // Has to come before wrapping in `?`: `type R = int? where ...`
            // already is an `int?`.
            (Ty::Adt(..), _) if self.refines(from, to) => true,
            (_, Ty::Opt(b)) if lift => self.can_coerce(from, b, false),
            (_, Ty::Res(b, _)) if lift => self.can_coerce(from, b, false),
            (Ty::Adt(d, _), _) if self.refined_base(d) == Some(to) => true,
            (Ty::Adt(d, _), _) if self.refined_base(d).is_some() => {
                let b = self.refined_base(d).unwrap();
                self.can_coerce(b, to, lift)
            }
            _ => false,
        }
    }

    /// Whether `to` is the base of `from`, directly or further down.
    fn refines(&self, from: TyId, to: TyId) -> bool {
        let mut t = from;
        // A refined type never leads back to itself (E0302).
        for _ in 0..=self.types.refined.len() {
            let Ty::Adt(d, _) = self.ty(t) else {
                return false;
            };
            match self.refined_base(d) {
                Some(b) if b == to => return true,
                Some(b) => t = b,
                None => return false,
            }
        }
        false
    }

    /// Whether converting `from` to `to` creates an interface value.
    fn boxes(&self, from: TyId, to: TyId) -> bool {
        from != to && matches!(self.ty(to), Ty::Iface(..))
    }

    /// Checks that expression `e` of type `from` fits `to`, reporting E0401 if not.
    pub fn coerce_at(&mut self, e: &'a Expr, from: TyId, to: TyId, lift: bool) -> TyId {
        if let Some(rd) = self.is_refined(self.strip_opt(to)) {
            let base = self.refined_base(rd).unwrap();
            // A single step down, like `base`: the type that is checked to make a `to`.
            let from_d = self
                .is_refined(from)
                .map_or(from, |d| self.refined_base(d).unwrap());
            if self.is_refined(from) != Some(rd)
                && (from_d == base || self.ty(from) == self.ty(base))
                && !self.is_never(from)
            {
                if self.is_const_expr(e) {
                    self.refine_checks.insert(e.id, rd);
                    self.const_where_check(e, rd, true);
                    return to;
                }
                let name = self.def(rd).name.clone();
                let [want, have] = self.tn2(to, from);
                self.err_help(
                    "E0432",
                    e.span,
                    format!("expected {want}, found {have}"),
                    format!("convert with `{name}(...)` or `{name}.check(...)`"),
                );
                return to;
            }
        }
        if self.can_coerce(from, to, lift) {
            self.note_boxed(from, to, e.span);
            if !self.lent_args.contains(&e.id) {
                self.no_boxed_view(e.span, from, to);
            }
            if !self.lent_args.contains(&e.id) {
                self.tier_box(e.span, from, to);
            }
            return to;
        }
        if matches!(self.ty(from), Ty::Seq(..)) {
            self.err("E0422", e.span, "a `Seq` can only be iterated, passed to a `Seq` parameter, or used as a method receiver");
            return to;
        }
        let help = self.mismatch_help(from, to, e);
        let [want, have] = self.tn2(to, from);
        let label = format!("expected {want}, found {have}");
        match help {
            Some(h) => self.err_help("E0401", e.span, label, h),
            None => self.err("E0401", e.span, label),
        }
        to
    }

    fn strip_opt(&self, t: TyId) -> TyId {
        match self.ty(t) {
            Ty::Opt(a) => a,
            Ty::Res(a, _) => a,
            _ => t,
        }
    }

    fn mismatch_help(&mut self, from: TyId, to: TyId, e: &Expr) -> Option<String> {
        let mut src = self.sm.snippet(e.span).to_string();
        if matches!(
            e.kind,
            ExprKind::Unary { .. } | ExprKind::Binary { .. } | ExprKind::Else { .. }
        ) {
            src = format!("({src})");
        }
        match (self.ty(from), self.ty(to)) {
            (Ty::Str, Ty::Int(k)) => Some(format!(
                "convert with `{src}.to_{}()`",
                if k == IntK::Int {
                    "int".to_string()
                } else {
                    k.name().to_string()
                }
            )),
            (Ty::Int(_), Ty::F64) => Some(format!("convert with `{src}.to_f64()`")),
            (Ty::F64, Ty::Int(_)) => Some(format!("convert with `{src}.to_int()`")),
            (Ty::Int(_), Ty::Int(k)) => Some(format!("convert with `{src}.to_{}()`", k.name())),
            (Ty::Opt(a), _) if a == to || self.can_coerce(a, to, false) => {
                Some("handle the absent case with `else`, `?.`, `match` or `if x != none`".into())
            }
            (Ty::Res(a, _), _) if a == to || self.can_coerce(a, to, false) => {
                Some("handle the error with `try` or `else`".into())
            }
            (Ty::Res(_, e1), Ty::Res(_, e2)) if e1 != e2 => {
                Some(format!("pass the error on with `try {src}`, or handle it with `else`"))
            }
            (Ty::Opt(_), Ty::Opt(b)) | (Ty::Res(_, _), Ty::Res(b, _))
                if matches!(self.ty(b), Ty::Iface(..)) =>
            {
                Some("take the value out first: `if x != none { fix s: S = x }`, or `x else ...`".into())
            }
            (Ty::Iface(..), Ty::Iface(..)) => Some(
                "an interface value cannot become one of another interface; take it with a bound, `fc f<T: S>(x: T)`".into(),
            ),
            (_, Ty::Str) => Some(format!("convert with `{src}.to_str()`")),
            _ => None,
        }
    }

    // ------------------------------------------------------------ scopes

    pub fn push_scope(&mut self) {
        self.cx.scopes.push(Vec::new());
    }

    pub fn pop_scope(&mut self) {
        if let Some(sc) = self.cx.scopes.pop() {
            for (name, id) in sc {
                if let Some(ids) = self.cx.names.get_mut(&name) {
                    ids.pop();
                }
                let l = &self.locals[&id];
                if l.warn_unused && !l.used && !l.name.starts_with('_') {
                    let (span, name) = (l.span, l.name.clone());
                    self.warn("W0002", span, format!("unused variable `{name}`"))
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn declare(
        &mut self,
        id: NodeId,
        name: &str,
        span: Span,
        ty: TyId,
        mutable: bool,
        warn_unused: bool,
    ) {
        let scope = self.cx.scopes.len();
        if scope > 0 {
            let ids = self.cx.names.entry(name.to_string()).or_default();
            let twice = ids.last().is_some_and(|(s, _)| *s == scope);
            ids.push((scope, id));
            if twice && name != "_" {
                self.err(
                    "E0303",
                    span,
                    format!("`{name}` is already declared in this block"),
                );
            }
        }
        self.locals.insert(
            id,
            Local {
                name: name.to_string(),
                ty,
                mutable,
                narrowable: !mutable,
                used: false,
                span,
                warn_unused,
                depth: self.cx.closure_depth,
                borrow_closure: false,
                read_by: None,
                is_self: false,
            },
        );
        self.local_tys.insert(id, ty);
        self.note_ty(ty, span);
        if let Some(sc) = self.cx.scopes.last_mut() {
            sc.push((name.to_string(), id));
        }
    }

    pub fn lookup_local(&self, name: &str) -> Option<NodeId> {
        self.cx.names.get(name)?.last().map(|(_, id)| *id)
    }

    /// Marks a local as used and adds it to the captures of enclosing closures.
    pub fn use_local(&mut self, id: NodeId) {
        let depth = match self.locals.get_mut(&id) {
            Some(l) => {
                l.used = true;
                l.depth
            }
            None => return,
        };
        let cd = self.cx.closure_depth;
        if depth < cd {
            // Captured by the closures at nesting levels depth+1 ..= cd.
            for (_, caps) in self.cx.closures.iter_mut().take(cd).skip(depth) {
                limits::scan(8 + caps.len());
                if !caps.contains(&id) {
                    caps.push(id);
                }
            }
        }
    }

    /// Looks up a top-level name in the current module, then in the prelude.
    pub fn lookup_global(&self, name: &str) -> Option<Res> {
        if let Some(r) = self.mscope[self.cur_mod].get(name) {
            return Some(r.clone());
        }
        if let Some(Res::Def(d)) = self.mscope[0].get(name) {
            if self.def(*d).is_pub {
                return Some(Res::Def(*d));
            }
        }
        None
    }

    /// Runs `f` with a fresh function context and restores the current one afterwards.
    pub fn with_fresh_cx<R>(&mut self, module: usize, f: impl FnOnce(&mut Self) -> R) -> R {
        let saved_cx = std::mem::take(&mut self.cx);
        let saved_mod = self.cur_mod;
        let saved_type = self.cur_type;
        let saved_iface = (self.in_iface, self.self_iface.take());
        let saved_gen = std::mem::take(&mut self.gen_scope);
        self.cur_mod = module;
        let r = f(self);
        self.cx = saved_cx;
        self.cur_mod = saved_mod;
        self.cur_type = saved_type;
        (self.in_iface, self.self_iface) = saved_iface;
        self.gen_scope = saved_gen;
        r
    }
}
