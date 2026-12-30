//! How we display things: the way their declaration is written, with
//! the `///` above it.

use zex_check::program::{DefKind, Program};
use zex_check::types::{DefId, Ty, TyId};
use zex_syntax::ast::*;
use zex_syntax::Span;

use crate::made;
use crate::names::{Names, Sym};

/// The type as it's written, or `...` in place of parts that are too long. Even a
/// short program can have a type whose name would fill up the memory.
pub fn ty(p: &Program, t: TyId) -> String {
    match fits(p, t, &mut 200) {
        true => p.ty_name(t),
        false => "...".into(),
    }
}

fn fits(p: &Program, t: TyId, left: &mut u32) -> bool {
    if *left == 0 || t.0 as usize >= p.types.len() {
        return false;
    }
    *left -= 1;
    match p.types.get(t) {
        Ty::List(a)
        | Ty::Set(a)
        | Ty::Range(a)
        | Ty::Seq(a, _)
        | Ty::Lend(a, _)
        | Ty::Opt(a)
        | Ty::Shared(a)
        | Ty::Weak(a)
        | Ty::Cell(a)
        | Ty::Raw(a) => fits(p, *a, left),
        Ty::Map(a, b) | Ty::Res(a, b) | Ty::Array(a, b) => fits(p, *a, left) && fits(p, *b, left),
        Ty::Tuple(ts) | Ty::Adt(_, ts) | Ty::Iface(_, ts) => ts.iter().all(|t| fits(p, *t, left)),
        Ty::Fn(ps, r) => ps.iter().all(|t| fits(p, t.1, left)) && fits(p, *r, left),
        Ty::CFn(ps, r) => ps.iter().all(|t| fits(p, *t, left)) && fits(p, *r, left),
        Ty::Poly(ms) => ms.len() < 50 && ms.iter().all(|m| m.0.len() < 50),
        _ => true,
    }
}

/// Whether the type contains an error, which makes it useless to display.
pub fn is_error(p: &Program, t: TyId) -> bool {
    t.0 as usize >= p.types.len() || matches!(p.types.get(t), Ty::Error)
}

/// A declaration and the comment above it.
#[derive(Default, Debug, PartialEq)]
pub struct Shown {
    pub code: String,
    pub doc: String,
}

/// Longer than any signature someone would read.
const MAX: usize = 4000;

fn source(p: &Program, s: Span) -> &str {
    let text = &p.sm.file(s.file).text;
    text.get(s.lo as usize..s.hi as usize).unwrap_or_default()
}

/// Removes the indentation shared by all lines but the first.
fn unindent(s: &str) -> String {
    let s = s.trim_end();
    let end = s.char_indices().nth(MAX).map_or(s.len(), |c| c.0);
    let mut lines = s.get(..end).unwrap_or_default().lines();
    let first = lines.next().unwrap_or_default();
    let rest: Vec<&str> = lines.collect();
    let blank = |l: &&str| l.len() - l.trim_start_matches([' ', '\t']).len();
    let used = rest.iter().filter(|l| !l.trim().is_empty());
    let min = used.map(blank).min().unwrap_or(0);
    let mut out = first.to_string();
    for l in rest {
        out.push('\n');
        out.push_str(l.get(min..).unwrap_or_default());
    }
    if end < s.len() {
        out.push_str(" ...");
    }
    out
}

/// The `///` directly above the position.
fn doc(p: &Program, at: Span) -> String {
    let text = &p.sm.file(at.file).text;
    let before = text.get(..at.lo as usize).unwrap_or_default();
    let mut lines: Vec<&str> = Vec::new();
    // Anything on the same line as the declaration isn't a comment.
    for l in before.rsplit('\n').skip(1).take(500) {
        let Some(d) = l.trim().strip_prefix("///") else {
            break;
        };
        lines.push(d.strip_prefix(' ').unwrap_or(d));
    }
    lines.reverse();
    crate::tame::tame(&lines.join("\n"))
}

/// Starts after the annotations.
fn after(start: Span, notes: &[Annotation], end: u32) -> Span {
    let lo = notes.iter().map(|a| a.span.hi).max();
    Span::new(start.file, lo.unwrap_or(start.lo), end)
}

