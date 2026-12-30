//! `unsafe`, the C boundary and memory layout (spec §22, §23, §25.1).

use std::collections::HashSet;

use zex_syntax::ast::*;
use zex_syntax::limits::{self, work};
use zex_syntax::manifest::{lib_name, LIB_NAME};
use zex_syntax::Span;

use crate::checker::*;
use crate::program::*;
use crate::types::*;

/// Integer types in `std.c`, by name. `c_char` and `c_long` aren't listed because
/// they depend on the target.
const C_INTS: &[(&str, IntK)] = &[
    ("c_schar", IntK::I8),
    ("c_uchar", IntK::U8),
    ("c_short", IntK::I16),
    ("c_ushort", IntK::U16),
    ("c_int", IntK::I32),
    ("c_uint", IntK::U32),
    ("c_longlong", IntK::I64),
    ("c_ulonglong", IntK::U64),
];

/// The argument of `@align(n)`: a power of two up to 65536.
pub fn align_arg(a: &Annotation) -> Option<u32> {
    let n = match a.args.as_deref() {
        Some([x]) if x.name.is_none() => match x.value.expr.kind {
            ExprKind::Int(v) => v,
            _ => return None,
        },
        _ => return None,
    };
    (n.is_power_of_two() && n <= 1 << 16).then_some(n as u32)
}

impl<'a> Checker<'a> {
    /// E0740: `what` is used outside `unsafe` (spec §22.1).
    pub fn need_unsafe(&mut self, span: Span, what: &str) {
        if self.cx.in_unsafe {
            return;
        }
        self.err_help(
            "E0740",
            span,
            format!("{what} needs `unsafe`"),
            "put it in `unsafe { ... }` with a comment `// SAFETY: ...`",
        );
    }

    /// E0741: an `unsafe fc`, or a compiler-generated function, is
    /// used as a value.
    pub fn unsafe_value(&mut self, d: DefId, span: Span) {
        let name = self.def(d).name.clone();
        self.err_help(
            "E0741",
            span,
            format!("`{name}` cannot be used as a value"),
            format!(
                "wrap the call: `fc(x) {{ {name}(x) }}`, in `unsafe` when `{name}` is `unsafe`"
            ),
        );
    }

    /// `*c_char`, the type of `c"..."` (spec §23).
    pub fn c_char_ptr(&mut self) -> TyId {
        let k = if self.c_char_unsigned {
            IntK::U8
        } else {
            IntK::I8
        };
        let c = self.types.int(k);
        self.types.intern(Ty::Raw(c))
    }

    // ------------------------------------------------------------ layout

    /// Reads `@repr`, `@packed` and `@align` on type `d` (spec §25.1).
    pub fn type_layout(&mut self, d: DefId) {
        let DefKind::Type { item } = self.def(d).kind else {
            return;
        };
        let item = self.item(self.def(d).module, item);
        let mut l = Layout::default();
        for a in &item.annotations {
            if a.is("repr") {
                self.repr_of(d, a, &mut l);
            } else if a.is("packed") {
                if a.args.is_some() {
                    self.err("E0744", a.span, "`@packed` takes no arguments");
                }
                if self.is_record(d) {
                    l.packed = true;
                } else {
                    self.err("E0744", a.span, "`@packed` is only for records");
                }
            } else if a.is("align") {
                match self.align_of_ann(a) {
                    Some(n) if self.is_record(d) => l.align = Some(n),
                    Some(_) => self.err("E0744", a.span, "`@align` is only for records"),
                    None => {}
                }
            }
        }
        if let Some(ti) = self.type_info.get_mut(&d) {
            ti.layout = l;
        }
    }

    fn is_record(&self, d: DefId) -> bool {
        matches!(
            self.type_info.get(&d).map(|t| (&t.shape, t.is_view)),
            Some((Shape::Record(_), false))
        )
    }

