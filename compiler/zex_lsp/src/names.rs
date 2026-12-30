//! Finds what each name in the source refers to. For expressions and patterns the
//! checker has already decided that. For types, imports, members and argument names
//! we look it up in the checker's tables here. The program may have errors. If
//! something is missing from the tables, the name refers to nothing.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use zex_check::loader;
use zex_check::program::{CallKind, DefKind, FieldInfo, ModRef, Program, Res, Shape};
use zex_check::types::{DefId, Lang, Ty, TyId};
use zex_check::Tables;
use zex_syntax::ast::*;
use zex_syntax::token::{Kw, Tok, Token};
use zex_syntax::{lexer, parser, Diags, Span};

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum Sym {
    /// A variable, parameter or generic parameter, by its declaration.
    Local(NodeId),
    Def(DefId),
    /// A field of a record or variant.
    Field(NodeId),
    Module(usize),
    /// Something that isn't declared in Zex: `print`, `math.sqrt`, `int`, or
    /// `.abs` for a method.
    Builtin(String),
    Label(NodeId),
}

/// An occurrence of a name.
#[derive(Clone, Debug)]
pub struct Use {
    pub span: Span,
    pub sym: Sym,
    /// It's the declaration.
    pub decl: bool,
}

/// Where the cursor is, for completion. This is the position of the made-up name.
#[derive(Debug)]
pub enum Place {
    Value,
    /// After the `.` of the expression (or `?.`, then `safe`).
    Member {
        base: NodeId,
        safe: bool,
    },
    /// After the `.` of a type or module.
    In(Sym),
    Type,
    Pattern(Option<TyId>),
    /// In the path of an import, after these names.
    Import(Vec<String>),
    /// In the name list of an import from the module.
    Names(Option<Sym>),
}

pub struct Here {
    pub place: Place,
    /// Names in scope, innermost last.
    pub locals: Vec<(String, NodeId)>,
    pub generics: Vec<(String, NodeId)>,
    /// The surrounding type or interface: `Self`.
    pub owner: Option<DefId>,
    pub call: Option<CallHere>,
    /// The name is an argument by itself, so `name:` could go here.
    pub is_arg: bool,
}

/// The innermost call with the position among its arguments.
#[derive(Clone, Debug)]
pub struct CallHere {
    pub callee: Callee,
    /// Number of arguments before it.
    pub before: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Callee {
    Fn(DefId),
    /// A constructor, given by its type or variant.
    Make(DefId),
    Builtin(String),
    /// A method that the compiler provides for the type.
    Made(TyId, String),
    /// A value of function type.
    Value(TyId),
    Unknown,
}

/// The tables, plus what's needed to look up names.
pub struct Names<'a> {
    pub p: &'a Program,
    imports: &'a [Vec<(usize, Option<ModRef>)>],
    /// What each module declares.
    pub top: Vec<HashMap<&'a str, DefId>>,
    /// By position of the name.
    defs: HashMap<(u32, u32), DefId>,
    /// The interfaces of each generic parameter.
    pub bounds: HashMap<NodeId, Vec<DefId>>,
    fields: HashSet<NodeId>,
}

impl<'a> Names<'a> {
    pub fn new(t: &'a Tables) -> Names<'a> {
        let p = &t.program;
        let mut n = Names {
            p,
            imports: &t.imports,
            top: vec![HashMap::new(); p.modules.len()],
            defs: HashMap::new(),
            bounds: HashMap::new(),
            fields: HashSet::new(),
        };
        for (i, d) in p.defs.iter().enumerate() {
            let id = DefId(i as u32);
            n.defs.insert((d.span.file.0, d.span.lo), id);
            let is_top = matches!(
                d.kind,
                DefKind::Fn { .. }
                    | DefKind::Type { .. }
                    | DefKind::Interface { .. }
                    | DefKind::Const { .. }
                    | DefKind::Static { .. }
            );
            if let Some(m) = n.top.get_mut(d.module).filter(|_| is_top) {
                m.entry(&d.name).or_insert(id);
            }
        }
        for i in p.type_info.values() {
            match &i.shape {
                Shape::Record(fs) => n.fields.extend(fs.iter().map(|f| f.id)),
                Shape::Choice(vs) => {
                    let fs = vs.iter().filter_map(|v| v.fields.as_ref()).flatten();
                    n.fields.extend(fs.map(|f| f.id));
                }
                _ => {}
            }
        }
        let of_fns = p.fn_sigs.values().flat_map(|s| s.generics.iter().cloned());
        n.bounds.extend(of_fns);
        for (m, module) in p.modules.iter().enumerate() {
            for it in &module.ast.items {
                let gs = match &it.kind {
                    ItemKind::Type(t) => &t.generics,
                    ItemKind::Interface(t) => &t.generics,
                    _ => continue,
                };
                for g in gs.iter().filter(|g| !g.bounds.is_empty()) {
                    let of = |t: &TypeExpr| match &t.kind {
                        TypeExprKind::Path { segs, .. } => match n.path(m, segs).pop()? {
                            Some(Sym::Def(d)) => Some(d),
                            _ => None,
                        },
                        _ => None,
                    };
                    let b = g.bounds.iter().filter_map(of).collect();
                    n.bounds.insert(g.id, b);
                }
            }
        }
        n
    }

    pub fn def(&self, d: DefId) -> Option<&'a zex_check::program::Def> {
        self.p.defs.get(d.0 as usize)
    }

