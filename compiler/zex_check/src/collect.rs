//! Collects declarations: definitions, imports, type expressions, type and
//! interface tables, signatures, interface conformance and `main`.

use std::collections::{HashMap, HashSet};

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::parser;
use zex_syntax::Span;

use crate::checker::*;
use crate::loader::{CHANNELS, TASKS};
use crate::program::*;
use crate::types::*;

/// Whether `Self` appears anywhere in the type expression.
pub fn mentions_self_syntax(t: &TypeExpr) -> bool {
    match &t.kind {
        TypeExprKind::Path { segs, args } => {
            segs.first().is_some_and(|s| s.name == "Self")
                || args.iter().any(|a| match a {
                    TypeArg::Type(_, t) => mentions_self_syntax(t),
                    TypeArg::Expr(_) => false,
                })
        }
        TypeExprKind::Tuple(ts) => ts.iter().any(mentions_self_syntax),
        TypeExprKind::Fn { params, ret, .. } => {
            params.iter().any(|(_, t)| mentions_self_syntax(t))
                || matches!(ret.as_deref(), Some(RetType::Type(t)) if mentions_self_syntax(t))
        }
        TypeExprKind::Optional(t)
        | TypeExprKind::Pointer(t)
        | TypeExprKind::Shared(t)
        | TypeExprKind::Weak(t) => mentions_self_syntax(t),
        TypeExprKind::Array { elem, .. } => mentions_self_syntax(elem),
        TypeExprKind::Result { ok, err } => {
            mentions_self_syntax(ok) || err.as_deref().is_some_and(mentions_self_syntax)
        }
        TypeExprKind::Error => false,
    }
}

/// The node ids by which the checker knows generic parameters.
pub fn ids(gs: &[GenericParam]) -> Vec<NodeId> {
    gs.iter().map(|g| g.id).collect()
}

/// The name in `@lang("name")`, which marks a library declaration that the compiler
/// implements. `lib` says whether the declaring module is part of the library. In
/// user code the annotation means nothing (and the parser has already rejected it).
pub fn lang_name(anns: &[Annotation], lib: bool) -> Option<String> {
    let a = anns.iter().find(|a| a.is("lang")).filter(|_| lib)?;
    a.text()
}

impl<'a> Checker<'a> {
    // ------------------------------------------------------------ definitions

    fn push_def(&mut self, def: Def) -> DefId {
        let id = DefId(self.defs.len() as u32);
        self.defs.push(def);
        id
    }

    fn add_top_def(&mut self, m: usize, name: &Ident, kind: DefKind, is_pub: bool) -> DefId {
        let d = self.push_def(Def {
            name: name.name.clone(),
            module: m,
            kind,
            span: name.span,
            is_pub,
        });
        if self.mod_defs[m].contains_key(&name.name) {
            self.err(
                "E0303",
                name.span,
                format!("`{}` is defined more than once in this module", name.name),
            );
            return d;
        }
        if !self.mods[m].is_lib {
            let builtin = BUILTIN_TYPE_NAMES.contains(&name.name.as_str())
                || BUILTIN_FNS.contains(&name.name.as_str())
                || name.name == "Self";
            let prelude = self.mod_defs[0]
                .get(&name.name)
                .is_some_and(|p| self.defs[p.0 as usize].is_pub);
            if builtin || prelude {
                self.err(
                    "E0303",
                    name.span,
                    format!("`{}` is already defined by the language", name.name),
                );
                return d;
            }
        }
        self.mod_defs[m].insert(name.name.clone(), d);
        d
    }

    /// Tells `types` what it has to know about a type or interface before it sees one.
    fn known_to_types(&mut self, d: DefId, is_view: bool) {
        let name = self.def(d).name.len() / limits::LONG_NAME;
        if name > 0 {
            self.types.long.insert(d, name as u32);
        }
        if is_view {
            self.types.views.insert(d);
        }
    }

    pub fn collect_defs(&mut self) {
        let mods = self.mods;
        for (m, module) in mods.iter().enumerate() {
            for (i, item) in module.ast.items.iter().enumerate() {
                limits::at(item.span);
                match &item.kind {
                    ItemKind::Fn(f) => {
                        self.add_top_def(m, &f.name, DefKind::Fn { item: i }, item.is_pub);
                    }
                    ItemKind::Const(c) => {
                        self.add_top_def(m, &c.name, DefKind::Const { item: i }, item.is_pub);
                    }
                    ItemKind::Static(c) => {
                        self.add_top_def(m, &c.name, DefKind::Static { item: i }, item.is_pub);
                    }
                    ItemKind::Type(t) => {
                        let d =
                            self.add_top_def(m, &t.name, DefKind::Type { item: i }, item.is_pub);
                        self.known_to_types(d, t.is_view);
                        if let TypeBody::Alias {
                            where_clause: Some(_),
                            ..
                        } = &t.body
                        {
                            // The base is filled in once its shape is resolved.
                            self.types.refined.insert(d, ERROR);
                        }
                        if let Some(l) = lang_name(&item.annotations, self.mods[m].is_lib) {
                            if let Some(l) = Lang::from_name(&l) {
                                self.types.lang.insert(d, l);
                            }
                        }
                        if let TypeBody::Members(ms) = &t.body {
                            let mut vi = 0;
                            for (j, mem) in ms.iter().enumerate() {
                                match mem {
                                    Member::Variant(v) => {
                                        self.push_def(Def {
                                            name: v.name.name.clone(),
                                            module: m,
                                            kind: DefKind::Variant {
                                                owner: d,
                                                index: vi,
                                            },
                                            span: v.name.span,
                                            is_pub: item.is_pub,
                                        });
                                        vi += 1;
                                    }
                                    Member::Method(f) => {
                                        self.push_def(Def {
                                            name: f.name.name.clone(),
                                            module: m,
                                            kind: DefKind::Method {
                                                owner: d,
                                                item: i,
                                                member: j,
                                            },
                                            span: f.name.span,
                                            is_pub: f.is_pub,
                                        });
                                    }
                                    Member::Field(_) => {}
                                }
                            }
                        }
                    }
                    ItemKind::Interface(t) => {
                        let d = self.add_top_def(
                            m,
                            &t.name,
                            DefKind::Interface { item: i },
                            item.is_pub,
                        );
                        self.known_to_types(d, false);
                        for (k, f) in t.methods.iter().enumerate() {
                            self.push_def(Def {
                                name: f.name.name.clone(),
                                module: m,
                                kind: DefKind::IfaceMethod {
                                    owner: d,
                                    item: i,
                                    index: k,
                                },
                                span: f.name.span,
                                is_pub: true,
                            });
                        }
                    }
                    _ => {}
                }
            }
        }
        // Well-known definitions from the prelude.
        let get = |s: &Self, n: &str| s.mod_defs[0][n];
        self.wk = Some(WellKnown {
            display: get(self, "Display"),
            eq: get(self, "Eq"),
            ord: get(self, "Ord"),
            hash: get(self, "Hash"),
            clone: get(self, "Clone"),
            copy: get(self, "Copy"),
            send: get(self, "Send"),
            error: get(self, "Error"),
            invalid: get(self, "Invalid"),
            drop: get(self, "Drop"),
            slice: get(self, "Slice"),
            slice_mut: get(self, "SliceMut"),
            cursor: get(self, "Cursor"),
            str_cursor: get(self, "StrCursor"),
        });
        self.error_ty = self.error_iface();
    }

    // ------------------------------------------------------------ imports

    /// Looks up `name` in module `m` as seen from another module. Returns what it
    /// refers to and whether it's public.
    pub fn module_member(&self, m: &ModRef, name: &str, depth: usize) -> Option<(Res, bool)> {
        match m {
            ModRef::Std(s) => {
                if let Some(b) = std_item(s, name) {
                    return Some((Res::Builtin(b), true));
                }
                let full = format!("std.{s}");
                let i = self.mods.iter().position(|m| m.is_lib && m.name == full)?;
                self.module_member(&ModRef::User(i), name, depth + 1)
            }
            ModRef::User(x) => {
                if let Some(d) = self.mod_defs[*x].get(name) {
                    return Some((Res::Def(*d), self.def(*d).is_pub));
                }
                if depth > 16 {
                    return None;
                }
                // `pub import` re-exports.
                for (item, target) in &self.imports[*x] {
                    let it = &self.mods[*x].ast.items[*item];
                    let ItemKind::Import(imp) = &it.kind else {
                        continue;
                    };
                    let Some(target) = target else { continue };
                    match &imp.kind {
                        ImportKind::Plain if imp.path.last().is_some_and(|p| p.name == name) => {
                            return Some((Res::Module(target.clone()), it.is_pub));
                        }
                        ImportKind::Alias(a) if a.name == name => {
                            return Some((Res::Module(target.clone()), it.is_pub));
                        }
                        ImportKind::Names(ns) if ns.iter().any(|n| n.name == name) => {
                            if let Some((r, _)) = self.module_member(target, name, depth + 1) {
                                return Some((r, it.is_pub));
                            }
                        }
                        _ => {}
                    }
                }
                None
            }
        }
    }

    fn mod_display(&self, m: &ModRef) -> String {
        match m {
            ModRef::Std(s) => format!("std.{s}"),
            ModRef::User(x) => self.mods[*x].shown.clone(),
        }
    }

    fn bind_top(&mut self, m: usize, name: &Ident, r: Res) {
        if self.mscope[m].contains_key(&name.name) {
            self.err(
                "E0303",
                name.span,
                format!("`{}` is defined more than once in this module", name.name),
            );
            return;
        }
        if m != 0 && BUILTIN_TYPE_NAMES.contains(&name.name.as_str()) {
            self.err(
                "E0303",
                name.span,
                format!("`{}` is already defined by the language", name.name),
            );
            return;
        }
        self.mscope[m].insert(name.name.clone(), r);
    }

