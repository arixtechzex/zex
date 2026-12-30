//! Renames something everywhere. We try it on copies first, and
//! don't do it at all if that causes a new error or makes a name
//! refer to something else.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use zex_check::program::DefKind;
use zex_check::types::DefId;
use zex_syntax::ast::*;
use zex_syntax::token::{StrPiece, Tok, Token};
use zex_syntax::{codes, lexer, Diags, FileId, Span};

use crate::ask::{self, Key, View};
use crate::check::{look, Docs, Looked, Target, Tried};
use crate::names::{is_word, Names, Sym, Use};
use crate::text::Text;
use crate::Env;

/// What's at the position, if it can be renamed.
pub fn prepare(v: &View, theirs: &[bool], at: u32) -> Result<(Use, Key, String), String> {
    let (Some(u), _) = v.names.at(v.module, at) else {
        return Err("there is no name here".into());
    };
    let name = text_at(v, u.span);
    if matches!(u.sym, Sym::Module(_)) {
        return Err(format!(
            "`{name}` is a module: its name is that of the file"
        ));
    }
    let (_, k) = declared(v, theirs, &u.sym, &name)?;
    Ok((u, k, name))
}

fn text_at(v: &View, s: Span) -> String {
    let text = &v.names.p.sm.file(s.file).text;
    let name = text.get(s.lo as usize..s.hi as usize);
    name.unwrap_or_default().into()
}

/// The declaration, if it can be changed.
fn declared(v: &View, theirs: &[bool], s: &Sym, name: &str) -> Result<(Span, Key), String> {
    let refuse = |why: &str| Err(format!("`{name}` {why}"));
    let Some(d) = v.names.declared(s) else {
        return refuse("is a part of the language");
    };
    let Some(k) = ask::key(v, s) else {
        return refuse("is declared in the library");
    };
    if theirs.get(d.file.0 as usize).is_some_and(|t| *t) {
        return refuse("is declared in another package");
    }
    let real = text_at(v, d);
    if real != name {
        return refuse(&format!("is another name for `{real}`"));
    }
    if name == "self" {
        return refuse("is a word of the language");
    }
    if let Sym::Def(d) = s {
        if v.names.p.main == Some(*d) || (name == "main" && is_top_fn(&v.names, *d)) {
            return refuse("is where the program starts");
        }
        if is_outside(&v.names, *d) {
            return refuse("is a name that C code knows");
        }
    }
    Ok((d, k))
}

fn is_top_fn(n: &Names, d: DefId) -> bool {
    matches!(n.def(d).map(|d| &d.kind), Some(DefKind::Fn { .. }))
}

fn is_outside(n: &Names, d: DefId) -> bool {
    let Some(d) = n.def(d) else { return false };
    let DefKind::Fn { item } = d.kind else {
        return false;
    };
    let items = n.p.modules.get(d.module).map(|m| &m.ast.items);
    items.and_then(|i| i.get(item)).is_some_and(|it| {
        let ItemKind::Fn(f) = &it.kind else {
            return false;
        };
        f.is_extern || it.annotations.iter().any(|a| a.is("export"))
    })
}

/// A method has the same name in the interface and all types that implement it.
fn family(n: &Names, s: &Sym) -> Vec<Sym> {
    let Sym::Def(first) = s else {
        return vec![s.clone()];
    };
    let name = match n.def(*first) {
        Some(d) if matches!(d.kind, DefKind::Method { .. } | DefKind::IfaceMethod { .. }) => {
            &d.name
        }
        _ => return vec![s.clone()],
    };
    // Groups the methods of each type with those of its interfaces: same
    // name, same thing.
    let mut groups: Vec<Vec<DefId>> = Vec::new();
    let of_iface = |i: &DefId| {
        let ms = n.p.iface_info.get(i).map_or(&[][..], |i| &i.methods);
        ms.iter().filter(|m| m.0 == *name).map(|m| m.1)
    };
    for t in n.p.type_info.values() {
        let own = t.methods.get(name).copied();
        groups.push(
            own.into_iter()
                .chain(t.impls.iter().flat_map(of_iface))
                .collect(),
        );
    }
    for (d, i) in &n.p.iface_info {
        let all = std::iter::once(d).chain(&i.supers);
        groups.push(all.flat_map(of_iface).collect());
    }
    let mut all = HashSet::from([*first]);
    loop {
        let before = all.len();
        for g in &groups {
            if g.iter().any(|d| all.contains(d)) {
                all.extend(g);
            }
        }
        if all.len() == before {
            break;
        }
    }
    let mut all: Vec<DefId> = all.into_iter().collect();
    all.sort_by_key(|d| d.0);
    all.into_iter().map(Sym::Def).collect()
}

