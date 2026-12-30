//! Interned types.

use std::collections::{HashMap, HashSet};

use zex_syntax::ast::{Mode, NodeId};
use zex_syntax::limits::{self, work};

/// Index into `Program::defs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DefId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TyId(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IntK {
    Int,
    I8,
    I16,
    I32,
    I64,
    U8,
    U16,
    U32,
    U64,
    Isize,
    Usize,
}

impl IntK {
    pub const ALL: [IntK; 11] = [
        IntK::Int,
        IntK::I8,
        IntK::I16,
        IntK::I32,
        IntK::I64,
        IntK::U8,
        IntK::U16,
        IntK::U32,
        IntK::U64,
        IntK::Isize,
        IntK::Usize,
    ];

    pub fn name(self) -> &'static str {
        match self {
            IntK::Int => "int",
            IntK::I8 => "i8",
            IntK::I16 => "i16",
            IntK::I32 => "i32",
            IntK::I64 => "i64",
            IntK::U8 => "u8",
            IntK::U16 => "u16",
            IntK::U32 => "u32",
            IntK::U64 => "u64",
            IntK::Isize => "isize",
            IntK::Usize => "usize",
        }
    }

    pub fn from_name(s: &str) -> Option<IntK> {
        IntK::ALL.iter().copied().find(|k| k.name() == s)
    }

    pub fn min(self) -> i128 {
        match self {
            IntK::I8 => i8::MIN as i128,
            IntK::I16 => i16::MIN as i128,
            IntK::I32 => i32::MIN as i128,
            IntK::Int | IntK::I64 | IntK::Isize => i64::MIN as i128,
            _ => 0,
        }
    }

    pub fn max(self) -> i128 {
        match self {
            IntK::I8 => i8::MAX as i128,
            IntK::I16 => i16::MAX as i128,
            IntK::I32 => i32::MAX as i128,
            IntK::Int | IntK::I64 | IntK::Isize => i64::MAX as i128,
            IntK::U8 => u8::MAX as i128,
            IntK::U16 => u16::MAX as i128,
            IntK::U32 => u32::MAX as i128,
            IntK::U64 | IntK::Usize => u64::MAX as i128,
        }
    }

    pub fn fits(self, v: i128) -> bool {
        v >= self.min() && v <= self.max()
    }

    pub fn bits(self) -> u32 {
        match self {
            IntK::I8 | IntK::U8 => 8,
            IntK::I16 | IntK::U16 => 16,
            IntK::I32 | IntK::U32 => 32,
            _ => 64,
        }
    }

    pub fn signed(self) -> bool {
        self.min() < 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Ty {
    Error,
    Void,
    Never,
    Bool,
    Char,
    Str,
    Bytes,
    Duration,
    Size,
    F32,
    F64,
    Int(IntK),
    List(TyId),
    Map(TyId, TyId),
    Set(TyId),
    Range(TyId),
    /// `Seq<T>`, `Seq<mut T>`, `Seq<own T>` (spec §18.2).
    Seq(TyId, Mode),
    /// `Lend<T>`, `Lend<mut T>`. Only appears as the declared return type of a lending
    /// function. Calling one gives a `T` (spec §18.1).
    Lend(TyId, Mode),
    Tuple(Vec<TyId>),
    Fn(Vec<(Mode, TyId)>, TyId),
    Opt(TyId),
    /// `T ! E`. `T!` is short for `T ! Error`.
    Res(TyId, TyId),
    /// Record, choice or refined type.
    Adt(DefId, Vec<TyId>),
    Iface(DefId, Vec<TyId>),
    /// A generic parameter, identified by the node id of its declaration.
    Param(NodeId),
    /// `Self` inside an interface.
    SelfTy,
    /// `shared T` (spec §20.2).
    Shared(TyId),
    /// `weak T` (spec §20.3).
    Weak(TyId),
    /// `Cell<T>` (spec §20.4).
    Cell(TyId),
    /// `[T; N]` (spec §24.1): element type and length. The length is a value type, i.e.
    /// `Val`, `Poly`, or the `Param` of a value parameter.
    Array(TyId, TyId),
    /// `*T` (spec §22.2).
    Raw(TyId),
    /// `extern fc(A, B): R`: the address of a C function (spec §22.2, §23).
    CFn(Vec<TyId>, TyId),
    /// A compile-time value used as a generic argument (spec §24.2).
    Val(CV),
    /// A polynomial over value parameters, with integer coefficients, in normal form:
    /// sorted monomials, no zero coefficients, at least one parameter, and not just a
    /// single parameter with coefficient 1 (spec §24.2).
    Poly(Vec<(Vec<NodeId>, i128)>),
}

/// A compile-time value whose type is allowed for value parameters (spec §24.2).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum CV {
    Int(i128),
    Bool(bool),
    Char(char),
    Arr(Vec<CV>),
}

