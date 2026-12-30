//! What can be written at a position, and which arguments a call takes. We put a
//! made-up name there and check the text, so it works while someone is typing. The
//! bodies of other functions are left out to make it fast.

use std::collections::HashSet;
use std::path::Path;

use zex_check::checker::{BUILTIN_FNS, BUILTIN_TYPE_NAMES, STD_ITEMS};
use zex_check::loader::{HIDDEN, LIB, STD_MODULES};
use zex_check::program::{DefKind, FieldInfo, Shape};
use zex_check::types::{DefId, Lang, Ty, TyId};
use zex_check::Tables;
use zex_syntax::ast::ImportKind;
use zex_syntax::build::Tier;
use zex_syntax::token::{Kw, Tok, Token};
use zex_syntax::{lexer, parser, Diags, FileId};

use crate::json::{map, Value};
use crate::made;
use crate::names::{Callee, Here, Names, Place, Sym};
use crate::show;

/// A text containing the made-up name.
pub struct Asked {
    pub text: String,
    pub name: String,
    pub at: u32,
    /// For a call: the number of arguments before the cursor, and the name given to
    /// the one at the cursor.
    pub before: usize,
    pub arg: Option<String>,
}

fn new_name(text: &str) -> String {
    let mut name = "zex_here".to_string();
    while text.contains(&name) {
        name.push('_');
    }
    name
}

/// The missing closing brackets, in case a block ends where a different token says
/// so. `at` is before the cursor.
fn closers(toks: &[Token], at: u32) -> String {
    let mut open: Vec<(char, u32)> = Vec::new();
    let mut missing: Vec<char> = Vec::new();
    for t in toks {
        let close = match t.tok {
            Tok::LParen => {
                open.push((')', t.span.lo));
                continue;
            }
            Tok::LBracket => {
                open.push((']', t.span.lo));
                continue;
            }
            Tok::LBrace => {
                open.push(('}', t.span.lo));
                continue;
            }
            Tok::RParen => ')',
            Tok::RBracket => ']',
            Tok::RBrace => '}',
            _ => continue,
        };
        // An extra bracket closes nothing.
        if !open.iter().any(|o| o.0 == close) {
            continue;
        }
        while let Some((c, lo)) = open.pop() {
            if c == close {
                break;
            }
            if lo < at && t.span.lo >= at && c != '}' {
                missing.push(c);
            }
        }
    }
    let rest = open.iter().rev().filter(|o| o.1 < at && o.0 != '}');
    missing.extend(rest.map(|o| o.0));
    missing.into_iter().collect()
}

/// `text` with `lo..hi` replaced by `new`, followed by something else if that
/// reduces the number of errors.
fn patch(text: &str, (lo, hi): (usize, usize), new: &str) -> Option<String> {
    let (a, b) = (text.get(..lo)?, text.get(hi..)?);
    let first = format!("{a}{new}{b}");
    let toks = lexer::lex(&first, FileId(0), &mut Diags::default());
    let close = closers(&toks, (lo + new.len()) as u32);
    let with = |s: &str| format!("{a}{new}{close}{s}{b}");
    let wrong = |t: &String| {
        let mut d = Diags::default();
        parser::parse_module(t, FileId(0), &mut 0, &mut d);
        d.list().iter().filter(|d| d.is_error()).count()
    };
    // A condition or function header is followed by a block, and the type of a
    // variable by its value.
    let mut all = vec![with(""), with(" {}"), with(" = 0")];
    // An arm of a `select` is one of a few calls and `->`.
    if text.contains("select") && all.iter().all(|t| wrong(t) > 0) {
        let rest = b.trim_start_matches(')');
        let shut = b.strip_suffix(rest).unwrap_or_default();
        let arrow = format!("{a}{new}{close}{shut} -> 0{rest}");
        all.extend([arrow, with(".recv()"), with(".recv() -> 0")]);
    }
    all.into_iter().min_by_key(wrong)
}

/// For completion. `None` where there can't be a name.
pub fn at_name(text: &str, at: usize) -> Option<Asked> {
    let part = |c: char| c.is_alphanumeric() || c == '_';
    let before = text.get(..at)?;
    let lo = before.trim_end_matches(part).len();
    let rest = text.get(at..)?;
    let hi = text.len() - rest.trim_start_matches(part).len();
    let word = text.get(lo..hi)?;
    if word.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let name = new_name(text);
    Some(Asked {
        text: patch(text, (lo, hi), &name)?,
        name,
        at: lo as u32,
        before: 0,
        arg: None,
    })
}

