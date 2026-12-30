//! Answers an editor's questions about a position in a file.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use zex_check::Tables;
use zex_syntax::ast::*;
use zex_syntax::extras::Extras;
use zex_syntax::{Diags, FileId, Span};

use crate::json::{map, Value};
use crate::names::{Names, Sym, Use};
use crate::show::{self, Shown};
use crate::text::{self, Pos, Text};

pub fn pos(p: Pos) -> Value {
    map([
        ("line", i64::from(p.line).into()),
        ("character", i64::from(p.col).into()),
    ])
}

pub fn range(t: &Text, s: Span) -> Value {
    range_of(&mut text::Ruler::new(t), s)
}

/// Same, for converting many spans in order.
pub fn range_of(t: &mut text::Ruler, s: Span) -> Value {
    let start = pos(t.pos(s.lo as usize));
    map([("start", start), ("end", pos(t.pos(s.hi as usize)))])
}

/// A checked program, the paths of its modules, and one file of it.
pub struct View<'a> {
    pub names: Names<'a>,
    pub paths: &'a [Option<PathBuf>],
    pub module: usize,
}

impl<'a> View<'a> {
    /// `None` if the file isn't part of the program.
    pub fn new(t: &'a Tables, paths: &'a [Option<PathBuf>], path: &Path) -> Option<View<'a>> {
        Some(View {
            module: paths.iter().position(|p| p.as_deref() == Some(path))?,
            names: Names::new(t),
            paths,
        })
    }

    pub fn path(&self, f: FileId) -> Option<&'a PathBuf> {
        self.paths.get(f.0 as usize)?.as_ref()
    }

    pub fn text(&self, f: FileId) -> Text {
        Text::new(self.names.p.sm.file(f).text.clone()).unwrap_or_default()
    }
}

pub type Uri<'a> = &'a dyn Fn(&Path) -> String;

pub fn definition(v: &View, at: u32, uri: Uri) -> Value {
    let (Some(u), _) = v.names.at(v.module, at) else {
        return Value::Null;
    };
    let Some(s) = v.names.declared(&u.sym) else {
        return Value::Null;
    };
    // Library code has no file that an editor could open.
    let Some(p) = v.path(s.file) else {
        return Value::Null;
    };
    map([("uri", uri(p).into()), ("range", range(&v.text(s.file), s))])
}

pub fn hover(v: &View, at: u32) -> Value {
    let p = v.names.p;
    let (u, e) = v.names.at(v.module, at);
    let Some(u) = u else { return Value::Null };
    // The name is the whole expression, or the end of it.
    let here = e.filter(|e| e.span.hi == u.span.hi && e.span.lo <= u.span.lo);
    let ty = here.and_then(|e| p.expr_ty.get(&e.id).copied());
    let ty = ty.filter(|t| !show::is_error(p, *t));
    let text = &p.sm.file(u.span.file).text;
    let name = text.get(u.span.lo as usize..u.span.hi as usize);
    let name = name.unwrap_or_default();
    let shown = match &u.sym {
        Sym::Builtin(b) if b.starts_with('.') => {
            let base = match e.map(|e| &e.kind) {
                Some(ExprKind::Field { base, .. } | ExprKind::SafeField { base, .. }) => {
                    p.expr_ty.get(&base.id).copied()
                }
                _ => None,
            };
            base.and_then(|t| show::made_method(&v.names, t, name))
        }
        s => show::sym(&v.names, s, name, ty),
    };
    let Some(mut s) = shown else {
        return Value::Null;
    };
    if let (Sym::Field(_), Some(t)) = (&u.sym, ty) {
        // Its type here can be more specific: a generic type filled in, or known not to be `none`.
        let t = show::ty(p, t);
        if !s.code.contains(&format!(": {t}")) {
            s.doc = format!("Here it is `{t}`.\n\n{}", s.doc).trim_end().into();
        }
    }
    map([
        ("contents", markdown(&s)),
        ("range", range(&v.text(u.span.file), u.span)),
    ])
}

