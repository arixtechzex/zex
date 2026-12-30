//! Writes the Zex source, and the C that lets the C compiler check it.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt::Write;
use std::sync::OnceLock;

use zex_syntax::ast::{ImportKind, ItemKind};
use zex_syntax::token::Kw;
use zex_syntax::{Diags, FileId};

use crate::macros::{Constant, Value};
use crate::parse::{Body, Func, Tag, TagKind, Unit};
use crate::types::*;
use crate::{shown, Options};

#[derive(Default)]
pub struct Made {
    /// Number of functions, types and constants translated.
    pub done: [usize; 3],
    /// What wasn't translated, and why.
    pub lost: Vec<(String, String)>,
    /// Function names.
    pub fns: Vec<String>,
    /// The Zex source below the header comment.
    pub text: String,
    /// C code without macros that fails to compile if the Zex source is wrong.
    pub check: String,
}

/// Names predefined in every Zex module, and those this file imports.
fn taken() -> &'static HashSet<String> {
    static NAMES: OnceLock<HashSet<String>> = OnceLock::new();
    NAMES.get_or_init(prelude_names)
}

fn prelude_names() -> HashSet<String> {
    let mut diags = Diags::default();
    let src = include_str!("../../../lib/prelude.zex");
    let m = zex_syntax::parser::parse_module(src, FileId(0), &mut 0, &mut diags);
    let mut out = HashSet::from(["Self".to_string(), "main".to_string()]);
    for it in m.items.iter().filter(|i| i.is_pub) {
        match &it.kind {
            ItemKind::Fn(x) => out.extend([x.name.name.clone()]),
            ItemKind::Type(x) => out.extend([x.name.name.clone()]),
            ItemKind::Interface(x) => out.extend([x.name.name.clone()]),
            ItemKind::Const(x) => out.extend([x.name.name.clone()]),
            ItemKind::Import(x) => match &x.kind {
                ImportKind::Names(ns) => out.extend(ns.iter().map(|n| n.name.clone())),
                ImportKind::Alias(n) => out.extend([n.name.clone()]),
                ImportKind::Plain => out.extend(x.path.last().map(|n| n.name.clone())),
            },
            _ => {}
        }
    }
    use zex_check::checker::{BUILTIN_FNS, BUILTIN_TYPE_NAMES};
    let std_c = Num::ALL.iter().map(|n| n.info().1);
    let names = BUILTIN_FNS.iter().chain(BUILTIN_TYPE_NAMES).copied();
    let names = names.chain(std_c).chain(["c_void", "transmute", "null"]);
    out.extend(names.map(String::from));
    out
}

/// Whether `s` is a valid name in both C and Zex.
fn is_name(s: &str) -> bool {
    s != "_"
        && !s.starts_with(|c: char| c.is_ascii_digit())
        && !s.is_empty()
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && Kw::from_word(s).is_none()
}

/// Name for a parameter or field, as close to the C one as possible.
fn inner_name(c: Option<&str>, i: usize, seen: &mut HashSet<String>) -> String {
    let mut name = match c {
        Some(n) if is_name(n) => n.to_string(),
        Some(n) if is_name(&format!("{n}_")) => format!("{n}_"),
        _ => format!("p{}", i + 1),
    };
    while !seen.insert(name.clone()) {
        name.push('_');
    }
    name
}

struct Writer<'u, 'a> {
    u: &'u Unit<'a>,
    o: &'u Options,
    /// Names that already mean something in Zex.
    taken: &'static HashSet<String>,
    /// Names declared by this file.
    used: HashSet<String>,
    /// What we use from `std.c`.
    imports: BTreeSet<&'static str>,
    /// The types used so far, and those we still have to write.
    tags: HashMap<TagId, String>,
    queue: VecDeque<TagId>,
    /// Last number appended to a name that was taken.
    numbers: HashMap<String, u32>,
    /// Whether `extern fc` is used.
    fns: bool,
    /// Pointers to functions that don't return get a name in the check, and this
    /// collects their declarations. gcc only accepts the attribute in a declaration,
    /// and not behind another `*`.
    never: RefCell<Vec<(TyId, String)>>,
    made: Made,
}