impl CV {
    /// Number of values it's written with.
    fn parts(&self) -> usize {
        match self {
            CV::Arr(vs) => 1 + vs.iter().map(CV::parts).sum::<usize>(),
            CV::Int(_) | CV::Bool(_) | CV::Char(_) => 1,
        }
    }

    pub fn show(&self) -> String {
        match self {
            CV::Int(v) => v.to_string(),
            CV::Bool(b) => b.to_string(),
            CV::Char(c) => format!("'{c}'"),
            CV::Arr(vs) => format!(
                "[{}]",
                vs.iter().map(|v| v.show()).collect::<Vec<_>>().join(", ")
            ),
        }
    }
}

/// A polynomial as a map from monomial (sorted parameter list) to coefficient.
pub type PolyMap = std::collections::BTreeMap<Vec<NodeId>, i128>;

/// What a type inherits from its parts.
#[derive(Clone, Copy, Default)]
struct Info {
    /// Number of parts it's written with, counting repeated ones each time.
    size: u32,
    /// How deep its parts are nested. `int` is 1, `List<int>?` is 3.
    depth: u32,
    /// Whether one of them is the error type, a generic parameter or `Self`.
    error: bool,
    param: bool,
    self_ty: bool,
    /// Among the parts that matter to `has_view`: whether one is a view type, and
    /// whether one is a parameter or `Self`, which could turn out to be one.
    view: bool,
    may_view: bool,
}

#[derive(Clone)]
pub struct Types {
    list: Vec<Ty>,
    infos: Vec<Info>,
    map: HashMap<Ty, TyId>,
    /// Source names of generic parameters, for messages.
    pub param_names: HashMap<NodeId, String>,
    /// Types declared with `@lang` in `lib/` that have a different notation in source,
    /// such as `*T` for `Raw<T>`. Interning one gives the other.
    pub lang: HashMap<DefId, Lang>,
    /// All view types.
    pub views: HashSet<DefId>,
    /// Refined types (`type R = B where ...`), each with its base once we know it
    /// (`ERROR` until then). See [`Types::base`].
    pub refined: HashMap<DefId, TyId>,
    /// How much a long name adds to the size of types that contain it.
    pub long: HashMap<DefId, u32>,
}

/// A builtin type whose methods are declared in `lib/`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lang {
    Int(IntK),
    F32,
    F64,
    Bool,
    Duration,
    Size,
    Raw,
    Char,
    Str,
    Bytes,
    List,
    Map,
    Set,
}

impl Lang {
    pub fn from_name(s: &str) -> Option<Lang> {
        match s {
            "raw" => Some(Lang::Raw),
            "f32" => Some(Lang::F32),
            "f64" => Some(Lang::F64),
            "bool" => Some(Lang::Bool),
            "Duration" => Some(Lang::Duration),
            "Size" => Some(Lang::Size),
            "char" => Some(Lang::Char),
            "str" => Some(Lang::Str),
            "bytes" => Some(Lang::Bytes),
            "List" => Some(Lang::List),
            "Map" => Some(Lang::Map),
            "Set" => Some(Lang::Set),
            _ => IntK::from_name(s).map(Lang::Int),
        }
    }
}

