//! Calls (spec §6, §7, §10, §14, §15): functions, methods, constructors,
//! conversions, built-in functions and built-in methods.

use std::collections::HashMap;

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::parser::{GROUP, SCOPE};
use zex_syntax::Span;

use crate::checker::*;
use crate::collect::lang_name;
use crate::consteval::{cval_str, CVal};
use crate::expr::Static;
use crate::program::*;
use crate::types::*;

/// Type variables of built-in generic methods and functions.
pub const GEN_U: NodeId = NodeId(u32::MAX - 1);
pub const GEN_A: NodeId = NodeId(u32::MAX - 2);
pub const GEN_T: NodeId = NodeId(u32::MAX - 3);
pub const GEN_E: NodeId = NodeId(u32::MAX - 4);
/// Type variables for the arguments passed to `...`, counting down from here.
pub const GEN_VARARG: NodeId = NodeId(u32::MAX - 100);
/// `ArgSrc::Default(NO_DEFAULT)`: an optional argument of a built-in was omitted.
pub const NO_DEFAULT: NodeId = NodeId(u32::MAX);

const WHERE_MSG: &str =
    "a `where` condition may only use operators, constants, `it`, earlier names and read-only methods of built-in types";

#[derive(Clone, Debug)]
pub struct BParam {
    pub name: String,
    pub mode: Mode,
    pub ty: TyId,
    pub default: bool,
}

/// Signature of a built-in function or method.
#[derive(Clone, Debug)]
pub struct BSig {
    pub params: Vec<BParam>,
    pub ret: TyId,
    pub generics: Vec<NodeId>,
    pub mut_self: bool,
}

impl BSig {
    fn new(params: Vec<BParam>, ret: TyId) -> BSig {
        BSig {
            params,
            ret,
            generics: Vec::new(),
            mut_self: false,
        }
    }
    fn gens(mut self, g: &[NodeId]) -> BSig {
        self.generics = g.to_vec();
        self
    }
}

fn rd(name: &str, ty: TyId) -> BParam {
    BParam {
        name: name.to_string(),
        mode: Mode::Read,
        ty,
        default: false,
    }
}

fn ow(name: &str, ty: TyId) -> BParam {
    BParam {
        name: name.to_string(),
        mode: Mode::Own,
        ty,
        default: false,
    }
}

fn mt(name: &str, ty: TyId) -> BParam {
    BParam {
        name: name.to_string(),
        mode: Mode::Mut,
        ty,
        default: false,
    }
}

fn s0(ret: TyId) -> Option<BSig> {
    Some(BSig::new(Vec::new(), ret))
}

/// Where the `where` conditions on a callee's parameters come from.
#[derive(Clone, Copy, Debug)]
pub enum WhereOwner {
    Fn(DefId),
    Type(DefId),
}

struct PSpec<'a> {
    name: String,
    id: NodeId,
    mode: Mode,
    ty: TyId,
    default: bool,
    cond: Option<&'a Expr>,
}

struct Callee<'a> {
    /// Used in messages: `f`, `User`, `Op.Push`, `push`.
    name: String,
    params: Vec<PSpec<'a>>,
    generics: Vec<(NodeId, Vec<DefId>)>,
    ret: TyId,
    sub: HashMap<NodeId, TyId>,
    self_ty: Option<TyId>,
    /// Constructor call. Fields are taken by value (E0508 for variables that move).
    ctor: bool,
    named_only: bool,
    positional_only: bool,
    where_owner: Option<WhereOwner>,
    /// Check constant arguments against `where` at compile time (E0803).
    const_where: bool,
    /// Index of the first parameter that belongs to `...`.
    varargs: usize,
}

impl<'a> Callee<'a> {
    fn new(name: impl Into<String>, ret: TyId) -> Callee<'a> {
        Callee {
            name: name.into(),
            params: Vec::new(),
            generics: Vec::new(),
            ret,
            sub: HashMap::new(),
            self_ty: None,
            ctor: false,
            named_only: false,
            positional_only: false,
            where_owner: None,
            const_where: true,
            varargs: usize::MAX,
        }
    }
}

impl<'a> Checker<'a> {
    fn gvar(&mut self, id: NodeId, name: &str) -> TyId {
        self.types
            .param_names
            .entry(id)
            .or_insert_with(|| name.to_string());
        self.types.intern(Ty::Param(id))
    }

    fn fn_ty(&mut self, ps: Vec<TyId>, r: TyId) -> TyId {
        let ps = ps.into_iter().map(|t| (Mode::Read, t)).collect();
        self.types.intern(Ty::Fn(ps, r))
    }

    pub fn snip(&self, sp: Span) -> String {
        self.sm.snippet(sp).to_string()
    }

    // ------------------------------------------------------------ built-in signatures

    /// The signature `lib/` declares for a function that the interpreter
    /// implements itself.
    fn declared_sig(&mut self, b: &str) -> Option<BSig> {
        let d = self.lang_fn(b)?;
        let sig = self.fn_sigs.get(&d)?;
        let params = sig.params.iter().map(|p| BParam {
            name: p.name.clone(),
            mode: p.mode,
            ty: p.ty,
            default: p.has_default,
        });
        Some(BSig::new(params.collect(), sig.ret))
    }

    /// The library function with this `@lang` name.
    pub fn lang_fn(&mut self, b: &str) -> Option<DefId> {
        if self.lang_fns.is_none() {
            let mut m = HashMap::new();
            for d in (0..self.defs.len()).map(|i| DefId(i as u32)) {
                if matches!(self.def(d).kind, DefKind::Fn { .. }) && self.is_lib(d) {
                    if let Some(n) = lang_name(&self.fn_decl(d).annotations, self.is_lib(d)) {
                        m.entry(n).or_insert(d);
                    }
                }
            }
            self.lang_fns = Some(m);
        }
        self.lang_fns.as_ref()?.get(b).copied()
    }

    /// Signatures of standard library functions (spec §14).
    pub fn std_fn_sig(&mut self, b: &str) -> Option<BSig> {
        let sig = match b {
            "math.sqrt" | "math.sin" | "math.cos" | "math.tan" | "math.ln" | "math.log10"
            | "math.exp" => BSig::new(vec![rd("x", F64)], F64),
            "math.pow" => BSig::new(vec![rd("x", F64), rd("y", F64)], F64),
            "time.now_ms" => BSig::new(vec![], INT),
            "time.sleep" => BSig::new(vec![rd("d", DURATION)], VOID),
            "test.fail" => BSig::new(vec![rd("msg", STR)], NEVER),
            "test.expect_fail" => {
                let t = self.gvar(GEN_T, "T");
                let er = self.gvar(GEN_E, "E");
                let r = self.types.res(t, er);
                BSig::new(vec![rd("r", r)], er).gens(&[GEN_T, GEN_E])
            }
            "mem.swap" => {
                let t = self.gvar(GEN_T, "T");
                BSig::new(vec![mt("a", t), mt("b", t)], VOID).gens(&[GEN_T])
            }
            "mem.replace" => {
                let t = self.gvar(GEN_T, "T");
                BSig::new(vec![mt("dst", t), ow("value", t)], t).gens(&[GEN_T])
            }
            "mem.take" => {
                let t = self.gvar(GEN_T, "T");
                let o = self.opt(t);
                BSig::new(vec![mt("dst", o)], o).gens(&[GEN_T])
            }
            "mem.drop" => {
                let t = self.gvar(GEN_T, "T");
                BSig::new(vec![ow("value", t)], VOID).gens(&[GEN_T])
            }
            // spec §20.4
            "Cell" => {
                let t = self.gvar(GEN_T, "T");
                let c = self.types.intern(Ty::Cell(t));
                BSig::new(vec![ow("value", t)], c).gens(&[GEN_T])
            }
            _ => return self.declared_sig(b),
        };
        Some(sig)
    }

    fn display_ok(&self, t: TyId) -> bool {
        let d = self.wk().display;
        self.implements(t, d)
    }

    /// A method without `pub` is only visible in the module of its type (spec §7.1),
    /// unless it implements an interface.
    pub fn is_hidden(&self, d: DefId, m: DefId) -> bool {
        let def = self.def(m);
        if def.is_pub || def.module == self.cur_mod {
            return false;
        }
        let name = &def.name;
        !self.type_info.get(&d).is_some_and(|ti| {
            ti.impls.iter().any(|i| {
                self.iface_info
                    .get(i)
                    .is_some_and(|ii| ii.methods.iter().any(|(n, _)| n == name))
            })
        })
    }

    fn private_method(&mut self, d: DefId, m: DefId, name: &Ident) {
        if self.is_hidden(d, m) {
            let tname = self.def(d).name.clone();
            self.err(
                "E0306",
                name.span,
                format!("method `{}` of `{tname}` is private", name.name),
            );
        }
    }

    /// If `name` is `clone`, explains that a value holding a `mut` borrow doesn't have one.
    fn no_clone(&mut self, recv: TyId, name: &Ident) -> bool {
        let by = (name.name == "clone").then(|| self.holds_mut(recv));
        let Some(by) = by.flatten() else {
            return false;
        };
        let why = &by.why;
        self.err_help(
            "E0417",
            name.span,
            format!(
                "{} has no `clone`: {why}, and only one can borrow that",
                self.tn(recv)
            ),
            by.help("make the view again from what it is of, when this one is used no more"),
        );
        true
    }

    /// The compiler-generated `fc hash(self, mut h: Hasher)`.
    fn hash_sig(&mut self) -> Option<BSig> {
        let (_, m) = self.iface_info[&self.wk().hash].methods.first()?.clone();
        let t = self.fn_sigs[&m].params.first()?.ty;
        Some(BSig::new(vec![mt("h", t)], VOID))
    }

    /// A method of a built-in type that `lib/` declares with `@lang` and a body. We
    /// take the signature from the declaration. Native programs use that body, the
    /// interpreter has its own implementation.
    fn lib_method(&mut self, recv: TyId, name: &str) -> Option<BSig> {
        let (d, args) = self.types.decl_of(recv)?;
        let m = *self.type_info.get(&d)?.methods.get(name)?;
        // Without `pub` it's internal to the library, and its body may trust its
        // caller (spec §7.1).
        if self.is_hidden(d, m) {
            return None;
        }
        let f = self.fn_decl(m);
        // Methods without a body are generated by the compiler. For these types they're
        // treated like any other method.
        let made = matches!(self.ty(recv), Ty::Char | Ty::Str | Ty::Bytes | Ty::List(_));
        if (f.body.is_none() && !made) || lang_name(&f.annotations, self.is_lib(m)).is_none() {
            return None;
        }
        let sig = self.fn_sigs.get(&m)?.clone();
        let sub = self.adt_subst(d, &args);
        let mut params = Vec::new();
        for p in &sig.params {
            params.push(BParam {
                name: p.name.clone(),
                mode: p.mode,
                ty: self.types.subst(p.ty, &sub, Some(recv)),
                default: p.has_default,
            });
        }
        Some(BSig {
            params,
            ret: self.types.subst(sig.ret, &sub, Some(recv)),
            generics: sig.generics.iter().map(|g| g.0).collect(),
            mut_self: sig.self_mode == Some(Mode::Mut),
        })
    }

    /// Methods of built-in types (spec §14, §18.2). `recv` is already decayed.
    pub fn builtin_method(&mut self, recv: TyId, name: &str) -> Option<BSig> {
        let t = recv;
        let ty = self.ty(t);
        match name {
            "clone"
                if !matches!(ty, Ty::Seq(..) | Ty::Void | Ty::Never | Ty::Error)
                    && self.auto_clone_ok(t) =>
            {
                return s0(t)
            }
            "to_str" if !matches!(ty, Ty::Bytes | Ty::Adt(..)) && self.display_ok(t) => {
                return s0(STR)
            }
            "eq" if !matches!(ty, Ty::Adt(..)) && self.auto_eq(t) => {
                return Some(BSig::new(vec![rd("other", t)], BOOL));
            }
            "ptr" => {
                let to = match ty {
                    Ty::Str | Ty::Bytes => Some(self.types.int(IntK::U8)),
                    Ty::List(a) | Ty::Array(a, _) => Some(a),
                    _ => None,
                };
                if let Some(a) = to {
                    let p = self.types.intern(Ty::Raw(a));
                    return s0(p);
                }
            }
            "view" if matches!(ty, Ty::Bytes | Ty::Array(..)) => {
                let el = match ty {
                    Ty::Array(a, _) => a,
                    _ => self.types.int(IntK::U8),
                };
                let d = self.wk().slice;
                return s0(self.types.intern(Ty::Adt(d, vec![el])));
            }
            "hash" if !matches!(ty, Ty::Adt(..)) && self.is_key_type(t) => return self.hash_sig(),
            "compare" if self.builtin_ord(t) => return Some(BSig::new(vec![rd("other", t)], INT)),
            _ => {}
        }
        if let Some(sig) = self.lib_method(t, name) {
            return Some(sig);
        }
        match ty {
            Ty::Int(_) => {
                if let Some(rest) = name.strip_prefix("to_") {
                    if let Some(k) = IntK::from_name(rest) {
                        return s0(self.types.int(k));
                    }
                }
                match name {
                    "to_f64" => s0(F64),
                    "to_f32" => s0(F32),
                    "abs" => s0(t),
                    "min" | "max" | "wrapping_add" | "wrapping_sub" | "wrapping_mul"
                    | "saturating_add" | "saturating_sub" | "saturating_mul" => {
                        Some(BSig::new(vec![rd("other", t)], t))
                    }
                    "checked_add" | "checked_sub" | "checked_mul" => {
                        let o = self.opt(t);
                        Some(BSig::new(vec![rd("other", t)], o))
                    }
                    "pow" => Some(BSig::new(vec![rd("n", INT)], t)),
                    "to_char" => s0(self.opt(CHAR)),
                    _ => None,
                }
            }
            Ty::F32 | Ty::F64 => match name {
                "to_int" => s0(INT),
                "to_f32" => s0(F32),
                "to_f64" => s0(F64),
                "abs" | "sqrt" | "floor" | "ceil" | "round" => s0(t),
                "min" | "max" => Some(BSig::new(vec![rd("other", t)], t)),
                "is_nan" => s0(BOOL),
                _ => None,
            },
            Ty::Str => match name {
                "cursor" => {
                    let d = self.wk().str_cursor;
                    s0(self.types.intern(Ty::Adt(d, Vec::new())))
                }
                "chars" => s0(self.types.seq(CHAR)),
                _ => None,
            },
            Ty::Duration => match name {
                "to_ns" | "to_us" | "to_ms" | "to_s" => s0(INT),
                _ => None,
            },
            Ty::Size => match name {
                "to_bytes" | "to_kb" | "to_mb" => s0(INT),
                _ => None,
            },
            Ty::Range(el) => match name {
                "contains" => Some(BSig::new(vec![rd("v", el)], BOOL)),
                "is_empty" => s0(BOOL),
                "len" => s0(INT),
                "rev" => s0(self.types.seq(el)),
                "step" => {
                    let s = self.types.seq(el);
                    Some(BSig::new(vec![rd("n", INT)], s))
                }
                _ => None,
            },
            Ty::List(el) => self.list_method(el, name),
            // `ptr` (spec §24.1) is handled above.
            Ty::Array(el, _) => match name {
                "len" => s0(INT),
                "contains" => Some(BSig::new(vec![rd("v", el)], BOOL)),
                _ => None,
            },
            Ty::Map(k, v) => match name {
                "keys" => s0(self.types.seq(k)),
                "values" => s0(self.types.seq(v)),
                _ => None,
            },
            Ty::Seq(el, _) => self.seq_method(el, name),
            // spec §20.2–20.4
            Ty::Shared(a) => match name {
                "weak" => s0(self.types.intern(Ty::Weak(a))),
                _ => None,
            },
            Ty::Weak(a) => match name {
                "get" => {
                    let s = self.types.intern(Ty::Shared(a));
                    s0(self.opt(s))
                }
                _ => None,
            },
            Ty::Cell(a) => match name {
                "get" => s0(a),
                "set" => Some(BSig::new(vec![ow("value", a)], VOID)),
                "read" => s0(self.types.intern(Ty::Lend(a, Mode::Read))),
                "edit" => s0(self.types.intern(Ty::Lend(a, Mode::Mut))),
                _ => None,
            },
            _ => None,
        }
    }