    /// The argument of `@align(n)`. Reports an error if it's invalid.
    pub fn align_of_ann(&mut self, a: &Annotation) -> Option<u32> {
        let n = align_arg(a);
        if n.is_none() {
            self.err(
                "E0744",
                a.span,
                "`@align` takes a power of two from 1 to 65536: `@align(16)`",
            );
        }
        n
    }

    /// Checks `@align` and `@thread_local` on statics.
    pub fn static_annotations(&mut self) {
        let mods = self.mods;
        for it in mods.iter().flat_map(|m| &m.ast.items) {
            if !matches!(it.kind, ItemKind::Static(_)) {
                continue;
            }
            for a in &it.annotations {
                if a.is("align") {
                    self.align_of_ann(a);
                } else if a.is("thread_local") && a.args.is_some() {
                    self.err("E0744", a.span, "`@thread_local` takes no arguments");
                }
            }
        }
    }

    fn repr_of(&mut self, d: DefId, a: &Annotation, l: &mut Layout) {
        let name = match a.args.as_deref() {
            Some([x]) if x.name.is_none() => match &x.value.expr.kind {
                ExprKind::Name(id) => Some(id.name.clone()),
                _ => None,
            },
            _ => None,
        };
        let Some(name) = name else {
            self.err("E0744", a.span, "write `@repr(c)` or `@repr(u8)`");
            return;
        };
        if name == "c" {
            if self.is_record(d) {
                l.c = true;
            } else {
                self.err_help(
                    "E0744",
                    a.span,
                    "`@repr(c)` is only for records",
                    "a choice without data takes an integer type: `@repr(c_int)`",
                );
            }
            return;
        }
        let k = IntK::from_name(&name)
            .filter(|k| *k != IntK::Int)
            .or_else(|| C_INTS.iter().find(|(n, _)| *n == name).map(|x| x.1));
        let Some(k) = k else {
            self.err(
                "E0744",
                a.span,
                format!("`{name}` is not `c` or an integer type with a fixed size"),
            );
            return;
        };
        if !self.is_dataless_choice(d) {
            self.err(
                "E0744",
                a.span,
                format!("`@repr({name})` is only for a choice whose variants have no data"),
            );
            return;
        }
        let big = match self.type_info.get(&d).map(|t| &t.shape) {
            Some(Shape::Choice(vs)) => vs.iter().find(|v| !k.fits(v.value)).cloned(),
            _ => None,
        };
        if let Some(v) = big {
            self.err(
                "E0744",
                a.span,
                format!(
                    "variant `{}` has number {}, which does not fit {name}",
                    v.name, v.value
                ),
            );
        }
        l.int = Some(k);
    }

    /// Checks the fields of `@packed` records, once all types are known.
    pub fn check_layouts(&mut self) {
        let mut ds: Vec<DefId> = self.type_info.keys().copied().collect();
        ds.sort();
        for d in ds {
            let ti = &self.type_info[&d];
            if !ti.layout.packed {
                continue;
            }
            let Shape::Record(fs) = ti.shape.clone() else {
                continue;
            };
            let decls = self.record_fields(d);
            for f in fs {
                if self.is_err(f.ty) || self.is_plain(f.ty, &mut HashSet::new()) {
                    continue;
                }
                let sp = decls
                    .iter()
                    .find(|x| x.id == f.id)
                    .map(|x| x.ty.span)
                    .unwrap_or(self.def(d).span);
                self.err_help(
                    "E0744",
                    sp,
                    format!("a `@packed` record cannot hold {}", self.tn(f.ty)),
                    "its fields are numbers, `bool`, `char`, raw pointers, arrays of them and records of them",
                );
            }
        }
    }