pub const ERROR: TyId = TyId(0);
pub const VOID: TyId = TyId(1);
pub const NEVER: TyId = TyId(2);
pub const BOOL: TyId = TyId(3);
pub const CHAR: TyId = TyId(4);
pub const STR: TyId = TyId(5);
pub const BYTES: TyId = TyId(6);
pub const DURATION: TyId = TyId(7);
pub const SIZE: TyId = TyId(8);
pub const F32: TyId = TyId(9);
pub const F64: TyId = TyId(10);
pub const INT: TyId = TyId(11);

impl Default for Types {
    fn default() -> Self {
        Self::new()
    }
}

/// What `has_view` asks about, i.e. whether this is or could be a view.
#[derive(Clone, Copy, Debug)]
pub enum Who {
    Type(DefId),
    Param(NodeId),
    SelfTy,
}

impl Types {
    /// The type that stands for `t` in every question of safety. For a refined type
    /// that's its base, all the way down. (An alias `type A = B` has already been
    /// replaced by `B` where it's used.) Everything that asks whether a type is or
    /// contains a view, a borrowing closure or a `Cell`, is `Copy`, has `Drop` or
    /// implements an interface goes through this first, so that no condition can hide
    /// what a value really is.
    pub fn base(&self, mut t: TyId) -> TyId {
        // A refined type never leads back to itself (E0302), so this terminates. The
        // counter is for programs where that error hasn't been reported yet.
        for _ in 0..=self.refined.len() {
            match self.get(t) {
                Ty::Adt(d, _) => match self.refined.get(d) {
                    Some(&b) => t = b,
                    None => return t,
                },
                _ => return t,
            }
        }
        ERROR
    }

    /// Whether a value of this type is or contains a view (spec §19). This is the only
    /// place that decides it. `is_view` knows about the declarations.
    pub fn has_view(&self, t: TyId, is_view: &dyn Fn(Who) -> bool) -> bool {
        self.has_view_in(t, is_view, &mut Vec::new())
    }

    /// `open` has the refined types already being looked into. One of them can contain
    /// itself through a field of another type (`type E = G<E> where ...`). Seeing it a
    /// second time adds nothing to what the first visit finds.
    fn has_view_in(
        &self,
        mut t: TyId,
        is_view: &dyn Fn(Who) -> bool,
        open: &mut Vec<DefId>,
    ) -> bool {
        while let Ty::Adt(d, _) = self.get(t) {
            let Some(&b) = self.refined.get(d) else { break };
            if open.contains(d) {
                return false;
            }
            open.push(*d);
            t = b;
        }
        let i = self.infos[t.0 as usize];
        if i.view || !i.may_view {
            return i.view;
        }
        work(1, &limits::TYPES);
        let has = |a: &TyId| self.has_view_in(*a, is_view, &mut open.clone());
        match self.get(t) {
            Ty::Adt(d, args) => is_view(Who::Type(*d)) || args.iter().any(has),
            Ty::List(a)
            | Ty::Set(a)
            | Ty::Opt(a)
            | Ty::Array(a, _)
            | Ty::Range(a)
            | Ty::Shared(a)
            | Ty::Weak(a)
            | Ty::Cell(a) => has(a),
            Ty::Map(a, b) | Ty::Res(a, b) => has(a) || has(b),
            Ty::Tuple(ts) => ts.iter().any(has),
            // What a `Seq` or `Lend` yields is checked where it's used.
            Ty::Seq(..) | Ty::Lend(..) => false,
            // Closures keep track of what they borrow themselves, and a view can't be turned
            // into an interface value.
            Ty::Fn(..) | Ty::Iface(..) => false,
            // Type parameters of functions and ordinary types are never views (E0727), but
            // those of a view can be.
            Ty::Param(p) => is_view(Who::Param(*p)),
            // In an interface method with a body, where the implementing type is a view.
            Ty::SelfTy => is_view(Who::SelfTy),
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
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => false,
        }
    }