    fn list_method(&mut self, el: TyId, name: &str) -> Option<BSig> {
        match name {
            "view" => {
                let d = self.wk().slice;
                s0(self.types.intern(Ty::Adt(d, vec![el])))
            }
            "cursor" => {
                let d = self.wk().cursor;
                s0(self.types.intern(Ty::Adt(d, vec![el])))
            }
            "enumerate" => {
                let p = self.types.tuple(vec![INT, el]);
                s0(self.types.seq(p))
            }
            _ => None,
        }
    }

    fn seq_method(&mut self, el: TyId, name: &str) -> Option<BSig> {
        let st = self.types.seq(el);
        let pred = self.fn_ty(vec![el], BOOL);
        match name {
            "map" => {
                let u = self.gvar(GEN_U, "U");
                let f = self.fn_ty(vec![el], u);
                let r = self.types.seq(u);
                Some(BSig::new(vec![rd("f", f)], r).gens(&[GEN_U]))
            }
            "filter" | "take_while" | "skip_while" => Some(BSig::new(vec![rd("f", pred)], st)),
            "take" | "skip" => Some(BSig::new(vec![rd("n", INT)], st)),
            "enumerate" => {
                let p = self.types.tuple(vec![INT, el]);
                s0(self.types.seq(p))
            }
            "flat_map" => {
                let u = self.gvar(GEN_U, "U");
                let lu = self.types.list(u);
                let f = self.fn_ty(vec![el], lu);
                let r = self.types.seq(u);
                Some(BSig::new(vec![rd("f", f)], r).gens(&[GEN_U]))
            }
            "chunks" => {
                let l = self.types.list(el);
                let r = self.types.seq(l);
                Some(BSig::new(vec![rd("n", INT)], r))
            }
            "to_list" => s0(self.types.list(el)),
            "to_set" => s0(self.types.intern(Ty::Set(el))),
            "to_map" => match self.ty(el) {
                Ty::Tuple(ts) if ts.len() == 2 => s0(self.types.intern(Ty::Map(ts[0], ts[1]))),
                _ => s0(ERROR),
            },
            "fold" => {
                let a = self.gvar(GEN_A, "A");
                let f = self.fn_ty(vec![a, el], a);
                Some(BSig::new(vec![ow("init", a), rd("f", f)], a).gens(&[GEN_A]))
            }
            "count" => s0(INT),
            "sum" => s0(self.full_decay(el)),
            "min" | "max" | "first" | "last" => s0(self.opt(el)),
            "find" => {
                let o = self.opt(el);
                Some(BSig::new(vec![rd("f", pred)], o))
            }
            "any" | "all" => Some(BSig::new(vec![rd("f", pred)], BOOL)),
            "join" => Some(BSig::new(vec![rd("sep", STR)], STR)),
            "each" => {
                let f = self.fn_ty(vec![el], VOID);
                Some(BSig::new(vec![rd("f", f)], VOID))
            }
            _ => None,
        }
    }

    /// `what` copies a value of type `t`, so `t` needs a `clone` (spec §8, §17).
    /// Otherwise two owners of one resource would release it twice.
    pub fn need_clone(&mut self, span: Span, what: &str, t: TyId) {
        if self.mods[self.cur_mod].is_lib || self.is_err(t) {
            return;
        }
        if self.has_view(t) && self.holds_mut(t).is_none() || self.auto_clone_ok(t) {
            return;
        }
        let tn = self.tn(t);
        let help = match self.ty(t) {
            Ty::Param(_) => format!("write `{tn}: Clone`"),
            _ => "borrow it where it is (`xs[i]`, `loop x in xs`), or move it out (`pop`, `remove`, `loop x in own xs`)".to_string(),
        };
        self.err_help(
            "E0417",
            span,
            format!("`{what}` makes a copy, and {tn} does not implement `Clone`"),
            help,
        );
    }

    /// What some built-in methods require of the element type.
    fn builtin_req(&mut self, span: Span, recv: TyId, name: &str) {
        let wk = self.wk();
        if let (Ty::Cell(a), "get") = (self.ty(recv), name) {
            if !self.is_copy(a) {
                self.err_help(
                    "E0417",
                    span,
                    format!(
                        "`get` copies the contents, and {} does not implement `Copy`",
                        self.tn(a)
                    ),
                    "borrow the contents with `with v = c.read() { ... }`",
                );
            }
            return;
        }
        // Methods that return an owned value have to copy it.
        match (self.ty(recv), name) {
            (Ty::List(_) | Ty::Map(..) | Ty::Set(_), "clone") => self.need_clone(span, name, recv),
            (Ty::List(a), "get" | "first" | "last" | "slice" | "filter")
            | (Ty::Map(_, a), "get") => self.need_clone(span, name, a),
            // A `Seq<own T>` moves its elements.
            (Ty::Seq(a, m), n) if m != Mode::Own => {
                if matches!(
                    n,
                    "to_list"
                        | "to_set"
                        | "to_map"
                        | "min"
                        | "max"
                        | "first"
                        | "last"
                        | "find"
                        | "chunks"
                ) {
                    self.need_clone(span, name, a);
                }
            }
            _ => {}
        }
        let el = match self.ty(recv) {
            Ty::List(a) | Ty::Seq(a, _) | Ty::Set(a) | Ty::Range(a) => a,
            _ => return,
        };
        let is_list = matches!(self.ty(recv), Ty::List(_));
        let is_seq = matches!(self.ty(recv), Ty::Seq(..));
        let is_range = matches!(self.ty(recv), Ty::Range(_));
        match name {
            "contains" if is_list && !self.auto_eq(el) => {
                self.err(
                    "E0417",
                    span,
                    format!(
                        "`contains` needs elements that implement `Eq`; {} does not",
                        self.tn(el)
                    ),
                );
            }
            "sort" if is_list && !self.implements(el, wk.ord) => {
                self.err(
                    "E0417",
                    span,
                    format!(
                        "`sort` needs elements that implement `Ord`; {} does not",
                        self.tn(el)
                    ),
                );
            }
            "min" | "max" if is_seq && !self.implements(el, wk.ord) => {
                self.err(
                    "E0417",
                    span,
                    format!(
                        "`{name}` needs elements that implement `Ord`; {} does not",
                        self.tn(el)
                    ),
                );
            }
            // What the elements borrow might not outlive the sequence.
            "min" | "max" | "first" | "last" | "find" if is_seq && self.has_view(el) => {
                self.err_help(
                    "E0727",
                    span,
                    format!(
                        "`{name}` would keep {}, which is valid only for its own step of the sequence",
                        self.tn(el)
                    ),
                    "use the element in a `loop`, or copy what it views with `map`",
                );
            }
            "join" if (is_list || is_seq) && self.decay(el) != STR && !self.is_err(el) => {
                self.err(
                    "E0403",
                    span,
                    format!(
                        "`join` is only available on lists and sequences of `str`, found {}",
                        self.tn(recv)
                    ),
                );
            }
            // In `par.sum` the element type is up to the caller, see `sums_numbers`.
            "sum"
                if is_seq
                    && self.mods[self.cur_mod].is_lib
                    && matches!(self.ty(el), Ty::Param(_)) => {}
            "sum" if is_seq && !self.types.is_numeric(self.decay(el)) && !self.is_err(el) => {
                self.err(
                    "E0403",
                    span,
                    format!("`sum` needs a sequence of numbers, found {}", self.tn(recv)),
                );
            }
            "to_set" if is_seq => self.require_key(el, span),
            "to_map" if is_seq => match self.ty(el) {
                Ty::Tuple(ts) if ts.len() == 2 => self.require_key(ts[0], span),
                Ty::Error => {}
                _ => {
                    self.err(
                        "E0403",
                        span,
                        format!(
                            "`to_map` needs a sequence of pairs `(K, V)`, found {}",
                            self.tn(recv)
                        ),
                    );
                }
            },
            "len" | "rev" | "step"
                if is_range && self.types.is_int(el).is_none() && !self.is_err(el) =>
            {
                self.err(
                    "E0403",
                    span,
                    format!(
                        "`{name}` is only available on integer ranges, found {}",
                        self.tn(recv)
                    ),
                );
            }
            _ => {}
        }
    }

    /// Whether a `bt` has a method called `name`, for messages.
    pub fn has_method(&mut self, bt: TyId, name: &str) -> bool {
        match self.ty(bt) {
            Ty::Adt(d, _) => {
                if self
                    .type_info
                    .get(&d)
                    .is_some_and(|ti| ti.methods.contains_key(name))
                {
                    return true;
                }
                if self.refined_base(d).is_none() {
                    return matches!(name, "to_str" | "clone")
                        || (name == "eq" && self.auto_eq(bt))
                        || (name == "hash" && self.is_key_type(bt))
                        || (name == "to_int" && self.is_dataless_choice(d));
                }
            }
            Ty::Iface(d, _) => return self.iface_method(d, name).is_some(),
            Ty::Param(p) => {
                let bs = self.param_bounds.get(&p).cloned().unwrap_or_default();
                return bs.iter().any(|b| self.iface_method(*b, name).is_some());
            }
            Ty::SelfTy => {
                return self
                    .cx
                    .iface
                    .is_some_and(|d| self.iface_method(d, name).is_some())
            }
            _ => {}
        }
        let t = self.decay(bt);
        self.builtin_method(t, name).is_some()
    }

    /// Maps the type parameters of interface `i` to the arguments with which
    /// `t` implements it.
    pub fn iface_subst(&mut self, t: TyId, i: DefId) -> HashMap<NodeId, TyId> {
        let args = self.impl_args(t, i).unwrap_or_default();
        let gs = self.iface_info.get(&i).map(|i| i.generics.clone());
        gs.unwrap_or_default().into_iter().zip(args).collect()
    }

    pub(crate) fn iface_method(&self, d: DefId, name: &str) -> Option<(DefId, DefId)> {
        self.iface_info.get(&d)?;
        let all = crate::program::all_ifaces(&self.iface_info, d);
        work(2 * all.len(), &limits::INTERFACES);
        all.into_iter().find_map(|i| {
            let info = self.iface_info.get(&i)?;
            let (_, m) = info.methods.iter().find(|(n, _)| n == name)?;
            Some((*m, i))
        })
    }

    // ------------------------------------------------------------ entry

    /// Checks a call. Applying the expected type is up to the caller.
    pub fn check_call(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        match &callee.kind {
            ExprKind::Name(id) => self.call_name(e, callee, id, args, hint),
            ExprKind::Field { base, name } => {
                if let Some(st) = self.resolve_static(base) {
                    return self.call_static(e, callee, st, name, args, hint);
                }
                self.call_method(e, base, name, args, hint, false)
            }
            ExprKind::SafeField { base, name } => self.call_method(e, base, name, args, hint, true),
            ExprKind::Generic { base, args: targs } => {
                self.call_generic(e, callee, base, targs, args, hint)
            }
            _ => {
                let t = self.check_expr(callee, Want::Hint(None));
                self.call_value(e, t, args, hint)
            }
        }
    }

    /// Checks the arguments of a call we couldn't resolve, to find more errors.
    fn loose_args(&mut self, args: &'a [Arg]) {
        for a in args {
            if matches!(a.value.expr.kind, ExprKind::Closure { .. }) {
                continue;
            }
            self.allow_seq = true;
            self.check_expr(&a.value.expr, Want::Hint(None));
        }
    }

    fn where_call_err(&mut self, span: Span) -> bool {
        if self.cx.in_where {
            self.err("E0421", span, WHERE_MSG);
            return true;
        }
        false
    }

    /// `spawn { ... }`, a call to `task.spawn` in `lib/std/rt/task.zex`.
    fn call_spawn(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        let group = args.get(1).map(|g| g.value.expr.id);
        let name = match group {
            Some(_) => "task.spawn_in",
            None => "task.spawn",
        };
        let Some(d) = self.lang_fn(name) else {
            self.err("E0750", e.span, "`spawn` needs the `std` tier");
            return ERROR;
        };
        self.res.insert(callee.id, Res::Def(d));
        let body = args[0].value.expr.id;
        self.spawn_body = Some(body);
        self.once.insert(body);
        self.spawn_failed = false;
        let t = self.call_def(e, callee, d, None, args, hint);
        if std::mem::take(&mut self.spawn_failed) {
            self.spawn_fails.insert(e.id);
        }
        self.send_closure(&args[0].value.expr, name);
        if let Some(Res::Local(g)) = group.and_then(|g| self.res.get(&g)) {
            self.lent_to_group.insert(body, *g);
            self.spawn_in.insert(e.id, callee.id);
        }
        t
    }

    /// Whether `e`, a call generated for `spawn`, can stand as a statement. Inside a `group`
    /// it can, and then the task's error becomes the error of the group (spec §30.1).
    pub fn loose_spawn(&mut self, e: &Expr) -> bool {
        let Some(&callee) = self.spawn_in.get(&e.id) else {
            return false;
        };
        let in_scope = self.lang_fn("thread.spawn_in_fallible");
        let thread = in_scope.is_some_and(|d| self.res.get(&callee) == Some(&Res::Def(d)));
        let (loose, plain, var) = match thread {
            true => ("thread.loose", "thread.spawn_in_fallible", SCOPE),
            false => ("task.loose", "task.spawn_in", GROUP),
        };
        let (Some(to), Some(from)) = (self.lang_fn(loose), self.lang_fn(plain)) else {
            return false;
        };
        // A `group` can be inside a `thread.scope` or the other way round.
        if let Some(open) = self.cx.groups.iter_mut().rev().find(|g| g.0 == var) {
            open.1 = true;
        }
        // Both have the same parameters, but each has type parameters of its own.
        self.calls_other(e, callee, to);
        let (old, new) = (self.type_params(from), self.type_params(to));
        if let Some(subs) = self.lend.call_subs.get_mut(&e.id) {
            for s in subs.iter_mut() {
                if let Some(i) = old.iter().position(|g| *g == s.0) {
                    s.0 = new[i];
                }
            }
        }
        true
    }

    /// Redirects the call `e` to `to`, whatever it was written as.
    fn calls_other(&mut self, e: &Expr, callee: NodeId, to: DefId) {
        self.res.insert(callee, Res::Def(to));
        if let Some(c) = self.calls.get_mut(&e.id) {
            c.kind = CallKind::Fn(to);
        }
    }

    fn type_params(&self, d: DefId) -> Vec<NodeId> {
        let sig = self.fn_sigs.get(&d);
        sig.map_or(Vec::new(), |s| s.generics.iter().map(|g| g.0).collect())
    }