fn function(p: &Program, start: Span, notes: &[Annotation], f: &FnDecl) -> Shown {
    let end = f.body.as_ref().map_or(f.span.hi, |b| b.span.lo);
    Shown {
        code: unindent(source(p, after(start, notes, end)).trim_start()),
        doc: doc(p, start),
    }
}

/// `A(b: int)`, without the leading `|`.
fn variant(p: &Program, v: &Variant) -> String {
    let s = source(p, after(v.span, &v.annotations, v.span.hi));
    unindent(s.trim_start().trim_start_matches('|').trim_start())
}

/// `type A<T>: B { the fields }`, without the methods.
fn type_decl(p: &Program, it: &Item, t: &TypeDecl) -> String {
    let TypeBody::Members(ms) = &t.body else {
        return unindent(source(p, after(it.span, &it.annotations, it.span.hi)).trim_start());
    };
    let gens = t.generics.iter().map(|g| g.span.hi);
    let impls = t.impls.iter().map(|i| i.ty.span.hi);
    let from = gens.chain(impls).chain([t.name.span.hi]).max();
    let rest = source(p, Span::new(it.span.file, from.unwrap_or(0), it.span.hi));
    let open = from.unwrap_or(0) + rest.find('{').unwrap_or(0) as u32;
    let mut out = unindent(source(p, after(it.span, &it.annotations, open)).trim());
    let of = |m: &Member| match m {
        Member::Field(f) => {
            let s = source(p, after(f.span, &f.annotations, f.span.hi));
            Some(unindent(s.trim_start()))
        }
        Member::Variant(v) => Some(format!("| {}", variant(p, v))),
        Member::Method(_) => None,
    };
    let parts: Vec<String> = ms.iter().filter_map(of).collect();
    if parts.is_empty() {
        return out;
    }
    out.push_str(" {\n");
    for line in parts.iter().take(30) {
        out.push_str(&format!("    {}\n", line.trim_end_matches([',', ';'])));
    }
    if parts.len() > 30 {
        out.push_str("    ...\n");
    }
    out + "}"
}

pub fn def(n: &Names, d: DefId) -> Option<Shown> {
    let p = n.p;
    let def = n.def(d)?;
    let module = p.modules.get(def.module)?;
    let item = |i: usize| module.ast.items.get(i);
    match &def.kind {
        DefKind::Fn { item: i } => {
            let it = item(*i)?;
            let ItemKind::Fn(f) = &it.kind else {
                return None;
            };
            Some(function(p, it.span, &it.annotations, f))
        }
        DefKind::Method {
            item: i, member, ..
        } => match &item(*i)?.kind {
            ItemKind::Type(TypeDecl {
                body: TypeBody::Members(ms),
                ..
            }) => match ms.get(*member)? {
                Member::Method(f) => Some(function(p, f.span, &f.annotations, f)),
                _ => None,
            },
            _ => None,
        },
        DefKind::IfaceMethod { item: i, index, .. } => match &item(*i)?.kind {
            ItemKind::Interface(t) => {
                let f = t.methods.get(*index)?;
                Some(function(p, f.span, &f.annotations, f))
            }
            _ => None,
        },
        DefKind::Type { item: i } => {
            let it = item(*i)?;
            let ItemKind::Type(t) = &it.kind else {
                return None;
            };
            Some(Shown {
                code: type_decl(p, it, t),
                doc: doc(p, it.span),
            })
        }
        DefKind::Interface { item: i }
        | DefKind::Const { item: i }
        | DefKind::Static { item: i } => {
            let it = item(*i)?;
            let s = after(it.span, &it.annotations, it.span.hi);
            Some(Shown {
                code: unindent(source(p, s).trim_start()),
                doc: doc(p, it.span),
            })
        }
        DefKind::Variant { owner, .. } => {
            let DefKind::Type { item: i } = n.def(*owner)?.kind else {
                return None;
            };
            let ItemKind::Type(TypeDecl {
                body: TypeBody::Members(ms),
                ..
            }) = &item(i)?.kind
            else {
                return None;
            };
            let v = ms.iter().find_map(|m| match m {
                Member::Variant(v) if v.name.span == def.span => Some(v),
                _ => None,
            })?;
            let name = &n.def(*owner)?.name;
            Some(Shown {
                code: format!("{name}.{}", variant(p, v)),
                doc: doc(p, v.span),
            })
        }
    }
}