/// The code in a fence that it can't close by itself, followed by the text.
pub fn markdown(s: &Shown) -> Value {
    let mut fence = "```".to_string();
    while s.code.contains(&fence) {
        fence.push('`');
    }
    let code = format!("{fence}zex\n{}\n{fence}", s.code);
    let value = match &*s.doc {
        "" => code,
        d => format!("{code}\n\n{d}"),
    };
    map([("kind", "markdown".into()), ("value", value.into())])
}

/// Identifies something with a name by the place of its declaration, so that it can
/// be found again in another check of the program.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    pub path: PathBuf,
    pub at: u32,
    pub module: bool,
}

pub fn key(v: &View, s: &Sym) -> Option<Key> {
    let d = v.names.declared(s)?;
    Some(Key {
        path: v.path(d.file)?.clone(),
        at: d.lo,
        module: matches!(s, Sym::Module(_)),
    })
}

/// What was declared there.
pub fn of_key(v: &View, k: &Key) -> Option<Sym> {
    let m = v.paths.iter().position(|p| p.as_ref() == Some(&k.path))?;
    if k.module {
        return Some(Sym::Module(m));
    }
    let uses = v.names.uses(m);
    let d = uses.iter().find(|u| u.decl && u.span.lo == k.at);
    d.map(|d| d.sym.clone())
}

/// The modules that can be changed, with all their names.
pub fn all_uses(v: &View) -> Vec<(usize, Vec<Use>)> {
    let ours = |m: &usize| v.paths.get(*m).is_some_and(Option::is_some);
    let all = (0..v.names.p.modules.len()).filter(ours);
    all.map(|m| (m, v.names.uses(m))).collect()
}

/// The places in each file. Two builds of a package have most of them in common.
pub type Places = BTreeMap<PathBuf, (Text, BTreeMap<(u32, u32), bool>)>;

pub fn references(v: &View, s: &Sym, out: &mut Places) {
    for (_, uses) in all_uses(v) {
        for u in uses.iter().filter(|u| u.sym == *s) {
            let Some(p) = v.path(u.span.file) else {
                continue;
            };
            let (_, places) = out
                .entry(p.clone())
                .or_insert_with(|| (v.text(u.span.file), BTreeMap::new()));
            places.insert((u.span.lo, u.span.hi), u.decl);
        }
    }
}

pub fn locations(all: &Places, with_decl: bool, uri: Uri) -> Value {
    let mut out: Vec<Value> = Vec::new();
    for (p, (text, places)) in all {
        let mut t = text::Ruler::new(text);
        for ((lo, hi), _) in places.iter().filter(|x| with_decl || !*x.1) {
            let s = Span::new(FileId(0), *lo, *hi);
            out.push(map([
                ("uri", uri(p).into()),
                ("range", range_of(&mut t, s)),
            ]));
        }
    }
    out.into()
}

/// The type after each name declared by a `fix` or `var` without one.
pub fn hints(v: &View, from: u32, to: u32) -> Value {
    let p = v.names.p;
    let mut out: Vec<Value> = Vec::new();
    let Some(m) = p.modules.get(v.module) else {
        return Value::Null;
    };
    let text = v.text(m.ast.file);
    let mut ruler = text::Ruler::new(&text);
    for (s, id) in v.names.without_type(v.module) {
        let Some(t) = p.local_tys.get(&id).filter(|t| !show::is_error(p, **t)) else {
            continue;
        };
        if s.hi < from || to < s.hi {
            continue;
        }
        out.push(map([
            ("position", pos(ruler.pos(s.hi as usize))),
            ("label", format!(": {}", show::ty(p, *t)).into()),
            // The kind for types.
            ("kind", 1.into()),
        ]));
    }
    out.into()
}

// ---- without a check