    /// Whether a `d` contains another `d`, as one of its parts or in an array. If so,
    /// its own bytes aren't the whole value (spec §16.7).
    fn holds_itself(&self, d: DefId) -> bool {
        let mut seen = HashSet::new();
        let mut open = vec![d];
        while let Some(x) = open.pop() {
            work(1, &limits::TYPES);
            let Some(Shape::Record(fs)) = self.type_info.get(&x).map(|i| &i.shape) else {
                continue;
            };
            let mut tys: Vec<TyId> = fs.iter().map(|f| f.ty).collect();
            while let Some(t) = tys.pop() {
                work(1, &limits::TYPES);
                match self.ty(t) {
                    Ty::Array(a, _) => tys.push(a),
                    Ty::Adt(y, args) => {
                        if y == d {
                            return true;
                        }
                        tys.extend(args);
                        if seen.insert(y) {
                            open.push(y);
                        }
                    }
                    // These store their contents elsewhere, or have no layout fixed
                    // by the language.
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
                    | Ty::Opt(_)
                    | Ty::Res(..)
                    | Ty::Iface(..)
                    | Ty::Param(_)
                    | Ty::SelfTy
                    | Ty::Shared(_)
                    | Ty::Weak(_)
                    | Ty::Cell(_)
                    | Ty::Raw(_)
                    | Ty::CFn(..)
                    | Ty::Val(_)
                    | Ty::Poly(_) => {}
                }
            }
        }
        false
    }

    /// Plain bytes, i.e. copying the bytes is all it takes to copy the value. `seen`
    /// holds the types visited so far.
    fn is_plain(&self, t: TyId, seen: &mut HashSet<TyId>) -> bool {
        match self.ty(t) {
            Ty::Int(_) | Ty::F32 | Ty::F64 | Ty::Bool | Ty::Char | Ty::Raw(_) | Ty::CFn(..) => true,
            Ty::Array(a, _) => self.is_plain(a, seen),
            Ty::Adt(d, args) if args.is_empty() && !self.holds_itself(d) => {
                self.is_dataless_choice(d)
                    || matches!(self.type_info.get(&d).map(|i| &i.shape), Some(Shape::Record(fs))
                        if !seen.insert(t) || fs.iter().all(|f| self.is_plain(f.ty, seen)))
            }
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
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
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Val(_)
            | Ty::Poly(_) => false,
            Ty::Adt(..) => false,
        }
    }

    /// Size and alignment of types whose layout is fixed by the language: numbers,
    /// pointers, arrays of those, and types with a layout annotation. For all other
    /// types it's decided during code generation.
    pub fn fixed_layout(&self, t: TyId) -> Option<(i128, i128)> {
        if let Some(&l) = self.layouts.borrow().get(&t) {
            return Some(l);
        }
        let l = self.find_layout(t)?;
        // Don't cache failures: the type may just not be known yet.
        self.layouts.borrow_mut().insert(t, l);
        Some(l)
    }

    fn find_layout(&self, t: TyId) -> Option<(i128, i128)> {
        let up = |n: i128, a: i128| n.saturating_add(a - 1) / a * a;
        Some(match self.ty(t) {
            Ty::Int(k) => (i128::from(k.bits() / 8), i128::from(k.bits() / 8)),
            Ty::Bool => (1, 1),
            Ty::Char | Ty::F32 => (4, 4),
            Ty::F64 | Ty::Raw(_) | Ty::CFn(..) => (8, 8),
            Ty::Array(a, n) => {
                let (s, al) = self.fixed_layout(a)?;
                match self.ty(n) {
                    Ty::Val(CV::Int(n)) => (s.checked_mul(n)?, al),
                    _ => return None,
                }
            }
            Ty::Adt(d, args) => {
                let ti = self.type_info.get(&d)?;
                let l = ti.layout;
                if self.holds_itself(d) {
                    return None;
                }
                match &ti.shape {
                    Shape::Choice(_) => {
                        let n = i128::from(l.int?.bits() / 8);
                        (n, n)
                    }
                    Shape::Record(fs) if l.c || l.packed => {
                        let sub = self.adt_subst(d, &args);
                        let (mut at, mut most) = (0i128, 1i128);
                        for f in fs {
                            let (s, a) = self.fixed_layout(self.subst_ro(f.ty, &sub))?;
                            let a = if l.packed { 1 } else { a };
                            at = up(at, a).checked_add(s)?;
                            most = most.max(a);
                        }
                        most = most.max(i128::from(l.align.unwrap_or(1)));
                        (up(at, most), most)
                    }
                    Shape::Record(_) | Shape::Refined(_) | Shape::Opaque | Shape::Pending => {
                        return None
                    }
                }
            }
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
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
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Val(_)
            | Ty::Poly(_) => return None,
        })
    }