    pub fn new() -> Types {
        let mut t = Types {
            list: Vec::new(),
            infos: Vec::new(),
            map: HashMap::new(),
            param_names: HashMap::new(),
            lang: HashMap::new(),
            views: HashSet::new(),
            refined: HashMap::new(),
            long: HashMap::new(),
        };
        for ty in [
            Ty::Error,
            Ty::Void,
            Ty::Never,
            Ty::Bool,
            Ty::Char,
            Ty::Str,
            Ty::Bytes,
            Ty::Duration,
            Ty::Size,
            Ty::F32,
            Ty::F64,
        ] {
            t.intern(ty);
        }
        for k in IntK::ALL {
            t.intern(Ty::Int(k));
        }
        t
    }

    pub fn intern(&mut self, ty: Ty) -> TyId {
        let ty = match ty {
            Ty::Adt(d, a) => match (self.lang.get(&d), a.as_slice()) {
                (Some(Lang::Raw), [x]) => Ty::Raw(*x),
                (Some(Lang::F32), []) => Ty::F32,
                (Some(Lang::F64), []) => Ty::F64,
                (Some(Lang::Bool), []) => Ty::Bool,
                (Some(Lang::Duration), []) => Ty::Duration,
                (Some(Lang::Size), []) => Ty::Size,
                (Some(Lang::Char), []) => Ty::Char,
                (Some(Lang::Str), []) => Ty::Str,
                (Some(Lang::Bytes), []) => Ty::Bytes,
                (Some(Lang::List), [x]) => Ty::List(*x),
                (Some(Lang::Map), [k, v]) => Ty::Map(*k, *v),
                (Some(Lang::Set), [x]) => Ty::Set(*x),
                (Some(Lang::Int(k)), []) => Ty::Int(*k),
                _ => Ty::Adt(d, a),
            },
            t => t,
        };
        if let Some(&id) = self.map.get(&ty) {
            return id;
        }
        let id = TyId(self.list.len() as u32);
        let info = self.info(&ty);
        if info.size > limits::TYPE_PARTS {
            limits::stop(
                format!(
                    "a type here is written out with more than {} parts",
                    limits::TYPE_PARTS
                ),
                "a type that is in itself twice doubles with each step; make a part of it a \
                 `type` with fields",
            );
        }
        work(8 + info.size as usize / 4, &limits::TYPES);
        self.list.push(ty.clone());
        self.infos.push(info);
        self.map.insert(ty, id);
        id
    }

    /// Number of parts a type is written with.
    pub fn size(&self, t: TyId) -> usize {
        self.infos[t.0 as usize].size as usize
    }

    /// How deep the parts of a type are nested.
    pub fn depth(&self, t: TyId) -> usize {
        self.infos[t.0 as usize].depth as usize
    }

    fn info(&self, ty: &Ty) -> Info {
        let mut parts = Vec::new();
        parts_of(ty, &mut parts);
        let mut out = Info {
            size: 1,
            depth: 1,
            ..Info::default()
        };
        for &p in &parts {
            let i = self.infos[p.0 as usize];
            out.size = out.size.saturating_add(i.size);
            out.depth = out.depth.max(i.depth.saturating_add(1));
            out.error |= i.error;
            out.param |= i.param;
            out.self_ty |= i.self_ty;
            out.view |= i.view;
            out.may_view |= i.may_view;
        }
        match ty {
            Ty::Error => out.error = true,
            Ty::Param(_) => (out.param, out.may_view) = (true, true),
            Ty::SelfTy => (out.self_ty, out.may_view) = (true, true),
            Ty::Poly(ms) => {
                out.param = true;
                let n = ms.iter().map(|(vs, _)| 1 + vs.len()).sum::<usize>();
                out.size = u32::try_from(n).unwrap_or(u32::MAX);
            }
            Ty::Val(v) => out.size = u32::try_from(1 + v.parts() / 16).unwrap_or(u32::MAX),
            Ty::Adt(d, _) | Ty::Iface(d, _) => {
                let more = self.long.get(d).copied().unwrap_or(0);
                out.size = out.size.saturating_add(more);
                out.view |= self.views.contains(d);
                // We may not know its base yet, so leave it to `has_view`.
                out.may_view |= self.refined.contains_key(d);
            }
            _ => {}
        }
        // Same as in `has_view`.
        if matches!(
            ty,
            Ty::Seq(..) | Ty::Lend(..) | Ty::Fn(..) | Ty::Iface(..) | Ty::Raw(_) | Ty::CFn(..)
        ) {
            (out.view, out.may_view) = (false, false);
        }
        out
    }