/// For the signature. The cursor is among the arguments of a call, and the
/// name replaces them.
pub fn at_call(text: &str, at: usize) -> Option<Asked> {
    let toks = lexer::lex(text, FileId(0), &mut Diags::default());
    let end = toks.partition_point(|t| (t.span.lo as usize) < at);
    // There can't be a call around a position in a string literal.
    let last = end.checked_sub(1).and_then(|i| toks.get(i))?;
    if matches!(last.tok, Tok::Str(_)) && at < last.span.hi as usize {
        return None;
    }
    let (mut depth, mut commas, mut arg_at, mut inner) = (0usize, 0, end, 0usize);
    let mut i = end;
    let open = loop {
        i = i.checked_sub(1)?;
        match &toks.get(i)?.tok {
            Tok::RParen | Tok::RBracket | Tok::RBrace => depth += 1,
            Tok::LParen | Tok::LBracket | Tok::LBrace if depth > 0 => depth -= 1,
            Tok::LParen if is_call(&toks, i) => break i,
            // A tuple or list. The call is further out.
            Tok::LParen | Tok::LBracket => (commas, arg_at, inner) = (0, i, inner + 1),
            Tok::LBrace => return None,
            Tok::Comma if depth == 0 => {
                if commas == 0 {
                    arg_at = i + 1;
                }
                commas += 1;
            }
            _ => {}
        }
    };
    if commas == 0 {
        arg_at = open + 1;
    }
    let arg = match (toks.get(arg_at), toks.get(arg_at + 1)) {
        (
            Some(Token {
                tok: Tok::Ident(n), ..
            }),
            Some(c),
        ) if c.tok == Tok::Colon => (c.span.lo as usize <= at).then(|| n.clone()),
        _ => None,
    };
    // Up to the end of the call, or the end of the line if the call isn't closed.
    let mut depth = 0usize;
    let mut hi = at + text.get(at..)?.find('\n').unwrap_or(text.len() - at);
    for t in toks.get(end..)? {
        match t.tok {
            Tok::LParen | Tok::LBracket | Tok::LBrace => depth += 1,
            Tok::RParen | Tok::RBracket if depth == 0 && inner > 0 => inner -= 1,
            Tok::RParen if depth == 0 => {
                hi = t.span.lo as usize;
                break;
            }
            Tok::RParen | Tok::RBracket | Tok::RBrace => match depth.checked_sub(1) {
                Some(d) => depth = d,
                None => break,
            },
            _ => {}
        }
    }
    let lo = toks.get(open)?.span.hi as usize;
    let name = new_name(text);
    Some(Asked {
        text: patch(text, (lo, hi.max(lo)), &name)?,
        name,
        at: lo as u32,
        before: commas,
        arg,
    })
}

/// Whether the `(` starts the arguments of a call.
fn is_call(toks: &[Token], i: usize) -> bool {
    let tok = |j: usize| i.checked_sub(j).and_then(|k| toks.get(k));
    let (Some(a), Some(open)) = (tok(1), toks.get(i)) else {
        return false;
    };
    // After `.` a keyword is a name: `thread.spawn(`.
    let is_name = match a.tok {
        Tok::Kw(_) => tok(2).is_some_and(|b| b.tok == Tok::Dot),
        _ => matches!(a.tok, Tok::Ident(_) | Tok::Gt | Tok::RParen | Tok::RBracket),
    };
    // `fc f(` is a declaration, and nobody writes `print (x)`.
    a.span.hi == open.span.lo && is_name && tok(2).is_none_or(|b| b.tok != Tok::Kw(Kw::Fc))
}

/// Values from `CompletionItemKind`.
#[derive(Clone, Copy)]
enum Kind {
    Method = 2,
    Function = 3,
    Field = 5,
    Variable = 6,
    Interface = 8,
    Module = 9,
    Property = 10,
    Enum = 13,
    Variant = 20,
    Constant = 21,
    Struct = 22,
    TypeParam = 25,
}

const THREAD: &str = "std.thread";