    pub fn ty(&self, t: TyId) -> &'a Ty {
        match (t.0 as usize) < self.p.types.len() {
            true => self.p.types.get(t),
            false => &Ty::Error,
        }
    }

    /// `Task` and the channels, which need no import in a module that has tasks.
    fn of_tasks(&self, m: usize, name: &str) -> Option<Sym> {
        let from = match name {
            "Task" => loader::TASKS,
            _ if parser::CHANNELS.contains(&name) => loader::CHANNELS,
            _ => return None,
        };
        self.p.modules.get(m).filter(|m| m.ast.tasks && !m.is_lib)?;
        let lib = |m: &zex_check::program::ModInfo| m.is_lib && m.name == from;
        let i = self.p.modules.iter().position(lib)?;
        self.top.get(i)?.get(name).map(|d| Sym::Def(*d))
    }

    /// What a name means at the top level of a module.
    pub fn global(&self, m: usize, name: &str) -> Option<Sym> {
        let here = self.member_of_module(m, name, 0).map(|x| x.0);
        let here = here.or_else(|| self.of_tasks(m, name));
        // Includes what the prelude imports, if it's `pub` where it's declared.
        let prelude = || match self.member_of_module(0, name, 0)?.0 {
            Sym::Def(d) if self.def(d)?.is_pub => Some(Sym::Def(d)),
            _ => None,
        };
        here.or_else(prelude)
    }

    fn module(&self, r: &ModRef) -> Sym {
        match r {
            ModRef::User(i) => Sym::Module(*i),
            ModRef::Std(s) => {
                let full = format!("std.{s}");
                let lib = |m: &zex_check::program::ModInfo| m.is_lib && m.name == full;
                match self.p.modules.iter().position(lib) {
                    Some(i) => Sym::Module(i),
                    None => Sym::Builtin(full),
                }
            }
        }
    }

    /// What `name` is when it comes from the module, and whether it's visible to others.
    pub fn member_of(&self, module: &Sym, name: &str) -> Option<(Sym, bool)> {
        match module {
            Sym::Module(i) => self
                .std_member(*i, name)
                .or_else(|| self.member_of_module(*i, name, 0)),
            Sym::Builtin(b) => {
                let item = zex_check::checker::std_item(b.strip_prefix("std.")?, name)?;
                Some((Sym::Builtin(item.into()), true))
            }
            _ => None,
        }
    }

    fn member_of_module(&self, m: usize, name: &str, depth: usize) -> Option<(Sym, bool)> {
        if let Some(d) = self.top.get(m)?.get(name) {
            return Some((Sym::Def(*d), self.def(*d)?.is_pub));
        }
        // Same depth limit as in the checker.
        if depth > 16 {
            return None;
        }
        for (is_pub, imp, target) in self.imports_of(m) {
            let target = target.map(|t| self.module(t));
            match &imp.kind {
                ImportKind::Plain if imp.path.last().is_some_and(|p| p.name == name) => {
                    return Some((target?, is_pub));
                }
                ImportKind::Alias(a) if a.name == name => return Some((target?, is_pub)),
                ImportKind::Names(ns) if ns.iter().any(|n| n.name == name) => {
                    let found = match target? {
                        Sym::Module(i) => self
                            .std_member(i, name)
                            .or_else(|| self.member_of_module(i, name, depth + 1)),
                        t => self.member_of(&t, name),
                    };
                    return Some((found?.0, is_pub));
                }
                _ => {}
            }
        }
        None
    }

    fn std_member(&self, m: usize, name: &str) -> Option<(Sym, bool)> {
        let m = self.p.modules.get(m).filter(|m| m.is_lib)?;
        let b = zex_check::checker::std_item(m.name.strip_prefix("std.")?, name)?;
        Some((Sym::Builtin(b.into()), true))
    }

    /// Each import, with whether it is `pub` and the module it's from.
    pub fn imports_of(
        &self,
        m: usize,
    ) -> impl Iterator<Item = (bool, &'a Import, Option<&'a ModRef>)> + 'a {
        let items = self.p.modules.get(m).map_or(&[][..], |m| &m.ast.items);
        let list = self.imports.get(m).map_or(&[][..], |l| l);
        list.iter().filter_map(move |(i, target)| {
            let it = items.get(*i)?;
            match &it.kind {
                ItemKind::Import(imp) => Some((it.is_pub, imp, target.as_ref())),
                _ => None,
            }
        })
    }

    /// What each part of a type path refers to.
    fn path(&self, m: usize, segs: &[Ident]) -> Vec<Option<Sym>> {
        let mut out: Vec<Option<Sym>> = Vec::new();
        for s in segs {
            let next = match out.last() {
                None => self.global(m, &s.name),
                Some(Some(q)) => self.inside(q, &s.name),
                Some(None) => None,
            };
            out.push(next);
        }
        out
    }

    /// A name after the `.` of a module or type.
    pub fn inside(&self, of: &Sym, name: &str) -> Option<Sym> {
        match of {
            Sym::Def(d) => {
                let i = self.p.type_info.get(d)?;
                let variant = match &i.shape {
                    Shape::Choice(vs) => vs.iter().find(|v| v.name == name).map(|v| v.def),
                    _ => None,
                };
                let own = variant.or(i.methods.get(name).copied());
                // `check` and the like, provided by the compiler.
                let made = ["check", "from_int"].contains(&name)
                    || self.p.types.lang_type(Lang::Size) == Some(*d);
                let made = || made.then(|| Sym::Builtin(format!(".{name}")));
                own.map(Sym::Def).or_else(made)
            }
            _ => self.member_of(of, name).map(|x| x.0),
        }
    }

    /// The type that `.` looks into: without `shared`, and `B` for a `type
    /// A = B where ...`.
    pub fn looked_into(&self, t: TyId) -> TyId {
        let mut t = t;
        for _ in 0..64 {
            t = match self.ty(t) {
                Ty::Shared(a) => *a,
                Ty::Adt(d, _) => match self.p.type_info.get(d).map(|i| &i.shape) {
                    Some(Shape::Refined(b)) => *b,
                    _ => return t,
                },
                _ => return t,
            };
        }
        t
    }

    /// Interfaces whose methods a value has just because of its type.
    pub fn interfaces(&self, t: TyId, owner: Option<DefId>) -> Vec<DefId> {
        let mut out = match self.ty(t) {
            Ty::Iface(d, _) => vec![*d],
            Ty::Param(p) => self.bounds.get(p).cloned().unwrap_or_default(),
            Ty::SelfTy => owner.into_iter().collect(),
            _ => Vec::new(),
        };
        let mut i = 0;
        while let Some(d) = out.get(i) {
            let supers = self.p.iface_info.get(d).map_or(&[][..], |i| &i.supers);
            for s in supers {
                if !out.contains(s) {
                    out.push(*s);
                }
            }
            i += 1;
        }
        out
    }

    /// The fields of a record or variant.
    pub fn fields(&self, d: DefId) -> &'a [FieldInfo] {
        let of = |d: &DefId| self.p.type_info.get(d).map(|i| &i.shape);
        match (of(&d), self.def(d).map(|d| &d.kind)) {
            (Some(Shape::Record(fs)), _) => fs,
            (_, Some(DefKind::Variant { owner, .. })) => match of(owner) {
                Some(Shape::Choice(vs)) => {
                    let v = vs.iter().find(|v| v.def == d);
                    v.and_then(|v| v.fields.as_deref()).unwrap_or_default()
                }
                _ => &[],
            },
            _ => &[],
        }
    }

    /// `x.name`, where `x` has the type `t`.
    pub fn member(&self, t: TyId, name: &str, owner: Option<DefId>) -> Option<Sym> {
        let of = |t: &Ty| {
            crate::made::methods(t)
                .iter()
                .any(|m| crate::made::name_of(m) == name)
        };
        // `weak`, which isn't a member of the contents.
        if matches!(self.ty(t), Ty::Shared(_)) && of(self.ty(t)) {
            return Some(Sym::Builtin(format!(".{name}")));
        }
        let t = self.looked_into(t);
        for i in self.interfaces(t, owner) {
            let ms = self.p.iface_info.get(&i).map_or(&[][..], |i| &i.methods);
            if let Some((_, d)) = ms.iter().find(|m| m.0 == name) {
                return Some(Sym::Def(*d));
            }
        }
        if let Some((d, _)) = self.p.types.decl_of(t) {
            if let Some(f) = self.fields(d).iter().find(|f| f.name == name) {
                return Some(Sym::Field(f.id));
            }
            let i = self.p.type_info.get(&d);
            if let Some(m) = i.and_then(|i| i.methods.get(name)) {
                return Some(Sym::Def(*m));
            }
        }
        match self.ty(t) {
            Ty::Error => None,
            _ => Some(Sym::Builtin(format!(".{name}"))),
        }
    }

    /// All names in a module, in source order.
    pub fn uses(&self, m: usize) -> Vec<Use> {
        let mut w = Walk::new(self, m);
        w.module();
        w.uses.sort_by_key(|u| (u.span.lo, u.span.hi));
        w.uses
    }

    /// The names declared by a `fix` or `var` without a type.
    pub fn without_type(&self, m: usize) -> Vec<(Span, NodeId)> {
        let mut w = Walk::new(self, m);
        w.module();
        w.bare
    }

    /// The name at a position, and the smallest expression there.
    pub fn at(&self, m: usize, byte: u32) -> (Option<Use>, Option<&'a Expr>) {
        let mut w = Walk::new(self, m);
        w.at = Some(byte);
        w.module();
        let here = |u: &&Use| u.span.lo <= byte && byte <= u.span.hi;
        // Between two adjacent names, take the second one.
        let u = w.uses.iter().filter(here).max_by_key(|u| u.span.lo);
        (u.cloned(), w.expr)
    }

    /// Where the made-up name is.
    pub fn here(&self, m: usize, made: &str) -> Option<Here> {
        let mut w = Walk::new(self, m);
        w.made = Some(made);
        w.module();
        w.here
    }

    /// The place where it's declared.
    pub fn declared(&self, s: &Sym) -> Option<Span> {
        match s {
            Sym::Def(d) => self.def(*d).map(|d| d.span),
            Sym::Module(i) => {
                let file = self.p.modules.get(*i)?.ast.file;
                Some(Span::new(file, 0, 0))
            }
            Sym::Builtin(_) => None,
            _ => (0..self.p.modules.len()).find_map(|m| {
                let uses = self.uses(m);
                let d = uses.iter().find(|u| u.decl && u.sym == *s);
                d.map(|d| d.span)
            }),
        }
    }
}