    /// Whether a `t` can be stored at any address. `seen` holds the
    /// types visited so far.
    fn align_one(&self, t: TyId, seen: &mut HashSet<TyId>) -> bool {
        match self.ty(t) {
            Ty::Int(k) => k.bits() == 8,
            Ty::Bool => true,
            Ty::Array(a, _) => self.align_one(a, seen),
            Ty::Adt(d, _) => {
                let Some(ti) = self.type_info.get(&d) else {
                    return false;
                };
                ti.layout.align.is_none()
                    && !self.holds_itself(d)
                    && match &ti.shape {
                        Shape::Record(fs) => {
                            ti.layout.packed
                                || !seen.insert(t)
                                || fs.iter().all(|f| self.align_one(f.ty, seen))
                        }
                        Shape::Choice(_) => ti.layout.int.is_some_and(|k| k.bits() == 8),
                        _ => false,
                    }
            }
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
            | Ty::F32
            | Ty::F64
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
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Raw(_)
            | Ty::CFn(..)
            | Ty::Val(_)
            | Ty::Poly(_) => false,
        }
    }

    /// E0748: a `mut` borrow of a part of a `@packed` record that might be misaligned
    /// for its type (spec §25.1).
    pub fn packed_check(&mut self, e: &Expr) {
        if self.packed_part(e) {
            let s = self.snip(e.span);
            self.err_help(
                "E0748",
                e.span,
                format!("`{s}` is a part of a `@packed` record and cannot be borrowed `mut`"),
                "copy it to a `var`, change that, and store it back",
            );
        }
    }

    /// E0748: slicing or viewing an array inside a `@packed` record. The slice
    /// would point into the array, where the elements might be misaligned. All
    /// other reads make a copy.
    pub fn packed_view_check(&mut self, array: &Expr) {
        if self.packed_part(array) {
            let s = self.snip(array.span);
            self.err_help(
                "E0748",
                array.span,
                format!("`{s}` is a part of a `@packed` record: no slice or view of it"),
                format!("copy it first: `fix a = {s}`, then take the slice of `a`"),
            );
        }
    }

    /// Whether `e` is part of a `@packed` record and has a type that
    /// needs alignment.
    fn packed_part(&mut self, e: &Expr) -> bool {
        let t = self.expr_ty.get(&e.id).copied().unwrap_or(ERROR);
        if self.is_err(t) || self.align_one(t, &mut HashSet::new()) {
            return false;
        }
        let mut x = e;
        while let ExprKind::Field { base, .. } | ExprKind::Index { base, .. } = &x.kind {
            let bt = self.expr_ty.get(&base.id).copied().unwrap_or(ERROR);
            let packed = match self.types.decl_of(bt) {
                Some((d, _)) => self.type_info.get(&d).is_some_and(|i| i.layout.packed),
                None => false,
            };
            if packed {
                return true;
            }
            x = base;
        }
        matches!(self.res.get(&x.id), Some(Res::Local(id)) if self.packed_binds.contains(id))
    }

    // ------------------------------------------------------------ extern