    /// Handles a call `e` that starts a thread running `f` and has type `t`. If `f`
    /// returns `T ! E` we still want a `Thread<T>`, as for tasks (spec §32.2), so the
    /// call is redirected to `to`, which takes both `T` and `E`.
    fn thread_fails(&mut self, e: &Expr, callee: &Expr, f: &Expr, to: &str, t: TyId) -> TyId {
        let Some(Ty::Fn(_, r)) = self.expr_ty.get(&f.id).map(|&t| self.ty(t)) else {
            return t;
        };
        let (Ty::Res(ok, err), Ty::Adt(thread, _)) = (self.ty(r), self.ty(t)) else {
            return t;
        };
        let Some(to) = self.lang_fn(to) else {
            return t;
        };
        let ei = self.error_iface();
        if err != ei && matches!(self.ty(err), Ty::Iface(..)) {
            self.err_help(
                "E0411",
                f.span,
                format!("a thread fails with `Error`, but this gives {}", self.tn(r)),
                "an interface value cannot become one of another interface",
            );
        }
        self.no_boxed_view(f.span, err, ei);
        self.tier_box(f.span, err, ei);
        self.spawn_fails.insert(e.id);
        self.calls_other(e, callee.id, to);
        let subs = self.type_params(to).into_iter().zip([ok, err]).collect();
        self.lend.call_subs.insert(e.id, subs);
        self.types.intern(Ty::Adt(thread, vec![ok]))
    }

    /// `group { ... }`, as the block the parser turns it into (see `group_expr`).
    pub fn check_group(&mut self, e: &'a Expr, b: &'a Block, want: Want) -> TyId {
        let [begin, Stmt {
            kind: StmtKind::Expr(body),
            ..
        }] = &b.stmts[..]
        else {
            return ERROR;
        };
        let var = match begins_with(b, SCOPE) {
            true => SCOPE,
            false => GROUP,
        };
        let of = self.cx.closures.last().map(|c| c.0);
        if var == SCOPE && !of.is_some_and(|c| self.scope_bodies.contains(&c)) {
            self.err_help(
                "E0858",
                e.span,
                "this is written as the closure of a `thread.scope`, but the call is of something else",
                "a name here hides `std.thread` or its `scope`: give one of the two another name",
            );
        }
        self.push_scope();
        self.check_stmt(begin);
        if let Some(id) = self.lookup_local(var) {
            self.use_local(id);
            self.groups.insert(id);
        }
        self.cx.groups.push((var, false));
        // We only find out later whether a task can fail.
        let want = match want {
            Want::As(t, _) | Want::Hint(Some(t)) => match self.ty(t) {
                Ty::Res(a, _) if a == VOID => Want::Hint(None),
                Ty::Res(a, _) => Want::Hint(Some(a)),
                _ => Want::Hint(Some(t)),
            },
            w => w,
        };
        let t = self.check_expr(body, want);
        let fails = self.cx.groups.pop().is_some_and(|g| g.1);
        self.pop_scope();
        if !fails || self.is_never(t) || self.is_err(t) {
            return t;
        }
        self.group_fails.insert(e.id);
        let ei = self.error_iface();
        let ok = match self.ty(t) {
            Ty::Res(a, _) => a,
            _ => t,
        };
        let to = self.types.intern(Ty::Res(ok, ei));
        if let Ty::Res(_, err) = self.ty(t) {
            if err != ei && matches!(self.ty(err), Ty::Iface(..)) {
                self.err_help(
                    "E0411",
                    body.span,
                    format!("a group fails with `Error`, but this gives {}", self.tn(t)),
                    "an interface value cannot become one of another interface",
                );
            }
            self.no_boxed_view(body.span, err, ei);
            self.tier_box(body.span, err, ei);
        }
        to
    }

    /// See `Program::is_blocking`.
    fn is_blocking(&self, d: DefId) -> bool {
        let def = self.def(d);
        def.name == BLOCKING.1 && self.mods[def.module].lib_named(BLOCKING.0)
    }

    /// Handles library functions that run their argument on another thread, or
    /// several times in parallel.
    fn starts_thread(&mut self, d: DefId, args: &'a [Arg]) {
        if !self.is_lib(d) {
            return;
        }
        // We substitute the others for `thread.spawn` ourselves, but a program can
        // also call them by name.
        for (name, of) in [
            ("thread.spawn", "thread.spawn"),
            ("thread.spawn_fallible", "thread.spawn"),
            ("thread.spawn_in", "thread.spawn_in"),
            ("thread.spawn_in_fallible", "thread.spawn_in"),
            ("thread.loose", "thread.spawn_in"),
        ] {
            if let (true, Some(a)) = (self.lang_fn(name) == Some(d), args.first()) {
                self.send_closure(&a.value.expr, of);
            }
        }
        if self.is_blocking(d) {
            if let Some(a) = args.first() {
                self.send_closure(&a.value.expr, "rt.blocking");
            }
        }
        let Some(name) = SIDE_BY_SIDE.iter().find(|n| self.lang_fn(n) == Some(d)) else {
            return;
        };
        for a in args {
            let e = &a.value.expr;
            let t = self.expr_ty.get(&e.id).map(|&t| self.ty(t));
            if matches!(t, Some(Ty::Fn(..))) {
                self.send_closure(e, name);
                self.side_by_side.insert(e.id);
            }
        }
        if *name == "par.sum" {
            self.sums_numbers(args);
        }
    }

    /// `par.sum` adds up the results of its closures the way `sum` does.
    fn sums_numbers(&mut self, args: &'a [Arg]) {
        for a in args {
            let e = &a.value.expr;
            let Some(Ty::Fn(_, r)) = self.expr_ty.get(&e.id).map(|&t| self.ty(t)) else {
                continue;
            };
            if !self.types.is_numeric(self.decay(r)) && !self.is_err(r) {
                self.err(
                    "E0417",
                    e.span,
                    format!("`par.sum` adds numbers, and this gives {}", self.tn(r)),
                );
            }
        }
    }

    /// A call to library function `to` that the parser generated for `what`.
    fn call_hidden(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        to: &str,
        what: &str,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        let Some(d) = self.lang_fn(to) else {
            self.err("E0750", e.span, format!("`{what}` needs the `std` tier"));
            return ERROR;
        };
        self.res.insert(callee.id, Res::Def(d));
        self.call_def(e, callee, d, None, args, hint)
    }

    fn call_name(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        id: &'a Ident,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        let name = id.name.as_str();
        if self.lookup_local(name).is_some() {
            let t = self.check_expr(callee, Want::Hint(None));
            return self.call_value(e, t, args, hint);
        }
        if name == "Self" {
            return match self.self_static(callee.span) {
                Static::Type(d, targs) => {
                    self.res.insert(callee.id, Res::Def(d));
                    self.call_type(e, d, targs, args, hint, false)
                }
                _ => {
                    self.loose_args(args);
                    ERROR
                }
            };
        }
        if name == zex_syntax::parser::SPAWN {
            return self.call_spawn(e, callee, args, hint);
        }
        if name == zex_syntax::parser::NEW_GROUP {
            return self.call_hidden(e, callee, "task.group", "group", args, hint);
        }
        let of_select = match name {
            zex_syntax::parser::ARM => Some("select.arm"),
            zex_syntax::parser::SELECT => Some("select.run"),
            zex_syntax::parser::SENT => Some("select.sent"),
            _ => None,
        };
        if let Some(to) = of_select {
            return self.call_hidden(e, callee, to, "select", args, hint);
        }
        match self.lookup_global(name) {
            Some(Res::Def(d)) => {
                self.res.insert(callee.id, Res::Def(d));
                self.call_def(e, callee, d, None, args, hint)
            }
            Some(Res::Builtin("<error>")) => {
                self.loose_args(args);
                ERROR
            }
            Some(Res::Builtin(b)) => {
                self.res.insert(callee.id, Res::Builtin(b));
                self.call_std(e, b, args, hint)
            }
            Some(Res::Module(_)) => {
                self.err(
                    "E0407",
                    callee.span,
                    format!("`{name}` is a module, not a function"),
                );
                self.loose_args(args);
                ERROR
            }
            Some(Res::Local(_) | Res::LocalConst(_)) => ERROR,
            None => {
                if let Some(b) = BUILTIN_FNS.iter().copied().find(|b| *b == name) {
                    return self.call_builtin(e, b, args);
                }
                if name == "Cell" {
                    self.res.insert(callee.id, Res::Builtin("Cell"));
                    return self.call_std(e, "Cell", args, hint);
                }
                if matches!(name, "List" | "Map" | "Set") {
                    let h = hint.map(|h| self.strip_hint(h));
                    let ok = match h.map(|h| self.ty(h)) {
                        Some(Ty::List(_)) => name == "List",
                        Some(Ty::Map(..)) => name == "Map",
                        Some(Ty::Set(_)) => name == "Set",
                        _ => false,
                    };
                    if ok {
                        if !args.is_empty() {
                            self.err("E0404", e.span, format!("`{name}()` takes no arguments"));
                            self.loose_args(args);
                        }
                        self.calls.insert(
                            e.id,
                            CallInfo {
                                kind: CallKind::CollectionNew,
                                args: Vec::new(),
                                safe: false,
                            },
                        );
                        return h.unwrap();
                    }
                    let shape = if name == "Map" {
                        "Map<K, V>()"
                    } else {
                        "List<T>()"
                    };
                    let shape = if name == "Set" { "Set<T>()" } else { shape };
                    self.err_help(
                        "E0405",
                        e.span,
                        format!("cannot infer the type of `{name}()`"),
                        format!("write the types: `{shape}`"),
                    );
                    self.loose_args(args);
                    return ERROR;
                }
                if BUILTIN_TYPE_NAMES.contains(&name) {
                    self.err(
                        "E0407",
                        callee.span,
                        format!("`{name}` is a type and cannot be called"),
                    );
                } else {
                    self.err("E0301", callee.span, format!("unknown name `{name}`"));
                }
                self.loose_args(args);
                ERROR
            }
        }
    }

    fn call_def(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        d: DefId,
        explicit: Option<Vec<TyId>>,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        // The result is made from values that exist, so don't infer a `U!` just because
        // the enclosing function can fail.
        let hint = match hint.map(|h| self.ty(h)) {
            Some(Ty::Res(a, _) | Ty::Opt(a))
                if self.is_lib(d)
                    && (self.lang_fn("par.sum") == Some(d)
                        || self.lang_fn("par.reduce") == Some(d)) =>
            {
                Some(a)
            }
            _ => hint,
        };
        if let (true, [f, g]) = (self.lang_fn("thread.spawn") == Some(d), args) {
            if matches!(&g.value.expr.kind, ExprKind::Name(n) if n.name == SCOPE) {
                return self.thread_in_scope(e, callee, f, g, args);
            }
        }
        let scope = self.lang_fn("thread.scope") == Some(d);
        if let (true, [f]) = (scope, args) {
            self.scope_bodies.insert(f.value.expr.id);
        }
        let thread = match args {
            [f] if self.lang_fn("thread.spawn") == Some(d) => Some(&f.value.expr),
            _ => None,
        };
        // Like a `spawn` body, it runs once and owns what it captured.
        if let Some(f) = thread {
            self.once.insert(f.id);
        }
        // `T` is decided by what the closure returns, even if that's a `T!` (`thread_fails`).
        let hint = hint.filter(|_| thread.is_none());
        let mut t = self.call_def_in(e, callee, d, explicit, args, hint);
        if let Some(f) = thread {
            t = self.thread_fails(e, callee, f, "thread.spawn_fallible", t);
        }
        self.starts_thread(d, args);
        if let (true, [f]) = (scope, args) {
            if !has_threads(&f.value.expr) {
                self.err_help(
                    "E0858",
                    f.span,
                    "`thread.scope` does not see which threads this starts",
                    "write the closure in the call: `thread.scope(fc() { ... })`",
                );
            }
        }
        t
    }

    /// `thread.spawn(f)` inside the closure of a `thread.scope`. Works like `spawn` in a `group`.
    fn thread_in_scope(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        f: &'a Arg,
        scope: &'a Arg,
        args: &'a [Arg],
    ) -> TyId {
        const IN: &str = "thread.spawn_in";
        let Some(d) = self.lang_fn(IN) else {
            return ERROR;
        };
        self.res.insert(callee.id, Res::Def(d));
        let f = &f.value.expr;
        self.once.insert(f.id);
        let t = self.call_def_in(e, callee, d, None, args, None);
        let t = self.thread_fails(e, callee, f, "thread.spawn_in_fallible", t);
        let owned = self.mods[self.cur_mod].ast.own_threads.contains(&f.id);
        self.send_closure(f, if owned { "thread.spawn" } else { IN });
        if let Some(Res::Local(g)) = self.res.get(&scope.value.expr.id) {
            if !owned && matches!(f.kind, ExprKind::Closure { .. }) {
                self.lent_to_group.insert(f.id, *g);
            }
            self.spawn_in.insert(e.id, callee.id);
        }
        t
    }

    fn call_def_in(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        d: DefId,
        explicit: Option<Vec<TyId>>,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        match self.def(d).kind.clone() {
            DefKind::Fn { .. } => {
                if self.where_call_err(e.span) {
                    self.loose_args(args);
                    return ERROR;
                }
                let sig = self.fn_sigs[&d].clone();
                let name = self.def(d).name.clone();
                let mut c = self.callee_from_sig(d, &sig, name);
                if self.fn_decl(d).variadic {
                    self.add_varargs(&mut c, args);
                }
                if let Some(ts) = explicit {
                    if ts.len() != c.generics.len() {
                        self.err(
                            "E0418",
                            callee.span,
                            format!(
                                "`{}` takes {} type argument(s), found {}",
                                c.name,
                                c.generics.len(),
                                ts.len()
                            ),
                        );
                        self.loose_args(args);
                        return ERROR;
                    }
                    for ((g, _), t) in c.generics.iter().zip(ts) {
                        let vp = self.is_value_param(*g);
                        self.generic_arg_ok(*g, vp, t, callee.span);
                        c.sub.insert(*g, t);
                    }
                }
                self.call_with(e, c, args, hint, CallKind::Fn(d), false)
            }
            DefKind::Type { .. } => self.call_type(e, d, explicit, args, hint, false),
            DefKind::Interface { .. } => {
                let name = self.def(d).name.clone();
                self.err(
                    "E0407",
                    callee.span,
                    format!("`{name}` is an interface and cannot be called"),
                );
                self.loose_args(args);
                ERROR
            }
            DefKind::Const { .. } => {
                let t = self.const_type(d, callee.span);
                self.expr_ty.insert(callee.id, t);
                self.call_value(e, t, args, hint)
            }
            _ => {
                let name = self.def(d).name.clone();
                self.err("E0407", callee.span, format!("`{name}` cannot be called"));
                self.loose_args(args);
                ERROR
            }
        }
    }