    pub fn collect_imports(&mut self) {
        for m in 0..self.mods.len() {
            let defs: Vec<(String, DefId)> = self.mod_defs[m]
                .iter()
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            for (k, v) in defs {
                self.mscope[m].insert(k, Res::Def(v));
            }
        }
        let imports = self.imports;
        for (m, list) in imports.iter().enumerate() {
            for (item, target) in list {
                let ItemKind::Import(imp) = &self.mods[m].ast.items[*item].kind else {
                    continue;
                };
                let bad = Res::Builtin("<error>");
                match &imp.kind {
                    ImportKind::Plain => {
                        let name = imp.path.last().unwrap();
                        let r = target.clone().map(Res::Module).unwrap_or(bad);
                        self.bind_top(m, name, r);
                    }
                    ImportKind::Alias(a) => {
                        let r = target.clone().map(Res::Module).unwrap_or(bad);
                        self.bind_top(m, a, r);
                    }
                    ImportKind::Names(ns) => {
                        for n in ns {
                            let r = match target {
                                None => bad.clone(),
                                Some(t) => match self.module_member(t, &n.name, 0) {
                                    Some((r, true)) => r,
                                    Some((_, false)) => {
                                        let md = self.mod_display(t);
                                        self.err(
                                            "E0306",
                                            n.span,
                                            format!("`{}` is private to module `{md}`", n.name),
                                        );
                                        bad.clone()
                                    }
                                    None => {
                                        let md = self.mod_display(t);
                                        self.err(
                                            "E0307",
                                            n.span,
                                            format!("module `{md}` has no item `{}`", n.name),
                                        );
                                        bad.clone()
                                    }
                                },
                            };
                            self.bind_top(m, n, r);
                        }
                    }
                }
            }
        }
        // `Task` (spec §28) and the channels (spec §29) don't need an import. They come
        // last, because a module may define or import a type with one of those names.
        let known = [(TASKS, &["Task"][..]), (CHANNELS, &parser::CHANNELS[..])];
        for (module, names) in known {
            let Some(t) = self.mods.iter().position(|m| m.is_lib && m.name == module) else {
                continue;
            };
            for &name in names {
                let Some(&d) = self.mod_defs[t].get(name) else {
                    continue;
                };
                for m in 0..self.mods.len() {
                    if self.mods[m].ast.tasks && !self.mods[m].is_lib {
                        self.mscope[m].entry(name.into()).or_insert(Res::Def(d));
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ type expressions

    /// Resolves a type as written in the source. `allow_seq` is only true for the
    /// outermost type of a parameter (spec §5.3).
    pub fn resolve_ty(&mut self, te: &'a TypeExpr, allow_seq: bool) -> TyId {
        let opaque_ok = std::mem::take(&mut self.opaque_ok);
        let outer = limits::at(te.span);
        let t = self.resolve_ty_in(te, allow_seq);
        limits::at(outer);
        self.shape_fits(t, te.span);
        self.tier_ty(te.span, t);
        if !opaque_ok {
            self.opaque_check(t, te.span);
        }
        t
    }

    fn resolve_ty_in(&mut self, te: &'a TypeExpr, allow_seq: bool) -> TyId {
        match &te.kind {
            TypeExprKind::Path { segs, args } => self.resolve_path_ty(te, segs, args, allow_seq),
            TypeExprKind::Tuple(ts) => {
                let v = ts.iter().map(|t| self.resolve_ty(t, false)).collect();
                self.types.tuple(v)
            }
            TypeExprKind::Pointer(inner) => {
                self.opaque_ok = true;
                let t = self.resolve_ty(inner, false);
                if self.has_view(t) {
                    self.err(
                        "E0726",
                        inner.span,
                        format!("a raw pointer cannot point to a view ({})", self.tn(t)),
                    );
                    return ERROR;
                }
                self.types.intern(Ty::Raw(t))
            }
            TypeExprKind::Fn {
                is_extern: true,
                params,
                ret,
            } => {
                let ps = params
                    .iter()
                    .map(|(m, t)| {
                        if *m != Mode::Read {
                            self.err(
                                "E0743",
                                t.span,
                                "a C function takes its arguments by value; write a pointer type",
                            );
                        }
                        let ty = self.resolve_ty(t, false);
                        self.defer(Deferred::CType(ty, t.span, CPlace::Param));
                        ty
                    })
                    .collect();
                let r = match ret.as_deref() {
                    None => VOID,
                    Some(r) => self.resolve_ret_type(r),
                };
                self.defer(Deferred::CType(r, te.span, CPlace::Ret));
                self.types.intern(Ty::CFn(ps, r))
            }
            TypeExprKind::Fn { params, ret, .. } => {
                let ps = params
                    .iter()
                    .map(|(m, t)| (*m, self.resolve_ty(t, false)))
                    .collect();
                let r = match ret.as_deref() {
                    None => VOID,
                    Some(r) => self.resolve_ret_type(r),
                };
                self.fn_value_ty(ps, r, te.span)
            }
            TypeExprKind::Optional(inner) => {
                let t = self.resolve_ty(inner, false);
                match self.ty(t) {
                    Ty::Opt(_) => {
                        self.err("E0211", te.span, "`T??` is not a valid type");
                        t
                    }
                    // A refined type counts as its base, so with `type R = int? where ...`,
                    // `R?` would be `int??`.
                    _ if matches!(self.ty(self.types.base(t)), Ty::Opt(_)) => {
                        let (r, b) = (self.tn(t), self.tn(self.types.base(t)));
                        let msg =
                            format!("`{r}?` is not a valid type: {r} is {b} with a condition");
                        self.err("E0211", te.span, msg);
                        ERROR
                    }
                    Ty::Void | Ty::Never => {
                        self.err(
                            "E0401",
                            te.span,
                            format!("`{}?` is not a valid type", self.tn(t)),
                        );
                        ERROR
                    }
                    _ => self.types.opt(t),
                }
            }
            TypeExprKind::Result { ok, err } => {
                let o = self.resolve_ty(ok, false);
                let e = match err.as_deref() {
                    None => self.error_ty,
                    Some(e) => {
                        let et = self.resolve_ty(e, false);
                        let wk = self.wk();
                        self.require_impl(et, wk.error, e.span);
                        et
                    }
                };
                self.types.res(o, e)
            }
            TypeExprKind::Array { elem, len } => self.resolve_array_ty(elem, len),
            TypeExprKind::Shared(inner) => {
                let t = self.resolve_ty(inner, false);
                if self.has_view(t) {
                    self.err(
                        "E0726",
                        inner.span,
                        format!("`shared` cannot hold a view ({})", self.tn(t)),
                    );
                    return ERROR;
                }
                self.types.intern(Ty::Shared(t))
            }
            TypeExprKind::Weak(inner) => {
                let t = self.resolve_ty(inner, false);
                self.types.intern(Ty::Weak(t))
            }
            _ => ERROR,
        }
    }

    pub fn resolve_ret_type(&mut self, r: &'a RetType) -> TyId {
        match r {
            RetType::Bang(_) => {
                let e = self.error_ty;
                self.types.res(VOID, e)
            }
            RetType::Type(t) => self.resolve_ret_ty(t),
        }
    }

    pub fn resolve_ret(&mut self, r: &'a Option<RetType>) -> TyId {
        match r {
            None => VOID,
            Some(r) => self.resolve_ret_type(r),
        }
    }

    /// Reports E0417 if `t` doesn't satisfy the bound `iface<args>`.
    fn require_bound(&mut self, t: TyId, iface: DefId, args: &[TyId], span: Span) {
        if args.is_empty() || !self.implements(t, iface) || self.has_iface(t, iface, args) {
            self.require_impl(t, iface, span);
            return;
        }
        let want = self.types.intern(Ty::Iface(iface, args.to_vec()));
        let have = self.impl_args(t, iface).unwrap_or_default();
        let have = self.types.intern(Ty::Iface(iface, have));
        let [have, want] = self.tn2(have, want);
        self.err(
            "E0417",
            span,
            format!("`{}` implements `{have}`, not `{want}`", self.tn(t)),
        );
    }

    /// Reports E0417 if `t` doesn't implement `iface`. Deferred until all type
    /// information is there.
    pub fn require_impl(&mut self, t: TyId, iface: DefId, span: Span) {
        if !self.infos_ready {
            self.defer(Deferred::Bound(t, iface, span));
            return;
        }
        if !self.implements(t, iface) {
            let iname = self.def(iface).name.clone();
            let lang = match &self.def(iface).kind {
                DefKind::Interface { item } => {
                    let m = self.def(iface).module;
                    lang_name(&self.item(m, *item).annotations, self.mods[m].is_lib)
                }
                _ => None,
            };
            if lang.is_some_and(|n| n == "rooted") {
                self.err_help(
                    "E0736",
                    span,
                    format!("blocks cannot stay with an allocator of type `{}`", self.tn(t)),
                    "only `mem.heap()`, `mem.Arena`, `mem.Pool` and `mem.Tracking` stay as long as their blocks; write `with allocator(a) { ... }`",
                );
                return;
            }
            self.err(
                "E0417",
                span,
                format!("`{}` does not implement `{iname}`", self.tn(t)),
            );
        }
    }

    pub fn require_key(&mut self, t: TyId, span: Span) {
        if !self.infos_ready {
            self.defer(Deferred::Key(t, span));
            return;
        }
        if !self.is_key_type(t) {
            let msg = format!(
                "`{}` has no `Hash`, so it cannot be a key of a `Map` or an element of a `Set`",
                self.tn(t)
            );
            let help = match self.ty(self.decay(t)) {
                Ty::F32 | Ty::F64 => "`nan` is not equal to itself: use a whole number or a text",
                Ty::Param(_) => "add the bound `Hash`",
                Ty::Adt(d, _) if self.needs_own_hash(d) => {
                    "it has its own `eq`, so it needs `Hash` in its interface list and its own \
                     `fc hash(self, mut h: Hasher)` that puts the same there for equal values"
                }
                Ty::Adt(..) | Ty::Tuple(_) | Ty::List(_) | Ty::Array(..) | Ty::Opt(_) => {
                    "a type has `Hash` when all its parts do"
                }
                _ => "",
            };
            match help {
                "" => self.err("E0907", span, msg),
                _ => self.err_help("E0907", span, msg, help.to_string()),
            }
        }
    }

    /// Whether `d` defines its own `eq` without a matching `Hash`.
    fn needs_own_hash(&self, d: DefId) -> bool {
        self.type_info.get(&d).is_some_and(|ti| {
            ti.methods.contains_key("eq")
                && !(ti.methods.contains_key("hash") && ti.impls.contains(&self.wk().hash))
        })
    }

    pub fn defer(&mut self, d: Deferred) {
        self.deferred.push((self.self_iface, d));
    }

    pub fn run_deferred(&mut self) {
        self.infos_ready = true;
        let here = self.self_iface;
        for (i, d) in std::mem::take(&mut self.deferred) {
            self.self_iface = i;
            match d {
                Deferred::Bound(t, i, s) => self.require_impl(t, i, s),
                Deferred::Bounds(gs, ts, s) => self.check_bounds(gs, ts, s),
                Deferred::Key(t, s) => self.require_key(t, s),
                Deferred::CType(t, s, p) => self.check_c_type(t, s, p),
            }
        }
        self.self_iface = here;
    }

    /// `Seq<[mut|own] T>` and `Lend<[mut] T>` (spec §18). `Seq` can be a
    /// parameter type or a return type, `Lend` only a return type (`ret` is true
    /// while we're resolving one).
    fn second_class_ty(
        &mut self,
        name: &str,
        args: &'a [TypeArg],
        span: Span,
        param: bool,
        ret: bool,
    ) -> TyId {
        if args.len() != 1 {
            self.arity(name, 1, args.len(), span);
            return ERROR;
        }
        let (mode, el) = match &args[0] {
            TypeArg::Type(m, t) => (*m, self.resolve_ty(t, false)),
            TypeArg::Expr(e) => {
                self.err(
                    "E0904",
                    e.span,
                    "constant type arguments are not supported in this version",
                );
                return ERROR;
            }
        };
        if name == "Lend" {
            if !ret {
                self.err(
                    "E0422",
                    span,
                    "`Lend` can only be the return type of a function",
                );
                return ERROR;
            }
            if mode == Mode::Own {
                self.err(
                    "E0729",
                    span,
                    "`Lend<own T>` is not a type: a lending function lends, it does not give away",
                );
            }
            return self.types.intern(Ty::Lend(el, mode));
        }
        if !param && !ret {
            self.err(
                "E0422",
                span,
                "`Seq` can only be the type of a parameter or the return type of a function",
            );
        }
        self.types.intern(Ty::Seq(el, mode))
    }

    /// The type of a function value. There is none for functions that take or return a
    /// `Seq`, or lend their result. What those borrow ends with the call, and only a direct
    /// call by name or a call through an interface can say how it continues (spec §18).
    pub fn fn_value_ty(&mut self, ps: Vec<(Mode, TyId)>, r: TyId, span: Span) -> TyId {
        let second = |c: &Self, t: TyId| match c.ty(t) {
            Ty::Res(ok, _) => matches!(c.ty(ok), Ty::Seq(..) | Ty::Lend(..)),
            t => matches!(t, Ty::Seq(..) | Ty::Lend(..)),
        };
        if second(self, r) || ps.iter().any(|p| second(self, p.1)) {
            self.err_help(
                "E0422",
                span,
                "a function value cannot take or give a `Seq` or a `Lend`",
                "call the function by its name, or through an interface with it as a method",
            );
            return ERROR;
        }
        self.types.intern(Ty::Fn(ps, r))
    }

    /// Return types can also be `Seq<..>`, `Lend<..>`, or either of those with `!`.
    fn resolve_ret_ty(&mut self, te: &'a TypeExpr) -> TyId {
        match &te.kind {
            TypeExprKind::Path { segs, args }
                if segs.len() == 1 && matches!(segs[0].name.as_str(), "Seq" | "Lend") =>
            {
                self.second_class_ty(&segs[0].name.clone(), args, te.span, false, true)
            }
            TypeExprKind::Result { ok, err } => {
                let is_second = matches!(&ok.kind, TypeExprKind::Path { segs, .. }
                    if segs.len() == 1 && matches!(segs[0].name.as_str(), "Seq" | "Lend"));
                if !is_second {
                    return self.resolve_ty(te, false);
                }
                let o = self.resolve_ret_ty(ok);
                let e = match err.as_deref() {
                    None => self.error_ty,
                    Some(e) => {
                        let et = self.resolve_ty(e, false);
                        let wk = self.wk();
                        self.require_impl(et, wk.error, e.span);
                        et
                    }
                };
                self.types.res(o, e)
            }
            _ => self.resolve_ty(te, false),
        }
    }

    /// Resolves type arguments. `view_ok` is set if they belong to a view type.
    fn type_args(&mut self, args: &'a [TypeArg], view_ok: bool) -> Vec<TyId> {
        args.iter()
            .map(|a| match a {
                TypeArg::Type(m, t) => {
                    if *m != Mode::Read {
                        self.err(
                            "E0729",
                            t.span,
                            "`mut` and `own` in a type argument are only allowed in `Seq` and `Lend`",
                        );
                    }
                    if let Some(v) = self.const_type_arg(t) {
                        return v;
                    }
                    let ty = self.resolve_ty(t, false);
                    if !view_ok && self.has_view(ty) {
                        self.err_help(
                            "E0727",
                            t.span,
                            format!("{} is a view type: it cannot be a type argument here", self.tn(ty)),
                            "a view is a type argument only of another view, `Lend` or `Seq`",
                        );
                        return ERROR;
                    }
                    ty
                }
                TypeArg::Expr(e) => self.value_arg(e),
            })
            .collect()
    }

    /// Rejects value arguments; builtin types only take types.
    fn types_only(&mut self, args: &[TyId], span: Span) -> bool {
        if let Some(&v) = args.iter().find(|&&a| self.is_value_ty(a)) {
            let msg = format!("{} is a value, where a type is needed", self.tn(v));
            self.err("E0433", span, msg);
            return false;
        }
        true
    }

    fn arity(&mut self, name: &str, want: usize, got: usize, span: Span) -> bool {
        if want != got {
            self.err(
                "E0418",
                span,
                format!(
                    "`{name}` takes {want} type argument{}, found {got}",
                    if want == 1 { "" } else { "s" }
                ),
            );
            return false;
        }
        true
    }

    fn resolve_path_ty(
        &mut self,
        te: &'a TypeExpr,
        segs: &'a [Ident],
        args: &'a [TypeArg],
        allow_seq: bool,
    ) -> TyId {
        let span = te.span;
        if segs.len() == 1 {
            let name = segs[0].name.as_str();
            let simple = match name {
                "f32" => Some(F32),
                "f64" => Some(F64),
                "bool" => Some(BOOL),
                "char" => Some(CHAR),
                "str" => Some(STR),
                "bytes" => Some(BYTES),
                "Duration" => Some(DURATION),
                "Size" => Some(SIZE),
                "void" => Some(VOID),
                "never" => Some(NEVER),
                _ => IntK::from_name(name).map(|k| self.types.int(k)),
            };
            if let Some(t) = simple {
                if !args.is_empty() {
                    self.arity(name, 0, args.len(), span);
                }
                return t;
            }
            match name {
                "Seq" | "Lend" => return self.second_class_ty(name, args, span, allow_seq, false),
                "Cell" => {
                    let a = self.type_args(args, false);
                    if !self.arity(name, 1, a.len(), span) || !self.types_only(&a, span) {
                        return ERROR;
                    }
                    return self.types.intern(Ty::Cell(a[0]));
                }
                "List" | "Set" | "Range" => {
                    let a = self.type_args(args, false);
                    if !self.arity(name, 1, a.len(), span) || !self.types_only(&a, span) {
                        return ERROR;
                    }
                    if name == "Set" {
                        self.require_key(a[0], span);
                    }
                    let ty = match name {
                        "List" => Ty::List(a[0]),
                        "Set" => Ty::Set(a[0]),
                        _ => Ty::Range(a[0]),
                    };
                    return self.types.intern(ty);
                }
                "Map" => {
                    let a = self.type_args(args, false);
                    if !self.arity(name, 2, a.len(), span) || !self.types_only(&a, span) {
                        return ERROR;
                    }
                    self.require_key(a[0], span);
                    return self.types.intern(Ty::Map(a[0], a[1]));
                }
                "Self" => {
                    if self.in_iface {
                        return Ty::SelfTy.into_id(self);
                    }
                    if let Some(d) = self.cur_type {
                        return self.self_adt(d);
                    }
                    self.err(
                        "E0424",
                        span,
                        "`Self` can only be used inside a type or interface",
                    );
                    return ERROR;
                }
                _ => {}
            }
            limits::scan(self.gen_scope.len());
            if let Some((_, id)) = self.gen_scope.iter().rev().find(|(n, _)| n == name) {
                let id = *id;
                if !args.is_empty() {
                    self.arity(name, 0, args.len(), span);
                }
                if self.is_value_param(id) {
                    self.err_help(
                        "E0433",
                        span,
                        format!("`{name}` is a value parameter, not a type"),
                        "a value parameter is an argument of a type or an array length",
                    );
                    return ERROR;
                }
                return self.types.intern(Ty::Param(id));
            }
            match self.lookup_global(name) {
                Some(Res::Def(d)) => self.def_as_type(d, args, span),
                Some(Res::Builtin("<error>")) => ERROR,
                _ => {
                    self.err("E0302", segs[0].span, format!("unknown type `{name}`"));
                    ERROR
                }
            }
        } else if segs.len() == 2 {
            match self.lookup_global(&segs[0].name) {
                Some(Res::Module(mr)) => match self.module_member(&mr, &segs[1].name, 0) {
                    Some((Res::Def(d), true)) => self.def_as_type(d, args, span),
                    Some((_, false)) => {
                        let md = self.mod_display(&mr);
                        self.err(
                            "E0306",
                            segs[1].span,
                            format!("`{}` is private to module `{md}`", segs[1].name),
                        );
                        ERROR
                    }
                    _ => {
                        let md = self.mod_display(&mr);
                        self.err(
                            "E0302",
                            segs[1].span,
                            format!("module `{md}` has no type `{}`", segs[1].name),
                        );
                        ERROR
                    }
                },
                Some(Res::Builtin("<error>")) => ERROR,
                _ => {
                    self.err(
                        "E0302",
                        span,
                        format!("unknown type `{}`", self.sm.snippet(span)),
                    );
                    ERROR
                }
            }
        } else {
            self.err(
                "E0302",
                span,
                format!("unknown type `{}`", self.sm.snippet(span)),
            );
            ERROR
        }
    }

    /// `Self` inside type `d`, i.e. `d` applied to its own parameters.
    pub fn self_adt(&mut self, d: DefId) -> TyId {
        let gs: Vec<TyId> = self
            .type_decl(d)
            .generics
            .iter()
            .map(|g| g.id)
            .collect::<Vec<_>>()
            .into_iter()
            .map(|id| self.types.intern(Ty::Param(id)))
            .collect();
        self.types.intern(Ty::Adt(d, gs))
    }

    fn def_as_type(&mut self, d: DefId, args: &'a [TypeArg], span: Span) -> TyId {
        let name = self.def(d).name.clone();
        match self.def(d).kind {
            DefKind::Type { .. } => {
                let decl = self.type_decl(d);
                let a = self.type_args(args, decl.is_view);
                if !self.arity(&name, decl.generics.len(), a.len(), span) {
                    return ERROR;
                }
                let mut kinds_ok = true;
                for (i, g) in decl.generics.iter().enumerate() {
                    let sp = match &args[i] {
                        TypeArg::Type(_, t) => t.span,
                        TypeArg::Expr(e) => e.span,
                    };
                    kinds_ok &= self.generic_arg_ok(g.id, g.is_const, a[i], sp);
                }
                if !kinds_ok {
                    return ERROR;
                }
                self.check_bounds(ids(&decl.generics), a.clone(), span);
                if let TypeBody::Alias {
                    where_clause: None, ..
                } = &decl.body
                {
                    let target = self.resolve_alias(d);
                    let mut sub = HashMap::new();
                    for (g, t) in decl.generics.iter().zip(&a) {
                        sub.insert(g.id, *t);
                    }
                    return self.types.subst(target, &sub, None);
                }
                self.types.intern(Ty::Adt(d, a))
            }
            DefKind::Interface { .. } => {
                let decl = self.iface_decl(d);
                let a = self.type_args(args, false);
                if !self.arity(&name, decl.generics.len(), a.len(), span) {
                    return ERROR;
                }
                self.check_bounds(ids(&decl.generics), a.clone(), span);
                if self.iface_bound_only(d) {
                    self.err_help(
                        "E0415",
                        span,
                        format!("interface `{name}` can only be used as a generic bound"),
                        format!("write a generic parameter: `<T: {name}>`"),
                    );
                    return ERROR;
                }
                self.types.intern(Ty::Iface(d, a))
            }
            _ => {
                self.err("E0302", span, format!("`{name}` is not a type"));
                ERROR
            }
        }
    }

    /// Checks that `args` satisfy the bounds of the parameters `gs`. Deferred until all
    /// types are known, since a type declared further down may be involved.
    pub fn check_bounds(&mut self, gs: Vec<NodeId>, args: Vec<TyId>, span: Span) {
        if !self.infos_ready {
            self.defer(Deferred::Bounds(gs, args, span));
            return;
        }
        let map: HashMap<NodeId, TyId> = gs.iter().copied().zip(args.iter().copied()).collect();
        for (g, t) in gs.into_iter().zip(args) {
            self.check_param(g, t, &map, span);
        }
    }

    /// Checks argument `t` against the bounds of parameter `g`. `map` has all the arguments.
    pub fn check_param(&mut self, g: NodeId, t: TyId, map: &HashMap<NodeId, TyId>, span: Span) {
        for b in self.param_bounds.get(&g).cloned().unwrap_or_default() {
            let args = self.bound_args.get(&(g, b)).cloned().unwrap_or_default();
            let args: Vec<TyId> = args
                .into_iter()
                .map(|a| self.types.subst(a, map, Some(t)))
                .collect();
            self.require_bound(t, b, &args, span);
        }
    }

    /// Type arguments of interface `id`, in a bound or in a list of interfaces.
    fn iface_targs(&mut self, te: &'a TypeExpr, id: DefId) -> Vec<TyId> {
        let TypeExprKind::Path { args, .. } = &te.kind else {
            return Vec::new();
        };
        let a = self.type_args(args, true);
        let (name, gs) = (self.def(id).name.clone(), &self.iface_decl(id).generics);
        if !self.arity(&name, gs.len(), a.len(), te.span) {
            return vec![ERROR; gs.len()];
        }
        self.check_bounds(ids(gs), a.clone(), te.span);
        a
    }

    /// Whether an interface can only be used as a bound (spec §7.4), because of one of
    /// its methods or an interface it extends.
    pub fn iface_bound_only(&self, d: DefId) -> bool {
        let (mut seen, mut todo) = (HashSet::new(), vec![d]);
        while let Some(d) = todo.pop() {
            if !seen.insert(d) {
                continue;
            }
            // Already worked out, including everything it extends.
            if let Some(i) = self.iface_info.get(&d) {
                if i.bound_only {
                    return true;
                }
                continue;
            }
            let decl = self.iface_decl(d);
            work(2 + decl.methods.len(), &limits::INTERFACES);
            let bound_only = decl.methods.iter().any(|m| {
                !m.generics.is_empty()
                    || m.params
                        .iter()
                        .filter(|p| !p.is_self)
                        .any(|p| p.ty.as_ref().is_some_and(mentions_self_syntax))
                    || matches!(&m.ret, Some(RetType::Type(t)) if mentions_self_syntax(t))
                // `interface J: Get<Self>`: this affects the methods of `Get` as well.
            }) || decl.supers.iter().any(mentions_self_syntax);
            if bound_only {
                return true;
            }
            let module = self.def(d).module;
            todo.extend(
                decl.supers
                    .iter()
                    .filter_map(|s| self.iface_named(module, s)),
            );
        }
        false
    }

    /// The interface `te` refers to in `module`. Reports nothing if there isn't one.
    fn iface_named(&self, module: usize, te: &TypeExpr) -> Option<DefId> {
        let TypeExprKind::Path { segs, .. } = &te.kind else {
            return None;
        };
        let top = |n: &str| {
            self.mscope[module]
                .get(n)
                .or(self.mscope[0].get(n))
                .cloned()
        };
        let found = match (top(&segs[0].name)?, &segs[1..]) {
            (Res::Def(d), []) => d,
            (Res::Module(m), [name]) => match self.module_member(&m, &name.name, 0)?.0 {
                Res::Def(d) => d,
                _ => return None,
            },
            _ => return None,
        };
        matches!(self.def(found).kind, DefKind::Interface { .. }).then_some(found)
    }

    /// Target of `type A = B` (without `where`), resolved in A's module and generics.
    pub(crate) fn resolve_alias(&mut self, d: DefId) -> TyId {
        if let Some(t) = self.alias_cache.get(&d) {
            return *t;
        }
        if self.alias_busy.contains(&d) {
            let span = self.def(d).span;
            let name = self.def(d).name.clone();
            self.err(
                "E0302",
                span,
                format!("type alias `{name}` refers to itself"),
            );
            return ERROR;
        }
        self.alias_busy.insert(d);
        let decl = self.type_decl(d);
        let saved = (
            self.cur_mod,
            self.cur_type,
            self.in_iface,
            std::mem::take(&mut self.gen_scope),
            self.self_iface.take(),
        );
        self.cur_mod = self.def(d).module;
        self.cur_type = None;
        self.in_iface = false;
        for g in &decl.generics {
            self.gen_scope.push((g.name.name.clone(), g.id));
            self.types.param_names.insert(g.id, g.name.name.clone());
        }
        let t = match &decl.body {
            TypeBody::Alias { ty, .. } => self.resolve_ty(ty, false),
            _ => ERROR,
        };
        self.cur_mod = saved.0;
        self.cur_type = saved.1;
        self.in_iface = saved.2;
        self.gen_scope = saved.3;
        self.self_iface = saved.4;
        self.alias_busy.remove(&d);
        self.alias_cache.insert(d, t);
        t
    }

    /// Resolves a bound to an interface.
    pub fn resolve_bound(&mut self, te: &'a TypeExpr) -> Option<DefId> {
        if let TypeExprKind::Path { segs, .. } = &te.kind {
            let r = if segs.len() == 1 {
                self.lookup_global(&segs[0].name)
            } else if segs.len() == 2 {
                match self.lookup_global(&segs[0].name) {
                    Some(Res::Module(mr)) => match self.module_member(&mr, &segs[1].name, 0) {
                        Some((_, false)) => {
                            let md = self.mod_display(&mr);
                            let msg = format!("`{}` is private to module `{md}`", segs[1].name);
                            self.err("E0306", segs[1].span, msg);
                            return None;
                        }
                        r => r.map(|x| x.0),
                    },
                    _ => None,
                }
            } else {
                None
            };
            match r {
                Some(Res::Def(d)) if matches!(self.def(d).kind, DefKind::Interface { .. }) => {
                    return Some(d)
                }
                Some(Res::Builtin("<error>")) => return None,
                Some(Res::Def(d)) => {
                    let name = self.def(d).name.clone();
                    self.err("E0417", te.span, format!("`{name}` is not an interface"));
                    return None;
                }
                _ => {}
            }
        }
        self.err(
            "E0302",
            te.span,
            format!("unknown interface `{}`", self.sm.snippet(te.span)),
        );
        None
    }

    /// Registers generic parameters (names and bounds) and brings them into scope.
    pub fn register_generics(&mut self, gs: &'a [GenericParam]) -> Vec<(NodeId, Vec<DefId>)> {
        self.name_generics(gs);
        self.bound_generics(gs)
    }

    /// Names of generic parameters, plus the types of the value parameters.
    fn name_generics(&mut self, gs: &'a [GenericParam]) {
        let mut seen: HashSet<&str> = HashSet::new();
        for g in gs {
            if !seen.insert(&g.name.name) {
                self.err(
                    "E0303",
                    g.name.span,
                    format!("generic parameter `{}` is declared twice", g.name.name),
                );
            }
            self.types.param_names.insert(g.id, g.name.name.clone());
            self.gen_scope.push((g.name.name.clone(), g.id));
            if g.is_const {
                self.lend.value_params.insert(g.id, ERROR);
            }
        }
        for g in gs {
            if g.is_const {
                let t = self.value_param_ty(g);
                self.lend.value_params.insert(g.id, t);
            }
        }
    }

    /// Bounds of generic parameters that are already in scope.
    fn bound_generics(&mut self, gs: &'a [GenericParam]) -> Vec<(NodeId, Vec<DefId>)> {
        let mut out = Vec::new();
        for g in gs {
            let mut bs = Vec::new();
            for b in &g.bounds {
                if let Some(d) = self.resolve_bound(b) {
                    bs.push(d);
                    let tys = self.iface_targs(b, d);
                    if !tys.is_empty() {
                        self.bound_args.insert((g.id, d), tys);
                    }
                }
            }
            self.param_bounds.insert(g.id, bs.clone());
            out.push((g.id, bs));
        }
        out
    }

    /// Brings generics that are already registered into scope. Reports nothing.
    pub fn scope_generics(&mut self, gs: &'a [GenericParam]) {
        for g in gs {
            self.gen_scope.push((g.name.name.clone(), g.id));
        }
    }

    // ------------------------------------------------------------ interfaces

    /// `d` and everything it extends, each before its own parents.
    fn all_supers(&self, d: DefId, out: &mut Vec<DefId>, seen: &mut HashSet<DefId>) {
        let all = all_ifaces(&self.iface_info, d);
        work(2 * all.len(), &limits::INTERFACES);
        for d in all {
            if seen.insert(d) {
                out.push(d);
            }
        }
    }

    /// Registers the generic parameter names of every type and interface up front,
    /// because the first declaration can refer to the last one.
    pub fn collect_generics(&mut self) {
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            let gs = match self.defs[i].kind {
                DefKind::Interface { .. } => &self.iface_decl(d).generics,
                DefKind::Type { .. } => &self.type_decl(d).generics,
                _ => continue,
            };
            self.cur_mod = self.def(d).module;
            self.gen_scope.clear();
            self.name_generics(gs);
        }
        self.gen_scope.clear();
    }

    /// E0417 for cycles such as `interface A: B` with `interface B: A`.
    fn iface_circles(&mut self) {
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            let Some(info) = self.iface_info.get(&d) else {
                continue;
            };
            let start = info.supers.iter().map(|s| (*s, ())).collect();
            let all = walk_supers(
                &self.iface_info,
                Order::Listed,
                start,
                |_, _, _| (),
                |_, _, _| (),
            );
            work(2 * all.len(), &limits::INTERFACES);
            if all.iter().any(|(s, _)| *s == d) {
                let (name, span) = (self.def(d).name.clone(), self.def(d).span);
                let what = format!("interface `{name}` extends itself through another one");
                self.err("E0417", span, what);
                // Breaking the cycle here is enough for the others in it.
                if let Some(info) = self.iface_info.get_mut(&d) {
                    info.supers.clear();
                }
            }
        }
    }

    pub fn collect_ifaces(&mut self) {
        let members = self.members();
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            limits::at(self.defs[i].span);
            if !matches!(self.defs[i].kind, DefKind::Interface { .. }) {
                continue;
            }
            let decl = self.iface_decl(d);
            self.cur_mod = self.def(d).module;
            self.cur_type = None;
            self.in_iface = true;
            self.self_iface = Some(d);
            self.gen_scope.clear();
            self.scope_generics(&decl.generics);
            let generics = self.bound_generics(&decl.generics);
            let mut supers = Vec::new();
            for s in &decl.supers {
                if let Some(sd) = self.resolve_bound(s) {
                    if sd == d {
                        self.err("E0417", s.span, "an interface cannot extend itself");
                    } else {
                        let tys = self.iface_targs(s, sd);
                        if supers.contains(&sd) && self.iface_args.get(&(d, sd)) != Some(&tys) {
                            self.two_ways(s.span, d, sd);
                        }
                        self.iface_args.insert((d, sd), tys);
                        supers.push(sd);
                        if self.iface_decl(sd).is_unsafe && !decl.is_unsafe {
                            // Otherwise a type could get the promise through `d` without saying so.
                            let name = self.def(sd).name.clone();
                            self.err(
                                "E0749",
                                s.span,
                                format!(
                                    "`{}` extends the `unsafe interface` `{name}`, so it is declared with `unsafe interface` too",
                                    decl.name.name
                                ),
                            );
                        }
                    }
                }
            }
            let defs = members.get(&d).map_or(&[][..], |m| &m.0);
            let methods = decl
                .methods
                .iter()
                .zip(defs)
                .map(|(m, md)| (m.name.name.clone(), *md))
                .collect();
            let bound_only = self.iface_bound_only(d);
            self.iface_info.insert(
                d,
                IfaceInfo {
                    generics: generics.iter().map(|g| g.0).collect(),
                    supers,
                    methods,
                    bound_only,
                },
            );
        }
        self.in_iface = false;
        self.self_iface = None;
        self.gen_scope.clear();
        self.iface_circles();
        self.parents_of_ifaces();
    }

    /// Fills in the type arguments of every interface that an interface extends,
    /// transitively, in terms of its own parameters.
    fn parents_of_ifaces(&mut self) {
        let mut all = Vec::new();
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            let Some(info) = self.iface_info.get(&d) else {
                continue;
            };
            let first = info.supers.clone();
            let first = first.into_iter().filter_map(|s| {
                let args = self.iface_args.get(&(d, s))?;
                Some((s, args.clone()))
            });
            let me = self.types.intern(Ty::SelfTy);
            let (args, twice) = self.with_parents(first.collect(), me);
            if let Some(s) = twice {
                self.two_ways(self.def(d).span, d, s);
            }
            all.extend(args.into_iter().map(|(s, a)| ((d, s), a)));
        }
        self.iface_args.extend(all);
    }

    /// The given interfaces and everything they extend, with the type arguments each
    /// one gets, plus one that gets conflicting arguments, if any. `me` is the type or
    /// interface that has them. The conflict is E0417 (`two_ways`). In that case
    /// methods are still checked, against the arguments reached first when walking the
    /// lists from the end (see the tests `h13_same_names` and `h13_self`).
    fn with_parents(
        &mut self,
        todo: Vec<(DefId, Vec<TyId>)>,
        me: TyId,
    ) -> (HashMap<DefId, Vec<TyId>>, Option<DefId>) {
        let mut twice = None;
        // The walk borrows the interface table while we build arguments.
        let info = std::mem::take(&mut self.iface_info);
        let all = walk_supers(
            &info,
            Order::LastFirst,
            todo,
            |i, args: &Vec<TyId>, s| {
                let gs = info.get(&i).map(|x| x.generics.as_slice()).unwrap_or(&[]);
                let map: HashMap<NodeId, TyId> =
                    gs.iter().copied().zip(args.iter().copied()).collect();
                let given = self.iface_args.get(&(i, s)).cloned().unwrap_or_default();
                self.subst_all(&given, &map, me)
            },
            |i, have, args| {
                if have != args {
                    twice = Some(i);
                }
            },
        );
        work(2 * all.len(), &limits::INTERFACES);
        let out = all
            .into_iter()
            .filter(|(i, _)| info.contains_key(i))
            .collect();
        self.iface_info = info;
        (out, twice)
    }

    /// E0417: `d` has interface `i` twice, with different arguments.
    fn two_ways(&mut self, span: Span, d: DefId, i: DefId) {
        let (dn, iname) = (self.def(d).name.clone(), self.def(i).name.clone());
        self.err_help(
            "E0417",
            span,
            format!("`{dn}` gets `{iname}` twice, with different type arguments"),
            "an interface is there once for a type, so its methods have one meaning",
        );
    }

    /// Definitions created for the members of each type and interface, as
    /// (methods, variants).
    fn members(&self) -> HashMap<DefId, (Vec<DefId>, Vec<DefId>)> {
        let mut out: HashMap<DefId, (Vec<DefId>, Vec<DefId>)> = HashMap::new();
        for (i, d) in self.defs.iter().enumerate() {
            let id = DefId(i as u32);
            match d.kind {
                DefKind::Method { owner, .. } | DefKind::IfaceMethod { owner, .. } => {
                    out.entry(owner).or_default().0.push(id);
                }
                DefKind::Variant { owner, .. } => out.entry(owner).or_default().1.push(id),
                _ => {}
            }
        }
        out
    }

    // ------------------------------------------------------------ types

    /// Finds the base of every refined type before anything asks what a type is.
    /// Whether a field or a type argument holds a view must not depend on
    /// declaration order. This reports nothing and leaves the state we keep
    /// untouched: `collect_types` resolves the bases again and reports whatever
    /// is wrong with them.
    pub fn refined_bases(&mut self) {
        let diags = std::mem::take(&mut self.diags);
        let deferred = std::mem::take(&mut self.deferred);
        let aliases = (self.alias_cache.clone(), self.alias_busy.clone());
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            if !self.types.refined.contains_key(&d) {
                continue;
            }
            limits::at(self.defs[i].span);
            let decl = self.type_decl(d);
            let TypeBody::Alias { ty, .. } = &decl.body else {
                continue;
            };
            self.cur_mod = self.def(d).module;
            self.cur_type = Some(d);
            self.in_iface = false;
            self.self_iface = None;
            self.gen_scope.clear();
            self.scope_generics(&decl.generics);
            let b = self.resolve_ty(ty, false);
            self.types.refined.insert(d, b);
        }
        // A cyclic one gets no base, so that nothing can loop on it forever. The E0302
        // comes later, from `refines_itself`.
        let mut all: Vec<DefId> = self.types.refined.keys().copied().collect();
        all.sort();
        let cyclic: Vec<DefId> = all.into_iter().filter(|&d| self.base_reaches(d)).collect();
        for d in cyclic {
            self.types.refined.insert(d, ERROR);
        }
        self.gen_scope.clear();
        (self.alias_cache, self.alias_busy) = aliases;
        self.deferred = deferred;
        self.diags = diags;
    }