/// Functions in [`THREAD`] that the compiler substitutes for `thread.spawn`.
/// Nobody writes these.
const FOR_SPAWN: [&str; 4] = ["spawn_fallible", "spawn_in", "spawn_in_fallible", "loose"];

struct Items<'a> {
    n: &'a Names<'a>,
    /// Where the request comes from. Things that aren't `pub` are only visible in their own module.
    module: usize,
    seen: HashSet<String>,
    out: Vec<Value>,
}

/// Puts it on one line and limits the length.
fn line(code: &str) -> String {
    let parts = code
        .lines()
        .map(|l| l.split("//").next().unwrap_or(l).trim());
    let all = parts
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    match all.char_indices().nth(300) {
        Some((i, _)) => format!("{}...", all.get(..i).unwrap_or_default()),
        None => all,
    }
}

impl<'a> Items<'a> {
    /// `order`: what's closer comes first.
    fn put(&mut self, order: u8, name: &str, kind: Kind, detail: String) {
        if !self.seen.insert(name.to_string()) {
            return;
        }
        self.out.push(map([
            ("label", name.into()),
            ("kind", (kind as i64).into()),
            ("detail", detail.into()),
            ("sortText", format!("{order}{name}").into()),
        ]));
    }

    fn sym(&mut self, order: u8, name: &str, s: &Sym) {
        let kind = match s {
            Sym::Def(d) => match self.n.def(*d).map(|d| &d.kind) {
                Some(DefKind::Fn { .. }) => Kind::Function,
                Some(DefKind::Method { .. } | DefKind::IfaceMethod { .. }) => Kind::Method,
                Some(DefKind::Interface { .. }) => Kind::Interface,
                Some(DefKind::Variant { .. }) => Kind::Variant,
                Some(DefKind::Const { .. } | DefKind::Static { .. }) => Kind::Constant,
                _ => match self.n.p.type_info.get(d).map(|i| &i.shape) {
                    Some(Shape::Choice(_)) => Kind::Enum,
                    _ => Kind::Struct,
                },
            },
            Sym::Module(_) => Kind::Module,
            Sym::Builtin(b) if b.starts_with("std.") => Kind::Module,
            Sym::Builtin(b) if BUILTIN_TYPE_NAMES.contains(&&**b) => Kind::Struct,
            Sym::Builtin(b) if b == "math.pi" || b == "math.e" => Kind::Constant,
            Sym::Builtin(_) => Kind::Function,
            _ => Kind::Variable,
        };
        // Only the header of a type.
        let shown = show::sym(self.n, s, name, None).map(|s| s.code);
        let shown = shown.unwrap_or_default();
        let head = match kind {
            Kind::Struct | Kind::Enum | Kind::Interface => shown.split(" {\n").next(),
            _ => None,
        };
        self.put(order, name, kind, line(head.unwrap_or(&shown)));
    }

    /// Whether it's visible to code in this module.
    fn sees(&self, d: DefId) -> bool {
        self.n
            .def(d)
            .is_some_and(|d| d.is_pub || d.module == self.module)
    }

    /// Everything a module makes available to others.
    fn of_module(&mut self, s: &Sym) {
        let std = match s {
            Sym::Module(m) => {
                let of_threads = |m: &zex_check::program::ModInfo| m.is_lib && m.name == THREAD;
                let threads = self.n.p.modules.get(*m).is_some_and(of_threads);
                for d in self.n.top.get(*m).into_iter().flatten() {
                    if self.sees(*d.1) && !(threads && FOR_SPAWN.contains(d.0)) {
                        self.sym(1, d.0, &Sym::Def(*d.1));
                    }
                }
                self.imports(*m, 1, true);
                let of = |m: &'a zex_check::program::ModInfo| m.is_lib.then_some(&*m.name);
                self.n.p.modules.get(*m).and_then(of)
            }
            Sym::Builtin(b) => Some(&**b),
            _ => None,
        };
        let Some(std) = std.and_then(|s| s.strip_prefix("std.")) else {
            return;
        };
        for i in STD_ITEMS {
            if let Some(name) = i.strip_prefix(std).and_then(|r| r.strip_prefix('.')) {
                self.sym(1, name, &Sym::Builtin(i.to_string()));
            }
        }
    }