    /// The declaration that a type gets its methods and fields from, along with the
    /// type arguments. For a builtin type that's the `@lang` type behind it.
    pub fn decl_of(&self, t: TyId) -> Option<(DefId, Vec<TyId>)> {
        let (l, args) = match self.get(t) {
            Ty::Adt(d, a) => return Some((*d, a.clone())),
            Ty::Raw(a) => (Lang::Raw, vec![*a]),
            Ty::F32 => (Lang::F32, vec![]),
            Ty::F64 => (Lang::F64, vec![]),
            Ty::Bool => (Lang::Bool, vec![]),
            Ty::Duration => (Lang::Duration, vec![]),
            Ty::Size => (Lang::Size, vec![]),
            Ty::Char => (Lang::Char, vec![]),
            Ty::Str => (Lang::Str, vec![]),
            Ty::Bytes => (Lang::Bytes, vec![]),
            Ty::List(a) => (Lang::List, vec![*a]),
            Ty::Map(k, v) => (Lang::Map, vec![*k, *v]),
            Ty::Set(a) => (Lang::Set, vec![*a]),
            Ty::Int(k) => (Lang::Int(*k), vec![]),
            _ => return None,
        };
        Some((self.lang_type(l)?, args))
    }

    /// The type in `lib/` that declares the methods of a builtin type.
    pub fn lang_type(&self, l: Lang) -> Option<DefId> {
        self.lang.iter().find(|(_, x)| **x == l).map(|(d, _)| *d)
    }

    /// Number of interned types.
    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn get(&self, id: TyId) -> &Ty {
        work(1, &limits::TYPES);
        &self.list[id.0 as usize]
    }

    pub fn int(&mut self, k: IntK) -> TyId {
        self.intern(Ty::Int(k))
    }

    /// `T?`, flattening `T??` to `T?`.
    pub fn opt(&mut self, t: TyId) -> TyId {
        match self.get(t) {
            Ty::Opt(_) | Ty::Error => t,
            _ => self.intern(Ty::Opt(t)),
        }
    }

    pub fn list(&mut self, t: TyId) -> TyId {
        self.intern(Ty::List(t))
    }

    pub fn seq(&mut self, t: TyId) -> TyId {
        self.intern(Ty::Seq(t, Mode::Read))
    }

    pub fn tuple(&mut self, ts: Vec<TyId>) -> TyId {
        self.intern(Ty::Tuple(ts))
    }

    pub fn res(&mut self, t: TyId, e: TyId) -> TyId {
        self.intern(Ty::Res(t, e))
    }

    pub fn is_error(&self, t: TyId) -> bool {
        matches!(self.get(t), Ty::Error)
    }

    pub fn contains_error(&self, t: TyId) -> bool {
        self.infos[t.0 as usize].error
    }

    /// Whether a generic parameter, `Self` or a sum of value parameters is
    /// part of the type: known when the type was made, without a walk.
    pub fn has_params(&self, t: TyId) -> bool {
        let i = self.infos[t.0 as usize];
        i.param || i.self_ty
    }

    /// The types that `t` is written with.
    pub fn parts(&self, t: TyId, out: &mut Vec<TyId>) {
        parts_of(self.get(t), out);
    }

    pub fn walk(&self, t: TyId, f: &mut dyn FnMut(&Ty)) {
        work(1, &limits::TYPES);
        f(self.get(t));
        if let Ty::Poly(ms) = self.get(t) {
            for v in ms.iter().flat_map(|(vs, _)| vs) {
                f(&Ty::Param(*v));
            }
        }
        let mut ts = Vec::new();
        self.parts(t, &mut ts);
        for t in ts {
            self.walk(t, f);
        }
    }