    /// Checks a function declared with `extern "C"` (spec §23).
    pub fn extern_sig(&mut self, f: &'a FnDecl, params: &[ParamInfo], ret: TyId) {
        if !f.is_extern {
            self.err(
                "E0743",
                f.name.span,
                "only an `extern \"C\"` function can take `...`",
            );
            return;
        }
        if let Some(g) = f.generics.first() {
            self.err("E0743", g.span, "a C function has no generic parameters");
        }
        if f.variadic && f.body.is_some() {
            self.err(
                "E0743",
                f.name.span,
                "a function written in Zex cannot take `...`",
            );
        }
        if f.variadic && params.is_empty() {
            self.err(
                "E0743",
                f.name.span,
                "a function with `...` needs a parameter before it",
            );
        }
        for p in f.params.iter().filter(|p| !p.is_self) {
            if p.mode != Mode::Read {
                self.err_help(
                    "E0743",
                    p.mode_span.unwrap_or(p.span),
                    "a C function takes its arguments by value",
                    "take a raw pointer: `*T`",
                );
            }
            if let Some(x) = p.default.as_ref().or(p.where_clause.as_ref()) {
                self.err(
                    "E0743",
                    x.span,
                    "a parameter of a C function has no default value and no `where`",
                );
            }
            if let (Some(t), Some(i)) = (&p.ty, params.iter().find(|i| i.id == p.id)) {
                self.defer(Deferred::CType(i.ty, t.span, CPlace::Param));
            }
        }
        let sp = match &f.ret {
            Some(RetType::Type(t)) => t.span,
            Some(RetType::Bang(s)) => *s,
            None => f.name.span,
        };
        self.defer(Deferred::CType(ret, sp, CPlace::Ret));
        for a in &f.annotations {
            if a.is("export") {
                let ok = a.text().is_some_and(|s| is_c_name(&s) && s != "main");
                if !ok {
                    self.err(
                        "E0744",
                        a.span,
                        "`@export` takes the C name of the function: `@export(\"zex_add\")`",
                    );
                }
            }
        }
    }

    /// Checks the library names in `@link`.
    pub fn check_links(&mut self) {
        let mods = self.mods;
        for m in mods {
            for it in &m.ast.items {
                for a in it.annotations.iter().filter(|a| a.is("link")) {
                    let ok = a.text().is_some_and(|s| lib_name(&s));
                    if !ok && !self.diags.list().iter().any(|d| d.span == a.span) {
                        self.err(
                            "E0744",
                            a.span,
                            format!("`@link` takes the name of a library, as `@link(\"sqlite3\")`: {LIB_NAME}"),
                        );
                    }
                }
            }
        }
    }

    /// Reports functions exported under the same C name.
    pub fn check_exports(&mut self) {
        let mods = self.mods;
        let mut seen = HashSet::new();
        for it in mods.iter().flat_map(|m| &m.ast.items) {
            let ItemKind::Fn(f) = &it.kind else { continue };
            for a in f.annotations.iter().filter(|a| a.is("export")) {
                let Some(n) = a.text() else { continue };
                if !seen.insert(n.clone()) {
                    self.err(
                        "E0744",
                        a.span,
                        format!("another function is already exported as `{n}`"),
                    );
                }
            }
        }
    }

    /// E0742: a type that can't cross to C (spec §23).
    pub fn check_c_type(&mut self, t: TyId, span: Span, place: CPlace) {
        // Passing an opaque type by value is E0747 instead.
        let opaque = |s: &Self, t: TyId| {
            matches!(s.ty(t), Ty::Adt(d, _)
                if matches!(s.type_info.get(&d).map(|i| &i.shape), Some(Shape::Opaque)))
        };
        if self.is_err(t) || opaque(self, t) {
            return;
        }
        let Err((bad, why)) = self.c_type(t, place, &mut HashSet::new()) else {
            return;
        };
        let label = if bad == t {
            format!("{} cannot cross to C: it {why}", self.tn(t))
        } else {
            format!("{} cannot cross to C: {} {why}", self.tn(t), self.tn(bad))
        };
        self.err_help(
            "E0742",
            span,
            label,
            "numbers, `bool`, raw pointers, `extern fc`, `@repr(c)` records and choices with `@repr(c_int)` can",
        );
    }