    /// Callee for a user-defined function or method; the parameters exclude `self`.
    fn callee_from_sig(&mut self, d: DefId, sig: &FnSig, name: String) -> Callee<'a> {
        let decl = self.fn_decl(d);
        let decl_params: Vec<&'a Param> = decl.params.iter().filter(|p| !p.is_self).collect();
        let mut c = Callee::new(name, sig.ret);
        for (i, p) in sig.params.iter().enumerate() {
            let cond = decl_params.get(i).and_then(|dp| dp.where_clause.as_ref());
            c.params.push(PSpec {
                name: p.name.clone(),
                id: p.id,
                mode: p.mode,
                ty: p.ty,
                default: p.has_default,
                cond,
            });
        }
        c.generics = sig.generics.clone();
        c.where_owner = Some(WhereOwner::Fn(d));
        c
    }

    /// Turns the arguments passed to `...` (spec §23) into parameters, each with the
    /// type of its argument.
    fn add_varargs(&mut self, c: &mut Callee<'a>, args: &'a [Arg]) {
        c.varargs = c.params.len();
        for i in c.params.len()..args.len() {
            let v = NodeId(GEN_VARARG.0 - i as u32);
            let ty = self.gvar(v, "T");
            c.generics.push((v, Vec::new()));
            c.params.push(PSpec {
                name: format!("#{i}"),
                id: NO_DEFAULT,
                mode: Mode::Read,
                ty,
                default: false,
                cond: None,
            });
        }
    }

    fn callee_from_bsig(&mut self, name: &str, sig: BSig) -> Callee<'a> {
        let mut c = Callee::new(name, sig.ret);
        for p in sig.params {
            c.params.push(PSpec {
                name: p.name,
                id: NO_DEFAULT,
                mode: p.mode,
                ty: p.ty,
                default: p.default,
                cond: None,
            });
        }
        c.generics = sig.generics.iter().map(|g| (*g, Vec::new())).collect();
        c
    }

    fn type_generics(&self, d: DefId) -> Vec<(NodeId, Vec<DefId>)> {
        let gs = self
            .type_info
            .get(&d)
            .map(|ti| ti.generics.clone())
            .unwrap_or_default();
        gs.into_iter()
            .map(|g| {
                let b = self.param_bounds.get(&g).cloned().unwrap_or_default();
                (g, b)
            })
            .collect()
    }

    /// The function that constructs a library type with private fields for code
    /// outside its module.
    fn lib_init(&self, d: DefId) -> Option<DefId> {
        let module = self.def(d).module;
        if !self.mods[module].is_lib || module == self.cur_mod {
            return None;
        }
        self.type_info.get(&d)?.methods.values().copied().find(|m| {
            let anns = &self.fn_decl(*m).annotations;
            crate::collect::lang_name(anns, self.mods[module].is_lib)
                .is_some_and(|n| n == "init" || n == "init.const")
        })
    }

    /// A call on a type name: record constructor or refined conversion.
    fn call_type(
        &mut self,
        e: &'a Expr,
        d: DefId,
        explicit: Option<Vec<TyId>>,
        args: &'a [Arg],
        hint: Option<TyId>,
        check: bool,
    ) -> TyId {
        let tname = self.def(d).name.clone();
        let shape = self.type_info.get(&d).map(|ti| ti.shape.clone());
        match shape {
            Some(Shape::Record(fields)) => {
                if self.where_call_err(e.span) {
                    self.loose_args(args);
                    return ERROR;
                }
                // A library type that always starts out in the same state, such
                // as `StrBuilder()`.
                let plain = args.is_empty()
                    && self.mods[self.def(d).module].is_lib
                    && fields.iter().all(|f| f.has_default);
                // Types constructed by a function, such as `mem.Arena(inner)`. They have no
                // conditions for `check` to test.
                let init = self.lib_init(d);
                if let Some(m) = init.filter(|_| !check) {
                    return self.call_fn_of(e, d, m, explicit, tname, args, hint);
                }
                // `Type.check(...)` constructs a value just like `Type(...)`, so the same
                // visibility rules apply.
                if (init.is_some() || !plain)
                    && fields.iter().any(|f| !f.is_pub)
                    && self.def(d).module != self.cur_mod
                {
                    let md = self.mods[self.def(d).module].name.clone();
                    self.err(
                        "E0306",
                        e.span,
                        format!("`{tname}` has private fields, so it can only be constructed inside module `{md}`"),
                    );
                    self.loose_args(args);
                    return ERROR;
                }
                let decls = self.record_fields(d);
                let self_ty = self.self_adt(d);
                let ret = if check {
                    let inv = self.types.intern(Ty::Adt(self.wk().invalid, Vec::new()));
                    self.types.res(self_ty, inv)
                } else {
                    self_ty
                };
                let mut c = Callee::new(tname.clone(), ret);
                let is_view = self.type_info.get(&d).is_some_and(|i| i.is_view);
                for f in &fields {
                    let cond = decls
                        .iter()
                        .find(|x| x.id == f.id)
                        .and_then(|x| x.where_clause.as_ref());
                    c.params.push(PSpec {
                        name: f.name.clone(),
                        id: f.id,
                        // Fields of a view are passed like parameters (spec §19).
                        mode: if is_view { f.mode } else { Mode::Own },
                        ty: f.ty,
                        default: f.has_default,
                        cond,
                    });
                }
                c.generics = self.type_generics(d);
                if !self.apply_explicit(&mut c, explicit, e.span) {
                    self.loose_args(args);
                    return ERROR;
                }
                c.ctor = true;
                c.named_only = true;
                c.where_owner = Some(WhereOwner::Type(d));
                c.const_where = !check;
                let kind = if check {
                    CallKind::Check(d)
                } else {
                    CallKind::Ctor(d)
                };
                self.call_with(e, c, args, hint, kind, false)
            }
            Some(Shape::Refined(base)) => self.call_refined(e, d, base, args, check),
            Some(Shape::Choice(vs)) => {
                let ex = vs
                    .first()
                    .map(|v| v.name.clone())
                    .unwrap_or_else(|| "Variant".into());
                self.err_help(
                    "E0419",
                    e.span,
                    format!("`{tname}` is a choice type and cannot be called"),
                    format!("construct one of its variants, such as `{tname}.{ex}`"),
                );
                self.loose_args(args);
                ERROR
            }
            _ => {
                self.err(
                    "E0419",
                    e.span,
                    format!("`{tname}` is a type alias and cannot be called"),
                );
                self.loose_args(args);
                ERROR
            }
        }
    }

    fn apply_explicit(
        &mut self,
        c: &mut Callee<'a>,
        explicit: Option<Vec<TyId>>,
        span: Span,
    ) -> bool {
        if let Some(ts) = explicit {
            if ts.len() != c.generics.len() {
                self.err(
                    "E0418",
                    span,
                    format!(
                        "`{}` takes {} type argument(s), found {}",
                        c.name,
                        c.generics.len(),
                        ts.len()
                    ),
                );
                return false;
            }
            for ((g, _), t) in c.generics.iter().zip(ts) {
                let vp = self.is_value_param(*g);
                self.generic_arg_ok(*g, vp, t, span);
                c.sub.insert(*g, t);
            }
        }
        true
    }

    /// `Age(n)` and `Age.check(n)`.
    fn call_refined(
        &mut self,
        e: &'a Expr,
        d: DefId,
        base: TyId,
        args: &'a [Arg],
        check: bool,
    ) -> TyId {
        let tname = self.def(d).name.clone();
        if self.where_call_err(e.span) {
            self.loose_args(args);
            return ERROR;
        }
        if args.len() != 1 || args[0].name.is_some() {
            let what = if check {
                format!("`{tname}.check(...)`")
            } else {
                format!("`{tname}(...)`")
            };
            self.err(
                "E0404",
                e.span,
                format!("{what} takes exactly one unnamed argument"),
            );
            self.loose_args(args);
            return ERROR;
        }
        let a = &args[0];
        self.check_expr(&a.value.expr, Want::As(base, false));
        if !matches!(a.value.mode, UseMode::Plain) {
            self.err(
                "E0506",
                a.value.mode_span.unwrap_or(a.value.expr.span),
                "unexpected `mut` or `own`: the conversion takes its argument by value",
            );
        }
        if !check && self.is_const_expr(&a.value.expr) {
            self.const_where_check(&a.value.expr, d, false);
        }
        self.calls.insert(
            e.id,
            CallInfo {
                kind: if check {
                    CallKind::Check(d)
                } else {
                    CallKind::RefinedNew(d)
                },
                args: vec![ArgSrc::Arg(0)],
                safe: false,
            },
        );
        let t = self.types.intern(Ty::Adt(d, Vec::new()));
        if check {
            let inv = self.types.intern(Ty::Adt(self.wk().invalid, Vec::new()));
            self.types.res(t, inv)
        } else {
            t
        }
    }

    // ------------------------------------------------------------ static paths

    fn call_static(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        st: Static,
        name: &'a Ident,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        match st {
            Static::Error => {
                self.loose_args(args);
                ERROR
            }
            Static::Module(m) => match self.module_member(&m, &name.name, 0) {
                None => {
                    let md = self.mod_name(&m);
                    self.err(
                        "E0307",
                        name.span,
                        format!("module `{md}` has no item `{}`", name.name),
                    );
                    self.loose_args(args);
                    ERROR
                }
                Some((_, false)) => {
                    let md = self.mod_name(&m);
                    self.err(
                        "E0306",
                        name.span,
                        format!("`{}` is private to module `{md}`", name.name),
                    );
                    self.loose_args(args);
                    ERROR
                }
                Some((Res::Def(d), true)) => {
                    self.res.insert(callee.id, Res::Def(d));
                    self.call_def(e, callee, d, None, args, hint)
                }
                Some((Res::Builtin(b), true)) => {
                    self.res.insert(callee.id, Res::Builtin(b));
                    self.call_std(e, b, args, hint)
                }
                Some(_) => {
                    self.err(
                        "E0407",
                        callee.span,
                        format!("`{}` is a module, not a function", name.name),
                    );
                    self.loose_args(args);
                    ERROR
                }
            },
            Static::Type(d, targs) => self.call_type_member(e, callee, d, targs, name, args, hint),
            Static::Param(p) => self.call_of_param(e, p, name, args, hint),
            Static::BuiltinType(n, ts) => {
                if n == "Size" && name.name == "zero" {
                    if !args.is_empty() {
                        self.err("E0404", e.span, "`Size.zero()` takes no arguments");
                        self.loose_args(args);
                    }
                    self.calls.insert(
                        e.id,
                        CallInfo {
                            kind: CallKind::BuiltinFn("Size.zero"),
                            args: Vec::new(),
                            safe: false,
                        },
                    );
                    return SIZE;
                }
                if let Some(d) = Lang::from_name(n).and_then(|l| self.types.lang_type(l)) {
                    let ts = Some(ts).filter(|ts| !ts.is_empty());
                    return self.call_type_member(e, callee, d, ts, name, args, hint);
                }
                self.err(
                    "E0402",
                    name.span,
                    format!("type `{n}` has no member `{}`", name.name),
                );
                self.loose_args(args);
                ERROR
            }
        }
    }

    /// `T.f(args)` on a type parameter. `f` is declared without `self` in an
    /// interface that bounds `T`.
    fn call_of_param(
        &mut self,
        e: &'a Expr,
        p: NodeId,
        name: &'a Ident,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        let t = self.types.intern(Ty::Param(p));
        let tn = self.tn(t);
        let bounds = self.param_bounds.get(&p).cloned().unwrap_or_default();
        let found = bounds
            .iter()
            .find_map(|b| self.iface_method(*b, &name.name));
        let Some((m, owner)) = found else {
            self.err_help(
                "E0402",
                name.span,
                format!("type `{tn}` has no member `{}`", name.name),
                format!("add a bound that declares it, such as `{tn}: Parse`"),
            );
            self.loose_args(args);
            return ERROR;
        };
        let sig = self.fn_sigs[&m].clone();
        if sig.self_mode.is_some() {
            self.err_help(
                "E0402",
                name.span,
                format!("`{tn}.{}` takes `self`", name.name),
                format!("call it on a value: `x.{}(...)`", name.name),
            );
            self.loose_args(args);
            return ERROR;
        }
        if self.where_call_err(e.span) {
            self.loose_args(args);
            return ERROR;
        }
        let mut c = self.callee_from_sig(m, &sig, format!("{tn}.{}", name.name));
        c.sub = self.iface_subst(t, owner);
        c.self_ty = Some(t);
        self.call_with(e, c, args, hint, CallKind::Fn(m), false)
    }

    /// Calls method `m` of type `d`; `m` has no `self`.
    #[allow(clippy::too_many_arguments)]
    fn call_fn_of(
        &mut self,
        e: &'a Expr,
        d: DefId,
        m: DefId,
        targs: Option<Vec<TyId>>,
        name: String,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        if self.where_call_err(e.span) {
            self.loose_args(args);
            return ERROR;
        }
        let sig = self.fn_sigs[&m].clone();
        let mut c = self.callee_from_sig(m, &sig, name);
        // Type arguments written after the method name belong to the method.
        let own = self.method_targs.take();
        if !self.apply_explicit(&mut c, own, e.span) {
            self.loose_args(args);
            return ERROR;
        }
        let mut gens = self.type_generics(d);
        let given = targs.map_or(0, |ts| {
            for ((g, _), t) in gens.iter().zip(&ts) {
                let vp = self.is_value_param(*g);
                self.generic_arg_ok(*g, vp, *t, e.span);
                c.sub.insert(*g, *t);
            }
            ts.len()
        });
        if given != 0 && given != gens.len() {
            let tname = self.def(d).name.clone();
            let n = gens.len();
            self.err(
                "E0418",
                e.span,
                format!("`{tname}` takes {n} type argument(s), found {given}"),
            );
            self.loose_args(args);
            return ERROR;
        }
        gens.append(&mut c.generics);
        c.generics = gens;
        let st = self.self_adt(d);
        if let DefKind::IfaceMethod { owner, .. } = self.def(m).kind {
            c.sub.extend(self.iface_subst(st, owner));
        }
        c.self_ty = Some(st);
        self.call_with(e, c, args, hint, CallKind::Fn(m), false)
    }

    #[allow(clippy::too_many_arguments)]
    fn call_type_member(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        d: DefId,
        targs: Option<Vec<TyId>>,
        name: &'a Ident,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        let tname = self.def(d).name.clone();
        if let Some(v) = self.find_variant(d, &name.name) {
            self.res.insert(callee.id, Res::Def(v.def));
            let Some(fields) = v.fields.clone() else {
                self.err_help(
                    "E0419",
                    e.span,
                    format!("variant `{tname}.{}` has no fields", name.name),
                    format!("write `{tname}.{}` without parentheses", name.name),
                );
                self.loose_args(args);
                return ERROR;
            };
            if self.where_call_err(e.span) {
                self.loose_args(args);
                return ERROR;
            }
            let vdecl = self.variant_decl(v.def);
            let decls: Vec<&'a Field> = vdecl
                .fields
                .as_ref()
                .map(|fs| fs.iter().collect())
                .unwrap_or_default();
            let ret = self.self_adt(d);
            let mut c = Callee::new(format!("{tname}.{}", name.name), ret);
            for f in &fields {
                let cond = decls
                    .iter()
                    .find(|x| x.id == f.id)
                    .and_then(|x| x.where_clause.as_ref());
                c.params.push(PSpec {
                    name: f.name.clone(),
                    id: f.id,
                    mode: Mode::Own,
                    ty: f.ty,
                    default: f.has_default,
                    cond,
                });
            }
            c.generics = self.type_generics(d);
            if !self.apply_explicit(&mut c, targs, e.span) {
                self.loose_args(args);
                return ERROR;
            }
            c.ctor = true;
            c.named_only = true;
            c.where_owner = Some(WhereOwner::Type(d));
            return self.call_with(e, c, args, hint, CallKind::VariantCtor(v.def), false);
        }
        let m = self
            .type_info
            .get(&d)
            .and_then(|ti| ti.methods.get(&name.name).copied());
        if let Some(m) = m {
            self.private_method(d, m, name);
            let sig = self.fn_sigs[&m].clone();
            if sig.self_mode.is_some() {
                self.err_help(
                    "E0402",
                    name.span,
                    format!("`{tname}.{}` takes `self`", name.name),
                    format!("call it on a value: `x.{}(...)`", name.name),
                );
                self.loose_args(args);
                return ERROR;
            }
            let name = format!("{tname}.{}", name.name);
            return self.call_fn_of(e, d, m, targs, name, args, hint);
        }
        match name.name.as_str() {
            "check" => match self.type_info.get(&d).map(|ti| ti.shape.clone()) {
                Some(Shape::Record(_)) | Some(Shape::Refined(_)) => {
                    self.call_type(e, d, targs, args, hint, true)
                }
                _ => {
                    self.err(
                        "E0402",
                        name.span,
                        format!("`check` is only available on records and refined types; `{tname}` is neither"),
                    );
                    self.loose_args(args);
                    ERROR
                }
            },
            "from_int" if self.is_dataless_choice(d) => {
                if args.len() != 1 || args[0].name.is_some() {
                    self.err(
                        "E0404",
                        e.span,
                        format!("`{tname}.from_int(...)` takes exactly one unnamed argument"),
                    );
                    self.loose_args(args);
                    return ERROR;
                }
                self.check_expr(&args[0].value.expr, Want::As(INT, false));
                if !matches!(args[0].value.mode, UseMode::Plain) {
                    self.err(
                        "E0506",
                        args[0].value.mode_span.unwrap_or(args[0].value.expr.span),
                        "unexpected `mut` or `own`",
                    );
                }
                self.calls.insert(
                    e.id,
                    CallInfo {
                        kind: CallKind::FromInt(d),
                        args: vec![ArgSrc::Arg(0)],
                        safe: false,
                    },
                );
                let t = self.types.intern(Ty::Adt(d, Vec::new()));
                self.opt(t)
            }
            _ => {
                self.err(
                    "E0402",
                    name.span,
                    format!("type `{tname}` has no variant or method `{}`", name.name),
                );
                self.loose_args(args);
                ERROR
            }
        }
    }

    fn call_generic(
        &mut self,
        e: &'a Expr,
        callee: &'a Expr,
        base: &'a Expr,
        targs: &'a [TypeArg],
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        if let ExprKind::Name(id) = &base.kind {
            if self.lookup_local(&id.name).is_none() {
                if let Some(Res::Def(d)) = self.lookup_global(&id.name) {
                    if matches!(self.def(d).kind, DefKind::Fn { .. }) {
                        self.res.insert(base.id, Res::Def(d));
                        let ts = self.type_arg_tys(targs);
                        return self.call_def(e, callee, d, Some(ts), args, hint);
                    }
                }
            }
        }
        if let ExprKind::Field { base: b, name } | ExprKind::SafeField { base: b, name } =
            &base.kind
        {
            match self.resolve_static(b) {
                Some(Static::Module(m)) => {
                    if let Some((Res::Def(d), true)) = self.module_member(&m, &name.name, 0) {
                        if matches!(self.def(d).kind, DefKind::Fn { .. }) {
                            self.res.insert(base.id, Res::Def(d));
                            let ts = self.type_arg_tys(targs);
                            return self.call_def(e, callee, d, Some(ts), args, hint);
                        }
                    }
                }
                // `W.m<int>(3)`: a method without `self`.
                Some(st @ Static::Type(..)) => {
                    let ts = self.type_arg_tys(targs);
                    self.method_targs = Some(ts);
                    let t = self.call_static(e, base, st, name, args, hint);
                    self.method_targs = None;
                    return t;
                }
                Some(_) => {}
                None => {
                    let ts = self.type_arg_tys(targs);
                    let safe = matches!(base.kind, ExprKind::SafeField { .. });
                    self.method_targs = Some(ts);
                    let t = self.call_method(e, b, name, args, hint, safe);
                    self.method_targs = None;
                    return t;
                }
            }
        }
        match self.resolve_static(callee) {
            Some(Static::Type(d, Some(ts))) => self.call_type(e, d, Some(ts), args, hint, false),
            Some(Static::BuiltinType(n, ts)) if matches!(n, "List" | "Map" | "Set") => {
                if !args.is_empty() {
                    self.err("E0404", e.span, format!("`{n}<...>()` takes no arguments"));
                    self.loose_args(args);
                }
                let want = if n == "Map" { 2 } else { 1 };
                if ts.len() != want {
                    self.err(
                        "E0418",
                        callee.span,
                        format!("`{n}` takes {want} type argument(s), found {}", ts.len()),
                    );
                    return ERROR;
                }
                let t = match n {
                    "List" => self.types.list(ts[0]),
                    "Set" => {
                        self.require_key(ts[0], callee.span);
                        self.types.intern(Ty::Set(ts[0]))
                    }
                    _ => {
                        self.require_key(ts[0], callee.span);
                        self.types.intern(Ty::Map(ts[0], ts[1]))
                    }
                };
                self.calls.insert(
                    e.id,
                    CallInfo {
                        kind: CallKind::CollectionNew,
                        args: Vec::new(),
                        safe: false,
                    },
                );
                t
            }
            Some(Static::Error) => {
                self.loose_args(args);
                ERROR
            }
            Some(_) => {
                self.err("E0407", callee.span, "this cannot be called");
                self.loose_args(args);
                ERROR
            }
            None => {
                let t = self.check_expr(callee, Want::Hint(None));
                self.call_value(e, t, args, hint)
            }
        }
    }

    // ------------------------------------------------------------ values and methods

    fn call_value(&mut self, e: &'a Expr, t: TyId, args: &'a [Arg], hint: Option<TyId>) -> TyId {
        match self.ty(t) {
            Ty::Error => {
                self.loose_args(args);
                ERROR
            }
            Ty::Fn(ps, r) => {
                if self.where_call_err(e.span) {
                    self.loose_args(args);
                    return ERROR;
                }
                let mut c = Callee::new("this function", r);
                for (i, (m, pt)) in ps.iter().enumerate() {
                    c.params.push(PSpec {
                        name: format!("#{i}"),
                        id: NO_DEFAULT,
                        mode: *m,
                        ty: *pt,
                        default: false,
                        cond: None,
                    });
                }
                c.positional_only = true;
                self.call_with(e, c, args, hint, CallKind::Value, false)
            }
            Ty::CFn(ps, r) => {
                if self.where_call_err(e.span) {
                    self.loose_args(args);
                    return ERROR;
                }
                self.need_unsafe(e.span, "calling an `extern fc` pointer");
                let mut c = Callee::new("this C function", r);
                for (i, pt) in ps.iter().enumerate() {
                    c.params.push(PSpec {
                        name: format!("#{i}"),
                        id: NO_DEFAULT,
                        mode: Mode::Read,
                        ty: *pt,
                        default: false,
                        cond: None,
                    });
                }
                c.positional_only = true;
                self.call_with(e, c, args, hint, CallKind::Value, false)
            }
            Ty::Opt(_) => {
                self.err_help(
                    "E0409",
                    e.span,
                    format!("this function has type {} and may be `none`", self.tn(t)),
                    "use `else` or check `!= none` first",
                );
                self.loose_args(args);
                ERROR
            }
            _ => {
                self.err(
                    "E0407",
                    e.span,
                    format!("a value of type {} cannot be called", self.tn(t)),
                );
                self.loose_args(args);
                ERROR
            }
        }
    }

    fn call_method(
        &mut self,
        e: &'a Expr,
        base: &'a Expr,
        name: &'a Ident,
        args: &'a [Arg],
        hint: Option<TyId>,
        safe: bool,
    ) -> TyId {
        self.allow_seq = true;
        let targs = self.method_targs.take();
        let rt = self.check_expr(base, Want::Hint(None));
        self.method_targs = targs;
        let recv = match self.ty(rt) {
            Ty::Error => {
                self.loose_args(args);
                return ERROR;
            }
            Ty::Never => {
                self.loose_args(args);
                return NEVER;
            }
            Ty::Opt(inner) if safe => inner,
            _ if safe => {
                self.err_help(
                    "E0401",
                    base.span,
                    format!("`?.` needs an optional value, found {}", self.tn(rt)),
                    "use `.` on a value that cannot be `none`",
                );
                self.loose_args(args);
                return ERROR;
            }
            Ty::Opt(_) => {
                let s = self.snip(base.span);
                self.err_help(
                    "E0409",
                    base.span,
                    format!("`{s}` may be `none`"),
                    "use `?.`, `else`, or check `!= none` first",
                );
                self.loose_args(args);
                return ERROR;
            }
            Ty::Res(..) => {
                let s = self.snip(base.span);
                self.err_help(
                    "E0401",
                    base.span,
                    format!("`{s}` has type {} and may be an error", self.tn(rt)),
                    "handle the error with `try` or `else` first",
                );
                self.loose_args(args);
                return ERROR;
            }
            _ => rt,
        };
        if let (Ty::Adt(d, of), "add" | "sub") = (self.ty(recv), name.name.as_str()) {
            if self.is_lib(d) && self.def(d).name == "Atomic" && of.first() == Some(&BOOL) {
                let what = format!("{} has no method `{}`", self.tn(recv), name.name);
                self.err_help("E0403", name.span, what, "only integers are added up");
                self.loose_args(args);
                return ERROR;
            }
        }
        let t = self.method_on(e, base, recv, name, args, hint, safe, false);
        if safe && self.lend.lend_calls.contains_key(&e.id) {
            // With no receiver there would be nothing to lend.
            let name = &name.name;
            self.err_help(
                "E0422",
                e.span,
                format!("`?.` cannot call `{name}`, which lends its result (§18.1)"),
                format!("handle the absent case first: `if x != none {{ x.{name}(…) }}`, `match` or `else`"),
            );
            return ERROR;
        }
        if safe && !self.is_err(t) {
            match self.ty(t) {
                Ty::Opt(_) | Ty::Void | Ty::Never => t,
                _ => self.opt(t),
            }
        } else {
            t
        }
    }

    /// Whether `x.drop()` on a `recv` refers to the `drop` of `Drop` (E0730).
    fn calls_drop(&self, recv: TyId) -> bool {
        let Some(wk) = self.wk else { return false };
        match self.ty(recv) {
            // In a default method, `Self` is whatever extends `Drop`.
            Ty::Adt(..) | Ty::Iface(..) | Ty::Param(_) | Ty::SelfTy => {
                self.implements(recv, wk.drop)
            }
            // Anything transparent has already been looked through.
            Ty::Shared(a) | Ty::Lend(a, _) => self.calls_drop(a),
            // The library declaration of a type with its own syntax.
            Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size => {
                let decl = self.types.decl_of(recv);
                decl.and_then(|(d, _)| self.type_info.get(&d))
                    .is_some_and(|ti| ti.impls.contains(&wk.drop))
            }
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Bool
            | Ty::Char
            | Ty::F32
            | Ty::F64
            | Ty::Int(_)
            | Ty::Range(_)
            | Ty::Seq(..)
            | Ty::Tuple(_)
            | Ty::Fn(..)
            | Ty::Opt(_)
            | Ty::Res(..)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Array(..)
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => false,
        }
    }

    /// If `e` is a place inside a `shared` value, returns that value (`cfg` for
    /// `cfg.port`, `cfg?.port`, `cfg.hosts[0].name`). The `shared` variable itself can
    /// be reassigned, but its contents are read-only.
    pub fn shared_part<'e>(&self, e: &'e Expr) -> Option<&'e Expr> {
        match &e.kind {
            ExprKind::Field { base, .. }
            | ExprKind::SafeField { base, .. }
            | ExprKind::Index { base, .. } => match self.opened.contains(&e.id) {
                true => Some(base),
                false => self.shared_part(base),
            },
            // A name, or a value created here; nobody else owns that. For a call that lends,
            // this was checked where its receiver got borrowed.
            _ => None,
        }
    }

    /// E0502: modifying the contents of a `shared` value (spec §20.2).
    pub fn shared_ro_err(&mut self, span: Span, s: &Expr, what: &str) {
        let n = self.snip(s.span);
        self.err_help(
            "E0502",
            span,
            format!("{what}: `{n}` is `shared`, and its contents are read-only"),
            "to change shared contents, share a `Cell`: `shared Cell(value)`, then `.edit()` or `.set(...)`",
        );
    }

    /// An `own self` method can't take the contents of a `shared` value. `opened` means
    /// that the receiver is what's inside the `shared` value `base`.
    fn own_recv_shared(&mut self, base: &'a Expr, mname: &str, opened: bool) {
        let s = if opened {
            Some(base)
        } else {
            self.shared_part(base)
        };
        if let Some(s) = s {
            self.shared_ro_err(base.span, s, &format!("`{mname}` takes its receiver"));
        }
    }

    /// A `mut self` method needs a mutable place. `opened` means that the receiver is what's
    /// inside the `shared` value `base`, including when it's reached through `base?.`.
    pub fn mut_recv_check(&mut self, base: &'a Expr, mname: &str, opened: bool) {
        if opened {
            self.shared_ro_err(base.span, base, &format!("`{mname}` changes its receiver"));
            return;
        }
        if let Some(s) = self.shared_part(base) {
            let s: &'a Expr = s;
            self.shared_ro_err(
                base.span,
                s,
                &format!("`{mname}` changes `{}`", self.snip(base.span)),
            );
            return;
        }
        if !self.is_mut_place(base) {
            let s = self.snip(base.span);
            if self.fixed_err("E0503", base, &format!("`{mname}` cannot change `{s}`")) {
                return;
            }
            let help = match &base.kind {
                ExprKind::Name(_)
                | ExprKind::Field { .. }
                | ExprKind::Index { .. }
                | ExprKind::SelfValue => "declare the variable with `var`".to_string(),
                _ => "store the value in a `var` first".to_string(),
            };
            self.err_help(
                "E0503",
                base.span,
                format!("`{mname}` changes `{s}`, which is not mutable"),
                help,
            );
            return;
        }
        self.mut_borrow_check(base, true);
    }

    /// `loop x in mut xs` and `loop x in own xs` need a mutable
    /// place (spec §18.3).
    pub fn loop_mut_check(&mut self, iter: &'a Expr, mode: UseMode) {
        if self.is_mut_place(iter) {
            if mode != UseMode::Own {
                self.mut_borrow_check(iter, true);
            } else if let Some(h) = self.held(iter, true) {
                self.held_err(iter, h, "take the elements of");
            }
            return;
        }
        if let Some(s) = self.shared_part(iter) {
            let w = if mode == UseMode::Own { "own" } else { "mut" };
            self.shared_ro_err(
                iter.span,
                s,
                &format!("cannot loop with `{w}` over `{}`", self.snip(iter.span)),
            );
            return;
        }
        // Nobody gets to see that a `fix` is empty after the loop.
        if mode == UseMode::Own
            && matches!(iter.kind, ExprKind::Name(_))
            && matches!(self.res.get(&iter.id), Some(Res::Local(_)))
        {
            self.lend.moved_loops.insert(iter.id);
            return;
        }
        let w = if mode == UseMode::Own { "own" } else { "mut" };
        let s = self.snip(iter.span);
        if self.fixed_err("E0511", iter, &format!("cannot loop with `{w}` over `{s}`")) {
            return;
        }
        let help = match &iter.kind {
            ExprKind::Name(_) => format!("declare `{s}` with `var`"),
            ExprKind::Field { .. } | ExprKind::Index { .. } | ExprKind::SelfValue => {
                "declare the variable with `var`".to_string()
            }
            _ => "store the value in a `var` first".to_string(),
        };
        self.err_help(
            "E0511",
            iter.span,
            format!("cannot loop with `{w}` over `{s}`, which is not mutable"),
            help,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn method_on(
        &mut self,
        e: &'a Expr,
        base: &'a Expr,
        recv: TyId,
        name: &'a Ident,
        args: &'a [Arg],
        hint: Option<TyId>,
        safe: bool,
        opened: bool,
    ) -> TyId {
        // A method that `select` calls. It belongs to the library and isn't visible to
        // programs (see `select_expr` in the parser).
        let hidden = name.name.strip_prefix('$');
        let mname = hidden.unwrap_or(name.name.as_str());
        let mut recv = recv;
        // Whether `recv` is the contents of a `shared` value. For method calls a `shared`
        // is only ever opened here, and this decides what may be modified.
        let mut opened = opened;
        let targs_given = self.method_targs.take();
        // A `shared T` reads through to `T` (spec §20.2). `weak` and `clone` belong to the
        // `shared` value itself.
        while let Ty::Shared(inner) = self.ty(recv) {
            if matches!(mname, "weak" | "clone") {
                break;
            }
            recv = inner;
            opened = true;
        }
        if mname == "drop" && self.calls_drop(recv) {
            let s = self.snip(base.span);
            self.err_help(
                "E0730",
                name.span,
                "`drop` runs by itself when the owner goes out of scope; it cannot be called directly",
                format!("to destroy the value now, write `mem.drop(own {s})`"),
            );
        }
        // Built-in type whose methods are declared in `lib/`.
        let recv_decl = match self.ty(recv) {
            Ty::Adt(..) => None,
            _ if self.lib_method(recv, mname).is_some() => None,
            _ => self.types.decl_of(recv).filter(|(d, _)| {
                self.type_info
                    .get(d)
                    .is_some_and(|ti| ti.methods.contains_key(mname))
            }),
        };
        let what = recv_decl.map_or_else(|| self.ty(recv), |(d, a)| Ty::Adt(d, a));
        if hidden.is_some() && !matches!(what, Ty::Adt(..)) {
            return self.not_to_wait_for(recv, base, args);
        }
        match what {
            Ty::Adt(d, targs) if self.refined_base(d).is_none() => {
                let m = self
                    .type_info
                    .get(&d)
                    .and_then(|ti| ti.methods.get(mname).copied())
                    .filter(|&m| hidden.is_none() || self.is_lib(m));
                if let Some(m) = m {
                    if hidden.is_none() {
                        self.private_method(d, m, name);
                    }
                    self.may_copy_self(mname, recv, name.span);
                    let sig = self.fn_sigs[&m].clone();
                    let tname = self.def(d).name.clone();
                    let Some(smode) = sig.self_mode else {
                        self.err_help(
                            "E0402",
                            name.span,
                            format!("`{tname}.{mname}` does not take `self`"),
                            format!("call it on the type: `{tname}.{mname}(...)`"),
                        );
                        self.loose_args(args);
                        return ERROR;
                    };
                    if self.where_call_err(e.span) {
                        self.loose_args(args);
                        return ERROR;
                    }
                    // The annotation only counts inside the library.
                    let clones = self.fn_decl(m).annotations.iter().any(|a| a.is("clones"));
                    if clones && self.is_lib(m) {
                        for &t in &targs {
                            self.need_clone(name.span, mname, t);
                        }
                    }
                    if smode == Mode::Mut {
                        self.recv_of = Some(m);
                        self.mut_recv_check(base, mname, opened);
                        self.recv_of = None;
                    } else if smode == Mode::Own {
                        self.own_recv_shared(base, mname, opened);
                    }
                    if smode != Mode::Read {
                        self.recv_modes.insert(e.id, smode);
                    }
                    let mut c = self.callee_from_sig(m, &sig, mname.to_string());
                    c.sub = self.adt_subst(d, &targs);
                    // Inherited from an interface.
                    if let DefKind::IfaceMethod { owner, .. } = self.def(m).kind {
                        c.sub.extend(self.iface_subst(recv, owner));
                    }
                    c.self_ty = Some(recv);
                    if !self.apply_explicit(&mut c, targs_given, e.span) {
                        self.loose_args(args);
                        return ERROR;
                    }
                    self.lends_any = hidden == Some("lend");
                    let t = self.call_with(e, c, args, hint, CallKind::Method(m), safe);
                    self.lends_any = false;
                    return t;
                }
                if hidden.is_some() {
                    return self.not_to_wait_for(recv, base, args);
                }
                let ret = match mname {
                    "to_str" => Some(BSig::new(vec![], STR)),
                    "clone" if self.auto_clone_ok(recv) => Some(BSig::new(vec![], recv)),
                    "eq" if self.auto_eq(recv) => Some(BSig::new(vec![rd("other", recv)], BOOL)),
                    "to_int" if self.is_dataless_choice(d) => Some(BSig::new(vec![], INT)),
                    "hash" if self.is_key_type(recv) => self.hash_sig(),
                    _ => None,
                };
                if let Some(sig) = ret {
                    if self.where_call_err(e.span) {
                        self.loose_args(args);
                        return ERROR;
                    }
                    let c = self.callee_from_bsig(mname, sig);
                    return self.call_with(
                        e,
                        c,
                        args,
                        hint,
                        CallKind::Dyn(mname.to_string()),
                        safe,
                    );
                }
                if self.no_clone(recv, name) {
                } else if matches!(mname, "try_send" | "try_recv") && self.is_lib(d) {
                    self.err_help(
                        "E0403",
                        name.span,
                        format!("{} has no method `{mname}`", self.tn(recv)),
                        "a `select` with `else` does it without waiting (§29.1)",
                    );
                } else {
                    self.err(
                        "E0403",
                        name.span,
                        format!("{} has no method `{mname}`", self.tn(recv)),
                    );
                }
                self.loose_args(args);
                return ERROR;
            }
            Ty::Adt(..) => {
                // A refined record or choice has those methods of its base that
                // don't modify `self`.
                let b = self.full_decay(recv);
                let m = match self.ty(b) {
                    Ty::Adt(bd, _) => self
                        .type_info
                        .get(&bd)
                        .and_then(|ti| ti.methods.get(mname).copied()),
                    _ => None,
                };
                if let Some(m) = m {
                    // `drop` gets rejected like on the base (E0730).
                    if self.fn_sigs[&m].self_mode == Some(Mode::Mut) && mname != "drop" {
                        let [t, bt] = self.tn2(recv, b);
                        self.err_help(
                            "E0401",
                            base.span,
                            format!("`{mname}` borrows `self` `mut`, and a `mut` borrow does not convert {t} to {bt}"),
                            format!("use a variable of type {bt}"),
                        );
                        self.loose_args(args);
                        return ERROR;
                    }
                    self.method_targs = targs_given;
                    return self.method_on(e, base, b, name, args, hint, safe, opened);
                }
                recv = self.decay(recv)
            }
            Ty::Iface(d, _) => {
                if let Some((m, owner)) = self.iface_method(d, mname) {
                    let sub = self.iface_subst(recv, owner);
                    self.method_targs = targs_given;
                    return self
                        .dyn_iface_call(e, base, recv, m, sub, name, args, hint, safe, opened);
                }
                self.err(
                    "E0403",
                    name.span,
                    format!("{} has no method `{mname}`", self.tn(recv)),
                );
                self.loose_args(args);
                return ERROR;
            }
            Ty::Param(p) => {
                let bs = self.param_bounds.get(&p).cloned().unwrap_or_default();
                for b in bs {
                    if let Some((m, owner)) = self.iface_method(b, mname) {
                        self.method_targs = targs_given;
                        let sub = self.iface_subst(recv, owner);
                        return self
                            .dyn_iface_call(e, base, recv, m, sub, name, args, hint, safe, opened);
                    }
                }
                let pname = self.tn(recv);
                self.err_help(
                    "E0403",
                    name.span,
                    format!("`{pname}` has no method `{mname}`"),
                    format!("add a bound that declares it, such as `{pname}: Display`"),
                );
                self.loose_args(args);
                return ERROR;
            }
            Ty::SelfTy => {
                if let Some(d) = self.cx.iface {
                    if let Some((m, owner)) = self.iface_method(d, mname) {
                        self.method_targs = targs_given;
                        let sub = self.iface_subst(recv, owner);
                        return self
                            .dyn_iface_call(e, base, recv, m, sub, name, args, hint, safe, opened);
                    }
                }
                self.err(
                    "E0403",
                    name.span,
                    format!("`Self` has no method `{mname}`"),
                );
                self.loose_args(args);
                return ERROR;
            }
            _ => {}
        }
        match self.builtin_method(recv, mname) {
            Some(_) if targs_given.is_some() => {
                self.err(
                    "E0418",
                    name.span,
                    format!("`{mname}` takes no type arguments"),
                );
                self.loose_args(args);
                ERROR
            }
            Some(sig) => {
                if self.cx.in_where && sig.mut_self {
                    self.err("E0421", e.span, WHERE_MSG);
                    self.loose_args(args);
                    return ERROR;
                }
                if sig.mut_self {
                    self.mut_recv_check(base, mname, opened);
                    self.recv_modes.insert(e.id, Mode::Mut);
                }
                // These access the array in place, through a slice.
                if matches!(self.ty(recv), Ty::Array(..)) && matches!(mname, "view" | "contains") {
                    self.packed_view_check(base);
                }
                self.builtin_req(name.span, recv, mname);
                let c = self.callee_from_bsig(mname, sig);
                self.call_with(e, c, args, hint, CallKind::Dyn(mname.to_string()), safe)
            }
            None => {
                if self.no_clone(recv, name) {
                } else if self.has_field_named(recv, mname) {
                    self.err_help(
                        "E0403",
                        name.span,
                        format!("`{mname}` is a field of {}, not a method", self.tn(recv)),
                        format!("remove the parentheses: `.{mname}`"),
                    );
                } else {
                    self.err(
                        "E0403",
                        name.span,
                        format!("{} has no method `{mname}`", self.tn(recv)),
                    );
                }
                self.loose_args(args);
                ERROR
            }
        }
    }

    fn has_field_named(&self, t: TyId, name: &str) -> bool {
        match self.ty(t) {
            Ty::Adt(d, _) => {
                matches!(self.type_info.get(&d).map(|ti| &ti.shape), Some(Shape::Record(fs)) if fs.iter().any(|f| f.name == name))
            }
            _ => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn dyn_iface_call(
        &mut self,
        e: &'a Expr,
        base: &'a Expr,
        recv: TyId,
        m: DefId,
        sub: HashMap<NodeId, TyId>,
        name: &'a Ident,
        args: &'a [Arg],
        hint: Option<TyId>,
        safe: bool,
        opened: bool,
    ) -> TyId {
        let targs = self.method_targs.take();
        let sig = self.fn_sigs[&m].clone();
        let mname = name.name.clone();
        let Some(smode) = sig.self_mode else {
            self.err(
                "E0402",
                name.span,
                format!("`{mname}` does not take `self`"),
            );
            self.loose_args(args);
            return ERROR;
        };
        if self.where_call_err(e.span) {
            self.loose_args(args);
            return ERROR;
        }
        if smode == Mode::Mut {
            self.mut_recv_check(base, &mname, opened);
        } else if smode == Mode::Own {
            self.own_recv_shared(base, &mname, opened);
        }
        if smode != Mode::Read {
            self.recv_modes.insert(e.id, smode);
        }
        if self.fn_decl(m).qual == FnQual::Unsafe {
            self.need_unsafe(e.span, &format!("calling the `unsafe fc` `{mname}`"));
        }
        let mut c = self.callee_from_sig(m, &sig, mname.clone());
        c.sub = sub;
        if !self.apply_explicit(&mut c, targs, e.span) {
            self.loose_args(args);
            return ERROR;
        }
        c.self_ty = Some(recv);
        self.call_with(e, c, args, hint, CallKind::Dyn(mname), safe)
    }

    // ------------------------------------------------------------ built-in functions

    fn call_std(
        &mut self,
        e: &'a Expr,
        b: &'static str,
        args: &'a [Arg],
        hint: Option<TyId>,
    ) -> TyId {
        if self.where_call_err(e.span) {
            self.loose_args(args);
            return ERROR;
        }
        if b == "test.expect_fail" {
            if args.len() != 1 || args[0].name.is_some() {
                self.err(
                    "E0404",
                    e.span,
                    "`test.expect_fail` takes exactly one unnamed argument",
                );
                self.loose_args(args);
                return ERROR;
            }
            let t = self.check_expr(&args[0].value.expr, Want::Hint(None));
            self.arg_mode(Mode::Read, &args[0].value, false);
            return match self.ty(t) {
                Ty::Res(_, er) => {
                    self.calls.insert(
                        e.id,
                        CallInfo {
                            kind: CallKind::BuiltinFn(b),
                            args: vec![ArgSrc::Arg(0)],
                            safe: false,
                        },
                    );
                    er
                }
                Ty::Error | Ty::Never => ERROR,
                _ => {
                    self.err(
                        "E0401",
                        args[0].value.expr.span,
                        format!("`test.expect_fail` needs a value that may be an error (`T!`), found {}", self.tn(t)),
                    );
                    ERROR
                }
            };
        }
        match self.std_fn_sig(b) {
            Some(sig) => {
                let c = self.callee_from_bsig(b, sig);
                self.call_with(e, c, args, hint, CallKind::BuiltinFn(b), false)
            }
            None => {
                self.err("E0407", e.span, format!("`{b}` is not a function"));
                self.loose_args(args);
                ERROR
            }
        }
    }

    /// `print`, `eprint`, `panic`, `assert`, `assert_eq` (spec §14).
    fn call_builtin(&mut self, e: &'a Expr, b: &'static str, args: &'a [Arg]) -> TyId {
        if self.where_call_err(e.span) {
            self.loose_args(args);
            return ERROR;
        }
        match b {
            "print" | "eprint" => {
                if args.len() != 1 || args[0].name.is_some() {
                    self.err(
                        "E0404",
                        e.span,
                        format!("`{b}` takes exactly one unnamed argument"),
                    );
                    self.loose_args(args);
                    return ERROR;
                }
                let a = &args[0].value;
                let t = self.check_expr(&a.expr, Want::Hint(None));
                self.arg_mode(Mode::Read, a, false);
                self.require_display(t, &a.expr);
                self.calls.insert(
                    e.id,
                    CallInfo {
                        kind: CallKind::BuiltinFn(b),
                        args: vec![ArgSrc::Arg(0)],
                        safe: false,
                    },
                );
                VOID
            }
            "assert_eq" => {
                if args.len() != 2 || args.iter().any(|a| a.name.is_some()) {
                    self.err(
                        "E0404",
                        e.span,
                        "`assert_eq` takes exactly two unnamed arguments",
                    );
                    self.loose_args(args);
                    return ERROR;
                }
                let at = self.check_expr(&args[0].value.expr, Want::Hint(None));
                let bt = self.check_expr(&args[1].value.expr, Want::Hint(Some(at)));
                self.arg_mode(Mode::Read, &args[0].value, false);
                self.arg_mode(Mode::Read, &args[1].value, false);
                if !self.is_err(at) && !self.is_err(bt) && !self.is_never(at) && !self.is_never(bt)
                {
                    let (da, db) = (self.decay(at), self.decay(bt));
                    let same =
                        da == db || self.can_coerce(bt, at, true) || self.can_coerce(at, bt, true);
                    if !same {
                        self.err(
                            "E0401",
                            e.span,
                            format!(
                                "`assert_eq` needs two values of the same type, found {} and {}",
                                self.tn(at),
                                self.tn(bt)
                            ),
                        );
                    } else {
                        let wide = if matches!(self.ty(at), Ty::Opt(_)) {
                            at
                        } else {
                            bt
                        };
                        self.may_copy_self("eq", wide, e.span);
                        self.may_copy_self("to_str", wide, e.span);
                        if !self.auto_eq(wide) {
                            self.err(
                                "E0417",
                                e.span,
                                format!(
                                    "`assert_eq` needs values that implement `Eq`; {} does not",
                                    self.tn(wide)
                                ),
                            );
                        } else if !self.display_ok(wide)
                            || matches!(self.ty(self.decay(wide)), Ty::Bytes)
                        {
                            self.err(
                                "E0417",
                                e.span,
                                format!("`assert_eq` needs values that implement `Display`; {} does not", self.tn(wide)),
                            );
                        }
                    }
                }
                self.calls.insert(
                    e.id,
                    CallInfo {
                        kind: CallKind::BuiltinFn(b),
                        args: vec![ArgSrc::Arg(0), ArgSrc::Arg(1)],
                        safe: false,
                    },
                );
                VOID
            }
            _ => {
                let sig = if b == "panic" {
                    BSig::new(vec![rd("msg", STR)], NEVER)
                } else {
                    let mut msg = rd("msg", STR);
                    msg.default = true;
                    BSig::new(vec![rd("cond", BOOL), msg], VOID)
                };
                let mut c = self.callee_from_bsig(b, sig);
                c.positional_only = true;
                self.call_with(e, c, args, None, CallKind::BuiltinFn(b), false)
            }
        }
    }

    /// `print(x)`: `x` must implement `Display`. A `T?` prints its value or
    /// `none` (spec §14).
    fn require_display(&mut self, t: TyId, x: &'a Expr) {
        if self.is_err(t) || self.is_never(t) {
            return;
        }
        match self.ty(t) {
            Ty::Opt(inner) => self.require_display(inner, x),
            Ty::Res(..) => {
                let s = self.snip(x.span);
                self.err_help(
                    "E0401",
                    x.span,
                    format!("`{s}` has type {} and may be an error", self.tn(t)),
                    "handle the error with `try` or `else` first",
                );
            }
            _ => {
                self.may_copy_self("to_str", t, x.span);
                let d = self.decay(t);
                if matches!(self.ty(d), Ty::Bytes) || !self.display_ok(t) {
                    self.err(
                        "E0417",
                        x.span,
                        format!("{} does not implement `Display`", self.tn(t)),
                    );
                }
            }
        }
    }

    // ------------------------------------------------------------ arguments

    /// Matches arguments to parameters. Returns `None` once E0404 has been reported.
    fn bind_args(
        &mut self,
        e: &Expr,
        c: &Callee<'a>,
        args: &'a [Arg],
    ) -> Option<Vec<Option<usize>>> {
        let n = c.params.len();
        let mut slots: Vec<Option<usize>> = vec![None; n];
        let mut ok = true;
        let positional = args.iter().filter(|a| a.name.is_none()).count();
        let mut next = 0;
        let mut seen_named = false;
        let what = if c.ctor { "field" } else { "parameter" };
        for (ai, a) in args.iter().enumerate() {
            match &a.name {
                None => {
                    if c.named_only {
                        let hint = c
                            .params
                            .get(next)
                            .map(|p| p.name.clone())
                            .unwrap_or_else(|| "name".into());
                        self.err_help(
                            "E0404",
                            a.span,
                            format!("the fields of `{}` must be named", c.name),
                            format!("write `{hint}: {}`", self.snip(a.value.expr.span)),
                        );
                        ok = false;
                        next += 1;
                        continue;
                    }
                    if seen_named {
                        self.err(
                            "E0404",
                            a.span,
                            "unnamed arguments must come before named ones",
                        );
                        ok = false;
                        continue;
                    }
                    if next >= n {
                        self.err(
                            "E0404",
                            a.span,
                            format!(
                                "`{}` takes {} argument(s), found {}",
                                c.name,
                                n,
                                positional.max(args.len())
                            ),
                        );
                        ok = false;
                        break;
                    }
                    slots[next] = Some(ai);
                    next += 1;
                }
                Some(id) => {
                    seen_named = true;
                    if c.positional_only {
                        self.err(
                            "E0404",
                            id.span,
                            format!("the arguments of `{}` cannot be named", c.name),
                        );
                        ok = false;
                        continue;
                    }
                    match c.params.iter().position(|p| p.name == id.name) {
                        None => {
                            self.err(
                                "E0404",
                                id.span,
                                format!("`{}` has no {what} `{}`", c.name, id.name),
                            );
                            ok = false;
                        }
                        Some(i) if slots[i].is_some() => {
                            self.err(
                                "E0404",
                                id.span,
                                format!("{what} `{}` is given twice", id.name),
                            );
                            ok = false;
                        }
                        Some(i) => slots[i] = Some(ai),
                    }
                }
            }
        }
        if ok {
            let missing: Vec<String> = c
                .params
                .iter()
                .zip(&slots)
                .filter(|(p, s)| s.is_none() && !p.default)
                .map(|(p, _)| p.name.clone())
                .collect();
            if !missing.is_empty() {
                if c.positional_only {
                    self.err(
                        "E0404",
                        e.span,
                        format!("`{}` takes {} argument(s), found {}", c.name, n, args.len()),
                    );
                } else {
                    let list = missing
                        .iter()
                        .map(|m| format!("`{m}`"))
                        .collect::<Vec<_>>()
                        .join(", ");
                    let s = if missing.len() > 1 { "s" } else { "" };
                    self.err(
                        "E0404",
                        e.span,
                        format!("missing {what}{s} {list} in the call to `{}`", c.name),
                    );
                }
                ok = false;
            }
        }
        ok.then_some(slots)
    }

    /// Records `out.put("{a} and {b}")` if `out` is a `fmt.Format`, and likewise
    /// `add` on a `StrBuilder`.
    fn format_put(&mut self, e: &Expr, name: &str, args: &[Arg]) {
        let (ExprKind::Call { callee, .. }, "put" | "add", [arg]) = (&e.kind, name, args) else {
            return;
        };
        let Some(base) = callee.called_base() else {
            return;
        };
        let parts = match &arg.value.expr.kind {
            ExprKind::Str(ps) => ps.iter(),
            _ => return,
        };
        if !parts
            .into_iter()
            .any(|p| matches!(p, StrPart::Interp { .. }))
        {
            return;
        }
        let find = |module: &str, name: &str| {
            work(1 + self.mods.len() / 4, &limits::CODE);
            let m = self.mods.iter().position(|m| m.lib_named(module))?;
            self.mod_defs[m].get(name).copied()
        };
        let t = self.expr_ty.get(&base.id).copied().unwrap_or(ERROR);
        let t = self.decay(t);
        let takes = if name == "put" {
            find("core.fmt", "Format").is_some_and(|f| self.implements(t, f))
        } else {
            let of = |d| matches!(self.types.get(t), Ty::Adt(x, _) if *x == d);
            find("std.text", "StrBuilder").is_some_and(of)
        };
        if takes {
            self.lend.format_puts.insert(arg.value.expr.id);
        }
    }

    /// Binds and checks the arguments of a call, infers its generic parameters and
    /// records it. Returns the result type.
    fn call_with(
        &mut self,
        e: &'a Expr,
        mut c: Callee<'a>,
        args: &'a [Arg],
        hint: Option<TyId>,
        kind: CallKind,
        safe: bool,
    ) -> TyId {
        if let CallKind::Fn(d) | CallKind::Method(d) = &kind {
            let f = self.fn_decl(*d);
            if f.qual == FnQual::Unsafe {
                self.need_unsafe(e.span, &format!("calling the `unsafe fc` `{}`", c.name));
            } else if f.is_extern && f.body.is_none() {
                self.need_unsafe(e.span, &format!("calling the C function `{}`", c.name));
            }
        }
        let Some(slots) = self.bind_args(e, &c, args) else {
            self.loose_args(args);
            return ERROR;
        };
        self.format_put(e, &c.name, args);
        let vars: Vec<NodeId> = c
            .generics
            .iter()
            .map(|g| g.0)
            .filter(|g| !c.sub.contains_key(g))
            .collect();
        let saved = self.infer_vars.len();
        self.infer_vars.extend(vars.iter().copied());
        if let Some(h) = hint {
            if !vars.is_empty() && !self.is_err(h) {
                let r = self.types.subst(c.ret, &HashMap::new(), c.self_ty);
                let r = self.strip_lend(r);
                self.unify(r, h, &vars, &mut c.sub);
            }
        }
        work(c.params.len() * (2 + vars.len() / 4), &limits::CODE);
        let mut order: Vec<usize> = (0..c.params.len()).collect();
        order.sort_by_key(|&i| {
            slots[i].is_some_and(|a| matches!(args[a].value.expr.kind, ExprKind::Closure { .. }))
        });
        let mut consts: HashMap<NodeId, CVal> = HashMap::new();
        // Set if an argument had an error, which can leave type variables open.
        let mut said = false;
        for i in order {
            let Some(ai) = slots[i] else { continue };
            let arg = &args[ai];
            let x = &arg.value.expr;
            let is_closure = matches!(x.kind, ExprKind::Closure { .. });
            if c.params[i].mode != Mode::Own {
                self.lent_args.insert(x.id);
            }
            if is_closure && self.cx.in_where {
                self.err("E0421", x.span, WHERE_MSG);
                continue;
            }
            if arg.value.mode == UseMode::Mut && matches!(x.kind, ExprKind::Index { .. }) {
                self.mut_view = Some(x.id);
            }
            let expected = self.types.subst(c.params[i].ty, &c.sub, c.self_ty);
            let unbound: Vec<NodeId> = vars
                .iter()
                .copied()
                .filter(|v| !c.sub.contains_key(v))
                .collect();
            if !unbound.is_empty() && self.types.mentions_param(expected, &unbound) {
                self.allow_seq = matches!(self.ty(expected), Ty::Seq(..));
                let array_lit = matches!(self.ty(expected), Ty::Array(..))
                    && matches!(x.kind, ExprKind::List(_) | ExprKind::RepeatList { .. });
                let h = if is_closure || array_lit {
                    Some(expected)
                } else {
                    None
                };
                let t = self.check_expr(x, Want::Hint(h));
                let of = match self.ty(t) {
                    Ty::Fn(_, r) => r,
                    _ => t,
                };
                said |= self.is_err(of);
                self.unify(expected, t, &unbound, &mut c.sub);
                let exp2 = self.types.subst(c.params[i].ty, &c.sub, c.self_ty);
                let still: Vec<NodeId> = vars
                    .iter()
                    .copied()
                    .filter(|v| !c.sub.contains_key(v))
                    .collect();
                if !self.is_never(t) && !self.types.mentions_param(exp2, &still) {
                    let to = self.coerce_at(x, t, exp2, true);
                    if to != t && !self.is_err(to) {
                        self.raw_tys.insert(x.id, t);
                        self.expr_ty.insert(x.id, to);
                    }
                }
            } else {
                self.check_expr(x, Want::As(expected, true));
            }
            let mode = c.params[i].mode;
            self.arg_mode(mode, &arg.value, c.ctor);
            if mode == Mode::Mut && arg.value.mode == UseMode::Mut {
                // Code that accepts any type can only replace the value or ignore it.
                if matches!(self.ty(c.params[i].ty), Ty::Param(_)) {
                    self.self_in_drop(x);
                }
                let want = self.types.subst(c.params[i].ty, &c.sub, c.self_ty);
                self.same_mut_type(x, want);
            }
            self.arg_where(&c, i, x, &mut consts);
            if i >= c.varargs {
                let t = self.types.subst(c.params[i].ty, &c.sub, c.self_ty);
                self.check_vararg(t, x.span);
            }
        }
        if let Some(h) = hint {
            let unbound: Vec<NodeId> = vars
                .iter()
                .copied()
                .filter(|v| !c.sub.contains_key(v))
                .collect();
            if !unbound.is_empty() && !self.is_err(h) {
                let r = self.types.subst(c.ret, &c.sub, c.self_ty);
                let r = self.strip_lend(r);
                self.unify(r, h, &unbound, &mut c.sub);
            }
        }
        for v in &vars {
            if !c.sub.contains_key(v) {
                let vn = self
                    .types
                    .param_names
                    .get(v)
                    .cloned()
                    .unwrap_or_else(|| "T".into());
                if !said {
                    self.err_help(
                        "E0405",
                        e.span,
                        format!("cannot infer the type `{vn}` in this call to `{}`", c.name),
                        "give the result a type, such as `fix x: [int] = ...`",
                    );
                }
                c.sub.insert(*v, ERROR);
            }
        }
        self.infer_vars.truncate(saved);
        // Generic code can keep, swap or drop what it's given, and doesn't know what a
        // view borrows. The one exception is `map` on a sequence, which passes the value
        // on while its source is still around. For a view type, the values it's
        // constructed from are checked separately (`view_inside`).
        let hands_on = match &kind {
            // But not a `map` declared by an interface, whose body is like any other.
            CallKind::Dyn(m) => m == "map" && c.self_ty.is_none(),
            CallKind::Ctor(d) => self.is_view_def(*d),
            _ => false,
        };
        for (g, bounds) in c.generics.clone() {
            let t = c.sub.get(&g).copied().unwrap_or(ERROR);
            let views = self.has_view(t) && !hands_on;
            if views && bounds.iter().all(|&b| self.implements(t, b)) {
                self.err_help(
                    "E0727",
                    e.span,
                    format!(
                        "{} is a view type: `{}` cannot take it as a type argument",
                        self.tn(t),
                        c.name
                    ),
                    "take the view type itself, or a borrowed interface value",
                );
            }
            self.check_param(g, t, &c.sub, e.span);
        }
        self.lengths_ok(&c, e.span);
        self.record_val_args(e.id, &c.sub);
        self.note_call(&kind, &c.sub, c.self_ty, e.span);
        let mut subs: Vec<(NodeId, TyId)> = c.sub.iter().map(|(k, v)| (*k, *v)).collect();
        subs.sort();
        self.lend.call_subs.insert(e.id, subs);
        if let Some(st) = c.self_ty {
            self.lend.call_self.insert(e.id, st);
        }
        self.lend
            .call_modes
            .insert(e.id, c.params.iter().map(|p| p.mode).collect());
        let srcs = slots
            .iter()
            .zip(&c.params)
            .map(|(s, p)| match s {
                Some(a) => ArgSrc::Arg(*a),
                None => ArgSrc::Default(p.id),
            })
            .collect();
        self.calls.insert(
            e.id,
            CallInfo {
                kind,
                args: srcs,
                safe,
            },
        );
        let r = self.types.subst(c.ret, &c.sub, c.self_ty);
        self.lend_result(e.id, r)
    }

    /// E0433, E0439: with the arguments of this call, a parameter or
    /// the result has an array of negative length, or one of more
    /// than 2^60 elements.
    fn lengths_ok(&mut self, c: &Callee<'a>, span: Span) {
        if !c.generics.iter().any(|(g, _)| self.is_value_param(*g)) {
            return;
        }
        // Inferred values haven't been checked against their type yet.
        for (g, _) in &c.generics {
            let (Some(&pt), Some(&v)) = (self.lend.value_params.get(g), c.sub.get(g)) else {
                continue;
            };
            if matches!(self.ty(v), Ty::Val(_)) && !self.value_fits(v, pt) {
                let name = self.types.param_names.get(g).cloned().unwrap_or_default();
                let (vs, ps) = (self.tn(v), self.tn(pt));
                let msg = format!("`{name}` would be {vs}, which is no {ps}");
                self.err("E0433", span, msg);
                return;
            }
        }
        let ts = c.params.iter().map(|p| p.ty).chain([c.ret]);
        for t in ts.collect::<Vec<_>>() {
            let t = self.types.subst(t, &c.sub, c.self_ty);
            let mut bad = None;
            self.types.walk(t, &mut |x| {
                if let Ty::Array(_, n) = x {
                    let most = i128::from(limits::ARRAY_LEN);
                    if matches!(self.types.get(*n), Ty::Val(CV::Int(v)) if !(0..=most).contains(v))
                    {
                        bad = Some(*n);
                    }
                }
            });
            if let Some(n) = bad {
                self.array_len_ok(n, span);
                return;
            }
        }
    }

    /// Matches a parameter type against an argument type structurally and binds the
    /// type variables `vars`.
    fn unify(&mut self, pat: TyId, act: TyId, vars: &[NodeId], sub: &mut HashMap<NodeId, TyId>) {
        if self.types.contains_error(act) || self.is_never(act) {
            return;
        }
        match (self.ty(pat), self.ty(act)) {
            (Ty::Param(p), _) if vars.contains(&p) => {
                sub.entry(p).or_insert(act);
            }
            (Ty::List(a), Ty::List(b))
            | (Ty::Set(a), Ty::Set(b))
            | (Ty::Range(a), Ty::Range(b))
            | (Ty::Seq(a, _), Ty::Seq(b, _))
            | (Ty::Shared(a), Ty::Shared(b))
            | (Ty::Weak(a), Ty::Weak(b))
            | (Ty::Cell(a), Ty::Cell(b))
            | (Ty::Raw(a), Ty::Raw(b))
            | (Ty::Opt(a), Ty::Opt(b)) => self.unify(a, b, vars, sub),
            (Ty::Array(a, n), Ty::Array(b, m)) => {
                self.unify(a, b, vars, sub);
                self.unify(n, m, vars, sub);
            }
            (Ty::Opt(a), _) => self.unify(a, act, vars, sub),
            (Ty::Map(a, b), Ty::Map(x, y)) | (Ty::Res(a, b), Ty::Res(x, y)) => {
                self.unify(a, x, vars, sub);
                self.unify(b, y, vars, sub);
            }
            (Ty::Res(a, _), _) => self.unify(a, act, vars, sub),
            (Ty::Tuple(xs), Ty::Tuple(ys)) if xs.len() == ys.len() => {
                for (x, y) in xs.into_iter().zip(ys) {
                    self.unify(x, y, vars, sub);
                }
            }
            (Ty::Adt(d1, xs), Ty::Adt(d2, ys)) | (Ty::Iface(d1, xs), Ty::Iface(d2, ys))
                if d1 == d2 && xs.len() == ys.len() =>
            {
                for (x, y) in xs.into_iter().zip(ys) {
                    self.unify(x, y, vars, sub);
                }
            }
            (Ty::CFn(ps, r), Ty::CFn(qs, s)) if ps.len() == qs.len() => {
                for (x, y) in ps.into_iter().zip(qs) {
                    self.unify(x, y, vars, sub);
                }
                self.unify(r, s, vars, sub);
            }
            (Ty::Fn(ps, r), Ty::Fn(qs, s)) if ps.len() == qs.len() => {
                for ((_, x), (_, y)) in ps.into_iter().zip(qs) {
                    self.unify(x, y, vars, sub);
                }
                self.unify(r, s, vars, sub);
            }
            _ => {}
        }
    }

    /// A `mut` borrow must have exactly the type it's used as. Going through a
    /// `T?`, an interface or a base type would let somebody write a value of
    /// another type into the place.
    pub fn same_mut_type(&mut self, x: &'a Expr, want: TyId) {
        let Some(have) = self.raw_tys.get(&x.id).or(self.expr_ty.get(&x.id)) else {
            return;
        };
        let have = match self.ty(*have) {
            Ty::Lend(t, _) => t,
            _ => *have,
        };
        if have == want || self.is_never(have) || self.is_err(have) || self.is_err(want) {
            return;
        }
        let [h, w] = self.tn2(have, want);
        self.err_help(
            "E0401",
            x.span,
            format!("expected {w}, found {h}: a `mut` borrow does not convert"),
            format!("use a variable of type {w}"),
        );
    }

    /// Reports a `select` arm on something it can't wait for: the value has its own
    /// `recv`, `send` or `wait`, or none at all.
    fn not_to_wait_for(&mut self, recv: TyId, base: &Expr, args: &'a [Arg]) -> TyId {
        self.err_help(
            "E0855",
            base.span,
            format!("a `select` cannot wait for {}", self.tn(recv)),
            "it waits for a `Channel<T>`, one end of it, or a `Task<T>`",
        );
        self.loose_args(args);
        ERROR
    }

    /// `mut` and `own` at the call site (spec §12, E0504–E0510).
    fn arg_mode(&mut self, pmode: Mode, v: &'a Value, ctor: bool) {
        let x = &v.expr;
        let msp = v.mode_span.unwrap_or(x.span);
        if self.cx.in_where && !matches!(v.mode, UseMode::Plain) {
            self.err("E0421", msp, WHERE_MSG);
            return;
        }
        match (pmode, v.mode) {
            (Mode::Mut, UseMode::Mut) => {
                let s = self.snip(x.span);
                if self.lends_any {
                    // `own x` in a `select` arm. The arm moves it, which is checked there, so it
                    // doesn't have to be mutable.
                } else if self.is_mut_place(x) {
                    self.mut_borrow_check(x, false);
                } else if !self.fixed_err("E0504", x, &format!("`mut {s}` is not possible")) {
                    self.err_help(
                        "E0504",
                        x.span,
                        format!("`mut {s}` needs a variable declared with `var`"),
                        "declare it with `var`",
                    );
                }
            }
            (Mode::Mut, _) => {
                let s = self.snip(x.span);
                self.err_help(
                    "E0505",
                    x.span,
                    "this parameter is `mut`: the call must say so",
                    format!("write `mut {s}`"),
                );
            }
            (_, UseMode::Mut) => {
                self.err("E0506", msp, "unexpected `mut`: the parameter is not `mut`");
            }
            // Closures that borrow can't be given away, not even as `own (fc ...)`.
            (Mode::Own, UseMode::Own) => {
                self.check_own_operand(x);
                self.own_escape_check(x);
            }
            (Mode::Own, UseMode::Plain) => {
                self.takes_new(x);
                if self.is_borrow_closure(x) {
                    self.escape_check(x);
                    return;
                }
                let t = self.expr_ty.get(&x.id).copied().unwrap_or(ERROR);
                if self.is_copy(t) || self.is_err(t) || self.static_move_check(x, false) {
                    return;
                }
                match &x.kind {
                    ExprKind::Name(_) | ExprKind::SelfValue if ctor => self.move_check(x),
                    ExprKind::Name(_) | ExprKind::SelfValue => {
                        if !matches!(self.res.get(&x.id), Some(Res::Local(_))) {
                            return;
                        }
                        let s = self.snip(x.span);
                        self.err_help(
                            "E0507",
                            x.span,
                            format!("this parameter takes ownership, and `{s}` has type {}, which moves", self.tn(t)),
                            format!("write `own {s}` to move it, or `{s}.clone()` to copy it"),
                        );
                    }
                    // A unit variant like `Tree.Leaf` creates a new value.
                    ExprKind::Field { .. } if self.pat_variant.contains_key(&x.id) => {}
                    ExprKind::Field { .. } | ExprKind::Index { .. } => {
                        let s = self.snip(x.span);
                        self.err_help(
                            "E0507",
                            x.span,
                            format!(
                                "this takes ownership, and `{s}` has type {}, which moves",
                                self.tn(t)
                            ),
                            format!("pass a copy: `{s}.clone()`"),
                        );
                    }
                    _ => {}
                }
            }
            (_, UseMode::Own) => {
                self.err(
                    "E0506",
                    msp,
                    "unexpected `own`: the parameter does not take ownership",
                );
            }
            _ => {}
        }
    }

    /// Whether `e` is a mutable place: a `var`, `mut` parameter or `mut self`, or a
    /// field or element of one.
    pub fn is_mut_place(&mut self, e: &Expr) -> bool {
        // `static var` is mutable (spec §25.2).
        if let (ExprKind::Name(_) | ExprKind::Field { .. }, Some(Res::Def(d))) =
            (&e.kind, self.res.get(&e.id))
        {
            return matches!(self.def(*d).kind, DefKind::Static { .. })
                && self.static_decl(*d).is_var;
        }
        match &e.kind {
            ExprKind::Name(_) | ExprKind::SelfValue => {
                matches!(self.res.get(&e.id), Some(Res::Local(id)) if self.locals.get(id).is_some_and(|l| l.mutable))
            }
            // The contents of a `shared` value are read-only (spec §20.2).
            ExprKind::Field { .. } | ExprKind::Index { .. } if self.opened.contains(&e.id) => false,
            // `a[i]` on a user type: `at_mut` (spec §26).
            ExprKind::Index { base, .. } if self.lend.index_calls.contains_key(&e.id) => {
                self.index_mut(e, base)
            }
            ExprKind::Field { .. } | ExprKind::Index { .. } if self.fixed(e) => false,
            ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => self.is_mut_place(base),
            // Calling a `Lend<mut T>` function lends a place (spec §18.1).
            ExprKind::Call { .. } => self.lend.lend_calls.get(&e.id) == Some(&Mode::Mut),
            _ => false,
        }
    }

    /// `drop` runs once, for the value it was called on (spec §17).
    pub fn self_in_drop(&mut self, e: &Expr) {
        if self.cx.in_drop && matches!(e.kind, ExprKind::SelfValue) {
            self.err_help(
                "E0207",
                e.span,
                "`drop` cannot give `self` another value",
                "change the fields: `self.field = ...`",
            );
        }
    }

    /// All of `self` is lent `mut` at `at`, either to the method `recv_of` or to code
    /// that might replace its value. Inside `drop`, a replacement would make `drop` run
    /// again on the old value and never on the new one (spec §17).
    pub fn self_lent_mut(&mut self, at: Span) {
        match (self.recv_of, self.cx.fn_def) {
            (Some(m), Some(f)) => {
                self.self_calls.entry(f).or_default().push(m);
                if self.cx.in_drop {
                    self.drop_calls.push((at, m));
                }
            }
            (None, f) => {
                if let Some(f) = f {
                    self.gives_self.insert(f);
                }
                if self.cx.in_drop {
                    self.err_help(
                        "E0207",
                        at,
                        "`drop` cannot lend all of `self` with `mut` here",
                        "change the fields: `self.field = ...`, or call a method of the type on `self`",
                    );
                }
            }
            (Some(_), None) => {}
        }
    }

    /// Methods that `drop` calls on `self` must not replace its value, and neither may
    /// anything they call (spec §17).
    pub fn drop_runs_once(&mut self) {
        let mut gives = self.gives_self.clone();
        loop {
            let mut more = false;
            for (f, ms) in &self.self_calls {
                work(1 + ms.len(), &limits::CODE);
                if !gives.contains(f) && ms.iter().any(|m| gives.contains(m)) {
                    gives.insert(*f);
                    more = true;
                }
            }
            if !more {
                break;
            }
        }
        for (at, m) in std::mem::take(&mut self.drop_calls) {
            if gives.contains(&m) {
                let name = self.def(m).name.clone();
                self.err_help(
                    "E0207",
                    at,
                    format!(
                        "`drop` cannot call `{name}` on `self`: it may give `self` another value"
                    ),
                    "change the fields: `self.field = ...`",
                );
            }
        }
    }

    /// Whether `e` itself can never be modified, even in a `var`: a view field borrowed
    /// for reading (spec §19), or a byte of `bytes`.
    fn fixed(&self, e: &Expr) -> bool {
        // A refined view is still a view.
        let ty = |e: &Expr| {
            self.expr_ty
                .get(&e.id)
                .map(|t| self.ty(self.types.base(*t)))
        };
        match &e.kind {
            ExprKind::Field { base, name } => {
                let Some(Ty::Adt(d, _)) = ty(base) else {
                    return false;
                };
                let Some(i) = self.type_info.get(&d).filter(|i| i.is_view) else {
                    return false;
                };
                match &i.shape {
                    Shape::Record(fs) => fs.iter().any(|f| {
                        f.name == name.name && f.mode == Mode::Read && !self.is_copy(f.ty)
                    }),
                    _ => false,
                }
            }
            ExprKind::Index { base, .. } => matches!(ty(base), Some(Ty::Bytes | Ty::Str)),
            _ => false,
        }
    }

    /// Reports an attempt to modify `e`, which is inside something immutable. `what`
    /// describes the attempt.
    pub fn fixed_err(&mut self, code: &'static str, e: &Expr, what: &str) -> bool {
        self.fixed_err_or(code, e, what, "")
    }

    /// Like `fixed_err`, with `other` (another way to write it) at the start of the help.
    pub fn fixed_err_or(&mut self, code: &'static str, e: &Expr, what: &str, other: &str) -> bool {
        let mut x = e;
        loop {
            if self.fixed(x) {
                break;
            }
            match &x.kind {
                ExprKind::Field { base, .. } | ExprKind::Index { base, .. } => x = base,
                ExprKind::Name(_) => return self.read_name_err(code, e, x, what, other),
                _ => return false,
            }
        }
        let (why, help) = match &x.kind {
            ExprKind::Field { base, name } => {
                let t = self.expr_ty.get(&base.id).copied().unwrap_or(ERROR);
                let (t, f) = (self.tn(t), &name.name);
                (
                    format!("`{t}` borrows `{f}` for reading"),
                    format!("{other}declare the field as `mut {f}`, or make a new `{t}`"),
                )
            }
            ExprKind::Index { base, .. } => {
                let t = self.expr_ty.get(&base.id).copied().unwrap_or(ERROR);
                (
                    format!("a value of type {} never changes", self.tn(t)),
                    "change a `[u8]` and make the value from it".to_string(),
                )
            }
            _ => return false,
        };
        self.err_help(code, e.span, format!("{what}: {why}"), help);
        true
    }

    /// Like `fixed_err`, for when `e` is, or is part of, a `name` bound by a pattern to
    /// something a view field borrows for reading.
    fn read_name_err(
        &mut self,
        code: &'static str,
        e: &Expr,
        name: &Expr,
        what: &str,
        other: &str,
    ) -> bool {
        let Some(Res::Local(id)) = self.res.get(&name.id) else {
            return false;
        };
        let Some(l) = self.locals.get(id) else {
            return false;
        };
        let Some(by) = l.read_by.clone() else {
            return false;
        };
        let (n, t, f) = (l.name.clone(), self.tn(by.view), by.field);
        self.err_help(
            code,
            e.span,
            format!(
                "{what}: `{n}` names what is in `{t}.{f}`, and `{t}` borrows `{f}` for reading"
            ),
            format!("{other}declare the field as `mut {f}`, or make a new `{t}`"),
        );
        true
    }

    /// E0803: a constant argument violates the `where` of its parameter or field.
    fn arg_where(
        &mut self,
        c: &Callee<'a>,
        i: usize,
        x: &'a Expr,
        consts: &mut HashMap<NodeId, CVal>,
    ) {
        if !self.is_const_expr(x) {
            return;
        }
        let Ok(v) = self.const_eval(x, &HashMap::new(), 0) else {
            return;
        };
        let p = &c.params[i];
        consts.insert(p.id, v.clone());
        let Some(w) = p.cond else { return };
        if !c.const_where {
            return;
        }
        if !self.where_ready.contains(&w.id) {
            if let Some(o) = c.where_owner {
                self.ensure_wheres(o);
            }
        }
        if !self.where_ready.contains(&w.id) {
            return;
        }
        if self.eval_where(w, v.clone(), consts) == Some(false) {
            let cond = self.snip(w.span);
            self.err(
                "E0803",
                x.span,
                format!(
                    "the constant {} violates `{}`: {cond}",
                    cval_str(&v),
                    p.name
                ),
            );
        }
    }
}

/// Whether `var` is the variable of the `group` in block `b`.
fn begins_with(b: &Block, var: &str) -> bool {
    matches!(b.stmts.first().map(|s| &s.kind), Some(StmtKind::Let { pat, .. })
        if matches!(&pat.kind, PatKind::Name(n) if n.name == var))
}

/// Whether the parser recognized `f` as the closure of a `thread.scope`.
fn has_threads(f: &Expr) -> bool {
    let ExprKind::Closure { body, .. } = &f.kind else {
        return false;
    };
    matches!(body.stmts.first().map(|s| &s.kind), Some(StmtKind::Expr(x))
        if matches!(&x.kind, ExprKind::Group(b) if begins_with(b, SCOPE)))
}