    /// Replaces generic parameters (and `Self`) with the given types.
    pub fn subst(&mut self, t: TyId, map: &HashMap<NodeId, TyId>, self_ty: Option<TyId>) -> TyId {
        let i = self.infos[t.0 as usize];
        let changes = i.param && !map.is_empty() || i.self_ty && self_ty.is_some();
        if !changes {
            return t;
        }
        work(1 + i.size as usize / 8, &limits::TYPES);
        let ty = self.get(t).clone();
        match ty {
            Ty::Param(p) => map.get(&p).copied().unwrap_or(t),
            Ty::SelfTy => self_ty.unwrap_or(t),
            Ty::List(a) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::List(a))
            }
            Ty::Set(a) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Set(a))
            }
            Ty::Range(a) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Range(a))
            }
            Ty::Seq(a, m) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Seq(a, m))
            }
            Ty::Lend(a, m) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Lend(a, m))
            }
            Ty::Opt(a) => {
                let a = self.subst(a, map, self_ty);
                self.opt(a)
            }
            Ty::Map(a, b) => {
                let a = self.subst(a, map, self_ty);
                let b = self.subst(b, map, self_ty);
                self.intern(Ty::Map(a, b))
            }
            Ty::Res(a, b) => {
                let a = self.subst(a, map, self_ty);
                let b = self.subst(b, map, self_ty);
                self.intern(Ty::Res(a, b))
            }
            Ty::Tuple(ts) => {
                let ts = ts.iter().map(|&x| self.subst(x, map, self_ty)).collect();
                self.intern(Ty::Tuple(ts))
            }
            Ty::Adt(d, ts) => {
                let ts = ts.iter().map(|&x| self.subst(x, map, self_ty)).collect();
                self.intern(Ty::Adt(d, ts))
            }
            Ty::Iface(d, ts) => {
                let ts = ts.iter().map(|&x| self.subst(x, map, self_ty)).collect();
                self.intern(Ty::Iface(d, ts))
            }
            Ty::Fn(ps, r) => {
                let ps = ps
                    .iter()
                    .map(|&(m, x)| (m, self.subst(x, map, self_ty)))
                    .collect();
                let r = self.subst(r, map, self_ty);
                self.intern(Ty::Fn(ps, r))
            }
            Ty::Shared(a) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Shared(a))
            }
            Ty::Weak(a) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Weak(a))
            }
            Ty::Cell(a) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Cell(a))
            }
            Ty::Raw(a) => {
                let a = self.subst(a, map, self_ty);
                self.intern(Ty::Raw(a))
            }
            Ty::CFn(ps, r) => {
                let ps = ps.iter().map(|&x| self.subst(x, map, self_ty)).collect();
                let r = self.subst(r, map, self_ty);
                self.intern(Ty::CFn(ps, r))
            }
            Ty::Array(a, n) => {
                let a = self.subst(a, map, self_ty);
                let n = self.subst(n, map, self_ty);
                self.intern(Ty::Array(a, n))
            }
            Ty::Poly(ms) => {
                let mut acc = PolyMap::new();
                for (mono, c) in ms {
                    let mut term = PolyMap::new();
                    term.insert(Vec::new(), c);
                    for p in mono {
                        let f = match map.get(&p) {
                            Some(&x) => match self.as_poly(x) {
                                Some(f) => f,
                                None => return t,
                            },
                            None => PolyMap::from([(vec![p], 1)]),
                        };
                        term = poly_mul(&term, &f);
                    }
                    poly_add(&mut acc, term, 1);
                }
                self.poly(acc)
            }
            _ => t,
        }
    }

    /// The polynomial of an integer value type: `Val`, `Param` or `Poly`.
    pub fn as_poly(&self, t: TyId) -> Option<PolyMap> {
        match self.get(t) {
            Ty::Val(CV::Int(v)) => Some(PolyMap::from([(Vec::new(), *v)])),
            Ty::Param(p) => Some(PolyMap::from([(vec![*p], 1)])),
            Ty::Poly(ms) => Some(ms.iter().cloned().collect()),
            _ => None,
        }
    }

    /// Interns a polynomial in normal form.
    pub fn poly(&mut self, m: PolyMap) -> TyId {
        let ms: Vec<(Vec<NodeId>, i128)> = m.into_iter().filter(|(_, c)| *c != 0).collect();
        if ms.is_empty() {
            return self.intern(Ty::Val(CV::Int(0)));
        }
        if ms.len() == 1 && ms[0].0.is_empty() {
            return self.intern(Ty::Val(CV::Int(ms[0].1)));
        }
        if ms.len() == 1 && ms[0].0.len() == 1 && ms[0].1 == 1 {
            return self.intern(Ty::Param(ms[0].0[0]));
        }
        self.intern(Ty::Poly(ms))
    }

    pub fn val_int(&mut self, v: i128) -> TyId {
        self.intern(Ty::Val(CV::Int(v)))
    }

    pub fn mentions_param(&self, t: TyId, params: &[NodeId]) -> bool {
        if params.is_empty() || !self.infos[t.0 as usize].param {
            return false;
        }
        work(params.len() / 8, &limits::TYPES);
        let mut found = false;
        self.walk(t, &mut |ty| {
            if let Ty::Param(p) = ty {
                if params.contains(p) {
                    found = true;
                }
            }
        });
        found
    }

    pub fn mentions_self(&self, t: TyId) -> bool {
        self.infos[t.0 as usize].self_ty
    }

    pub fn is_int(&self, t: TyId) -> Option<IntK> {
        match self.get(t) {
            Ty::Int(k) => Some(*k),
            _ => None,
        }
    }

    pub fn is_float(&self, t: TyId) -> bool {
        matches!(self.get(t), Ty::F32 | Ty::F64)
    }

    pub fn is_numeric(&self, t: TyId) -> bool {
        self.is_int(t).is_some() || self.is_float(t)
    }
}