    fn imports(&mut self, m: usize, order: u8, only_pub: bool) {
        for (is_pub, imp, _) in self.n.imports_of(m) {
            if only_pub && !is_pub {
                continue;
            }
            let names = match &imp.kind {
                ImportKind::Plain => imp.path.last().map_or(&[][..], std::slice::from_ref),
                ImportKind::Alias(a) => std::slice::from_ref(a),
                ImportKind::Names(ns) => ns,
            };
            for n in names {
                if let Some(s) = self.n.global(m, &n.name) {
                    self.sym(order, &n.name, &s);
                }
            }
        }
    }

    /// All names usable anywhere in the module. `types`: only those usable as a type.
    fn globals(&mut self, types: bool) {
        let fits = |s: &Items, d: DefId| match s.n.def(d).map(|d| &d.kind) {
            Some(DefKind::Type { .. }) => true,
            Some(DefKind::Interface { .. }) => types,
            _ => !types,
        };
        let top = self.n.top.get(self.module);
        for (name, d) in top.into_iter().flatten() {
            if fits(self, *d) {
                self.sym(1, name, &Sym::Def(*d));
            }
        }
        self.imports(self.module, 1, false);
        let n = self.n;
        let names = n.imports_of(0).filter_map(|(_, i, _)| match &i.kind {
            ImportKind::Names(ns) => Some(ns),
            _ => None,
        });
        let names = names.flatten().map(|n| &*n.name);
        let declared = n.top.first().into_iter().flat_map(|t| t.keys().copied());
        for name in declared.chain(names) {
            match n.global(0, name) {
                Some(Sym::Def(d)) if n.def(d).is_some_and(|x| x.is_pub) && fits(self, d) => {
                    self.sym(2, name, &Sym::Def(d));
                }
                _ => {}
            }
        }
        // These need no import. Using one of them makes it a program with tasks.
        let has_tasks = |m: &zex_check::program::ModInfo| m.tier == Tier::Std;
        if n.p.modules.get(self.module).is_some_and(has_tasks) {
            let all: &[&str] = match types {
                true => &["Task", "Channel", "Sender", "Receiver"],
                false => &["Channel"],
            };
            for name in all {
                match n.global(self.module, name) {
                    Some(s) => self.sym(2, name, &s),
                    None => self.put(2, name, Kind::Struct, format!("type {name}")),
                }
            }
        }
        let made = ["List", "Map", "Set", "Cell", "Size"];
        let more = match types {
            true => BUILTIN_TYPE_NAMES.iter().chain(&["Cell"]),
            false => BUILTIN_FNS.iter().chain(&made),
        };
        for b in more {
            self.sym(2, b, &Sym::Builtin(b.to_string()));
        }
    }

    fn fields(&mut self, fs: &[FieldInfo], of: DefId) {
        let module = self.n.def(of).map(|d| d.module);
        for f in fs {
            if f.is_pub || module == Some(self.module) {
                let detail = format!("{}: {}", f.name, show::ty(self.n.p, f.ty));
                self.put(0, &f.name, Kind::Field, detail);
            }
        }
    }

    /// After the `.` of a value.
    fn members(&mut self, t: TyId, owner: Option<DefId>) {
        let (n, p) = (self.n, self.n.p);
        let inner = n.looked_into(t);
        for i in n.interfaces(inner, owner) {
            let ms = p.iface_info.get(&i).map_or(&[][..], |i| &i.methods);
            for (name, d) in ms {
                self.sym(1, name, &Sym::Def(*d));
            }
        }
        if let Some((d, _)) = p.types.decl_of(inner) {
            self.fields(n.fields(d), d);
            self.methods(d, true);
        }
        for t in [t, inner] {
            for sig in made::methods(n.ty(t)) {
                // A `shared` value is used like its contents.
                if t == inner || made::name_of(sig) == "weak" {
                    let sig = made::for_type(p, t, sig);
                    self.put(2, made::name_of(&sig), Kind::Method, sig.clone());
                }
            }
        }
    }

    fn methods(&mut self, d: DefId, of_value: bool) {
        let ms = self.n.p.type_info.get(&d).map(|i| &i.methods);
        for (name, m) in ms.into_iter().flatten() {
            let sig = self.n.p.fn_sigs.get(m);
            let has_self = sig.is_some_and(|s| s.self_mode.is_some());
            if has_self == of_value && self.sees(*m) {
                self.sym(1, name, &Sym::Def(*m));
            }
        }
    }