/// A field, by the id of its declaration.
fn field(p: &Program, id: NodeId) -> Option<Shown> {
    for it in p.modules.iter().flat_map(|m| &m.ast.items) {
        let ItemKind::Type(TypeDecl {
            body: TypeBody::Members(ms),
            ..
        }) = &it.kind
        else {
            continue;
        };
        for m in ms {
            let fs = match m {
                Member::Field(f) => std::slice::from_ref(f),
                Member::Variant(v) => v.fields.as_deref().unwrap_or_default(),
                Member::Method(_) => &[],
            };
            if let Some(f) = fs.iter().find(|f| f.id == id) {
                let s = after(f.span, &f.annotations, f.span.hi);
                return Some(Shown {
                    code: unindent(source(p, s).trim_start()),
                    doc: doc(p, f.span),
                });
            }
        }
    }
    None
}

/// What we know about a name. `here` is its type at this position, and `name` is
/// how it's written there.
pub fn sym(n: &Names, s: &Sym, name: &str, here: Option<TyId>) -> Option<Shown> {
    let p = n.p;
    let plain = |code: String| {
        Some(Shown {
            code,
            doc: String::new(),
        })
    };
    let here = here.filter(|t| !is_error(p, *t));
    match s {
        Sym::Local(id) => {
            let value = p.lend.value_params.get(id);
            let t = here.or(value.copied()).or(p.local_tys.get(id).copied());
            match t.filter(|t| !is_error(p, *t)) {
                Some(t) => plain(format!("{name}: {}", ty(p, t))),
                None => {
                    let bounds = n.bounds.get(id).into_iter().flatten();
                    let bounds = bounds.filter_map(|d| Some(&*n.def(*d)?.name));
                    let bounds: Vec<&str> = bounds.collect();
                    match &*bounds {
                        [] => plain(name.into()),
                        b => plain(format!("{name}: {}", b.join(" + "))),
                    }
                }
            }
        }
        Sym::Def(d) => def(n, *d),
        Sym::Field(id) => field(p, *id),
        Sym::Module(i) => plain(format!("module {}", p.modules.get(*i)?.name)),
        Sym::Label(_) => None,
        Sym::Builtin(b) => builtin(n, b),
    }
}

/// `print`, `math.sqrt`, `std.math`, `int`.
pub fn builtin(n: &Names, b: &str) -> Option<Shown> {
    if let Some((_, sig)) = made::FNS.iter().find(|f| f.0 == b) {
        return Some(Shown {
            code: sig.to_string(),
            doc: String::new(),
        });
    }
    // Some are declared in the library, and the compiler just knows them.
    if let Some((m, name)) = b.split_once('.').filter(|x| !x.0.is_empty()) {
        let m = format!("std.{m}");
        let m = n.p.modules.iter().position(|x| x.is_lib && x.name == m);
        if let Some(d) = m.and_then(|m| n.top.get(m)?.get(name)) {
            return def(n, *d);
        }
    }
    let code = match b {
        _ if b.starts_with("std.") => format!("module {b}"),
        _ if b.starts_with('.') => return None,
        _ => format!("type {b}"),
    };
    Some(Shown {
        code,
        doc: String::new(),
    })
}

/// A method that the compiler provides for the type.
pub fn made_method(n: &Names, t: TyId, name: &str) -> Option<Shown> {
    let find = |t| {
        let ms = made::methods(n.ty(t)).into_iter();
        let sig = { ms }.find(|m| made::name_of(m) == name)?;
        Some(made::for_type(n.p, t, sig))
    };
    Some(Shown {
        code: find(t).or_else(|| find(n.looked_into(t)))?,
        doc: String::new(),
    })
}