    /// Whether `d` is part of its own base, looking through type arguments and the
    /// bases of other refined types, like `refines_itself`.
    fn base_reaches(&self, d: DefId) -> bool {
        let mut seen = HashSet::new();
        let mut todo: Vec<TyId> = self.types.refined.get(&d).copied().into_iter().collect();
        while let Some(t) = todo.pop() {
            work(1, &limits::TYPES);
            if !seen.insert(t) {
                continue;
            }
            match self.types.get(t) {
                Ty::Adt(x, _) if *x == d => return true,
                Ty::Adt(x, args) => {
                    todo.extend(args.iter().copied());
                    todo.extend(self.types.refined.get(x).copied());
                }
                Ty::Iface(..) => {}
                _ => self.types.parts(t, &mut todo),
            }
        }
        false
    }

    pub fn collect_types(&mut self) {
        let members = self.members();
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            limits::at(self.defs[i].span);
            if !matches!(self.defs[i].kind, DefKind::Type { .. }) {
                continue;
            }
            let decl = self.type_decl(d);
            self.cur_mod = self.def(d).module;
            self.cur_type = Some(d);
            self.in_iface = false;
            self.self_iface = None;
            self.gen_scope.clear();
            self.scope_generics(&decl.generics);
            self.bound_generics(&decl.generics);
            let generics = ids(&decl.generics);
            let mut has_where = false;
            let shape = match &decl.body {
                TypeBody::Opaque => Shape::Opaque,
                TypeBody::Alias {
                    where_clause: None, ..
                } => Shape::Pending,
                TypeBody::Alias { ty, .. } => {
                    has_where = true;
                    // The condition applies to the base exactly as it's written here.
                    if let Some(g) = decl.generics.first() {
                        self.err_help(
                            "E0421",
                            g.name.span,
                            "a type with a condition cannot have generic parameters",
                            "write the type for the arguments you need: `type Names = [str] where ...`",
                        );
                    }
                    // `refined_bases` has already set the base in `types`.
                    let b = self.resolve_ty(ty, false);
                    Shape::Refined(b)
                }
                TypeBody::Members(ms) => {
                    let mut fields = Vec::new();
                    let mut variants = Vec::new();
                    let mut names: HashSet<&str> = HashSet::new();
                    let mut vi = 0usize;
                    let mut next_val: i128 = 0;
                    let mut used_vals: HashSet<i128> = HashSet::new();
                    let any_data = ms
                        .iter()
                        .any(|m| matches!(m, Member::Variant(v) if v.fields.is_some()));
                    for m in ms {
                        let (nm, sp) = match m {
                            Member::Field(f) => (&f.name.name, f.name.span),
                            Member::Variant(v) => (&v.name.name, v.name.span),
                            Member::Method(f) => (&f.name.name, f.name.span),
                        };
                        if !names.insert(nm) {
                            self.err(
                                "E0429",
                                sp,
                                format!("`{nm}` is declared more than once in this type"),
                            );
                        }
                        match m {
                            Member::Field(f) => {
                                if f.where_clause.is_some() {
                                    has_where = true;
                                }
                                fields.push(self.field_info(f, decl.is_view));
                            }
                            Member::Variant(v) => {
                                let vdef = members[&d].1[vi];
                                vi += 1;
                                let vfields = v.fields.as_ref().map(|fs| {
                                    fs.iter()
                                        .map(|f| {
                                            if f.where_clause.is_some() {
                                                has_where = true;
                                            }
                                            self.field_info(f, false)
                                        })
                                        .collect::<Vec<_>>()
                                });
                                if let Some(fs) = &v.fields {
                                    let mut seen: HashSet<&str> = HashSet::new();
                                    for f in fs {
                                        if !seen.insert(&f.name.name) {
                                            self.err(
                                                "E0429",
                                                f.name.span,
                                                format!(
                                                    "field `{}` is declared more than once",
                                                    f.name.name
                                                ),
                                            );
                                        }
                                    }
                                }
                                let mut value = next_val;
                                if let Some(e) = &v.value {
                                    if any_data {
                                        self.err(
                                            "E0430",
                                            e.span,
                                            "only choices without data can number their variants",
                                        );
                                    } else if let Some(n) = self.const_int(e) {
                                        value = n;
                                    }
                                }
                                // Its explicit number, or one more than the previous variant's.
                                if used_vals.contains(&value) {
                                    self.number_twice(v, value, &variants);
                                } else if !IntK::Int.fits(value) {
                                    let n = &v.name.name;
                                    self.err(
                                        "E0430",
                                        v.name.span,
                                        format!("`{n}` has number {value}, which is no `int`"),
                                    );
                                }
                                used_vals.insert(value);
                                next_val = value.saturating_add(1);
                                variants.push(VariantInfo {
                                    name: v.name.name.clone(),
                                    def: vdef,
                                    fields: vfields,
                                    value,
                                });
                            }
                            Member::Method(_) => {}
                        }
                    }
                    if !variants.is_empty() {
                        Shape::Choice(variants)
                    } else {
                        Shape::Record(fields)
                    }
                }
            };
            let mut impls = Vec::new();
            let mut impl_set = HashSet::new();
            let mut listed: HashSet<DefId> = HashSet::new();
            let mut given = Vec::new();
            for r in &decl.impls {
                if let Some(id) = self.resolve_bound(&r.ty) {
                    if !listed.insert(id) {
                        // A type implements each interface at most once (spec §26); Zex
                        // has no overloading.
                        let (tn, iname) = (decl.name.name.clone(), self.def(id).name.clone());
                        self.err_help(
                            "E0417",
                            r.ty.span,
                            format!("`{tn}` implements `{iname}` more than once"),
                            "a type implements an interface once; give the other operation a method name",
                        );
                        continue;
                    }
                    self.promises(decl, r, id);
                    let tys = self.iface_targs(&r.ty, id);
                    // Default method bodies aren't written with views in mind. This applies to
                    // the interface itself and to every interface it extends, with the type
                    // arguments given here.
                    let me = self.self_adt(d);
                    let (all, _) = self.with_parents(vec![(id, tys.clone())], me);
                    let mut all: Vec<(DefId, Vec<TyId>)> = all.into_iter().collect();
                    all.sort_by_key(|(i, _)| (*i != id, i.0));
                    let found = all.iter().find_map(|(i, args)| {
                        let bodies = self.iface_decl(*i).methods.iter().any(|m| m.body.is_some());
                        let v = args.iter().find(|&&t| bodies && self.has_view(t))?;
                        Some((*i, *v))
                    });
                    if let Some((i, v)) = found {
                        let (v, iname) = (self.tn(v), self.def(i).name.clone());
                        self.err_help(
                            "E0727",
                            r.ty.span,
                            format!("{v} is a view type: `{iname}` has default methods, which cannot have one"),
                            "use an interface whose methods have no body",
                        );
                    }
                    given.push((id, tys));
                    self.all_supers(id, &mut impls, &mut impl_set);
                }
            }
            let me = self.self_adt(d);
            let (args, twice) = self.with_parents(given, me);
            if let Some(i) = twice {
                self.two_ways(decl.name.span, d, i);
            }
            self.iface_args
                .extend(args.into_iter().map(|(i, a)| ((d, i), a)));
            let wk = self.wk();
            let is_copy = impls.contains(&wk.copy)
                || match &shape {
                    // A view without `mut` and `own` fields is a copy type (spec §19).
                    Shape::Record(fs) => decl.is_view && fs.iter().all(|f| f.mode == Mode::Read),
                    // A choice without data is just a number, unless it has a `Drop`.
                    Shape::Choice(vs) => {
                        vs.iter().all(|v| v.fields.is_none()) && !impls.contains(&wk.drop)
                    }
                    Shape::Refined(_) | Shape::Pending | Shape::Opaque => false,
                };
            let own = members.get(&d).map_or(&[][..], |m| &m.0);
            let methods = own.iter().map(|&m| (self.def(m).name.clone(), m));
            let methods = methods.collect();
            self.type_info.insert(
                d,
                TypeInfo {
                    generics,
                    shape,
                    methods,
                    impls,
                    is_copy,
                    has_where,
                    is_view: decl.is_view,
                    layout: Layout::default(),
                },
            );
            if let TypeBody::Alias { ty, .. } = &decl.body {
                self.refines_itself(d, ty.span);
            }
            self.type_layout(d);
        }
        self.cur_type = None;
        self.gen_scope.clear();
    }

    /// E0430: two variants share a number, so a `match` couldn't tell them apart.
    fn number_twice(&mut self, v: &Variant, n: i128, before: &[VariantInfo]) {
        let Some(first) = before.iter().find(|x| x.value == n) else {
            return;
        };
        let (a, b) = (&first.name, &v.name.name);
        let what = format!("variant number {n} is used twice: by `{a}` and by `{b}`");
        if v.value.is_some() {
            self.err("E0430", v.name.span, what);
        } else {
            let help = "a variant without a number has the one after the variant before it";
            self.err_help("E0430", v.name.span, what, help);
        }
    }

    /// E0749: an `unsafe interface`, and only that, is implemented with `unsafe`.
    fn promises(&mut self, decl: &TypeDecl, r: &ImplRef, iface: DefId) {
        let needs = self.iface_decl(iface).is_unsafe;
        if needs == r.is_unsafe {
            return;
        }
        let (tn, iname) = (&decl.name.name, self.def(iface).name.clone());
        let (what, help) = if needs {
            (
                format!("`{iname}` is an `unsafe interface`, and `{tn}` does not say that it keeps what it asks for"),
                format!("write `type {tn}: unsafe {iname}` when it does"),
            )
        } else {
            (
                format!("`{iname}` is a safe interface: there is nothing to promise"),
                format!("write `type {tn}: {iname}`"),
            )
        };
        self.err_help("E0749", r.ty.span, what, help);
    }

    /// E0302: `type A = A where ...`, also by way of other refined types or wrapped in
    /// something, as in `type A = (A, int) where ...`. Only a type with fields or
    /// variants can contain itself (spec §16.7). The error is reported for whichever
    /// type in the cycle is collected last.
    fn refines_itself(&mut self, d: DefId, span: Span) {
        let Some(b) = self.refined_base(d) else {
            return;
        };
        let mut seen = HashSet::new();
        let mut todo = vec![b];
        while let Some(t) = todo.pop() {
            work(1, &limits::TYPES);
            if !seen.insert(t) {
                continue;
            }
            match self.ty(t) {
                Ty::Adt(x, _) if x == d => {
                    let name = self.def(d).name.clone();
                    self.err_help(
                        "E0302",
                        span,
                        format!("type `{name}` refers to itself"),
                        "a type with `where` is another type with a condition; only a field can hold the type it is in",
                    );
                    if let Some(ti) = self.type_info.get_mut(&d) {
                        ti.shape = Shape::Refined(ERROR);
                    }
                    self.types.refined.insert(d, ERROR);
                    return;
                }
                // Type arguments count too (`type E = G<E> where ...`): a refined type is laid out
                // as its base, which would then be infinite.
                Ty::Adt(x, args) => {
                    todo.extend(args);
                    todo.extend(self.refined_base(x));
                }
                Ty::Iface(..) => {}
                _ => self.types.parts(t, &mut todo),
            }
        }
    }

    fn field_info(&mut self, f: &'a Field, in_view: bool) -> FieldInfo {
        let ty = self.resolve_ty(&f.ty, false);
        if !in_view && self.has_view(ty) {
            self.err_help(
                "E0726",
                f.ty.span,
                format!(
                    "a field of an ordinary type cannot hold a view ({})",
                    self.tn(ty)
                ),
                "make the type a `view type`, or store the data the view borrows",
            );
        }
        if f.mode != Mode::Read && !in_view {
            self.err_help(
                "E0729",
                f.name.span,
                "only a field of a `view type` can be `mut` or `own`",
                "declare the type with `view type`, or remove the mode",
            );
        }
        FieldInfo {
            name: f.name.name.clone(),
            ty,
            id: f.id,
            is_pub: f.is_pub,
            has_default: f.default.is_some(),
            has_where: f.where_clause.is_some(),
            mode: if in_view { f.mode } else { Mode::Read },
        }
    }

    // ------------------------------------------------------------ signatures

    /// Sets up the declaration context of a function: module, owner type, generics.
    pub fn enter_fn_context(&mut self, d: DefId) {
        let def = self.def(d).clone();
        self.cur_mod = def.module;
        self.gen_scope.clear();
        self.cur_type = None;
        self.in_iface = false;
        self.self_iface = None;
        match def.kind {
            DefKind::Method { owner, .. } => {
                self.cur_type = Some(owner);
                let gs = &self.type_decl(owner).generics;
                self.scope_generics(gs);
            }
            DefKind::IfaceMethod { owner, .. } => {
                self.in_iface = true;
                self.self_iface = Some(owner);
                let gs = &self.iface_decl(owner).generics;
                self.scope_generics(gs);
            }
            _ => {}
        }
    }

    pub fn collect_sigs(&mut self) {
        for i in 0..self.defs.len() {
            let d = DefId(i as u32);
            limits::at(self.defs[i].span);
            if !matches!(
                self.defs[i].kind,
                DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::IfaceMethod { .. }
            ) {
                continue;
            }
            self.enter_fn_context(d);
            let f = self.fn_decl(d);
            let in_type = matches!(
                self.defs[i].kind,
                DefKind::Method { .. } | DefKind::IfaceMethod { .. }
            );
            let generics = self.register_generics(&f.generics);
            let mut self_mode = None;
            let mut params = Vec::new();
            let mut seen_default = false;
            let mut names: HashSet<&str> = HashSet::new();
            for (k, p) in f.params.iter().enumerate() {
                if p.is_self {
                    if k != 0 || !in_type {
                        self.err(
                            "E0424",
                            p.name.span,
                            "`self` can only be the first parameter of a method",
                        );
                    } else {
                        self_mode = Some(p.mode);
                    }
                    continue;
                }
                if !names.insert(&p.name.name) {
                    self.err(
                        "E0303",
                        p.name.span,
                        format!("parameter `{}` is declared twice", p.name.name),
                    );
                }
                let ty = match &p.ty {
                    Some(t) => self.resolve_ty(t, true),
                    None => ERROR,
                };
                if p.default.is_some() {
                    seen_default = true;
                    if p.mode == Mode::Mut {
                        self.err(
                            "E0425",
                            p.name.span,
                            "a `mut` parameter cannot have a default value",
                        );
                    }
                } else if seen_default {
                    self.err(
                        "E0425",
                        p.name.span,
                        "parameters without a default must come before those with one",
                    );
                }
                params.push(ParamInfo {
                    name: p.name.name.clone(),
                    id: p.id,
                    mode: p.mode,
                    ty,
                    has_default: p.default.is_some(),
                    has_where: p.where_clause.is_some(),
                });
            }
            let ret = self.resolve_ret(&f.ret);
            if f.is_extern || f.variadic {
                self.extern_sig(f, &params, ret);
            } else if f.body.is_none()
                && lang_name(&f.annotations, self.is_lib(DefId(i as u32))).is_none()
                && !matches!(self.defs[i].kind, DefKind::IfaceMethod { .. })
            {
                self.err("E0426", f.name.span, "function has no body");
            }
            self.fn_sigs.insert(
                d,
                FnSig {
                    generics,
                    self_mode,
                    params,
                    ret,
                },
            );
        }
        self.gen_scope.clear();
        self.cur_type = None;
        self.in_iface = false;
        self.self_iface = None;
    }

    // ------------------------------------------------------------ conformance

    pub fn check_conformance(&mut self) {
        let wk = self.wk();
        let automatic = [wk.display, wk.eq, wk.hash, wk.clone, wk.copy];
        self.parents_agree();
        let tys: Vec<DefId> = self.type_info.keys().copied().collect();
        let mut tys = tys;
        tys.sort();
        for d in tys {
            let impls = self.type_info[&d].impls.clone();
            let self_ty = self.self_adt(d);
            let tspan = self.def(d).span;
            let tname = self.def(d).name.clone();
            self.fixed_names(d);
            if matches!(self.type_info[&d].shape, Shape::Refined(_)) && !impls.is_empty() {
                self.err("E0417", tspan, "a refined type cannot implement interfaces");
                continue;
            }
            self.one_meaning(d, self_ty);
            for &iface in &impls {
                let methods = self.iface_info[&iface].methods.clone();
                for (mname, mdef) in methods {
                    let own = self.type_info[&d].methods.get(&mname).copied();
                    match own {
                        Some(od) if matches!(self.def(od).kind, DefKind::Method { .. }) => {
                            if self.fn_decl(od).qual == FnQual::Unsafe
                                && self.fn_decl(mdef).qual != FnQual::Unsafe
                            {
                                let iname = self.def(iface).name.clone();
                                let sp = self.def(od).span;
                                self.err(
                                    "E0741",
                                    sp,
                                    format!(
                                        "`{mname}` is an `unsafe fc` and cannot be the `{mname}` of interface `{iname}`, which is safe to call"
                                    ),
                                );
                            }
                            if !self.sig_matches(od, mdef, self_ty, (d, iface)) {
                                let iname = self.def(iface).name.clone();
                                let sp = self.def(od).span;
                                self.err(
                                    "E0414",
                                    sp,
                                    format!(
                                        "method `{mname}` does not match its declaration in interface `{iname}`"
                                    ),
                                );
                            }
                        }
                        Some(_) => {}
                        None => {
                            if let Some(body) = self.given_body(d, &mname) {
                                self.type_info
                                    .get_mut(&d)
                                    .unwrap()
                                    .methods
                                    .insert(mname.clone(), body);
                            } else if !automatic.contains(&iface)
                                || (iface == wk.clone && impls.contains(&wk.drop))
                            {
                                let iname = self.def(iface).name.clone();
                                self.err(
                                    "E0414",
                                    tspan,
                                    format!(
                                        "`{tname}` is missing method `{mname}` required by interface `{iname}`"
                                    ),
                                );
                            }
                        }
                    }
                }
            }
            // A view with a `mut` field can only have a hand-written `clone`, whatever its
            // type arguments are.
            let wants =
                impls.contains(&wk.clone) && !self.type_info[&d].methods.contains_key("clone");
            if let Some(by) = self.holds_mut_in(self_ty, true).filter(|_| wants) {
                let why = &by.why;
                self.err_help(
                    "E0417",
                    tspan,
                    format!(
                        "`{tname}` cannot implement `Clone`: {why}, and only one can borrow that"
                    ),
                    "remove `Clone`: a view with a `mut` field moves",
                );
                continue;
            }
            // The compiler-generated ones need every field to have it. For a generic type
            // that's checked at each use instead.
            if self.type_info[&d].generics.is_empty() {
                for (iface, name) in [(wk.clone, "clone"), (wk.eq, "eq"), (wk.hash, "hash")] {
                    let listed = impls.contains(&iface) && !impls.contains(&wk.drop);
                    let written = self.type_info[&d].methods.contains_key(name);
                    if listed && !written && !self.implements(self_ty, iface) {
                        let iname = self.def(iface).name.clone();
                        self.err_help(
                            "E0417",
                            tspan,
                            format!("`{tname}` cannot implement `{iname}`: not every field has it"),
                            format!("write `fc {name}` yourself, or remove `{iname}`"),
                        );
                    }
                }
            }
            if self.type_info[&d].is_copy && impls.contains(&wk.drop) {
                if self.type_info[&d].is_view && !impls.contains(&wk.copy) {
                    self.err_help(
                        "E0733",
                        tspan,
                        format!("`{tname}` is copied, so it cannot have `Drop`"),
                        "a view with only copied fields and read borrows is copied (§19): give it an `own` or a `mut` field",
                    );
                    continue;
                }
                self.err_help(
                    "E0733",
                    tspan,
                    format!("`{tname}` cannot be both `Copy` and `Drop`"),
                    "a value with `Drop` has one owner; remove `Copy`",
                );
                continue;
            }
            // A view of only copied fields and read borrows is copied (spec §19).
            if self.type_info[&d].is_view {
                let all_read = match &self.type_info[&d].shape {
                    Shape::Record(fs) => fs.iter().all(|f| f.mode == Mode::Read),
                    _ => false,
                };
                if all_read {
                    if let Some(ti) = self.type_info.get_mut(&d) {
                        ti.is_copy = true;
                    }
                }
            }
        }
        self.copy_fixed_point();
    }

    /// Decides which of the types that claim to be `Copy` really are. This is a least
    /// fixed point: every type starts out as moving and becomes `Copy` once all of its
    /// fields are. A recursive type, even through other types, never gets there. The
    /// recursive part is boxed, and a box can't be copied bitwise.
    fn copy_fixed_point(&mut self) {
        let mut claimed: Vec<DefId> = self
            .type_info
            .iter()
            .filter(|(_, ti)| ti.is_copy && self.copy_fields(ti).is_some())
            .map(|(d, _)| *d)
            .collect();
        claimed.sort();
        for d in &claimed {
            if let Some(ti) = self.type_info.get_mut(d) {
                ti.is_copy = false;
            }
        }
        loop {
            limits::scan(claimed.len());
            let mut more = false;
            for &d in &claimed {
                if !self.type_info[&d].is_copy && self.copy_fault(d).is_none() {
                    self.type_info.get_mut(&d).unwrap().is_copy = true;
                    more = true;
                }
            }
            if !more {
                break;
            }
        }
        let faults: Vec<_> = claimed
            .into_iter()
            .filter(|d| !self.type_info[d].is_copy)
            .map(|d| (d, self.copy_fault(d)))
            .collect();
        for (d, fault) in faults {
            // The program is already rejected. Treat the type as `Copy` anyway, so that we
            // don't also report every value of it that gets moved.
            self.type_info.get_mut(&d).unwrap().is_copy = true;
            let tspan = self.def(d).span;
            let tname = self.def(d).name.clone();
            match fault {
                Some((f, None)) => self.err_help(
                    "E0417",
                    tspan,
                    format!(
                        "`{tname}` cannot implement `Copy`: field `{f}` is `mut`, and only one can borrow that"
                    ),
                    "remove `Copy`: a view with a `mut` field moves",
                ),
                Some((f, Some(t))) => {
                    let msg = format!(
                        "`{tname}` cannot implement `Copy`: field `{f}` has type {}, which moves",
                        self.tn(t)
                    );
                    if self.copy_reaches(d, t) {
                        self.err_help(
                            "E0417",
                            tspan,
                            msg,
                            "a type that holds itself keeps that part in a box, which is not copied by its bits",
                        );
                    } else {
                        self.err("E0417", tspan, msg);
                    }
                }
                None => {}
            }
        }
    }

    /// The fields that matter for `Copy`; `None` if there aren't any.
    fn copy_fields(&self, ti: &TypeInfo) -> Option<Vec<FieldInfo>> {
        let fs: Vec<FieldInfo> = match &ti.shape {
            Shape::Record(fs) => fs.clone(),
            Shape::Choice(vs) => vs
                .iter()
                .flat_map(|v| v.fields.clone().unwrap_or_default())
                .collect(),
            Shape::Refined(_) | Shape::Opaque | Shape::Pending => return None,
        };
        // Whatever a view borrows for reading can be shared by two readers.
        let fs: Vec<FieldInfo> = fs
            .into_iter()
            .filter(|f| !(ti.is_view && f.mode == Mode::Read))
            .collect();
        (!fs.is_empty()).then_some(fs)
    }

    /// The first field that currently keeps `d` from being `Copy`: its name, plus its
    /// type if it's one that moves (`None` if the field is `mut`).
    fn copy_fault(&self, d: DefId) -> Option<(String, Option<TyId>)> {
        let ti = &self.type_info[&d];
        if let Some(f) = ti.mut_field() {
            return Some((f.name.clone(), None));
        }
        for f in self.copy_fields(ti).unwrap_or_default() {
            if !self.is_copy(f.ty) {
                return Some((f.name, Some(f.ty)));
            }
        }
        None
    }

    /// Whether a `t` can contain a `d`.
    fn copy_reaches(&self, d: DefId, t: TyId) -> bool {
        let mut seen = HashSet::new();
        let mut todo = vec![t];
        while let Some(t) = todo.pop() {
            work(1, &limits::TYPES);
            if !seen.insert(t) {
                continue;
            }
            let t = self.types.base(t);
            match self.ty(t) {
                Ty::Adt(x, _) if x == d => return true,
                Ty::Adt(x, _) => {
                    self.types.parts(t, &mut todo);
                    if let Some(ti) = self.type_info.get(&x) {
                        todo.extend(
                            self.copy_fields(ti)
                                .unwrap_or_default()
                                .iter()
                                .map(|f| f.ty),
                        );
                    }
                }
                _ => self.types.parts(t, &mut todo),
            }
        }
        false
    }

    /// The default body for method `name`, which type `d` doesn't define
    /// itself, from the interfaces of `d`. An interface takes precedence over
    /// the ones it extends.
    fn given_body(&mut self, d: DefId, name: &str) -> Option<DefId> {
        let mut found: Vec<(DefId, DefId)> = Vec::new();
        for &i in &self.type_info[&d].impls {
            for (n, m) in &self.iface_info[&i].methods {
                if n == name && self.fn_decl(*m).body.is_some() {
                    found.push((i, *m));
                }
            }
        }
        let all: Vec<DefId> = found.iter().map(|f| f.0).collect();
        found.retain(|(i, _)| !all.iter().any(|x| x != i && self.iface_extends(*x, *i)));
        if let [(a, _), (b, _), ..] = found[..] {
            let (a, b) = (self.def(a).name.clone(), self.def(b).name.clone());
            let (span, tname) = (self.def(d).span, self.def(d).name.clone());
            self.err_help(
                "E0414",
                span,
                format!("`{a}` and `{b}` both have a body for the method `{name}` of `{tname}`"),
                format!("write `{name}` in `{tname}`"),
            );
        }
        found.first().map(|f| f.1)
    }

    /// Methods are found by name, so methods with the same name in different interfaces
    /// of a type are one method and must have the same signature. Every type has
    /// `Display` and `Eq`, and most have `Clone`, without declaring them.
    fn one_meaning(&mut self, d: DefId, me: TyId) {
        let wk = self.wk();
        let mut all = self.type_info[&d].impls.clone();
        // What `bytes` and the like have is known without looking at `lib/`.
        if !self.types.lang.contains_key(&d) {
            for i in [wk.display, wk.eq, wk.clone] {
                if !all.contains(&i) && (i != wk.clone || self.clones_itself(d)) {
                    all.push(i);
                }
            }
        }
        self.no_other_drop(d, &all);
        self.same_names(d, me, &all);
        // `same_names` doesn't cover interfaces that the type didn't list.
        for &i in &all {
            if self.type_info[&d].impls.contains(&i) {
                continue;
            }
            let Some((name, m)) = self.iface_info[&i].methods.first().cloned() else {
                continue;
            };
            let own = self.type_info[&d].methods.get(&name).copied();
            if let Some(own) = own.filter(|&o| !self.sig_matches(o, m, me, (d, i))) {
                let (iname, sp) = (self.def(i).name.clone(), self.def(own).span);
                self.err_help(
                    "E0414",
                    sp,
                    format!("every type has `{iname}`, whose method is `{name}`: this one has another signature"),
                    format!("give it another name, or the signature of `{name}` in `{iname}`"),
                );
            }
        }
    }

    /// E0414: methods that syntax calls by name have a fixed signature, and we
    /// check it at the declaration rather than at each use. Loops call `each`,
    /// `each_mut` or `drain`, and `a[i..]` calls `len`. All other names the
    /// compiler calls (`to_str`, `eq`, `clone`, `hash`, `drop`, `compare`,
    /// `contains`, `at`, `put`, `message`…) belong to an interface and are
    /// checked along with it.
    fn fixed_names(&mut self, d: DefId) {
        let mut ms: Vec<(String, DefId)> = self.type_info[&d]
            .methods
            .iter()
            .map(|(n, &m)| (n.clone(), m))
            .collect();
        ms.sort();
        for (name, m) in ms {
            let (want, how) = match name.as_str() {
                "each" => (Mode::Read, "fc each(self): Seq<T>"),
                "each_mut" => (Mode::Mut, "fc each_mut(mut self): Seq<mut T>"),
                "drain" => (Mode::Own, "fc drain(own self): Seq<own T>"),
                "len" => (Mode::Read, "fc len(self): int"),
                _ => continue,
            };
            let Some(s) = self.fn_sigs.get(&m) else {
                continue;
            };
            let ret = match self.types.get(s.ret) {
                _ if name == "len" => s.ret == INT,
                // The `each` of a channel gives away what it receives (spec §29). `drain` may lend
                // its elements too, as in `fc drain(own self): Seq<int>`, where the loop has each
                // one for a single iteration.
                Ty::Seq(_, em) => {
                    let gives = *em == Mode::Own && self.mods[self.def(d).module].is_lib;
                    *em == want || name == "drain" && *em == Mode::Read || name == "each" && gives
                }
                _ => false,
            };
            let ok = s.self_mode == Some(want) && s.params.is_empty() && s.generics.is_empty();
            if !(ok && ret) {
                let sp = self.def(m).span;
                self.err_help(
                    "E0414",
                    sp,
                    format!("the language calls `{name}` by its name, so its signature is fixed"),
                    format!("write `{how}`, or give the method another name"),
                );
            }
        }
    }

    /// Whether the compiler can generate a `clone` for `d`.
    fn clones_itself(&self, d: DefId) -> bool {
        if self.has_drop(d) || self.type_info[&d].mut_field().is_some() {
            return false;
        }
        let fields: Vec<TyId> = match &self.type_info[&d].shape {
            Shape::Record(fs) => fs.iter().map(|f| f.ty).collect(),
            Shape::Choice(vs) => {
                let fs = vs.iter().flat_map(|v| v.fields.iter().flatten());
                fs.map(|f| f.ty).collect()
            }
            Shape::Refined(b) => vec![*b],
            Shape::Pending | Shape::Opaque => Vec::new(),
        };
        fields.into_iter().all(|f| self.part_clones(f))
    }

    /// E0414: some interface other than `Drop` also has a `drop`. Calling that one
    /// would run the `drop` of `Drop`, which then runs a second time on its own.
    fn no_other_drop(&mut self, d: DefId, all: &[DefId]) {
        let wk = self.wk();
        if !all.contains(&wk.drop) {
            return;
        }
        for &i in all {
            let has = self.iface_info[&i].methods.iter().any(|(n, _)| n == "drop");
            if i != wk.drop && has {
                let (tn, iname) = (self.def(d).name.clone(), self.def(i).name.clone());
                self.err_help(
                    "E0414",
                    self.def(d).span,
                    format!("`{tn}` has `Drop`, so it cannot have the method `drop` of `{iname}`"),
                    "nobody calls the `drop` of `Drop`: give the method of the interface another name",
                );
            }
        }
    }

    /// Same for an interface and what it extends: one signature per name.
    fn parents_agree(&mut self) {
        let mut ds: Vec<DefId> = self.iface_info.keys().copied().collect();
        ds.sort();
        let me = self.types.intern(Ty::SelfTy);
        for d in ds {
            let mut all = Vec::new();
            self.all_supers(d, &mut all, &mut HashSet::new());
            if all.len() > 1 {
                self.self_iface = Some(d);
                self.no_other_drop(d, &all);
                self.same_names(d, me, &all);
            }
        }
        self.self_iface = None;
    }

    /// E0414 if two methods in the interfaces `all` of `d` share a name but not a
    /// signature. `d` is a type or an interface.
    fn same_names(&mut self, d: DefId, me: TyId, all: &[DefId]) {
        let mut first: HashMap<String, (DefId, DefId)> = HashMap::new();
        for &i in all {
            for (name, m) in self.iface_info[&i].methods.clone() {
                let Some(&(j, n)) = first.get(&name) else {
                    first.insert(name, (i, m));
                    continue;
                };
                // Already reported where one of them extends the other.
                if i == j
                    || (d != i && d != j && (self.iface_extends(i, j) || self.iface_extends(j, i)))
                {
                    continue;
                }
                let (a, b) = (self.iface_map(d, i), self.iface_map(d, j));
                let qual = |c: &Self, m| c.fn_decl(m).qual == FnQual::Unsafe;
                if self.same_sig(m, &a, n, &b, me)
                    && self.same_sig(n, &b, m, &a, me)
                    && qual(self, m) == qual(self, n)
                {
                    continue;
                }
                let (dn, i, j) = (
                    self.def(d).name.clone(),
                    self.def(i).name.clone(),
                    self.def(j).name.clone(),
                );
                self.err_help(
                    "E0414",
                    self.def(d).span,
                    format!("`{dn}` gets a method `{name}` from `{j}` and another one from `{i}`, with another signature"),
                    "a method is called by its name: give one of them another name",
                );
            }
        }
    }

    /// Maps the type parameters of interface `i` to what they are in `d`.
    fn iface_map(&self, d: DefId, i: DefId) -> HashMap<NodeId, TyId> {
        let gs = self.iface_info[&i].generics.iter().copied();
        let args = self.iface_args.get(&(d, i)).cloned().unwrap_or_default();
        gs.zip(args).collect()
    }

    /// Whether a type's method has the signature the interface declares.
    fn sig_matches(&mut self, own: DefId, decl: DefId, me: TyId, imp: (DefId, DefId)) -> bool {
        let map = self.iface_map(imp.0, imp.1);
        self.same_sig(own, &HashMap::new(), decl, &map, me)
    }

    /// Whether method `a` can be called the way `b` is declared: same parameters and
    /// result, and `a` has no stricter bounds on its type parameters. The maps cover
    /// the type parameters in scope around each of them. `me` is `Self` in both.
    fn same_sig(
        &mut self,
        a: DefId,
        amap: &HashMap<NodeId, TyId>,
        b: DefId,
        bmap: &HashMap<NodeId, TyId>,
        me: TyId,
    ) -> bool {
        let x = self.fn_sigs[&a].clone();
        let y = self.fn_sigs[&b].clone();
        if x.self_mode != y.self_mode
            || x.params.len() != y.params.len()
            || x.generics.len() != y.generics.len()
        {
            return false;
        }
        // Rename the parameters of `a` to those of `b`.
        let mut amap = amap.clone();
        let gs = x.generics.iter().zip(&y.generics);
        for (&(g, _), &(h, _)) in gs {
            let kind = |c: &Self, g| c.lend.value_params.get(&g).copied();
            if kind(self, g) != kind(self, h) {
                return false;
            }
            let t = self.types.intern(Ty::Param(h));
            amap.insert(g, t);
        }
        let same = |c: &mut Self, p: TyId, q: TyId| {
            let p = c.types.subst(p, &amap, Some(me));
            let q = c.types.subst(q, bmap, Some(me));
            p == q || c.types.contains_error(p) || c.types.contains_error(q)
        };
        for (p, q) in x.params.iter().zip(&y.params) {
            if p.mode != q.mode || !same(self, p.ty, q.ty) {
                return false;
            }
        }
        if !same(self, x.ret, y.ret) {
            return false;
        }
        for ((g, bounds), (h, _)) in x.generics.iter().zip(&y.generics) {
            let t = self.types.intern(Ty::Param(*h));
            for i in bounds {
                let want = self.bound_args.get(&(*g, *i)).cloned().unwrap_or_default();
                let want = self.subst_all(&want, &amap, me);
                let have = self.impl_args(t, *i).unwrap_or_default();
                let have = self.subst_all(&have, bmap, me);
                if !self.implements(t, *i) || want != have {
                    return false;
                }
            }
        }
        true
    }

    // ------------------------------------------------------------ main and tests

    pub fn find_main(&mut self) {
        for (i, root) in self.roots.clone().into_iter().enumerate() {
            let file = self.mods[root].ast.file;
            let main = self.mod_defs[root].get("main").copied();
            match main {
                Some(d) if matches!(self.def(d).kind, DefKind::Fn { .. }) => {
                    let sig = self.fn_sigs[&d].clone();
                    let ok_ret = sig.ret == VOID || sig.ret == self.types.res(VOID, self.error_ty);
                    if !sig.params.is_empty() || !sig.generics.is_empty() || !ok_ret {
                        let sp = self.def(d).span;
                        self.err_help(
                            "E0309",
                            sp,
                            "`main` must take no parameters and return nothing or `!`",
                            "write `fc main()` or `fc main() !`",
                        );
                    }
                    if i == 0 {
                        self.main = Some(d);
                    }
                }
                Some(d) if self.require_main => {
                    let sp = self.def(d).span;
                    self.err("E0309", sp, "`main` must be a function");
                }
                None if self.require_main => {
                    self.err_help(
                        "E0309",
                        Span::new(file, 0, 0),
                        "no `main` function in the entry file",
                        "add `fc main() { ... }`",
                    );
                }
                _ => {}
            }
        }
    }

    pub fn collect_tests(&mut self) {
        let mods = self.mods;
        for &m in &self.test_modules.clone() {
            let mut names: HashSet<&str> = HashSet::new();
            for (i, item) in mods[m].ast.items.iter().enumerate() {
                let ItemKind::Test(t) = &item.kind else {
                    continue;
                };
                if !names.insert(&t.name) {
                    self.err(
                        "E0303",
                        t.name_span,
                        format!(
                            "test \"{}\" is defined more than once in this module",
                            t.name
                        ),
                    );
                }
                let mut skip = None;
                for a in &item.annotations {
                    if a.path.len() == 1 && a.path[0].name == "skip" {
                        let reason = a
                            .args
                            .as_ref()
                            .and_then(|args| args.first())
                            .and_then(|arg| match &arg.value.expr.kind {
                                ExprKind::Str(parts) => Some(
                                    parts
                                        .iter()
                                        .map(|p| match p {
                                            StrPart::Text(s) => s.clone(),
                                            StrPart::Interp { .. } => String::new(),
                                        })
                                        .collect::<String>(),
                                ),
                                _ => None,
                            })
                            .unwrap_or_default();
                        skip = Some(reason);
                    }
                }
                self.tests.push(TestInfo {
                    module: m,
                    item: i,
                    name: t.name.clone(),
                    skip,
                });
            }
        }
    }
}

trait IntoId {
    fn into_id(self, c: &mut Checker) -> TyId;
}

impl IntoId for Ty {
    fn into_id(self, c: &mut Checker) -> TyId {
        c.types.intern(self)
    }
}