    /// After the `.` of a type.
    fn of_type(&mut self, d: DefId) {
        let p = self.n.p;
        let Some(i) = p.type_info.get(&d) else { return };
        if let Shape::Choice(vs) = &i.shape {
            self.variants(vs);
            if vs.iter().all(|v| v.fields.is_none()) {
                self.put(1, "from_int", Kind::Function, "fc from_int(n: int)".into());
            }
        }
        self.methods(d, false);
        if i.has_where {
            self.put(1, "check", Kind::Function, "fc check(...)".into());
        }
        if p.types.lang_type(Lang::Size) == Some(d) {
            self.put(1, "zero", Kind::Function, "fc zero(): Size".into());
        }
    }

    fn variants(&mut self, vs: &[zex_check::program::VariantInfo]) {
        for v in vs {
            self.sym(0, &v.name, &Sym::Def(v.def));
        }
    }

    fn arguments(&mut self, h: &Here) {
        let Some(call) = h.call.as_ref().filter(|_| h.is_arg) else {
            return;
        };
        let p = self.n.p;
        let all: Vec<(&str, TyId)> = match &call.callee {
            Callee::Fn(d) => {
                let ps = p.fn_sigs.get(d).map_or(&[][..], |s| &s.params);
                ps.iter().map(|p| (&*p.name, p.ty)).collect()
            }
            Callee::Make(d) => {
                let fs = self.n.fields(*d).iter();
                fs.map(|f| (&*f.name, f.ty)).collect()
            }
            _ => Vec::new(),
        };
        for (name, t) in all.iter().skip(call.before) {
            let detail = format!("{name}: {}", show::ty(p, *t));
            self.put(0, &format!("{name}: "), Kind::Property, detail);
        }
    }
}

/// Everything that can go where the made-up name is.
pub fn items(t: &Tables, m: usize, made: &str, path: &Path) -> Value {
    let n = Names::new(t);
    let Some(h) = n.here(m, made) else {
        return Vec::new().into();
    };
    let mut l = Items {
        n: &n,
        module: m,
        seen: HashSet::from([made.to_string()]),
        out: Vec::new(),
    };
    match &h.place {
        Place::Value => {
            l.arguments(&h);
            for (name, id) in h.locals.iter().rev() {
                l.sym(0, name, &Sym::Local(*id));
            }
            let values = h.generics.iter().rev();
            for (name, id) in values.filter(|g| n.p.lend.value_params.contains_key(&g.1)) {
                l.sym(0, name, &Sym::Local(*id));
            }
            l.globals(false);
        }
        Place::Type => {
            for (name, id) in h.generics.iter().rev() {
                let shown = show::sym(&n, &Sym::Local(*id), name, None);
                let shown = shown.map(|s| s.code).unwrap_or_default();
                l.put(0, name, Kind::TypeParam, shown);
            }
            if h.owner.is_some() {
                l.put(0, "Self", Kind::Struct, "the type around it".into());
            }
            l.globals(true);
        }
        Place::Member { base, safe } => {
            if let Some(mut t) = n.p.expr_ty.get(base).copied() {
                if let (true, Ty::Opt(a)) = (safe, n.ty(t)) {
                    t = *a;
                }
                l.members(t, h.owner);
            }
        }
        Place::In(Sym::Def(d)) => l.of_type(*d),
        Place::In(s) | Place::Names(Some(s)) => l.of_module(s),
        Place::Names(None) => {}
        Place::Pattern(t) => {
            let inner = t.and_then(|t| n.p.types.decl_of(n.looked_into(t)));
            let i = inner.and_then(|(d, _)| n.p.type_info.get(&d));
            if let Some(Shape::Choice(vs)) = i.map(|i| &i.shape) {
                l.variants(vs);
            }
        }
        Place::Import(before) => {
            let before: Vec<&str> = before.iter().map(|s| &**s).collect();
            for m in modules(path) {
                let rest = m.split('.').skip(before.len());
                if m.split('.').take(before.len()).eq(before.iter().copied()) {
                    if let Some(next) = { rest }.next() {
                        l.put(1, next, Kind::Module, "module".into());
                    }
                }
            }
        }
    }
    let mut all = l.out;
    all.sort_by_cached_key(|i| i.get("sortText").and_then(Value::str).map(String::from));
    all.into()
}