    /// Finds the part of `t` that can't cross to C, and why. `seen` holds the
    /// types visited so far.
    fn c_type(
        &self,
        t: TyId,
        place: CPlace,
        seen: &mut HashSet<TyId>,
    ) -> Result<(), (TyId, String)> {
        match self.ty(t) {
            Ty::Int(_) | Ty::F32 | Ty::F64 | Ty::Bool | Ty::Raw(_) | Ty::CFn(..) => Ok(()),
            Ty::Void | Ty::Never if place == CPlace::Ret => Ok(()),
            Ty::Array(a, _) if place == CPlace::Inside => self.c_type(a, place, seen),
            Ty::Array(..) => Err((t, "is passed by C as a pointer to its first element".into())),
            Ty::Adt(d, args) => {
                let Some(ti) = self.type_info.get(&d) else {
                    return Ok(());
                };
                match &ti.shape {
                    Shape::Record(_) if self.holds_itself(d) => {
                        Err((t, "holds itself, so a part of it is somewhere else".into()))
                    }
                    Shape::Record(_) if seen.contains(&t) => Ok(()),
                    Shape::Record(fs) if ti.layout.c => {
                        seen.insert(t);
                        let sub = self.adt_subst(d, &args);
                        for f in fs {
                            let ft = self.subst_ro(f.ty, &sub);
                            self.c_type(ft, CPlace::Inside, seen)?;
                        }
                        if fs.is_empty() {
                            return Err((t, "has no fields".into()));
                        }
                        Ok(())
                    }
                    Shape::Record(_) => Err((t, "has no `@repr(c)`".into())),
                    Shape::Choice(_) if ti.layout.int.is_some() => Ok(()),
                    Shape::Choice(_) if self.is_dataless_choice(d) => {
                        Err((t, "has no `@repr(c_int)`".into()))
                    }
                    Shape::Choice(_) => Err((t, "is a choice with data".into())),
                    Shape::Opaque => Err((t, "is only known by name; use a pointer".into())),
                    Shape::Refined(_) | Shape::Pending => Err((t, "is not a type of C".into())),
                }
            }
            Ty::Error
            | Ty::Void
            | Ty::Never
            | Ty::Char
            | Ty::Str
            | Ty::Bytes
            | Ty::Duration
            | Ty::Size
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
            | Ty::Iface(..)
            | Ty::Param(_)
            | Ty::SelfTy
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Cell(_)
            | Ty::Val(_)
            | Ty::Poly(_) => Err((t, "is not a type of C".into())),
        }
    }

    /// E0742 if a `t` can't be passed to a `...` parameter.
    pub fn check_vararg(&mut self, t: TyId, span: Span) {
        if !self.is_err(t)
            && !matches!(
                self.ty(t),
                Ty::Int(_) | Ty::F32 | Ty::F64 | Ty::Bool | Ty::Raw(_) | Ty::CFn(..)
            )
        {
            self.err_help(
                "E0742",
                span,
                format!("{} cannot be passed to `...`", self.tn(t)),
                "`...` takes numbers, `bool` and pointers",
            );
        }
    }

    /// E0747: a C type known only by name is used by value.
    pub fn opaque_check(&mut self, t: TyId, span: Span) {
        if let Ty::Adt(d, _) = self.ty(t) {
            if matches!(self.type_decl(d).body, TypeBody::Opaque) {
                let n = self.def(d).name.clone();
                self.err_help(
                    "E0747",
                    span,
                    format!("the size of the C type `{n}` is not known"),
                    format!("use a pointer to it: `*{n}`"),
                );
            }
        }
    }
}

/// Whether `s` is a valid C identifier.
fn is_c_name(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}