/// Whether the name was made up by the parser. It turns `spawn`, `group`, `select`
/// and `thread.scope` into library calls, with names that can't be written in
/// source code. Users must never see one. Nodes with such a name have the span of
/// something that was actually written.
fn is_hidden(name: &str) -> bool {
    name.starts_with('$')
}

fn hidden_name(e: &Expr) -> Option<&str> {
    match &e.kind {
        ExprKind::Name(id) if is_hidden(&id.name) => Some(&id.name),
        _ => None,
    }
}

/// Whether the name is part of the syntax there and refers to nothing: in an
/// annotation, `build` and its parts, everything before the last name of an import,
/// `_`, and the words `test`, `view`, `group`, `select` and `after`.
pub fn is_word(tokens: &[Token], i: usize) -> bool {
    let tok = |j: Option<usize>| j.and_then(|j| tokens.get(j)).map(|t| &t.tok);
    let is = |t: Option<&Tok>, s: &str| matches!(t, Some(Tok::Ident(x)) if x == s);
    let (before, after) = (tok(i.checked_sub(1)), tok(i.checked_add(1)));
    if is(tok(Some(i)), "_")
        || is(tok(Some(i)), "test") && matches!(after, Some(Tok::Str(_)))
        || is(tok(Some(i)), "view") && after == Some(&Tok::Kw(Kw::Type))
        || (is(tok(Some(i)), "group") || is(tok(Some(i)), "select")) && after == Some(&Tok::LBrace)
        || is(tok(Some(i)), "after") && begins_arm(before, after)
        || is(tok(Some(i)), "build") && after == Some(&Tok::Dot)
        || before == Some(&Tok::At)
        || before == Some(&Tok::Dot) && is(tok(i.checked_sub(2)), "build")
    {
        return true;
    }
    // Go back to what it's part of: `import a.b.` or `@name(a, b, `.
    let mut j = i;
    while let Some(k) = j.checked_sub(1) {
        match tok(Some(k)) {
            Some(Tok::Kw(Kw::Import)) => return after == Some(&Tok::Dot),
            Some(Tok::LParen) => return tok(k.checked_sub(2)) == Some(&Tok::At),
            Some(Tok::Dot | Tok::Comma | Tok::Colon | Tok::Ident(_) | Tok::Int(_)) => j = k,
            _ => return false,
        }
    }
    false
}

/// Whether an `after` between these two could start an arm of a `select`.
fn begins_arm(before: Option<&Tok>, after: Option<&Tok>) -> bool {
    matches!(
        before,
        Some(Tok::Newline | Tok::Comma | Tok::Semi | Tok::LBrace)
    ) && !matches!(after, Some(Tok::Assign | Tok::Dot))
}