/// The modules a file can import: those of the library and those of
/// its own package.
fn modules(path: &Path) -> Vec<String> {
    let lib = LIB.iter().map(|l| l.0);
    let lib = lib.filter(|l| l.starts_with("std.") && !HIDDEN.contains(l));
    let mut all: Vec<String> = lib.map(String::from).collect();
    all.extend(STD_MODULES.iter().map(|m| format!("std.{m}")));
    let dir = path.ancestors().find(|d| d.join("zex.toml").is_file());
    let Some(src) = dir.map(|d| d.join("src")).filter(|s| path.starts_with(s)) else {
        return all;
    };
    let mut dirs = vec![(src, "app".to_string())];
    let mut seen = 0;
    while let Some((d, name)) = dirs.pop() {
        for e in std::fs::read_dir(d).into_iter().flatten().flatten() {
            seen += 1;
            if seen > 10_000 {
                return all;
            }
            let (file, Ok(t)) = (e.file_name(), e.file_type()) else {
                continue;
            };
            let file = file.to_string_lossy();
            // A link could lead back here.
            if t.is_dir() {
                dirs.push((e.path(), format!("{name}.{file}")));
            } else if let Some(m) = file.strip_suffix(".zex") {
                let root = name == "app" && ["main", "lib"].contains(&m);
                if t.is_file() && e.path() != path && !root {
                    all.push(format!("{name}.{m}"));
                }
            }
        }
    }
    all
}

/// The parameters in a signature, without `self`.
fn params(sig: &str) -> Vec<String> {
    let mut depth = 0;
    let mut out: Vec<String> = Vec::new();
    let mut inside = false;
    let mut last = ' ';
    for c in sig.chars() {
        match c {
            '(' if depth == 0 && !inside => {
                inside = true;
                out.push(String::new());
                continue;
            }
            ')' if depth == 0 && inside => break,
            '(' | '[' | '{' | '<' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            '>' if last != '-' => depth -= 1,
            ',' if depth == 0 && inside => {
                out.push(String::new());
                continue;
            }
            _ => {}
        }
        last = c;
        if let (true, Some(p)) = (inside, out.last_mut()) {
            p.push(c);
        }
    }
    let all = out.iter().map(|p| p.trim().to_string());
    let is_self = |p: &String| p.split(' ').next_back() == Some("self");
    all.filter(|p| !p.is_empty() && !is_self(p)).collect()
}