fn is_name(s: &str) -> bool {
    let mut d = Diags::default();
    let toks = lexer::lex(s, FileId(0), &mut d);
    let first = matches!(toks.first().map(|t| &t.tok), Some(Tok::Ident(n)) if n == s);
    d.list().is_empty() && first && s != "_" && s.len() <= 200
}

/// The places to change in each file.
pub type Edits = BTreeMap<PathBuf, (Text, Vec<(u32, u32)>)>;

/// `builds` has every program that could use it.
pub fn rename(
    builds: &[Target],
    docs: &Docs,
    env: &Env,
    (key, old): (&Key, &str),
    new: &str,
) -> Result<Edits, String> {
    if !is_name(new) {
        return Err(format!("`{new}` is not a name"));
    }
    let mut edits = Edits::new();
    if old == new {
        return Ok(edits);
    }
    let mut before: Vec<(&Target, Looked)> = Vec::new();
    for t in builds {
        let Some(l) = look(t, docs, &Tried::new(), env) else {
            return Err("the program cannot be checked".into());
        };
        if l.broken {
            return Err("the program has syntax errors, so not all names are known".into());
        }
        let Some(v) = View::new(&l.tables, &l.paths, &key.path) else {
            continue;
        };
        let Some(s) = ask::of_key(&v, key) else {
            continue;
        };
        collect(&v, &l.theirs, &s, old, &mut edits)?;
        before.push((t, l));
    }
    if let Some(p) = edits.keys().find(|p| !belongs(p, builds)) {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        let why = "which is there only through a link, so it stays as it is";
        return Err(format!(
            "`{old}` is also in `{name}` of another directory, {why}"
        ));
    }
    for (_, spans) in edits.values_mut() {
        spans.sort();
        spans.dedup();
    }
    let mut tried = Tried::new();
    for (path, (text, spans)) in &edits {
        let mut out = String::new();
        let mut from = 0;
        for (lo, hi) in spans {
            out += text.as_str().get(from..*lo as usize).unwrap_or_default();
            out += new;
            from = *hi as usize;
        }
        out += text.as_str().get(from..).unwrap_or_default();
        tried.insert(path.clone(), out);
    }
    for (t, a) in &before {
        let b = look(t, docs, &tried, env).filter(|b| !b.broken);
        let b = b.ok_or_else(|| format!("with `{new}` the program does not parse"))?;
        same(a, &b, &edits, old, new)?;
    }
    Ok(edits)
}

/// Whether the file, given with links resolved, belongs to something that's open:
/// it's in the directory of the package, or is the single file.
fn belongs(path: &Path, builds: &[Target]) -> bool {
    match builds.iter().find(|t| !t.is_file) {
        Some(package) => path.starts_with(&package.path),
        None => builds.iter().any(|t| t.path == path),
    }
}