struct Walk<'n, 'a> {
    n: &'n Names<'a>,
    m: usize,
    uses: Vec<Use>,
    locals: Vec<(&'a str, NodeId)>,
    generics: Vec<(&'a str, NodeId)>,
    labels: Vec<(&'a str, NodeId)>,
    owner: Option<DefId>,
    at: Option<u32>,
    expr: Option<&'a Expr>,
    made: Option<&'n str>,
    calls: Vec<CallHere>,
    is_arg: bool,
    here: Option<Here>,
    bare: Vec<(Span, NodeId)>,
    /// Results of `named` for each `a.b`, since the ones after it in a chain ask again.
    named: RefCell<HashMap<NodeId, Option<Sym>>>,
    /// The arguments that a `spawn` evaluates before its call, by their hidden names.
    /// We visit them where they're written, in the call.
    given: HashMap<&'a str, &'a Expr>,
}

impl<'n, 'a> Walk<'n, 'a> {
    fn new(n: &'n Names<'a>, m: usize) -> Self {
        Walk {
            n,
            m,
            uses: Vec::new(),
            locals: Vec::new(),
            generics: Vec::new(),
            labels: Vec::new(),
            owner: None,
            at: None,
            expr: None,
            made: None,
            calls: Vec::new(),
            is_arg: false,
            here: None,
            bare: Vec::new(),
            named: RefCell::default(),
            given: HashMap::new(),
        }
    }

    fn put(&mut self, id: &Ident, sym: Option<Sym>) {
        self.put_as(id, sym, false);
    }

    fn put_as(&mut self, id: &Ident, sym: Option<Sym>, decl: bool) {
        if let Some(sym) = sym {
            self.uses.push(Use {
                span: id.span,
                sym,
                decl,
            });
        }
    }

    /// Records where the made-up name is.
    fn found(&mut self, id: &Ident, place: impl FnOnce(&mut Self) -> Place) -> bool {
        if self.made != Some(id.name.as_str()) {
            return false;
        }
        let own = |v: &[(&str, NodeId)]| v.iter().map(|(n, i)| (n.to_string(), *i)).collect();
        let here = Here {
            place: place(self),
            locals: own(&self.locals),
            generics: own(&self.generics),
            owner: self.owner,
            call: self.calls.last().cloned(),
            is_arg: self.is_arg,
        };
        self.here = Some(here);
        true
    }

    /// The declaration of a top-level item or a method.
    fn def(&mut self, id: &Ident) -> Option<DefId> {
        let d = self.n.defs.get(&(id.span.file.0, id.span.lo)).copied();
        self.put_as(id, d.map(Sym::Def), true);
        d
    }

    fn local(&self, id: NodeId) -> Sym {
        match self.n.fields.contains(&id) {
            // Inside a `where`, fields act like variables.
            true => Sym::Field(id),
            false => Sym::Local(id),
        }
    }

    fn declare(&mut self, name: &'a Ident, id: NodeId) {
        let s = self.local(id);
        self.put_as(name, Some(s), true);
        self.locals.push((&name.name, id));
    }

    fn module(&mut self) {
        let Some(m) = self.n.p.modules.get(self.m) else {
            return;
        };
        let targets = self.n.imports.get(self.m).map_or(&[][..], |l| l);
        for (i, it) in m.ast.items.iter().enumerate() {
            match &it.kind {
                ItemKind::Import(imp) => {
                    let t = targets.iter().find(|t| t.0 == i);
                    let t = t.and_then(|t| t.1.as_ref());
                    self.import(imp, t.map(|t| self.n.module(t)));
                }
                ItemKind::Const(c) => {
                    self.def(&c.name);
                    c.ty.iter().for_each(|t| self.ty(t));
                    self.expr(&c.value);
                }
                ItemKind::Static(c) => {
                    self.def(&c.name);
                    self.ty(&c.ty);
                    self.expr(&c.value);
                }
                ItemKind::Fn(f) => self.function(f),
                ItemKind::Type(t) => self.type_decl(t),
                ItemKind::Interface(t) => {
                    self.owner = self.def(&t.name);
                    self.with_generics(&t.generics, |w| {
                        t.supers.iter().for_each(|t| w.ty(t));
                        t.methods.iter().for_each(|f| w.function(f));
                    });
                    self.owner = None;
                }
                ItemKind::Test(t) => self.block(&t.body),
                ItemKind::Link | ItemKind::AnnotationDecl(_) | ItemKind::ConstAssert(_) => {}
            }
        }
    }

    fn import(&mut self, imp: &'a Import, target: Option<Sym>) {
        for (i, s) in imp.path.iter().enumerate() {
            self.found(s, |_| {
                let before = imp.path.get(..i).unwrap_or_default();
                Place::Import(before.iter().map(|s| s.name.clone()).collect())
            });
        }
        if let Some(last) = imp.path.last() {
            self.put(last, target.clone());
        }
        match &imp.kind {
            ImportKind::Plain => {}
            ImportKind::Alias(a) => self.put(a, target),
            ImportKind::Names(ns) => {
                for n in ns {
                    self.found(n, |_| Place::Names(target.clone()));
                    let s = target.as_ref().and_then(|t| self.n.inside(t, &n.name));
                    self.put(n, s);
                }
            }
        }
    }

    fn with_generics(&mut self, gs: &'a [GenericParam], f: impl FnOnce(&mut Self)) {
        let mark = self.generics.len();
        for g in gs {
            self.put_as(&g.name, Some(Sym::Local(g.id)), true);
            self.generics.push((&g.name.name, g.id));
        }
        for g in gs {
            g.bounds.iter().for_each(|t| self.ty(t));
            g.const_ty.iter().for_each(|t| self.ty(t));
        }
        f(self);
        self.generics.truncate(mark);
    }

    fn function(&mut self, f: &'a FnDecl) {
        self.def(&f.name);
        let mark = self.locals.len();
        self.with_generics(&f.generics, |w| {
            for p in &f.params {
                p.ty.iter().for_each(|t| w.ty(t));
                p.default.iter().for_each(|x| w.expr(x));
                w.declare(&p.name, p.id);
            }
            // It can see the other parameters.
            for p in &f.params {
                p.where_clause.iter().for_each(|x| w.expr(x));
            }
            f.ret.iter().for_each(|r| w.ret(r));
            f.body.iter().for_each(|b| w.block(b));
        });
        self.locals.truncate(mark);
    }

    fn ret(&mut self, r: &'a RetType) {
        if let RetType::Type(t) = r {
            self.ty(t);
        }
    }

    fn type_decl(&mut self, t: &'a TypeDecl) {
        self.owner = self.def(&t.name);
        self.with_generics(&t.generics, |w| {
            t.impls.iter().for_each(|i| w.ty(&i.ty));
            match &t.body {
                TypeBody::Opaque => {}
                TypeBody::Alias { ty, where_clause } => {
                    w.ty(ty);
                    where_clause.iter().for_each(|x| w.expr(x));
                }
                TypeBody::Members(ms) => {
                    let own = ms.iter().filter_map(|m| match m {
                        Member::Field(f) => Some(f),
                        _ => None,
                    });
                    w.fields(&own.collect::<Vec<_>>());
                    for m in ms {
                        match m {
                            Member::Field(_) => {}
                            Member::Variant(v) => {
                                w.def(&v.name);
                                let fs = v.fields.iter().flatten().collect::<Vec<_>>();
                                w.fields(&fs);
                                v.value.iter().for_each(|x| w.expr(x));
                            }
                            Member::Method(f) => w.function(f),
                        }
                    }
                }
            }
        });
        self.owner = None;
    }

    fn fields(&mut self, fs: &[&'a Field]) {
        let mark = self.locals.len();
        for f in fs {
            self.ty(&f.ty);
            f.default.iter().for_each(|x| self.expr(x));
        }
        for f in fs {
            self.put_as(&f.name, Some(Sym::Field(f.id)), true);
            self.locals.push((&f.name.name, f.id));
        }
        for f in fs {
            f.where_clause.iter().for_each(|x| self.expr(x));
        }
        self.locals.truncate(mark);
    }

    // ---- types

    fn ty(&mut self, t: &'a TypeExpr) {
        match &t.kind {
            TypeExprKind::Path { segs, args } => {
                // `[T]` and `{K: V}` have no name we could point at.
                if !t.is_short_form() {
                    self.type_path(segs);
                }
                args.iter().for_each(|a| self.type_arg(a));
            }
            TypeExprKind::Tuple(ts) => ts.iter().for_each(|t| self.ty(t)),
            TypeExprKind::Fn { params, ret, .. } => {
                params.iter().for_each(|(_, t)| self.ty(t));
                ret.iter().for_each(|r| self.ret(r));
            }
            TypeExprKind::Optional(t)
            | TypeExprKind::Pointer(t)
            | TypeExprKind::Shared(t)
            | TypeExprKind::Weak(t) => self.ty(t),
            TypeExprKind::Result { ok, err } => {
                self.ty(ok);
                err.iter().for_each(|t| self.ty(t));
            }
            TypeExprKind::Array { elem, len } => {
                self.ty(elem);
                self.expr(len);
            }
            TypeExprKind::Error => {}
        }
    }

    fn type_arg(&mut self, a: &'a TypeArg) {
        match a {
            TypeArg::Type(_, t) => self.ty(t),
            TypeArg::Expr(x) => self.expr(x),
        }
    }

    fn type_path(&mut self, segs: &'a [Ident]) {
        let [first, rest @ ..] = segs else { return };
        if let Some(s) = self.builtin_type(&first.name) {
            return self.put(first, Some(s));
        }
        let mut syms = self.n.path(self.m, segs);
        let generic = self.generics.iter().rev().find(|g| g.0 == first.name);
        if let (Some((_, id)), []) = (generic, rest) {
            syms = vec![Some(Sym::Local(*id))];
        }
        self.found(first, |_| Place::Type);
        for (i, (id, s)) in segs.iter().zip(&syms).enumerate() {
            let before = i.checked_sub(1).and_then(|i| syms.get(i)?.clone());
            if let Some(b) = before {
                self.found(id, |_| Place::In(b));
            }
            self.put(id, s.clone());
        }
    }

    fn builtin_type(&self, name: &str) -> Option<Sym> {
        if name == "Self" {
            return self.owner.map(Sym::Def);
        }
        let known = zex_check::checker::BUILTIN_TYPE_NAMES.contains(&name);
        (known || matches!(name, "Lend" | "Cell")).then(|| Sym::Builtin(name.into()))
    }

    // ---- statements

    fn block(&mut self, b: &'a Block) {
        let mark = self.locals.len();
        b.stmts.iter().for_each(|s| self.stmt(s));
        self.locals.truncate(mark);
    }

    fn stmt(&mut self, s: &'a Stmt) {
        match &s.kind {
            StmtKind::Let {
                pat:
                    Pattern {
                        kind: PatKind::Name(id),
                        ..
                    },
                value,
                ..
            } if is_hidden(&id.name) => {
                match id.name.starts_with("$arg") {
                    true => drop(self.given.insert(&id.name, &value.expr)),
                    false => self.expr(&value.expr),
                };
            }
            StmtKind::Let { pat, ty, value, .. } => {
                ty.iter().for_each(|t| self.ty(t));
                self.expr(&value.expr);
                let t = self.n.p.expr_ty.get(&value.expr.id).copied();
                let mark = self.uses.len();
                self.pattern(pat, t, true);
                // The name in an arm of a `select` comes before the statement created by the
                // parser, and can't have a type there.
                if ty.is_none() && s.span.lo <= pat.span.lo {
                    let new = self.uses.get(mark..).unwrap_or_default();
                    let new = new.iter().filter_map(|u| match u.sym {
                        Sym::Local(id) if u.decl => Some((u.span, id)),
                        _ => None,
                    });
                    self.bare.extend(new);
                }
            }
            StmtKind::Const(c) => {
                c.ty.iter().for_each(|t| self.ty(t));
                self.expr(&c.value);
                self.declare(&c.name, c.id);
            }
            StmtKind::ConstAssert(c) => self.expr(&c.cond),
            StmtKind::Assign { place, value, .. } => {
                self.expr(place);
                self.expr(&value.expr);
            }
            StmtKind::Loop { label, kind, body } => {
                let mark = self.locals.len();
                match kind {
                    LoopKind::Infinite => {}
                    LoopKind::While(x) => self.expr(x),
                    LoopKind::For { binding, iter, .. } => {
                        self.expr(iter);
                        binding.iter().for_each(|b| self.declare(&b.name, b.id));
                    }
                }
                let labels = self.labels.len();
                if let Some(l) = label {
                    self.put_as(l, Some(Sym::Label(s.id)), true);
                    self.labels.push((&l.name, s.id));
                }
                self.block(body);
                self.labels.truncate(labels);
                self.locals.truncate(mark);
            }
            StmtKind::ConstLoop { iter, body, .. } => {
                self.expr(iter);
                self.block(body);
            }
            StmtKind::Defer(x) | StmtKind::Expr(x) => self.expr(x),
            StmtKind::Yield(v) => v.iter().for_each(|v| self.expr(&v.expr)),
            StmtKind::Error => {}
        }
    }

    // ---- patterns

    /// `t` is the type of the value, if known.
    fn pattern(&mut self, p: &'a Pattern, t: Option<TyId>, is_let: bool) {
        match &p.kind {
            PatKind::Wild | PatKind::None | PatKind::Error => {}
            PatKind::Lit(x) => self.expr(x),
            PatKind::Range { lo, hi, .. } => {
                self.expr(lo);
                self.expr(hi);
            }
            PatKind::Name(id) => {
                if !is_let && self.found(id, |_| Place::Pattern(t)) {
                    return;
                }
                if let Some(v) = self.n.p.pat_variant.get(&p.id) {
                    return self.put(id, Some(Sym::Def(*v)));
                }
                // After the first `|`, a name is the same one as before it.
                match self.n.p.res.get(&p.id) {
                    Some(Res::Local(first)) if *first != p.id => {
                        self.put(id, Some(Sym::Local(*first)));
                    }
                    _ => self.declare(id, p.id),
                }
            }
            PatKind::Tuple(ps) => {
                let ts = match t.map(|t| self.n.ty(t)) {
                    Some(Ty::Tuple(ts)) => &ts[..],
                    _ => &[],
                };
                for (i, p) in ps.iter().enumerate() {
                    self.pattern(p, ts.get(i).copied(), is_let);
                }
            }
            PatKind::Ctor { path, subs, .. } => {
                let of = self.pat_path(p, path);
                let fields = match of {
                    Some(Sym::Def(d)) => self.n.fields(d),
                    _ => &[],
                };
                for (i, s) in subs.iter().enumerate() {
                    let f = match &s.name {
                        Some(n) => fields.iter().find(|f| f.name == n.name),
                        None => fields.get(i),
                    };
                    if let Some(n) = &s.name {
                        self.put(n, f.map(|f| Sym::Field(f.id)));
                    }
                    self.pattern(&s.pat, f.map(|f| f.ty), is_let);
                }
            }
        }
    }

    /// The variant or type at the end of a pattern's path.
    fn pat_path(&mut self, p: &Pattern, path: &'a [Ident]) -> Option<Sym> {
        let variant = self.n.p.pat_variant.get(&p.id).copied();
        let mut syms = self.n.path(self.m, path);
        if let (Some(v), Some(last)) = (variant, syms.last_mut()) {
            *last = Some(Sym::Def(v));
        }
        for (i, (id, s)) in path.iter().zip(&syms).enumerate() {
            let before = i.checked_sub(1).and_then(|i| syms.get(i)?.clone());
            if let Some(b) = before {
                self.found(id, |_| Place::In(b));
            }
            self.put(id, s.clone());
        }
        syms.pop()?
    }

    // ---- expressions

    fn value_name(&self, e: &Expr, name: &str) -> Option<Sym> {
        let local = |v: &[(&str, NodeId)]| {
            let found = v.iter().rev().find(|l| l.0 == name);
            found.map(|l| self.local(l.1))
        };
        match self.n.p.res.get(&e.id) {
            Some(Res::Local(id) | Res::LocalConst(id)) => Some(self.local(*id)),
            Some(Res::Def(d)) => Some(self.as_written(*d, name, || self.n.global(self.m, name))),
            Some(Res::Module(m)) => Some(self.n.module(m)),
            Some(Res::Builtin(b)) => Some(Sym::Builtin(b.to_string())),
            // The checker only records it if there's no error.
            None => local(&self.locals)
                .or_else(|| local(&self.generics))
                .or_else(|| self.n.global(self.m, name))
                .or_else(|| self.builtin_type(name))
                .or_else(|| {
                    let known = zex_check::checker::BUILTIN_FNS.contains(&name);
                    known.then(|| Sym::Builtin(name.into()))
                }),
        }
    }

    /// The module or type named by an expression.
    fn named(&self, e: &Expr) -> Option<Sym> {
        if !matches!(e.kind, ExprKind::Field { .. }) {
            return self.find_named(e);
        }
        if let Some(s) = self.named.borrow().get(&e.id) {
            return s.clone();
        }
        let s = self.find_named(e);
        self.named.borrow_mut().insert(e.id, s.clone());
        s
    }

    fn find_named(&self, e: &Expr) -> Option<Sym> {
        let s = match &e.kind {
            ExprKind::Name(id) => self.value_name(e, &id.name)?,
            ExprKind::Field { base, name } => self.n.inside(&self.named(base)?, &name.name)?,
            ExprKind::Generic { base, .. } => return self.named(base),
            _ => return None,
        };
        match &s {
            Sym::Module(_) => Some(s),
            Sym::Builtin(b) if b.starts_with("std.") => Some(s),
            Sym::Builtin(b) => {
                // The methods of `int` belong to a type in the library.
                let l = Lang::from_name(b)?;
                self.n.p.types.lang_type(l).map(Sym::Def)
            }
            Sym::Def(d) => match self.n.def(*d)?.kind {
                DefKind::Type { .. } | DefKind::Interface { .. } => Some(s),
                _ => None,
            },
            _ => None,
        }
    }

    fn member(&mut self, e: &'a Expr, base: &'a Expr, name: &'a Ident, safe: bool) {
        let s = self.member_sym(e, base, name, safe);
        let of = self.named(base);
        self.found(name, |_| match of {
            Some(s) => Place::In(s),
            None => Place::Member {
                base: base.id,
                safe,
            },
        });
        self.expr(base);
        self.put(name, s);
    }

    /// What a name refers to if the checker resolved it to `d`. In a `thread.scope`,
    /// `thread.spawn` turns into a call of a different function that nobody can call
    /// directly. In that case use what was written.
    fn as_written(&self, d: DefId, name: &str, written: impl FnOnce() -> Option<Sym>) -> Sym {
        let is_other =
            |x: &zex_check::program::Def| matches!(x.kind, DefKind::Fn { .. }) && x.name != name;
        let other = self.n.def(d).is_some_and(is_other);
        other.then(written).flatten().unwrap_or(Sym::Def(d))
    }

    fn member_sym(&self, e: &Expr, base: &Expr, name: &Ident, safe: bool) -> Option<Sym> {
        if let Some(Res::Def(d)) = self.n.p.res.get(&e.id) {
            let written = || self.n.inside(&self.named(base)?, &name.name);
            return Some(self.as_written(*d, &name.name, written));
        }
        if let Some(of) = self.named(base) {
            return self.n.inside(&of, &name.name);
        }
        let mut t = *self.n.p.expr_ty.get(&base.id)?;
        if let (true, Ty::Opt(a)) = (safe, self.n.ty(t)) {
            t = *a;
        }
        self.n.member(t, &name.name, self.owner)
    }

    fn callee(&self, e: &Expr, callee: &Expr) -> Callee {
        use zex_check::program::CallInfo;
        let sym = match &callee.kind {
            ExprKind::Generic { base, .. } => return self.callee(e, base),
            ExprKind::Name(id) => self.value_name(callee, &id.name),
            ExprKind::Field { base, name } => self.member_sym(callee, base, name, false),
            ExprKind::SafeField { base, name } => self.member_sym(callee, base, name, true),
            _ => None,
        };
        // If there's no error, the checker knows better what was called.
        let call: Option<&CallInfo> = self.n.p.calls.get(&e.id);
        match call.map(|c| &c.kind) {
            Some(CallKind::Fn(d) | CallKind::Method(d)) => {
                let is_fn = |d: &DefId| {
                    let d = self.n.def(*d);
                    d.is_some_and(|d| matches!(d.kind, DefKind::Fn { .. }))
                };
                // See `as_written`.
                return match &sym {
                    Some(Sym::Def(s)) if is_fn(s) => Callee::Fn(*s),
                    _ => Callee::Fn(*d),
                };
            }
            Some(CallKind::Ctor(d) | CallKind::VariantCtor(d) | CallKind::Check(d)) => {
                return Callee::Make(*d)
            }
            _ => {}
        }
        match sym {
            Some(Sym::Def(d)) => match self.n.def(d).map(|d| &d.kind) {
                Some(DefKind::Type { .. } | DefKind::Variant { .. }) => Callee::Make(d),
                Some(DefKind::Fn { .. } | DefKind::Method { .. } | DefKind::IfaceMethod { .. }) => {
                    Callee::Fn(d)
                }
                _ => self.called_value(callee),
            },
            Some(Sym::Builtin(b)) => match (b.strip_prefix('.'), &callee.kind) {
                (Some(m), ExprKind::Field { base, .. } | ExprKind::SafeField { base, .. }) => {
                    match self.n.p.expr_ty.get(&base.id) {
                        Some(t) => Callee::Made(*t, m.into()),
                        None => Callee::Unknown,
                    }
                }
                _ => Callee::Builtin(b),
            },
            _ => self.called_value(callee),
        }
    }

    fn called_value(&self, callee: &Expr) -> Callee {
        let t = self.n.p.expr_ty.get(&callee.id);
        t.map_or(Callee::Unknown, |t| Callee::Value(*t))
    }

    fn call(&mut self, e: &'a Expr, callee: &'a Expr, args: &'a [Arg]) {
        self.expr(callee);
        let c = self.callee(e, callee);
        self.args(c, args);
    }

    fn args(&mut self, c: Callee, args: &'a [Arg]) {
        for (i, a) in args.iter().enumerate() {
            let call = CallHere {
                callee: c.clone(),
                before: i,
            };
            self.calls.push(call);
            if let Some(n) = &a.name {
                let s = match &c {
                    Callee::Fn(d) => self.n.p.fn_sigs.get(d).and_then(|s| {
                        let p = s.params.iter().find(|p| p.name == n.name)?;
                        Some(Sym::Local(p.id))
                    }),
                    Callee::Make(d) => {
                        let f = self.n.fields(*d).iter().find(|f| f.name == n.name);
                        f.map(|f| Sym::Field(f.id))
                    }
                    _ => None,
                };
                self.put(n, s);
            }
            let x = self.written(&a.value.expr);
            self.is_arg = a.name.is_none() && matches!(x.kind, ExprKind::Name(_));
            self.expr(x);
            self.is_arg = false;
            self.calls.pop();
        }
    }

    /// Given an argument in the call created by the parser, returns the one written in the `spawn`.
    fn written(&self, e: &'a Expr) -> &'a Expr {
        match &e.kind {
            ExprKind::Match { scrutinee, .. } => {
                let of = hidden_name(scrutinee).and_then(|n| self.given.get(n));
                of.copied().unwrap_or(e)
            }
            _ => e,
        }
    }

    /// If the expression was created by the parser, visits only the parts that were
    /// actually written. Returns whether it was one.
    fn hidden(&mut self, e: &'a Expr) -> bool {
        match &e.kind {
            ExprKind::Name(_) => hidden_name(e).is_some(),
            // `$arms[i]`
            ExprKind::Index { base, .. } => hidden_name(base).is_some(),
            ExprKind::Match { scrutinee, .. } => hidden_name(scrutinee).is_some(),
            ExprKind::Call { callee, args } => match &callee.kind {
                ExprKind::Name(id) if is_hidden(&id.name) => {
                    args.iter().for_each(|a| self.expr(&a.value.expr));
                    true
                }
                ExprKind::Field { base, name } if is_hidden(&name.name) => {
                    match &*name.name {
                        "$recv_arm" => self.arm(e, base, "recv", args),
                        "$send_arm" | "$own_arm" => self.arm(e, base, "send", args),
                        "$sent_own" => args.iter().for_each(|a| self.expr(&a.value.expr)),
                        // The others only have hidden or repeated things in them.
                        _ => {}
                    }
                    true
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// `base.recv()` or `base.send(v)` in a `select`. The parser calls
    /// something else there.
    fn arm(&mut self, e: &'a Expr, base: &'a Expr, name: &str, args: &'a [Arg]) {
        self.inmost(e);
        self.expr(base);
        let t = self.n.p.expr_ty.get(&base.id).copied();
        let sym = t.and_then(|t| self.n.member(t, name, self.owner));
        let callee = match &sym {
            Some(Sym::Def(d)) => Callee::Fn(*d),
            _ => Callee::Unknown,
        };
        if let Some(span) = self.name_after(base.span.hi, e.span, name) {
            let name = name.to_string();
            self.put(&Ident { name, span }, sym);
        }
        self.args(callee, args);
    }

    /// Where the name is written after the next `.`.
    fn name_after(&self, from: u32, e: Span, name: &str) -> Option<Span> {
        let text = &self.n.p.sm.file(e.file).text;
        let rest = text.get(from as usize..e.hi as usize)?;
        let toks = lexer::lex(rest, e.file, &mut Diags::default());
        let mut toks = toks.iter();
        // The base may be in parentheses.
        toks.find(|t| t.tok == Tok::Dot)?;
        let t = toks.find(|t| t.tok != Tok::Newline)?;
        let is = matches!(&t.tok, Tok::Ident(n) if n == name);
        is.then(|| Span::new(e.file, from + t.span.lo, from + t.span.hi))
    }

    /// Records the expression if it's the smallest one at the position. The ones
    /// created by the parser come last, and can be larger.
    fn inmost(&mut self, e: &'a Expr) {
        let len = |e: &Expr| e.span.hi - e.span.lo;
        if self.at.is_some_and(|b| e.span.lo <= b && b <= e.span.hi)
            && self.expr.is_none_or(|old| len(e) <= len(old))
        {
            self.expr = Some(e);
        }
    }

    fn expr(&mut self, e: &'a Expr) {
        if self.hidden(e) {
            return;
        }
        self.inmost(e);
        match &e.kind {
            ExprKind::Int(_)
            | ExprKind::Float(_)
            | ExprKind::Duration(_)
            | ExprKind::Size(_)
            | ExprKind::Char(_)
            | ExprKind::Bool(_)
            | ExprKind::None
            | ExprKind::CStr(_)
            | ExprKind::Continue(None)
            | ExprKind::Break(None)
            | ExprKind::Return(None)
            | ExprKind::Error => {}
            ExprKind::Str(ps) => {
                for p in ps {
                    if let StrPart::Interp { expr, .. } = p {
                        self.expr(expr);
                    }
                }
            }
            ExprKind::Name(id) => {
                if !self.found(id, |_| Place::Value) {
                    let s = self.value_name(e, &id.name);
                    self.put(id, s);
                }
            }
            ExprKind::SelfValue => {
                let name = Ident {
                    name: "self".into(),
                    span: e.span,
                };
                let s = self.value_name(e, "self");
                self.put(&name, s);
            }
            ExprKind::Tuple(vs) | ExprKind::List(vs) => {
                vs.iter().for_each(|v| self.expr(&v.expr));
            }
            ExprKind::RepeatList { elem: a, count: b }
            | ExprKind::Binary { lhs: a, rhs: b, .. } => {
                self.expr(a);
                self.expr(b);
            }
            ExprKind::Map(ps) => {
                for (k, v) in ps {
                    self.expr(k);
                    self.expr(&v.expr);
                }
            }
            ExprKind::Unary { expr, .. }
            | ExprKind::Try(expr)
            | ExprKind::Return(Some(expr))
            | ExprKind::Fail(expr)
            | ExprKind::Spawn(expr)
            | ExprKind::Shared { expr, .. } => self.expr(expr),
            ExprKind::Range { lo, hi, .. } => {
                lo.iter().for_each(|x| self.expr(x));
                hi.iter().for_each(|x| self.expr(x));
            }
            ExprKind::Else { lhs, rhs } => {
                self.expr(lhs);
                let mark = self.locals.len();
                self.locals.push(("err", e.id));
                self.expr(rhs);
                self.locals.truncate(mark);
            }
            ExprKind::Generic { base, args } => {
                self.expr(base);
                args.iter().for_each(|a| self.type_arg(a));
            }
            ExprKind::Call { callee, args } => {
                // Methods are looked up by the call.
                self.call(e, callee, args);
            }
            ExprKind::Index { base, index } => {
                self.expr(base);
                self.expr(&index.expr);
            }
            ExprKind::Field { base, name } => self.member(e, base, name, false),
            ExprKind::SafeField { base, name } => self.member(e, base, name, true),
            ExprKind::DotIndex { base, args } => {
                self.expr(base);
                args.iter().for_each(|x| self.expr(x));
            }
            ExprKind::As { expr, ty } => {
                self.expr(expr);
                self.ty(ty);
            }
            ExprKind::If { cond, then, els } | ExprKind::ConstIf { cond, then, els } => {
                self.expr(cond);
                self.block(then);
                els.iter().for_each(|x| self.expr(x));
            }
            ExprKind::Match {
                scrutinee, arms, ..
            } => {
                self.expr(scrutinee);
                let t = self.n.p.expr_ty.get(&scrutinee.id).copied();
                let t = match t.map(|t| self.n.ty(t)) {
                    Some(Ty::Opt(a)) => Some(*a),
                    _ => t,
                };
                for a in arms {
                    let mark = self.locals.len();
                    a.pats.iter().for_each(|p| self.pattern(p, t, false));
                    a.guard.iter().for_each(|x| self.expr(x));
                    self.expr(&a.body);
                    self.locals.truncate(mark);
                }
            }
            ExprKind::Block(b) | ExprKind::Group(b) | ExprKind::Unsafe(b) => self.block(b),
            ExprKind::Closure {
                params, ret, body, ..
            } => {
                let mark = self.locals.len();
                for p in params {
                    p.ty.iter().for_each(|t| self.ty(t));
                    self.declare(&p.name, p.id);
                }
                ret.iter().for_each(|r| self.ret(r));
                self.block(body);
                self.locals.truncate(mark);
            }
            ExprKind::Break(Some(l)) | ExprKind::Continue(Some(l)) => {
                let s = self.labels.iter().rev().find(|x| x.0 == l.name);
                let s = s.map(|x| Sym::Label(x.1));
                self.put(l, s);
            }
            ExprKind::With { name, expr, body } => {
                self.expr(expr);
                let mark = self.locals.len();
                name.iter().for_each(|n| self.declare(n, e.id));
                self.block(body);
                self.locals.truncate(mark);
            }
            ExprKind::Select(arms) => {
                for a in arms {
                    match &a.kind {
                        SelectArmKind::Recv { expr, .. } | SelectArmKind::After(expr) => {
                            self.expr(expr);
                        }
                        SelectArmKind::Else => {}
                    }
                    self.expr(&a.body);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::{Path, PathBuf};
    use zex_check::{Mode, Sources};
    use zex_syntax::build::BuildCfg;

    fn programs(dir: &str) -> Vec<PathBuf> {
        let d = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
        let all = std::fs::read_dir(d.join(dir)).unwrap();
        let mut all: Vec<_> = all.map(|e| e.unwrap().path()).collect();
        all.retain(|p| p.extension().is_some_and(|e| e == "zex") || p.join("src").is_dir());
        all.sort();
        all
    }

    fn tables(p: &Path) -> Option<(Tables, bool)> {
        let package = zex_check::open_package(p).ok()?;
        let from = Sources {
            files: &zex_check::Disk,
            graph: None,
            parsed: None,
        };
        let (l, d) =
            zex_check::load_program(p, package.as_ref(), from, Mode::Test, BuildCfg::default())
                .ok()?;
        if d.has_errors() {
            return None;
        }
        let (t, d) = zex_check::check_tables(l, Mode::Test);
        Some((t.ok()?, d.has_errors()))
    }

    #[test]
    fn every_name_stands_for_something() {
        // Per module, the names that refer to nothing. With tasks, a library module can
        // have a different part of a `const if build.tasks`. So we check it both with and
        // without them, and each name has to be known in one of the two.
        let mut bad: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        let mut seen = HashSet::new();
        let mut count = 0;
        let mut native = programs("native");
        // Programs with tasks, except those where `@if` leaves something out.
        let has_tasks = |t: String| t.contains("spawn") && !t.contains("@if(");
        native.retain(|p| std::fs::read_to_string(p).is_ok_and(has_tasks));
        for p in [programs("run"), programs("zir_borrow"), native].concat() {
            // `@if` leaves out a large part of it.
            if p.ends_with("25_3_cond.zex") {
                continue;
            }
            let Some((t, _)) = tables(&p) else { continue };
            let n = Names::new(&t);
            let mut all = t.program.modules.iter();
            let tasks = all.any(|m| m.name == loader::TASKS);
            for (m, info) in t.program.modules.iter().enumerate() {
                // `std.c` has types with `@if`.
                if info.name == "std.c" || !seen.insert((info.path.clone(), tasks)) {
                    continue;
                }
                let mut unknown = HashSet::new();
                let uses = n.uses(m);
                for w in uses.windows(2) {
                    let same = w[0].span.hi > w[1].span.lo && w[0].sym != w[1].sym;
                    assert!(!same, "{}: {w:?}", info.path.display());
                }
                let at: HashMap<u32, &Use> = uses.iter().map(|u| (u.span.lo, u)).collect();
                let file = t.program.sm.file(info.ast.file);
                let tokens = lexer::lex(&file.text, info.ast.file, &mut Diags::default());
                for (i, k) in tokens.iter().enumerate() {
                    let Tok::Ident(name) = &k.tok else { continue };
                    count += 1;
                    let same = at.get(&k.span.lo).is_some_and(|u| u.span == k.span);
                    if !same && !is_word(&tokens, i) {
                        let (l, c) = file.line_col(k.span.lo);
                        unknown.insert(format!("{}:{l}:{c}: {name}", info.path.display()));
                    }
                }
                let all = bad.entry(info.path.clone());
                all.and_modify(|b| b.retain(|n| unknown.contains(n)))
                    .or_insert(unknown);
            }
        }
        assert!(count > 30_000, "only {count} names");
        let mut bad: Vec<String> = bad.into_values().flatten().collect();
        bad.sort();
        assert!(
            bad.is_empty(),
            "{} of {count}:\n{}",
            bad.len(),
            bad.join("\n")
        );
    }
}