/// The signature of the call containing the made-up name.
pub fn signature(t: &Tables, m: usize, a: &Asked) -> Value {
    let n = Names::new(t);
    let call = n.here(m, &a.name).and_then(|h| h.call);
    let Some(call) = call else { return Value::Null };
    let p = n.p;
    let made_of = |d: DefId| {
        let fs = n.fields(d).iter();
        let fs: Vec<String> = fs
            .map(|f| format!("{}: {}", f.name, show::ty(p, f.ty)))
            .collect();
        let def = n.def(d)?;
        Some(format!("{}({})", def.name, fs.join(", ")))
    };
    let (label, doc) = match &call.callee {
        Callee::Fn(d) => match show::def(&n, *d) {
            Some(s) => (line(&s.code), s.doc),
            None => return Value::Null,
        },
        Callee::Make(d) => match made_of(*d) {
            Some(l) => (l, String::new()),
            None => return Value::Null,
        },
        Callee::Builtin(b) => match show::builtin(&n, b).filter(|s| s.code.contains('(')) {
            Some(s) => (line(&s.code), s.doc),
            None => return Value::Null,
        },
        Callee::Made(t, name) => match show::made_method(&n, *t, name) {
            Some(s) => (line(&s.code), String::new()),
            None => return Value::Null,
        },
        Callee::Value(t) if matches!(n.ty(*t), Ty::Fn(..) | Ty::CFn(..)) => {
            (show::ty(p, *t), String::new())
        }
        Callee::Value(_) | Callee::Unknown => return Value::Null,
    };
    let params = params(&label);
    let named = |x: &&str| {
        let of = |p: &String| p.split(':').next().and_then(|n| n.split(' ').next_back()) == Some(x);
        params.iter().position(of)
    };
    let active = match &a.arg {
        Some(x) => named(&&**x).unwrap_or(params.len()),
        None => a.before,
    };
    let list: Vec<Value> = params
        .iter()
        .map(|p| map([("label", p.as_str().into())]))
        .collect();
    let mut s = map([("label", label.into()), ("parameters", list.into())]);
    if let (Value::Map(s), false) = (&mut s, doc.is_empty()) {
        let doc = map([("kind", "markdown".into()), ("value", doc.into())]);
        s.insert("documentation".into(), doc);
    }
    map([
        ("signatures", vec![s].into()),
        ("activeSignature", 0.into()),
        ("activeParameter", (active as i64).into()),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` is the cursor, and `_` is the made-up name in the result.
    fn name(s: &str) -> String {
        let at = s.find('|').unwrap();
        let a = at_name(&s.replace('|', ""), at);
        a.map_or_else(|| "none".into(), |a| a.text.replace(&a.name, "_"))
    }

    #[test]
    fn the_made_up_name_makes_a_text_that_parses() {
        assert_eq!(name("fc f() {\n    x.|\n}"), "fc f() {\n    x._\n}");
        assert_eq!(name("fc f() {\n    x.le|n()\n}"), "fc f() {\n    x._()\n}");
        assert_eq!(
            name("fc f() {\n    g(a, [|\n}"),
            "fc f() {\n    g(a, [_])\n}"
        );
        assert_eq!(
            name("fc f() {\n    g(a.|\n    h(b)\n}"),
            "fc f() {\n    g(a._)\n    h(b)\n}"
        );
        assert_eq!(
            name("fc f() {\n    if a.|\n}"),
            "fc f() {\n    if a._ {}\n}"
        );
        assert_eq!(name("fc f(a: |"), "fc f(a: _) {}");
        assert_eq!(
            name("fc f() {\n    fix a: |\n}"),
            "fc f() {\n    fix a: _ = 0\n}"
        );
        assert_eq!(name("fc f() { 1|2 }"), "none");
        // In an arm of a `select`, both before and after the `->` is written.
        let arm = |s: &str| format!("fc f() {{\n    select {{\n        {s}\n    }}\n}}");
        for (given, want) in [
            ("v = c.|", "v = c._.recv() -> 0"),
            ("v = c.re| -> v", "v = c._.recv() -> v"),
            ("c.recv() -> x.|", "c.recv() -> x._"),
            ("c.send(|)", "c.send(_) -> 0"),
            ("c.recv() -> 1, after |", "c.recv() -> 1, after _ -> 0"),
        ] {
            assert_eq!(name(&arm(given)), arm(want));
        }
    }

    #[test]
    fn the_call_around_a_place() {
        let call = |s: &str| {
            let at = s.find('|').unwrap();
            let a = at_call(&s.replace('|', ""), at)?;
            Some((a.text.replace(&a.name, "_"), a.before, a.arg))
        };
        let is = |s: &str, t: &str, n, arg: Option<&str>| {
            let want = Some((t.to_string(), n, arg.map(String::from)));
            assert_eq!(call(s), want, "{s}");
        };
        is("fc f() { g(|) }", "fc f() { g(_) }", 0, None);
        is("fc f() { g(1, h(2, 3), |4) }", "fc f() { g(_) }", 2, None);
        is("fc f() { g(1, (2, |3)) }", "fc f() { g(_) }", 1, None);
        is("fc f() { g(1, |\n}", "fc f() { g(_)\n}", 1, None);
        is("fc f() { g(1, b: |2) }", "fc f() { g(_) }", 1, Some("b"));
        is("fc f() { g(b: |2) }", "fc f() { g(_) }", 0, Some("b"));
        is("fc f() { a.spawn(|) }", "fc f() { a.spawn(_) }", 0, None);
        is("fc f() { spawn g(1, |) }", "fc f() { spawn g(_) }", 1, None);
        for none in [
            "fc f(|) {}",
            "fc f() { g(fc(x) { |x }) }",
            "fc f() { g(\"a|\") }",
            "fc f() { spawn(|) }",
            "|",
        ] {
            assert_eq!(call(none), None, "{none}");
        }
    }

    #[test]
    fn parameters_of_a_signature() {
        let p = params("fc fold<A>(mut self, own init: A, f: fc(A, (T, U)): A): A");
        assert_eq!(p, ["own init: A", "f: fc(A, (T, U)): A"]);
        assert_eq!(params("fc f()"), Vec::<String>::new());
        assert_eq!(params("fc(int, str): bool"), ["int", "str"]);
    }
}