/// Finds all places in one build.
fn collect(v: &View, theirs: &[bool], s: &Sym, old: &str, edits: &mut Edits) -> Result<(), String> {
    let all = family(&v.names, s);
    for s in &all {
        declared(v, theirs, s, old)?;
    }
    // A local is only visible there, except for the name of a parameter in a call.
    let inside = match s {
        Sym::Local(_) | Sym::Label(_) => v.names.declared(s).map(|d| {
            let m = v.names.p.modules.get(d.file.0 as usize);
            let mut items = m.into_iter().flat_map(|m| &m.ast.items);
            let around = |i: &&Item| i.span.lo <= d.lo && d.hi <= i.span.hi;
            items.find(around).map_or(d, |i| i.span)
        }),
        _ => None,
    };
    for (m, uses) in ask::all_uses(v) {
        let Some(module) = v.names.p.modules.get(m) else {
            continue;
        };
        let file = module.ast.file;
        let Some(path) = v.path(file) else { continue };
        let text = &v.names.p.sm.file(file).text;
        let mut spans: Vec<(u32, u32)> = Vec::new();
        for u in uses.iter().filter(|u| all.contains(&u.sym)) {
            // `Self`, or a different name from an import, stays as it is.
            if text.get(u.span.lo as usize..u.span.hi as usize) == Some(old) {
                spans.push((u.span.lo, u.span.hi));
            }
        }
        let known: HashSet<u32> = uses.iter().map(|u| u.span.lo).collect();
        let mut unknown = None;
        let toks = lexer::lex(text, file, &mut Diags::default());
        each_name(&toks, &mut |toks, i, at| {
            let (Some(Tok::Ident(n)), false) = (toks.get(i).map(|t| &t.tok), unknown.is_some())
            else {
                return;
            };
            let here = inside.is_none_or(|s| s.file == file && s.lo <= at && at < s.hi);
            if n == old && here && !known.contains(&at) && !is_word(toks, i) {
                unknown = Some(at);
            }
        });
        if let Some(at) = unknown {
            let t = Text::new(text.clone()).unwrap_or_default();
            let line = t.pos(at as usize).line + 1;
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            return Err(format!(
                "it is not known what `{old}` in line {line} of `{name}` stands for"
            ));
        }
        if !spans.is_empty() && theirs.get(m).is_some_and(|t| *t) {
            return Err(format!("another package uses `{old}`"));
        }
        if !spans.is_empty() {
            let e = edits.entry(path.clone());
            let new = || (Text::new(text.clone()).unwrap_or_default(), Vec::new());
            e.or_insert_with(new).1.extend(spans);
        }
    }
    Ok(())
}

/// Includes those inside string literals.
fn each_name(toks: &[Token], f: &mut dyn FnMut(&[Token], usize, u32)) {
    for (i, t) in toks.iter().enumerate() {
        match &t.tok {
            Tok::Ident(_) => f(toks, i, t.span.lo),
            Tok::Str(ps) => {
                for p in ps {
                    // The lexer limits the nesting depth.
                    if let StrPiece::Interp { tokens, .. } = p {
                        each_name(tokens, f);
                    }
                }
            }
            _ => {}
        }
    }
}

/// Whether the program is the same apart from the name.
fn same(a: &Looked, b: &Looked, edits: &Edits, old: &str, new: &str) -> Result<(), String> {
    let moved = |s: Span| {
        let path = a.paths.get(s.file.0 as usize).and_then(Option::as_ref);
        let spans = path.and_then(|p| edits.get(p)).map_or(&[][..], |e| &e.1);
        let to = |at: u32| {
            let n = spans.partition_point(|e| e.1 <= at) as i64;
            (i64::from(at) + n * (new.len() as i64 - old.len() as i64)) as u32
        };
        (s.file, to(s.lo), to(s.hi))
    };
    let mut known: HashMap<_, i32> = HashMap::new();
    for (code, s) in &a.errors {
        *known.entry((*code, moved(*s).0, moved(*s).1)).or_default() += 1;
    }
    for (code, s) in &b.errors {
        let n = known.entry((*code, s.file, s.lo)).or_default();
        *n -= 1;
        if *n < 0 {
            let title = codes::title(code);
            return Err(format!("with `{new}` there is an error: {title} ({code})"));
        }
    }
    let other = || {
        Err(format!(
            "with `{new}` a name would stand for something else"
        ))
    };
    if a.paths != b.paths {
        return other();
    }
    let (na, nb) = (Names::new(&a.tables), Names::new(&b.tables));
    let mut there: HashMap<Sym, Sym> = HashMap::new();
    let mut back: HashMap<Sym, Sym> = HashMap::new();
    for m in 0..a.paths.len() {
        if a.paths.get(m).is_none_or(Option::is_none) {
            continue;
        }
        let (ua, ub) = (na.uses(m), nb.uses(m));
        if ua.len() != ub.len() {
            return other();
        }
        for (x, y) in ua.iter().zip(&ub) {
            let place = moved(x.span) == (y.span.file, y.span.lo, y.span.hi);
            let to = there.entry(x.sym.clone()).or_insert_with(|| y.sym.clone());
            let from = back.entry(y.sym.clone()).or_insert_with(|| x.sym.clone());
            if !place || *to != y.sym || *from != x.sym {
                return other();
            }
        }
    }
    Ok(())
}