/// `wanted` has the files whose declarations were asked for.
pub fn write(
    u: &Unit<'_>,
    macros: &[Constant<'_>],
    wanted: &HashSet<u32>,
    o: &Options,
) -> Result<Made, String> {
    let mut w = Writer {
        u,
        o,
        taken: taken(),
        used: HashSet::new(),
        imports: BTreeSet::new(),
        tags: HashMap::new(),
        queue: VecDeque::new(),
        numbers: HashMap::new(),
        fns: false,
        never: RefCell::default(),
        made: Made {
            check: numbers(),
            ..Made::default()
        },
    };
    // Functions go first, since their names can't change.
    let mut fns = String::new();
    for f in &u.funcs {
        if !f.files.iter().any(|f| wanted.contains(f)) || !keep(o, f.name) {
            continue;
        }
        match w.func(f) {
            Ok(s) => {
                let _ = writeln!(fns, "    {s}");
                let c = w.c_func(f);
                // The symbol must already exist, otherwise there's nothing to compare.
                let there = format!("_Static_assert(sizeof(&{}) == 8, \"\")", f.name);
                w.check(f.name, &format!("{there};\n{c}"));
                w.used.insert(f.name.into());
                w.made.fns.push(f.name.into());
                w.made.done[0] += 1;
            }
            Err(why) => w.lose(f.name, &why),
        }
    }
    // Types, in the order of the header.
    let mut types: Vec<(usize, String)> = Vec::new();
    for t in &u.typedef_list {
        if wanted.contains(&t.file) && keep(o, t.name) {
            match w.alias(t.name, t.ty) {
                Ok(Some(s)) => types.push((t.pos, s)),
                Ok(None) => {}
                Err(why) => w.lose(t.name, &why),
            }
        }
    }
    for id in &u.done {
        let t = &u.tags[id.0 as usize];
        let named = t.known_as().is_some_and(|n| keep(o, n));
        let inside = matches!(&t.body, Body::Enum(vs, _) if vs.iter().any(|v| keep(o, v.0)));
        if wanted.contains(&t.file) && (named || inside) {
            w.tag(*id);
        }
        // Otherwise nobody would find out that its names are missing.
        if let (true, None, TagKind::Enum, Body::Lost(why)) =
            (wanted.contains(&t.file), t.known_as(), t.kind, &t.body)
        {
            w.lose("an `enum` without a name", why);
        }
    }
    let mut opaque = Vec::new();
    while let Some(id) = w.queue.pop_front() {
        let t = &u.tags[id.0 as usize];
        match w.body(id, t)? {
            Some(s) => types.push((t.pos, s)),
            None => opaque.push((t.pos, w.tags[&id].clone())),
        }
    }
    types.sort_by_key(|x| x.0);
    opaque.sort();
    for n in &o.enum_choice {
        let is = |t: &Tag<'_>| t.kind == TagKind::Enum && t.known_as() == Some(n);
        if !w.tags.iter().any(|(id, _)| is(&u.tags[id.0 as usize])) {
            return Err(format!("there is no `enum` of the name `{}`", shown(n, 80)));
        }
    }
    let mut consts = String::new();
    for c in macros {
        match w.constant(c) {
            Ok(Some(s)) => {
                let _ = writeln!(consts, "{s}");
            }
            Ok(None) => {}
            Err(why) => w.lose(c.name, &why),
        }
    }
    for l in &u.lost {
        if wanted.contains(&l.file) && keep(o, &l.name) {
            w.lose(&l.name, &l.why);
        }
    }
    // Keep one-line declarations together.
    let mut text = String::new();
    let mut before = 1;
    for (_, t) in &types {
        let t = t.trim();
        let lines = t.lines().count();
        if lines.max(before) > 1 && !text.is_empty() {
            text.push('\n');
        }
        text += t;
        text.push('\n');
        before = lines;
    }
    let opaque: Vec<String> = opaque.into_iter().map(|t| t.1).collect();
    Ok(w.file(&text, &consts, &opaque, &fns))
}

/// Whether `--allow` and `--block` let the name through.
pub fn keep(o: &Options, n: &str) -> bool {
    let has = |list: &[String]| list.iter().any(|p| n.starts_with(p.as_str()));
    (o.allow.is_empty() || has(&o.allow)) && !has(&o.block)
}

/// `s` as a Zex string literal.
fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' | '{' => out.extend(['\\', c]),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c == ' ' || c.is_ascii_graphic() || c.is_alphanumeric() => out.push(c),
            c => {
                let _ = write!(out, "\\u{{{:x}}}", c as u32);
            }
        }
    }
    out + "\""
}