/// The types that a type is written with.
fn parts_of(ty: &Ty, out: &mut Vec<TyId>) {
    match ty {
        Ty::List(a)
        | Ty::Set(a)
        | Ty::Range(a)
        | Ty::Seq(a, _)
        | Ty::Lend(a, _)
        | Ty::Shared(a)
        | Ty::Weak(a)
        | Ty::Cell(a)
        | Ty::Raw(a)
        | Ty::Opt(a) => out.push(*a),
        Ty::Map(a, b) | Ty::Res(a, b) | Ty::Array(a, b) => out.extend([*a, *b]),
        Ty::Tuple(ts) | Ty::Adt(_, ts) | Ty::Iface(_, ts) => out.extend(ts),
        Ty::Fn(ps, r) => {
            out.extend(ps.iter().map(|p| p.1));
            out.push(*r);
        }
        Ty::CFn(ps, r) => {
            out.extend(ps);
            out.push(*r);
        }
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
}

/// `to + n * from`.
pub fn poly_add(to: &mut PolyMap, from: PolyMap, n: i128) {
    for (m, c) in from {
        let x = to.entry(m).or_insert(0);
        *x = c
            .checked_mul(n)
            .and_then(|c| x.checked_add(c))
            .unwrap_or_else(|| poly_large());
    }
}

pub fn poly_mul(a: &PolyMap, b: &PolyMap) -> PolyMap {
    let parts = |p: &PolyMap| p.keys().map(|m| 1 + m.len()).sum::<usize>();
    work(parts(a).saturating_mul(parts(b)), &limits::TYPES);
    let mut out = PolyMap::new();
    for (ma, ca) in a {
        for (mb, cb) in b {
            let mut m = ma.clone();
            m.extend(mb.iter().copied());
            m.sort();
            let x = out.entry(m).or_insert(0i128);
            *x = ca
                .checked_mul(*cb)
                .and_then(|c| x.checked_add(c))
                .unwrap_or_else(|| poly_large());
        }
    }
    if parts(&out) > limits::TYPE_PARTS as usize {
        limits::stop(
            format!(
                "a value argument here multiplies out to more than {} parts",
                limits::TYPE_PARTS
            ),
            "give the function one more value parameter for a part of it",
        );
    }
    out
}

fn poly_large() -> ! {
    limits::stop(
        "a number in a value argument here has more than 127 bits",
        "a length or a size that large cannot be used",
    )
}