/// A single edit covering everything that differs.
pub fn formatting(text: &Text, new: &str) -> Value {
    let old = text.as_str();
    if old == new {
        return Vec::new().into();
    }
    let same = |a: &mut dyn Iterator<Item = (char, char)>| -> usize {
        a.take_while(|(a, b)| a == b).map(|x| x.0.len_utf8()).sum()
    };
    let start = same(&mut old.chars().zip(new.chars()));
    let (a, b) = (old.get(start..), new.get(start..));
    let (a, b) = (a.unwrap_or_default(), b.unwrap_or_default());
    let end = same(&mut a.chars().rev().zip(b.chars().rev()));
    let s = Span::new(FileId(0), start as u32, (old.len() - end) as u32);
    let new = new.get(start..new.len() - end).unwrap_or_default();
    vec![map([("range", range(text, s)), ("newText", new.into())])].into()
}

/// The declarations in a file, even if it has errors.
pub fn symbols(text: &Text) -> Value {
    let mut d = Diags::default();
    let mut extras = Extras {
        keep_all: true,
        ..Extras::default()
    };
    let m = zex_syntax::parser::parse_module_extras(
        text.as_str(),
        FileId(0),
        &mut 0,
        &mut d,
        zex_syntax::build::BuildCfg::default(),
        Some(&mut extras),
    );
    let one = |name: &str, kind: Kind, all: Span, at: Span, inner: Vec<Value>| {
        let name = match name.trim() {
            "" => "?",
            n => n,
        };
        let mut v = map([
            ("name", name.into()),
            ("kind", (kind as i64).into()),
            ("range", range(text, all.to(at))),
            ("selectionRange", range(text, at)),
        ]);
        if let (Value::Map(v), false) = (&mut v, inner.is_empty()) {
            v.insert("children".into(), inner.into());
        }
        v
    };
    let method = |f: &FnDecl| one(&f.name.name, Kind::Method, f.span, f.name.span, vec![]);
    let field = |f: &Field| one(&f.name.name, Kind::Field, f.span, f.name.span, vec![]);
    let mut out: Vec<Value> = Vec::new();
    for it in &m.items {
        let (name, kind, inner) = match &it.kind {
            ItemKind::Const(c) => (&c.name, Kind::Constant, vec![]),
            ItemKind::Static(c) => (&c.name, Kind::Variable, vec![]),
            ItemKind::Fn(f) => (&f.name, Kind::Function, vec![]),
            ItemKind::Interface(t) => {
                let ms = t.methods.iter().map(method);
                (&t.name, Kind::Interface, ms.collect())
            }
            ItemKind::Type(t) => {
                let ms = match &t.body {
                    TypeBody::Members(ms) => &ms[..],
                    _ => &[],
                };
                let variants = ms.iter().any(|m| matches!(m, Member::Variant(_)));
                let inner = ms.iter().map(|m| match m {
                    Member::Field(f) => field(f),
                    Member::Method(f) => method(f),
                    Member::Variant(v) => {
                        let fs = v.fields.iter().flatten().map(field).collect();
                        one(&v.name.name, Kind::Variant, v.span, v.name.span, fs)
                    }
                });
                let kind = if variants { Kind::Enum } else { Kind::Struct };
                (&t.name, kind, inner.collect())
            }
            ItemKind::Test(t) => {
                let name = format!("test \"{}\"", t.name);
                out.push(one(&name, Kind::Function, it.span, t.name_span, vec![]));
                continue;
            }
            ItemKind::Import(_)
            | ItemKind::Link
            | ItemKind::AnnotationDecl(_)
            | ItemKind::ConstAssert(_) => continue,
        };
        out.push(one(&name.name, kind, it.span, name.span, inner));
    }
    out.into()
}

/// Values from `SymbolKind`.
#[derive(Clone, Copy)]
enum Kind {
    Method = 6,
    Field = 8,
    Enum = 10,
    Interface = 11,
    Function = 12,
    Variable = 13,
    Constant = 14,
    Variant = 22,
    Struct = 23,
}