impl<'a> Writer<'_, 'a> {
    /// Puts the parts in order.
    fn file(mut self, types: &str, consts: &str, opaque: &[String], fns: &str) -> Made {
        let mut parts: Vec<String> = Vec::new();
        let mut helpers = String::new();
        if self.fns {
            self.imports.insert("c_void");
            let null = self.free("null_fn".into());
            let addr = self.free("fn_addr".into());
            let _ = write!(
                helpers,
                "/// The null pointer as a function of C, where C takes it for \"none\". `F` is an\n\
                 /// `extern fc`; the place where the result is used says which.\n\
                 pub unsafe fc {null}<F>(): F {{ transmute<*c_void, F>(null()) }}\n\n\
                 /// The address of a function of C, an `extern fc`: one that comes from C may be\n\
                 /// null, and then it must not be called.\n\
                 pub unsafe fc {addr}<F>(own f: F): *c_void {{ transmute<F, *c_void>(own f) }}\n"
            );
        }
        let mut imports = String::new();
        if !self.imports.is_empty() {
            let names: Vec<&str> = self.imports.iter().copied().collect();
            let _ = writeln!(imports, "import std.c.{{{}}}", names.join(", "));
        }
        if self.fns {
            imports.push_str("import std.mem.{transmute}\nimport core.ptr.{null}\n");
        }
        parts.extend([imports, types.into(), consts.into()]);
        // Each block has one library, and even an empty block links it.
        let mut block = String::new();
        let last = self.o.link.len().saturating_sub(1);
        let empty = opaque.is_empty() && fns.is_empty();
        for (i, l) in self.o.link.iter().enumerate() {
            let _ = writeln!(block, "@link({})", quoted(l));
            if i < last || empty {
                let _ = writeln!(block, "extern \"C\" {{}}\n");
            }
        }
        if !empty {
            let _ = writeln!(block, "extern \"C\" {{");
            for n in opaque {
                let _ = writeln!(block, "    pub type {n}");
            }
            let gap = if opaque.is_empty() || fns.is_empty() {
                ""
            } else {
                "\n"
            };
            let _ = writeln!(block, "{gap}{fns}}}");
        }
        parts.extend([block, helpers]);
        let mut lost = String::new();
        for (n, why) in &self.made.lost {
            let _ = writeln!(lost, "// not translated: {n}: {why}");
        }
        parts.push(lost);
        let parts: Vec<&str> = parts.iter().map(|p| p.trim_end()).collect();
        let parts: Vec<&str> = parts.into_iter().filter(|p| !p.is_empty()).collect();
        self.made.text = parts.join("\n\n") + "\n";
        self.made
    }

    fn lose(&mut self, name: &str, why: &str) {
        self.made.lost.push((shown(name, 80), shown(why, 200)));
    }

    fn check(&mut self, name: &str, c: &str) {
        let name = shown(name, 80).replace('\\', "");
        for (_, d) in self.never.get_mut().iter_mut() {
            if !d.is_empty() {
                let _ = writeln!(self.made.check, "# 1 \"zex bindgen: {name}\"\n{d};");
                d.clear();
            }
        }
        let _ = writeln!(self.made.check, "# 1 \"zex bindgen: {name}\"\n{c};");
    }

    fn assert(&mut self, name: &str, c: &str) {
        self.check(name, &format!("_Static_assert({c}, \"zex bindgen\")"));
    }

    fn func(&mut self, f: &Func<'_>) -> Result<String, String> {
        if let Some(why) = &f.bad {
            return Err(why.clone());
        }
        if f.body {
            return Err("it has its body in the header: a library need not have it".into());
        }
        if !is_name(f.name) || self.taken.contains(f.name) {
            return Err("its name means something else in Zex".into());
        }
        if f.variadic && f.params.is_empty() {
            return Err("it has no parameter before `...`".into());
        }
        // Check this before writing anything for it.
        for p in &f.params {
            self.fits(p.ty.ty, false)?;
        }
        self.fits(f.ret.ty, true)?;
        let mut seen = HashSet::new();
        let mut ps = Vec::new();
        for (i, p) in f.params.iter().enumerate() {
            let name = inner_name(p.name, i, &mut seen);
            ps.push(format!("{name}: {}", self.ty(p.ty.ty)));
        }
        if f.variadic {
            ps.push("...".into());
        }
        let ret = match self.u.types.get(f.ret.ty) {
            Ty::Void if f.noreturn => ": never".into(),
            Ty::Void => String::new(),
            _ => format!(": {}", self.ty(f.ret.ty)),
        };
        Ok(format!("pub fc {}({}){ret}", f.name, ps.join(", ")))
    }

    /// Whether a value of type `t` can be passed to C and back, or why it can't. `void`
    /// is only allowed as a result.
    fn fits(&self, t: TyId, ret: bool) -> Result<(), String> {
        let u = self.u;
        match u.types.get(t) {
            Ty::Void if ret => Ok(()),
            Ty::Array(..) => Err("an array as a value".into()),
            Ty::Ptr(q) => match u.types.get(q.ty) {
                Ty::Void => Ok(()),
                Ty::Tag(t) => match &u.tags[t.0 as usize] {
                    t if t.known_as().is_none() => Err(format!(
                        "{} `{}` without a name",
                        t.kind.an(),
                        t.kind.word()
                    )),
                    // Nothing tells us how large it is.
                    t if t.kind == TagKind::Enum && !matches!(t.body, Body::Enum(..)) => {
                        Err("an `enum` whose values are not known".into())
                    }
                    _ => Ok(()),
                },
                Ty::Array(..) => Err("a pointer to an array".into()),
                Ty::Fn { variadic: true, .. } => Err("a pointer to a function with `...`".into()),
                Ty::Fn { ret, params, .. } => {
                    params.iter().try_for_each(|p| self.fits(p.ty, false))?;
                    self.fits(ret.ty, true)
                }
                _ => self.fits(q.ty, false),
            },
            Ty::BadPtr(why) => Err(why.clone()),
            Ty::Tag(id) => {
                u.layout(t)?;
                match u.tags[id.0 as usize].known_as() {
                    Some(_) => Ok(()),
                    None => Err("a type without a name".into()),
                }
            }
            _ => u.layout(t).map(drop),
        }
    }

    /// The Zex type for `t`. Only call this once `fits` or `layout` has said
    /// that there is one.
    fn ty(&mut self, t: TyId) -> String {
        let u = self.u;
        match u.types.get(t) {
            Ty::Num(n) => self.num(*n),
            Ty::Fixed(n, _) => (*n).into(),
            Ty::Bool => "bool".into(),
            Ty::Array(q, n) => format!("[{}; {}]", self.ty(q.ty), n.unwrap_or(0)),
            Ty::Tag(id) => self.tag(*id),
            Ty::Ptr(q) => match u.types.get(q.ty) {
                Ty::Fn { ret, params, .. } => {
                    self.fns = true;
                    let ps: Vec<String> = params.iter().map(|p| self.ty(p.ty)).collect();
                    let ret = match u.types.get(ret.ty) {
                        Ty::Void if q.quals & NORETURN != 0 => ": never".into(),
                        Ty::Void => String::new(),
                        _ => format!(": {}", self.ty(ret.ty)),
                    };
                    format!("extern fc({}){ret}", ps.join(", "))
                }
                _ => format!("*{}", self.ty(q.ty)),
            },
            Ty::Void | Ty::Fn { .. } | Ty::Bad(_) | Ty::BadPtr(_) => {
                self.imports.insert("c_void");
                "c_void".into()
            }
        }
    }

    fn num(&mut self, n: Num) -> String {
        let n = n.info().1;
        self.imports.insert(n);
        n.into()
    }

    /// The name of a type. Makes sure that the type gets written.
    fn tag(&mut self, id: TagId) -> String {
        if let Some(n) = self.tags.get(&id) {
            return n.clone();
        }
        let t = &self.u.tags[id.0 as usize];
        let name = match (t.known_as(), &t.body) {
            (Some(name), _) => self.tag_name(t, name),
            // Only its names get written.
            (None, Body::Enum(_, n)) => self.num(*n),
            (None, _) => String::new(),
        };
        self.tags.insert(id, name.clone());
        self.queue.push_back(id);
        name
    }

    fn tag_name(&mut self, t: &Tag<'a>, name: &str) -> String {
        let u = self.u;
        // C keeps tags separate from other names.
        let is = |q: &Q| matches!(u.types.get(q.ty), Ty::Tag(i) if std::ptr::eq(&u.tags[i.0 as usize], t));
        let here = u.typedefs.get(name).is_some_and(|q| !is(q));
        let other = here || u.vars.contains(name) || u.is_func(name) || u.consts.contains_key(name);
        let other = other || self.taken.contains(name);
        let odd = |c: char| !(c.is_ascii_alphanumeric() || c == '_');
        let name = match is_name(name) && !other {
            true => name.to_string(),
            false => format!("{}_{}", t.kind.word(), name.replace(odd, "_")),
        };
        self.free(name)
    }

    /// `name`, with a number appended if it's taken.
    fn free(&mut self, name: String) -> String {
        let u = self.u;
        let mut out = name.clone();
        let mut first = true;
        loop {
            let c = u.is_func(&out) || u.consts.contains_key(&out[..]);
            let ours = first || !u.typedefs.contains_key(&out[..]);
            if !c && ours && !self.taken.contains(&out) && self.used.insert(out.clone()) {
                return out;
            }
            first = false;
            let n = self.numbers.entry(name.clone()).or_insert(1);
            *n += 1;
            out = format!("{name}_{n}");
        }
    }

    /// `typedef`: another name for a type, unless it's the only one.
    fn alias(&mut self, name: &str, q: Q) -> Result<Option<String>, String> {
        let u = self.u;
        match u.types.get(q.ty) {
            Ty::Void => return Err("another name for `void`".into()),
            Ty::Fn { .. } => return Err("a function; pointers to it are `extern fc`".into()),
            Ty::Array(..) => {
                u.layout(q.ty)?;
            }
            Ty::Tag(id) => {
                let t = &u.tags[id.0 as usize];
                if t.known_as() == Some(name) {
                    self.tag(*id);
                    return Ok(None);
                }
                if !matches!(t.body, Body::Fields(..) | Body::Enum(..)) {
                    let n = t.known_as().unwrap_or("");
                    return Err(format!(
                        "another name for `{n}`, of which the size is not known"
                    ));
                }
            }
            _ => self.fits(q.ty, false)?,
        }
        if !is_name(name) || self.taken.contains(name) || !self.used.insert(name.into()) {
            return Err("its name means something else in Zex".into());
        }
        let ty = self.ty(q.ty);
        match (self.c_type(q.ty), u.layout(q.ty)) {
            (Some(c), _) => {
                self.assert(name, &format!("__builtin_types_compatible_p({name}, {c})"));
            }
            (None, Ok((size, _))) => self.assert(name, &format!("sizeof({name}) == {size}")),
            (None, Err(why)) => return Err(why),
        }
        self.made.done[1] += 1;
        Ok(Some(format!("pub type {name} = {ty}\n")))
    }

    /// The type `id` with its contents, or `None` if only its name is used.
    fn body(&mut self, id: TagId, t: &Tag<'a>) -> Result<Option<String>, String> {
        let name = self.tags[&id].clone();
        let known = t.known_as().unwrap_or("");
        match &t.body {
            Body::Enum(vs, n) => self.names(&name, t, vs, *n).map(Some),
            Body::Fields(fs, size, align) => {
                let c = t.in_c();
                self.assert(
                    known,
                    &format!("sizeof({c}) == {size} && _Alignof({c}) == {align}"),
                );
                let mut s = format!("@repr(c)\npub type {name} {{\n");
                let mut seen = HashSet::new();
                for (i, f) in fs.iter().enumerate() {
                    let field = inner_name(Some(f.name), i, &mut seen);
                    // All pointers have the same size, so a record can hold one even if Zex has no
                    // type for its target.
                    let (ty, note) = match self.field(f.ty.ty) {
                        Ok(ty) => (ty, String::new()),
                        Err(why) => {
                            self.imports.insert("c_void");
                            (
                                "*c_void".to_string(),
                                format!(" // not the type of C: {}", shown(&why, 200)),
                            )
                        }
                    };
                    let _ = writeln!(s, "    pub {field}: {ty}{note}");
                    let at = format!("(({c} *)0)->{}", f.name);
                    let (fs, fa) = (f.size, f.at);
                    let place = format!("__builtin_offsetof({c}, {}) == {fa}", f.name);
                    self.assert(known, &format!("{place} && sizeof({at}) == {fs}"));
                    if let (true, Some(t)) = (note.is_empty(), self.c_type(f.ty.ty)) {
                        let same = format!("__builtin_types_compatible_p(__typeof__({at}), {t})");
                        self.assert(known, &same);
                    }
                }
                self.made.done[1] += 1;
                Ok(Some(s + "}\n"))
            }
            body => {
                if let Body::Lost(why) = body {
                    let word = t.kind.word();
                    self.lose(known, &format!("what is in the `{word}`: {why}"));
                }
                self.made.done[1] += 1;
                Ok(None)
            }
        }
    }

    /// The type of a field. An error for a pointer to something Zex can't express.
    fn field(&mut self, t: TyId) -> Result<String, String> {
        match self.u.types.get(t) {
            Ty::Ptr(_) | Ty::BadPtr(_) => self.fits(t, false)?,
            Ty::Array(q, n) => {
                let (q, n) = (*q, n.unwrap_or(0));
                return Ok(format!("[{}; {n}]", self.field(q.ty)?));
            }
            _ => {}
        }
        Ok(self.ty(t))
    }

    /// An `enum`, as either a number plus one constant per name, or a choice.
    fn names(
        &mut self,
        name: &str,
        t: &Tag<'a>,
        vs: &[(&'a str, i128)],
        n: Num,
    ) -> Result<String, String> {
        let known = t.known_as();
        let choice = known.is_some_and(|k| self.o.enum_choice.iter().any(|c| c == k));
        if known.is_some() {
            let c = t.in_c();
            self.assert(
                known.unwrap_or(""),
                &format!("sizeof({c}) == {0} && _Alignof({c}) == {0}", n.info().2),
            );
            self.made.done[1] += 1;
        }
        if choice {
            let shown = shown(name, 80);
            let mut seen = HashSet::new();
            let mut s = format!("@repr({})\npub type {name} {{\n", n.info().1);
            for (v, i) in vs {
                if !seen.insert(*i) {
                    return Err(format!(
                        "`{shown}` has two names for {i}, which no choice has"
                    ));
                }
                if !is_name(v) {
                    return Err(format!("`{shown}` has a name that cannot be one in Zex"));
                }
                self.assert(v, &format!("{v} == {}", c_int(*i, n)));
                let _ = writeln!(s, "    | {v} = {i}");
            }
            if matches!(n, Num::Char | Num::Long | Num::ULong) || vs.is_empty() {
                return Err(format!("`{shown}` cannot be a choice: its numbers"));
            }
            return Ok(s + "}\n");
        }
        let mut s = String::new();
        let ty = match known {
            Some(_) => {
                let _ = writeln!(s, "pub type {name} = {}", self.num(n));
                name.to_string()
            }
            None => self.num(n),
        };
        for (v, i) in vs {
            // If it's blocked, we don't want it as part of something else either.
            if self.o.block.iter().any(|b| v.starts_with(b.as_str())) {
                continue;
            }
            if !is_name(v) || self.taken.contains(*v) || !self.used.insert((*v).into()) {
                self.lose(v, "its name means something else in Zex");
                continue;
            }
            self.assert(v, &format!("{v} == {}", c_int(*i, n)));
            let _ = writeln!(s, "pub const {v}: {ty} = {i}");
            self.made.done[2] += 1;
        }
        Ok(s)
    }

    /// A macro, or `None` if something else already has the name.
    fn constant(&mut self, c: &Constant<'_>) -> Result<Option<String>, String> {
        let u = self.u;
        // `#define f(x) g(x)` for a function, `#define A A` for an `enum`.
        if u.is_func(c.name) || u.vars.contains(c.name) || u.consts.contains_key(c.name) {
            return Ok(None);
        }
        let (v, text) = c.value.as_ref().map_err(Clone::clone)?;
        if !is_name(c.name) || self.taken.contains(c.name) || !self.used.insert(c.name.into()) {
            return Err("its name means something else in Zex".into());
        }
        let (ty, zex) = match v {
            Value::Text(s) => {
                let n = s.len() + 1;
                self.assert(c.name, &format!("sizeof({text}) == {n}"));
                ("str".into(), quoted(s))
            }
            Value::Int(v) => {
                self.number(c.name, text, &c_int(v.v, v.n), v.n);
                (self.num(v.n), v.v.to_string())
            }
            Value::Float(v, n) => {
                let f = if *n == Num::Float { "f" } else { "" };
                self.number(c.name, text, &format!("({v}{f})"), *n);
                (self.num(*n), v.clone())
            }
        };
        self.made.done[2] += 1;
        Ok(Some(format!("pub const {}: {ty} = {zex}", c.name)))
    }

    /// Checks that the expression `text` equals `v` and has the type `n`.
    fn number(&mut self, name: &str, text: &str, v: &str, n: Num) {
        let c = n.info().0;
        let ty = format!("_Generic(({text}), {c}: 1, default: 0)");
        self.assert(name, &format!("({text}) == {v} && {ty}"));
    }

    // ---------------------------------------------------------------- C

    /// Declares `f` the way we understood it.
    fn c_func(&self, f: &Func<'_>) -> String {
        let ps = f.params.iter().map(|p| p.ty).collect::<Vec<_>>();
        self.c_decl(f.ret, self.c_params(f.name, &ps, f.variadic))
    }

    fn c_params(&self, inner: &str, ps: &[Q], variadic: bool) -> String {
        let mut ps: Vec<String> = ps.iter().map(|p| self.c_decl(*p, String::new())).collect();
        if variadic {
            ps.push("...".into());
        }
        if ps.is_empty() {
            ps.push("void".into());
        }
        format!("{inner}({})", ps.join(", "))
    }

    /// The type `t` where C expects just a type, or `None` if it has no name.
    fn c_type(&self, t: TyId) -> Option<String> {
        let mut of = t;
        while let Ty::Array(q, _) = self.u.types.get(of) {
            of = q.ty;
        }
        match self.u.types.get(of) {
            Ty::Tag(id) if self.u.tags[id.0 as usize].known_as().is_none() => None,
            Ty::Bad(_) | Ty::BadPtr(_) => None,
            _ => Some(self.c_decl(Q { ty: t, quals: 0 }, String::new())),
        }
    }

    /// Name for the pointer `t` to `f`, a function that doesn't return.
    fn c_never(&self, t: TyId, f: Q) -> String {
        let name = format!("zex_never_{}", t.0);
        if !self.never.borrow().iter().any(|n| n.0 == t) {
            let d = self.c_decl(Q { quals: 0, ..f }, format!("(*{name})"));
            let d = format!("typedef {d} __attribute__((noreturn))");
            self.never.borrow_mut().push((t, d));
        }
        name
    }

    /// Declares `inner` as a `q`. Types are at most `limits::DEPTH` deep.
    fn c_decl(&self, q: Q, inner: String) -> String {
        let mut quals = String::new();
        for (bit, w) in [
            (CONST, "const "),
            (VOLATILE, "volatile "),
            (RESTRICT, "__restrict "),
        ] {
            if q.quals & bit != 0 {
                quals.push_str(w);
            }
        }
        let name = match self.u.types.get(q.ty) {
            Ty::Void => "void".into(),
            Ty::Bool => "_Bool".into(),
            Ty::Num(n) | Ty::Fixed(_, n) => n.info().0.into(),
            Ty::Tag(t) => self.u.tags[t.0 as usize].in_c(),
            Ty::Ptr(to) => {
                if to.quals & NORETURN != 0 {
                    return format!("{quals}{} {inner}", self.c_never(q.ty, *to));
                }
                let inner = format!("*{quals}{inner}");
                return match self.u.types.get(to.ty) {
                    Ty::Fn { .. } | Ty::Array(..) => self.c_decl(*to, format!("({inner})")),
                    _ => self.c_decl(*to, inner),
                };
            }
            Ty::Fn {
                ret,
                params,
                variadic,
            } => return self.c_decl(*ret, self.c_params(&inner, params, *variadic)),
            Ty::Array(of, n) => {
                let of = Q {
                    ty: of.ty,
                    quals: of.quals | q.quals,
                };
                return self.c_decl(of, format!("{inner}[{}]", n.unwrap_or(0)));
            }
            // Neither of these is ever part of a comparison.
            Ty::Bad(_) | Ty::BadPtr(_) => String::new(),
        };
        format!("{quals}{name} {inner}")
    }
}

/// `v` as a C expression of type `n`.
pub fn c_int(v: i128, n: Num) -> String {
    let c = n.info().0;
    match i64::try_from(v) {
        // C has no negative literals, only a minus applied to a positive one.
        Ok(i64::MIN) => format!("(({c})(-9223372036854775807LL - 1))"),
        Ok(_) => format!("(({c}){v}LL)"),
        Err(_) => format!("(({c}){v}ULL)"),
    }
}

/// Checks that the number types are what `std.c` says they are.
fn numbers() -> String {
    let mut s = String::from("# 1 \"zex bindgen: the numbers of C\"\n");
    for n in Num::ALL {
        let (c, _, size) = n.info();
        let _ = writeln!(s, "_Static_assert(sizeof({c}) == {size}, \"{c}\");");
    }
    s.push_str("_Static_assert(sizeof(void *) == 8 && sizeof(_Bool) == 1, \"pointers\");\n");
    s
}
