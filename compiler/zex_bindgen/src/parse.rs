//! Parses preprocessed C declarations.
//!
//! We never guess. A declaration we don't understand is dropped, with the reason.
//! An attribute either is known not to change how a function is called, or it
//! causes its declaration to be dropped.

use std::collections::{HashMap, HashSet};

use crate::eval::Val;
use crate::lex::{Decl, Kind, Limit, Reader, Tok};
use crate::limits;
use crate::types::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TagKind {
    Struct,
    Union,
    Enum,
}

impl TagKind {
    pub fn word(self) -> &'static str {
        match self {
            TagKind::Struct => "struct",
            TagKind::Union => "union",
            TagKind::Enum => "enum",
        }
    }

    pub fn an(self) -> &'static str {
        match self {
            TagKind::Enum => "an",
            _ => "a",
        }
    }
}

pub struct Field<'a> {
    pub name: &'a str,
    pub ty: Q,
    pub at: u64,
    pub size: u64,
}

pub enum Body<'a> {
    /// Only its name is known.
    None,
    /// Fields of a `struct` that has the same layout in Zex as in C, plus its
    /// size and alignment.
    Fields(Vec<Field<'a>>, u64, u64),
    /// The names in an `enum`, and a type that can hold them all.
    Enum(Vec<(&'a str, i128)>, Num),
    /// Why Zex can't use a value of it.
    Lost(String),
}

/// A `struct`, `union` or `enum`.
pub struct Tag<'a> {
    pub kind: TagKind,
    pub name: Option<&'a str>,
    /// The first typedef that is exactly this type, and the first of those that
    /// doesn't start with `_`.
    first: Option<&'a str>,
    public: Option<&'a str>,
    /// Set by an attribute that comes before the body.
    before: Option<String>,
    /// File that has its body or, without one, mentions it first.
    pub file: u32,
    pub pos: usize,
    pub body: Body<'a>,
}

impl<'a> Tag<'a> {
    /// The name people use for it: for `typedef struct _IO_FILE FILE`
    /// that's the second one.
    pub fn known_as(&self) -> Option<&'a str> {
        self.public.or(self.name).or(self.first)
    }

    /// Its name in C.
    pub fn in_c(&self) -> String {
        match self.name {
            Some(n) => format!("{} {n}", self.kind.word()),
            None => self.first.unwrap_or("").into(),
        }
    }
}

pub struct Typedef<'a> {
    pub name: &'a str,
    pub ty: Q,
    pub file: u32,
    pub pos: usize,
}

pub struct Param<'a> {
    pub name: Option<&'a str>,
    pub ty: Q,
}

pub struct Func<'a> {
    pub name: &'a str,
    /// Files that declare it.
    pub files: Vec<u32>,
    pub ret: Q,
    pub params: Vec<Param<'a>>,
    pub variadic: bool,
    pub noreturn: bool,
    /// Why Zex can't call it.
    pub bad: Option<String>,
    /// Every declaration has a body in the header, so it may be missing from the library.
    pub body: bool,
}

/// A declaration we don't translate.
pub struct Lost {
    pub name: String,
    pub why: String,
    pub file: u32,
}

pub struct Unit<'a> {
    pub types: Types,
    pub tags: Vec<Tag<'a>>,
    tag_ids: HashMap<&'a str, TagId>,
    /// Those with a body, in the order in which the bodies end.
    pub done: Vec<TagId>,
    pub typedefs: HashMap<&'a str, Q>,
    pub typedef_list: Vec<Typedef<'a>>,
    /// Names from all `enum`s.
    pub consts: HashMap<&'a str, Val>,
    pub funcs: Vec<Func<'a>>,
    fn_ids: HashMap<&'a str, usize>,
    pub vars: HashSet<&'a str>,
    pub lost: Vec<Lost>,
    /// The prefix that the compiler gives every symbol.
    pub prefix: &'a str,
}

/// The error says why we don't understand a declaration.
type R<T> = Result<T, String>;

/// Attributes that affect neither the symbol of a function, nor how it's called,
/// nor the size of a type.
const HARMLESS: &[&str] = &[
    "access",
    "acquire_capability",
    "alloc_align",
    "alloc_size",
    "always_inline",
    "analyzer_noreturn",
    "artificial",
    "assume_aligned",
    "assert_capability",
    "availability",
    "cf_audited_transfer",
    "cf_consumed",
    "cf_returns_not_retained",
    "cf_returns_retained",
    "cold",
    "const",
    "deprecated",
    "diagnose_if",
    "enum_extensibility",
    "error",
    "fallthrough",
    "fd_arg",
    "fd_arg_read",
    "fd_arg_write",
    "flag_enum",
    "flatten",
    "format",
    "format_arg",
    "gnu_inline",
    "hot",
    "leaf",
    "malloc",
    "maybe_unused",
    "may_alias",
    "no_sanitize",
    "no_sanitize_address",
    "nodebug",
    "nodiscard",
    "noescape",
    "noinline",
    "nonnull",
    "nonstring",
    "noplt",
    "noreturn",
    "nothrow",
    "null_terminated_string_arg",
    "ownership_holds",
    "ownership_returns",
    "ownership_takes",
    "pure",
    "reproducible",
    "returns_nonnull",
    "sentinel",
    "swift_async",
    "swift_async_error",
    "swift_async_name",
    "swift_attr",
    "swift_name",
    "swift_newtype",
    "swift_private",
    "type_visibility",
    "unsequenced",
    "unused",
    "used",
    "visibility",
    "warn_unused_result",
    "warning",
    "weak",
    "weak_import",
];

/// Functions that return twice can't be used in a program whose compiler doesn't know about it.
const TWICE: &[&str] = &[
    "setjmp",
    "_setjmp",
    "__setjmp",
    "sigsetjmp",
    "__sigsetjmp",
    "savectx",
    "getcontext",
    "vfork",
];

/// Reads all of `r`.
pub fn read<'a>(r: &mut Reader<'a>) -> Result<Unit<'a>, Limit> {
    let mut u = Unit {
        types: Types::new(),
        tags: Vec::new(),
        tag_ids: HashMap::new(),
        done: Vec::new(),
        typedefs: HashMap::new(),
        typedef_list: Vec::new(),
        consts: HashMap::new(),
        funcs: Vec::new(),
        fn_ids: HashMap::new(),
        vars: HashSet::new(),
        lost: Vec::new(),
        prefix: "",
    };
    // The line that `cc::expand` puts in front of the header.
    if let Some(d) = r.next()? {
        if let [.., _, _, Tok { text: b"int", .. }, p, _, _] = &d.toks[..] {
            u.prefix = std::str::from_utf8(p.text).unwrap_or("");
        }
    }
    r.watch = true;
    loop {
        let d = r.next()?;
        // A `#pragma` can refer to a function we've already seen.
        let renamed = std::mem::take(&mut r.renamed);
        renamed.iter().for_each(|n| u.other_name(n));
        let Some(d) = d else { break };
        u.decl(&d);
        // Or to this one, if the `#pragma` comes first.
        renamed.iter().for_each(|n| u.other_name(n));
        if u.types.full() {
            let n = limits::TYPES;
            return Err(Limit(format!("it has more than {n} types")));
        }
    }
    Ok(u)
}

impl<'a> Unit<'a> {
    fn decl(&mut self, d: &Decl<'a>) {
        if d.toks.is_empty() {
            return;
        }
        let mut p = Parser::new(self, &d.toks);
        (p.file, p.pos, p.pack) = (d.file, d.pos, d.pack);
        let r = match &d.lost {
            Some(why) => Err(why.clone()),
            None => p.outermost(d),
        };
        let Err(why) = r else { return };
        let typedef = d.toks.iter().take(2).any(|t| t.is("typedef"));
        let name = match guess(&d.toks) {
            // Don't mention text from other files.
            _ if d.mixed => {
                return self.lost.push(Lost {
                    name: "a declaration".into(),
                    why,
                    file: d.file,
                })
            }
            Some(n) if !typedef => n,
            n => {
                return self.lost.push(Lost {
                    name: n.unwrap_or("a declaration").into(),
                    why,
                    file: d.file,
                })
            }
        };
        // It might add something to a function that's also declared elsewhere.
        let ty = self.types.add(Ty::Void);
        self.func(Func {
            name,
            files: vec![d.file],
            ret: Q { ty, quals: 0 },
            params: Vec::new(),
            variadic: false,
            noreturn: false,
            bad: Some(why),
            body: false,
        });
    }

    /// Size and alignment of a value according to `@repr(c)`, which the C compiler is
    /// asked to confirm. An error if Zex can't have such a value.
    pub fn layout(&self, t: TyId) -> R<(u64, u64)> {
        let (mut t, mut times) = (t, 1u64);
        // Arrays can only be nested `limits::DEPTH` deep.
        let (size, align) = loop {
            break match self.types.get(t) {
                Ty::Array(of, Some(n @ 1..)) => {
                    times = times.saturating_mul(*n);
                    t = of.ty;
                    continue;
                }
                Ty::Array(..) => return Err("an array without a length".into()),
                Ty::Bool => (1, 1),
                Ty::Num(n) | Ty::Fixed(_, n) => (u64::from(n.info().2), u64::from(n.info().2)),
                Ty::Ptr(_) | Ty::BadPtr(_) => (8, 8),
                Ty::Void | Ty::Fn { .. } => return Err("it is not a value".into()),
                Ty::Bad(why) => return Err(why.clone()),
                Ty::Tag(id) => {
                    let t = &self.tags[id.0 as usize];
                    match &t.body {
                        Body::Enum(_, n) => (u64::from(n.info().2), u64::from(n.info().2)),
                        Body::Fields(..) if t.known_as().is_none() => {
                            return Err("a `struct` without a name".into())
                        }
                        Body::Fields(_, s, a) => (*s, *a),
                        Body::None => {
                            let w = t.kind.word();
                            return Err(format!("{} `{w}` without a body", t.kind.an()));
                        }
                        // One reason is enough.
                        Body::Lost(why) if why.starts_with("the field") => {
                            return Err("a `struct` that has no type in Zex".into())
                        }
                        Body::Lost(_) if t.kind == TagKind::Union => return Err("a `union`".into()),
                        Body::Lost(why) => {
                            return Err(format!("{} `{}`: {why}", t.kind.an(), t.kind.word()))
                        }
                    }
                }
            };
        };
        let size = size.checked_mul(times).filter(|s| *s <= limits::RECORD);
        Ok((size.ok_or("it is too large")?, align))
    }

    /// Drops the function `name`, because the linker knows it under another name.
    pub fn other_name(&mut self, name: &str) {
        if let Some(i) = self.fn_ids.get(name) {
            let why = || "the library has it by another name".to_string();
            self.funcs[*i].bad.get_or_insert_with(why);
        }
    }

    pub fn is_func(&self, name: &str) -> bool {
        self.fn_ids.contains_key(name)
    }

    fn func(&mut self, f: Func<'a>) {
        match self.fn_ids.get(f.name) {
            None => {
                self.fn_ids.insert(f.name, self.funcs.len());
                self.funcs.push(f);
            }
            Some(&i) => {
                let old = &mut self.funcs[i];
                old.noreturn |= f.noreturn;
                old.files.extend(f.files);
                old.bad = old.bad.take().or(f.bad);
                old.body &= f.body;
            }
        }
    }
}

/// Guesses the name in a declaration we couldn't read: the one before the first `(`
/// at the top level, the one after a `(*`, or else the last one.
fn guess<'a>(toks: &[Tok<'a>]) -> Option<&'a str> {
    let (mut depth, mut name) = (0usize, None);
    for (i, t) in toks.iter().enumerate() {
        let text = std::str::from_utf8(t.text).unwrap_or("");
        let word = |t: &&Tok<'a>| t.kind == Kind::Ident && !blank(&t.shown());
        match text {
            "(" if depth == 0 && toks.get(i + 1).is_some_and(|t| t.is("*") || t.is("^")) => {
                let n = toks[i..].iter().take(16).find(word);
                return n.and_then(|t| std::str::from_utf8(t.text).ok()).or(name);
            }
            "(" | "{" | "[" => depth += 1,
            ")" | "}" | "]" => depth = depth.saturating_sub(1),
            "=" if depth == 0 => break,
            "__attribute__" | "__attribute" | "__declspec" | "asm" | "__asm" | "__asm__" => {}
            "struct" | "union" | "enum" | "typedef" | "static" | "extern" | "inline" => {}
            "__inline" | "__inline__" => {}
            _ if t.kind != Kind::Ident || depth > 0 || text.is_empty() => {}
            _ if blank(text) || starts_type(text) => {}
            _ if i > 0 && matches!(toks[i - 1].text, b"struct" | b"union" | b"enum") => {}
            _ => {
                name = Some(text);
                if toks.get(i + 1).is_some_and(|t| t.is("(")) {
                    break;
                }
            }
        }
    }
    name
}

/// Maps each token to its own index, except that an opening bracket is mapped to
/// the closing one, or to the end if there is none.
fn partners(toks: &[Tok<'_>]) -> Vec<u32> {
    let mut out: Vec<u32> = (0..toks.len() as u32).collect();
    let mut open = Vec::new();
    for (i, t) in toks.iter().enumerate().filter(|x| x.1.kind == Kind::Punct) {
        match t.text {
            b"(" | b"[" | b"{" => {
                out[i] = toks.len() as u32;
                open.push(i);
            }
            b")" | b"]" | b"}" => {
                if let Some(o) = open.pop() {
                    out[o] = i as u32;
                }
            }
            _ => {}
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Storage {
    None,
    Typedef,
    Static,
    Extern,
}

struct Specs {
    storage: Storage,
    ty: Q,
}

/// What a declarator does to its base type, in the order of application.
enum Op<'a> {
    Ptr(u8),
    Array(Option<u64>),
    Fn {
        /// `None` for `()`, which says nothing about the parameters.
        params: Option<Vec<Param<'a>>>,
        variadic: bool,
    },
    Bad(String),
}

struct Declarator<'a> {
    name: Option<&'a str>,
    ops: Vec<Op<'a>>,
}

pub struct Parser<'a, 'u> {
    toks: &'u [Tok<'a>],
    /// For each opening bracket, where it closes.
    close: Vec<u32>,
    at: usize,
    pub u: &'u mut Unit<'a>,
    file: u32,
    pos: usize,
    pack: Option<u64>,
    /// Set if we understood the declaration but can't use what it declares.
    pub bad: Option<String>,
    noreturn: bool,
    pub depth: usize,
    /// How many parameter lists we're in.
    pub params: usize,
}

impl<'a, 'u> Parser<'a, 'u> {
    pub fn new(u: &'u mut Unit<'a>, toks: &'u [Tok<'a>]) -> Parser<'a, 'u> {
        Parser {
            toks,
            close: partners(toks),
            at: 0,
            u,
            file: 0,
            pos: 0,
            pack: None,
            bad: None,
            noreturn: false,
            depth: 0,
            params: 0,
        }
    }

    pub fn peek(&self) -> Option<Tok<'a>> {
        self.toks.get(self.at).copied()
    }

    pub fn is(&self, s: &str) -> bool {
        self.peek().is_some_and(|t| t.is(s))
    }

    pub fn eat(&mut self, s: &str) -> bool {
        let yes = self.is(s);
        self.at += usize::from(yes);
        yes
    }

    pub fn expected<T>(&self, what: &str) -> R<T> {
        Err(match self.peek() {
            Some(t) => format!("expected {what}, found `{}`", t.shown()),
            None => format!("expected {what}"),
        })
    }

    pub fn expect(&mut self, s: &str) -> R<()> {
        match self.eat(s) {
            true => Ok(()),
            false => self.expected(&format!("`{s}`")),
        }
    }

    /// The identifier at this point, without consuming it.
    pub fn word(&self) -> Option<&'a str> {
        let t = self.peek().filter(|t| t.kind == Kind::Ident)?;
        std::str::from_utf8(t.text).ok()
    }

    /// Skips a token, or a whole pair of brackets if one opens here.
    fn skip(&mut self) -> R<()> {
        self.at = self.close.get(self.at).map_or(self.at, |n| *n as usize) + 1;
        match self.at > self.toks.len() {
            true => self.expected("a closing bracket"),
            false => Ok(()),
        }
    }

    pub fn enter(&mut self) -> R<()> {
        self.depth += 1;
        match self.depth > limits::NESTING {
            true => Err("it is nested too deep".into()),
            false => Ok(()),
        }
    }

    pub fn leave(&mut self) {
        self.depth -= 1;
    }

    pub fn skip_one(&mut self) {
        self.at += 1;
    }

    /// `long *)`: the type in a cast or `sizeof`, including the `)`.
    pub fn type_name(&mut self) -> R<TyId> {
        // Types first named here aren't visible anywhere else.
        self.params += 1;
        let s = self.specs()?;
        let d = self.declarator()?;
        self.params -= 1;
        self.expect(")")?;
        Ok(self.apply(s.ty, d.ops).0.ty)
    }

    fn lose(&mut self, why: impl Into<String>) {
        self.bad.get_or_insert_with(|| why.into());
    }

    // -------------------------------------------------------- declarations

    fn outermost(&mut self, d: &Decl<'a>) -> R<()> {
        if matches!(
            self.word(),
            Some("_Static_assert" | "static_assert" | "asm" | "__asm" | "__asm__")
        ) {
            return Ok(());
        }
        let s = self.specs()?;
        if self.peek().is_none() {
            return Ok(());
        }
        // What follows a name applies to that name only.
        let (bad, noreturn) = (self.bad.clone(), self.noreturn);
        loop {
            (self.bad, self.noreturn) = (bad.clone(), noreturn);
            let x = self.declarator()?;
            self.one(d, &s, x)?;
            if !self.eat(",") {
                break;
            }
        }
        match self.peek() {
            None => Ok(()),
            Some(_) => self.expected("`;`"),
        }
    }

    /// A single declared name, starting right after its declarator.
    fn one(&mut self, d: &Decl<'a>, s: &Specs, x: Declarator<'a>) -> R<()> {
        let mut label = None;
        loop {
            match self.word() {
                Some("asm" | "__asm" | "__asm__") => {
                    self.at += 1;
                    label = Some(self.label()?);
                }
                _ if self.attribute()? => {}
                _ => break,
            }
        }
        let Some(name) = x.name else {
            return self.expected("a name");
        };
        if self.eat("=") {
            // The value tells us nothing about the type Zex would use.
            while self.peek().is_some() && !self.is(",") {
                self.skip()?;
            }
        }
        let (ty, params) = self.apply(s.ty, x.ops);
        if s.storage == Storage::Typedef {
            let ty = self.never_back(ty);
            let mut q = self.u.types.named(name, ty);
            if let Some(why) = self.bad.clone() {
                q.ty = self.u.types.bad(why);
            }
            if let Ty::Tag(t) = *self.u.types.get(q.ty) {
                let t = &mut self.u.tags[t.0 as usize];
                // If it comes after the body, it's just another name.
                let late = !matches!(t.body, Body::None) && t.pos != d.pos;
                let it = q.quals == 0 && (!late || t.name == Some(name));
                // There might not be another, as in `typedef struct {...} const S;`.
                if it || t.name.is_none() {
                    t.first.get_or_insert(name);
                    if !name.starts_with('_') {
                        t.public.get_or_insert(name);
                    }
                }
            }
            // Repeating the same typedef is allowed.
            if self.u.typedefs.insert(name, q).is_none() {
                self.u.typedef_list.push(Typedef {
                    name,
                    ty: q,
                    file: d.file,
                    pos: d.pos,
                });
            }
            return Ok(());
        }
        // A function can be declared using a typedef of its type.
        let (ret, types, variadic) = match self.u.types.get(ty.ty).clone() {
            Ty::Fn {
                ret,
                params,
                variadic,
            } => (ret, params, variadic),
            Ty::Bad(why) | Ty::BadPtr(why) if params.is_some() || d.body => {
                let why = self.bad.clone().unwrap_or(why);
                self.u.func(Func {
                    name,
                    files: vec![d.file],
                    ret: ty,
                    params: Vec::new(),
                    variadic: false,
                    noreturn: false,
                    bad: Some(why),
                    body: d.body,
                });
                return Ok(());
            }
            _ => {
                self.u.vars.insert(name);
                self.u.lost.push(Lost {
                    name: name.into(),
                    why: "Zex has no declaration for a variable of C".into(),
                    file: d.file,
                });
                return Ok(());
            }
        };
        let params = params.unwrap_or_else(|| {
            let unnamed = |ty: &Q| Param {
                name: None,
                ty: *ty,
            };
            types.iter().map(unnamed).collect()
        });
        let mut bad = self.bad.clone();
        if s.storage == Storage::Static {
            bad = Some("`static`: no library has it".into());
        } else if TWICE.contains(&name) {
            bad = Some("it returns twice".into());
        } else if label.is_some_and(|l| l.strip_prefix(self.u.prefix) != Some(name)) {
            bad.get_or_insert("the library has it by another name (`asm`)".into());
        }
        self.u.func(Func {
            name,
            files: vec![d.file],
            ret,
            params,
            variadic,
            noreturn: self.noreturn,
            bad,
            body: d.body,
        });
        Ok(())
    }

    /// `("_" "open")` after `asm`: the name for the linker.
    fn label(&mut self) -> R<String> {
        self.expect("(")?;
        let mut s = Vec::new();
        while let Some(t) = self.peek().filter(|t| t.kind == Kind::Str) {
            self.at += 1;
            s.extend(crate::lex::unquote(t.text).0);
        }
        self.expect(")")?;
        Ok(String::from_utf8_lossy(&s).into_owned())
    }

    /// Consumes an attribute if there is one.
    fn attribute(&mut self) -> R<bool> {
        if self.is("[") && self.toks.get(self.at + 1).is_some_and(|t| t.is("[")) {
            self.at += 2;
            self.attribute_list("]")?;
            self.expect("]")?;
            return Ok(true);
        }
        match self.word() {
            Some("__attribute__" | "__attribute") => {
                self.at += 1;
                self.expect("(")?;
                self.expect("(")?;
                self.attribute_list(")")?;
                self.expect(")")?;
                Ok(true)
            }
            Some("__declspec") => {
                self.at += 1;
                self.expect("(")?;
                self.attribute_list(")")?;
                Ok(true)
            }
            Some("_Alignas" | "alignas") if self.after("(") => {
                self.at += 1;
                self.skip()?;
                self.lose("`_Alignas`");
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn after(&self, s: &str) -> bool {
        self.toks.get(self.at + 1).is_some_and(|t| t.is(s))
    }

    fn attribute_list(&mut self, close: &str) -> R<()> {
        while !self.eat(close) {
            if self.eat(",") {
                continue;
            }
            let Some(mut name) = self.word() else {
                return self.expected("an attribute");
            };
            self.at += 1;
            if self.eat("::") || (self.is(":") && self.after(":")) {
                if self.eat(":") {
                    self.at += 1;
                }
                let Some(w) = self.word() else {
                    return self.expected("an attribute");
                };
                name = w;
                self.at += 1;
            }
            let from = self.at;
            if self.is("(") {
                self.skip()?;
            }
            let args = &self.toks[from..self.at];
            let short = name.strip_prefix("__").and_then(|n| n.strip_suffix("__"));
            let name = short.unwrap_or(name);
            match name {
                "noreturn" | "_Noreturn" => self.noreturn = true,
                // `availability(macos, unavailable)`
                "availability" => {
                    let on = |t: &Tok<'_>| t.is("macos") || t.is("macosx");
                    let not = args.iter().any(|t| t.is("unavailable"));
                    if cfg!(target_os = "macos") && not && args.iter().any(on) {
                        self.lose("it is not available on this system");
                    }
                }
                n if HARMLESS.contains(&n) => {}
                n => self.lose(format!("the attribute `{n}`")),
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------ types

    /// The specifiers before the first declarator.
    fn specs(&mut self) -> R<Specs> {
        let mut storage = Storage::None;
        let (mut quals, mut ty) = (0, None::<Q>);
        // `unsigned long int`: count how often each word occurs.
        let (mut long, mut short, mut signed, mut unsigned) = (0, 0, 0, 0);
        let mut base = None::<&str>;
        // A word that changes the type it's combined with.
        let mut odd = None::<&str>;
        loop {
            if self.attribute()? {
                continue;
            }
            let Some(w) = self.word() else { break };
            let typed = ty.is_some() || base.is_some() || long + short + signed + unsigned > 0;
            match w {
                "typedef" => storage = Storage::Typedef,
                "static" => storage = Storage::Static,
                "extern" => storage = Storage::Extern,
                "const" | "__const" | "__const__" => quals |= CONST,
                "volatile" | "__volatile" | "__volatile__" => quals |= VOLATILE,
                "restrict" | "__restrict" | "__restrict__" => quals |= RESTRICT,
                "inline" | "__inline" | "__inline__" | "register" | "auto" => {}
                "_Noreturn" => self.noreturn = true,
                w if blank(w) => {}
                "_Complex" | "__complex__" => odd = Some(w),
                "_Atomic" if !self.after("(") => odd = Some(w),
                "_Thread_local" | "__thread" | "thread_local" | "constexpr" => {}
                "long" => long += 1,
                "short" => short += 1,
                "signed" | "__signed" | "__signed__" => signed += 1,
                "unsigned" => unsigned += 1,
                "void" | "char" | "int" | "float" | "double" | "_Bool" => {
                    if base.replace(w).is_some() || ty.is_some() {
                        return self.expected("a name");
                    }
                }
                "struct" | "union" | "enum" => {
                    if typed {
                        return self.expected("a name");
                    }
                    ty = Some(self.tag()?);
                    continue;
                }
                // `unsigned __int128`
                "__int128" if ty.is_none() && base.is_none() => {
                    let t = self.u.types.bad(format!("`{w}` has no type in Zex"));
                    ty = Some(Q { ty: t, quals: 0 });
                }
                _ if typed => break,
                w if self.u.typedefs.contains_key(w) => ty = self.u.typedefs.get(w).copied(),
                "bool" => base = Some("_Bool"),
                "typeof" | "__typeof" | "__typeof__" | "typeof_unqual" | "_BitInt" | "_Atomic" => {
                    self.at += 1;
                    self.skip()?;
                    let t = self.u.types.bad(format!("`{w}(...)` has no type in Zex"));
                    ty = Some(Q { ty: t, quals: 0 });
                    continue;
                }
                "__int128_t" | "__uint128_t" | "__builtin_va_list" | "__fp16" | "_Float16"
                | "_Float32" | "_Float64" | "_Float128" | "_Float32x" | "_Float64x"
                | "__float128" | "__float80" | "_Decimal32" | "_Decimal64" | "_Decimal128" => {
                    let t = self.u.types.bad(format!("`{w}` has no type in Zex"));
                    ty = Some(Q { ty: t, quals: 0 });
                }
                _ => return Err(format!("`{w}` is not known")),
            }
            self.at += 1;
        }
        let words = long + short + signed + unsigned;
        let ty = match ty {
            Some(t) if base.is_none() && words == 0 => t,
            // `unsigned __int128`, `double _Complex`
            Some(t) if matches!(self.u.types.get(t.ty), Ty::Bad(_)) => t,
            Some(_) => return self.expected("a name"),
            None if base.is_none() && words == 0 => return self.expected("a type"),
            None => {
                let n = number(base, long, short, signed, unsigned)?;
                let ty = match n {
                    Some(t) => self.u.types.add(t),
                    None => self.u.types.bad("`long double` has no type in Zex"),
                };
                Q { ty, quals: 0 }
            }
        };
        let ty = match odd {
            None => ty,
            Some(w) => Q {
                ty: self.u.types.bad(format!("`{w}` has no type in Zex")),
                quals: 0,
            },
        };
        Ok(Specs {
            storage,
            ty: Q {
                ty: ty.ty,
                quals: ty.quals | quals,
            },
        })
    }

    /// `struct S` or `enum { ... }`, starting at the keyword.
    fn tag(&mut self) -> R<Q> {
        let kind = match self.word() {
            Some("struct") => TagKind::Struct,
            Some("union") => TagKind::Union,
            _ => TagKind::Enum,
        };
        self.at += 1;
        // These attributes are about the type and not about what's being declared. They
        // don't matter if only the name of the type is used.
        let outer = self.bad.take();
        while self.attribute()? {}
        let before = self.bad.take();
        let name = self.word();
        self.at += usize::from(name.is_some());
        let mut base = None;
        if kind == TagKind::Enum && self.eat(":") {
            let noreturn = self.noreturn;
            self.enter()?;
            base = Some(self.specs()?.ty);
            self.depth -= 1;
            self.noreturn = noreturn;
        }
        let open = self.is("{");
        if name.is_none() && !open {
            return self.expected("a name");
        }
        let id = match name.and_then(|n| self.u.tag_ids.get(n)) {
            // With a body it's a new type, even if the name is known.
            Some(id) if self.params == 0 || !open => *id,
            // Not visible anywhere else.
            _ if self.params > 0 => {
                if open {
                    self.skip()?;
                    while self.attribute()? {}
                }
                self.bad = outer;
                let w = kind.word();
                let n = name.unwrap_or("");
                let t = format!("`{w} {n}` is first named among the parameters");
                let ty = self.u.types.bad(t);
                return Ok(Q { ty, quals: 0 });
            }
            _ => {
                let id = TagId(self.u.tags.len() as u32);
                self.u.tags.push(Tag {
                    kind,
                    name,
                    first: None,
                    public: None,
                    before: None,
                    file: self.file,
                    pos: self.pos,
                    body: Body::None,
                });
                if let Some(n) = name {
                    self.u.tag_ids.insert(n, id);
                }
                id
            }
        };
        if open {
            let from = self.at;
            let state = (self.depth, self.noreturn, self.params);
            self.enter()?;
            let body = match kind {
                TagKind::Enum => self.enumerators(base),
                _ => self.fields(kind),
            };
            let body = body.unwrap_or_else(Body::Lost);
            // However much we understood, it ends at its closing bracket.
            (self.depth, self.noreturn, self.params) = state;
            self.at = from;
            self.skip()?;
            while self.attribute()? {}
            let early = self.u.tags[id.0 as usize].before.take();
            let body = match early.or(before).or(self.bad.take()) {
                Some(why) => Body::Lost(why),
                None => body,
            };
            let tag = &mut self.u.tags[id.0 as usize];
            if matches!(tag.body, Body::None) {
                (tag.file, tag.pos, tag.body) = (self.file, self.pos, body);
                self.u.done.push(id);
            }
        } else if before.is_some() {
            // Some compilers remember it for the body, others don't.
            let tag = &mut self.u.tags[id.0 as usize];
            tag.before = tag.before.take().or(before);
        }
        self.bad = outer;
        let ty = self.u.types.add(Ty::Tag(id));
        Ok(Q { ty, quals: 0 })
    }

    /// `{ A, B = 4 }`
    fn enumerators(&mut self, base: Option<Q>) -> R<Body<'a>> {
        self.expect("{")?;
        let (mut out, mut next) = (Vec::new(), Some(0i128));
        let mut lost = None;
        while !self.eat("}") {
            let Some(name) = self.word() else {
                return self.expected("a name");
            };
            self.at += 1;
            while self.attribute()? {}
            if self.eat("=") {
                next = match self.value() {
                    Ok(v) => Some(v.v),
                    Err(why) => {
                        while self.peek().is_some() && !self.is(",") && !self.is("}") {
                            self.skip()?;
                        }
                        lost.get_or_insert(format!("the value of `{name}`: {why}"));
                        None
                    }
                };
            }
            if let Some(v) = next {
                let n = if Num::Int.fits(v) {
                    Num::Int
                } else {
                    Num::UInt
                };
                self.u.consts.insert(name, Val { v, n });
                out.push((name, v));
                next = Some(v + 1);
            }
            if !self.eat(",") {
                self.expect("}")?;
                break;
            }
        }
        if let Some(why) = lost {
            return Err(why);
        }
        let n = match base.map(|q| self.u.types.get(q.ty)) {
            Some(Ty::Num(n) | Ty::Fixed(_, n)) if n.sign().is_some() => {
                let n = *n;
                // The names have that type too.
                for (name, v) in &out {
                    self.u.consts.insert(name, Val { v: *v, n });
                }
                n
            }
            Some(_) => return Err("its type is not read".into()),
            // If nothing is negative, both compilers choose `unsigned`. But the bits are the
            // same, and C treats the names as `int`.
            None if out.iter().all(|x| Num::Int.fits(x.1)) => Num::Int,
            None if out.iter().all(|x| Num::UInt.fits(x.1)) => {
                // In gcc all the names are then `unsigned`, in clang only those that need it. So a
                // macro that uses them has no single type.
                for (name, _) in &out {
                    self.u.consts.remove(name);
                }
                Num::UInt
            }
            None => {
                for (name, _) in out.iter().filter(|x| !Num::Int.fits(x.1)) {
                    self.u.consts.remove(name);
                }
                return Err("it is larger than `int`".into());
            }
        };
        Ok(Body::Enum(out, n))
    }

    /// `{ int a; struct S *b, c[3]; }`
    fn fields(&mut self, kind: TagKind) -> R<Body<'a>> {
        self.expect("{")?;
        let mut out: Vec<Field<'a>> = Vec::new();
        let (mut at, mut most) = (0u64, 1u64);
        // Read the rest anyway, since it can name types.
        let mut lost = (kind == TagKind::Union).then(|| "Zex has none".to_string());
        while !self.eat("}") {
            if self.eat(";") {
                continue;
            }
            if matches!(self.word(), Some("_Static_assert" | "static_assert")) {
                self.at += 1;
                self.skip()?;
                continue;
            }
            self.bad = None;
            self.noreturn = false;
            let s = self.specs()?;
            let noreturn = self.noreturn;
            if self.eat(";") {
                let nameless = match self.u.types.get(s.ty.ty) {
                    Ty::Tag(t) => {
                        let t = &self.u.tags[t.0 as usize];
                        t.name.is_none() && t.kind != TagKind::Enum
                    }
                    _ => true,
                };
                if nameless {
                    lost.get_or_insert("it has a field without a name".into());
                }
                continue;
            }
            loop {
                self.noreturn = noreturn;
                let d = if self.is(":") {
                    Declarator {
                        name: None,
                        ops: Vec::new(),
                    }
                } else {
                    self.declarator()?
                };
                if self.eat(":") {
                    self.value()?;
                    lost.get_or_insert("it has a bit field".into());
                }
                while self.attribute()? {}
                if let Some(why) = &self.bad {
                    lost.get_or_insert(why.clone());
                }
                let (ty, _) = self.apply(s.ty, d.ops);
                let ty = self.never_back(ty);
                match (d.name, self.u.layout(ty.ty)) {
                    (Some(name), Ok((size, align))) => {
                        if self.pack.is_some_and(|p| p < align) {
                            lost.get_or_insert("`#pragma pack`".into());
                        }
                        at = at.next_multiple_of(align);
                        most = most.max(align);
                        out.push(Field { name, ty, at, size });
                        at += size;
                        if at > limits::RECORD {
                            lost.get_or_insert("it is too large".into());
                            at = 0;
                        }
                    }
                    (Some(name), Err(why)) => {
                        lost.get_or_insert(format!("the field `{name}`: {why}"));
                    }
                    (None, _) => {
                        lost.get_or_insert("it has a field without a name".into());
                    }
                }
                if !self.eat(",") {
                    break;
                }
            }
            if !self.is("}") {
                self.expect(";")?;
            }
        }
        self.bad = None;
        match lost {
            Some(why) => Err(why),
            None if out.is_empty() => Err("it has no fields".into()),
            None => Ok(Body::Fields(out, at.next_multiple_of(most), most)),
        }
    }

    /// `*(*name[3])(int)`, with or without a name.
    fn declarator(&mut self) -> R<Declarator<'a>> {
        self.enter()?;
        let mut ops = Vec::new();
        loop {
            if self.eat("*") {
                let mut quals = 0;
                loop {
                    match self.word() {
                        Some("const" | "__const" | "__const__") => quals |= CONST,
                        Some("volatile" | "__volatile" | "__volatile__") => quals |= VOLATILE,
                        Some("restrict" | "__restrict" | "__restrict__") => quals |= RESTRICT,
                        Some("_Atomic") => ops.push(Op::Bad("`_Atomic`".into())),
                        Some(w) if blank(w) => {}
                        _ if self.attribute()? => continue,
                        _ => break,
                    }
                    self.at += 1;
                }
                ops.push(Op::Ptr(quals));
            } else if self.eat("^") {
                ops.push(Op::Bad("a block (`^`)".into()));
            } else if self.word().is_some_and(blank) {
                self.at += 1;
            } else if !self.attribute()? {
                break;
            }
        }
        let mut inner = None;
        let mut name = None;
        if self.is("(") && self.nested() {
            self.at += 1;
            let d = self.declarator()?;
            self.expect(")")?;
            name = d.name;
            inner = Some(d.ops);
        } else if let Some(w) = self.word() {
            // The name can also be that of a type; after a type it's a new name.
            name = Some(w);
            self.at += 1;
        }
        let mut after = Vec::new();
        loop {
            if self.is("[") && !self.after("[") {
                after.push(Op::Array(self.length()?));
            } else if self.eat("(") {
                after.push(self.parameters()?);
            } else if !self.attribute()? {
                break;
            }
        }
        ops.extend(after.into_iter().rev());
        ops.extend(inner.into_iter().flatten());
        self.depth -= 1;
        Ok(Declarator { name, ops })
    }

    /// `[4 * 2]`, `[static 3]`, `[]`
    fn length(&mut self) -> R<Option<u64>> {
        let from = self.at;
        self.at += 1;
        let n = match self.is("]") {
            true => None,
            false => self.value().ok(),
        };
        let n = n.filter(|_| self.is("]"));
        self.at = from;
        self.skip()?;
        Ok(n.and_then(|n| u64::try_from(n.v).ok()))
    }

    /// Whether this `(` starts a nested declarator and not a parameter list.
    fn nested(&self) -> bool {
        let Some(t) = self.toks.get(self.at + 1) else {
            return false;
        };
        match t.kind {
            Kind::Punct => t.is("*") || t.is("^") || t.is("("),
            Kind::Ident => {
                let w = std::str::from_utf8(t.text).unwrap_or("");
                w.starts_with("__attribute")
                    || blank(w)
                    || !(starts_type(w) || self.u.typedefs.contains_key(w))
            }
            _ => false,
        }
    }

    /// The parameters of a function, after the `(`.
    fn parameters(&mut self) -> R<Op<'a>> {
        if self.eat(")") {
            return Ok(Op::Fn {
                params: None,
                variadic: false,
            });
        }
        let (mut out, mut variadic) = (Vec::new(), false);
        self.params += 1;
        // An attribute on a parameter doesn't apply to the function.
        let noreturn = self.noreturn;
        loop {
            if self.eat("...") {
                variadic = true;
                break;
            }
            self.noreturn = false;
            let s = self.specs()?;
            let d = self.declarator()?;
            let (q, _) = self.apply(s.ty, d.ops);
            let ty = match *self.u.types.get(q.ty) {
                Ty::Void if d.name.is_none() && out.is_empty() && self.is(")") => break,
                // If an array is `const`, so are its elements.
                Ty::Array(of, _) => self.u.types.add(Ty::Ptr(Q {
                    ty: of.ty,
                    quals: of.quals | q.quals,
                })),
                Ty::Fn { .. } => self.u.types.add(Ty::Ptr(q)),
                _ => q.ty,
            };
            // A `const` on the parameter itself doesn't matter to callers.
            out.push(Param {
                name: d.name,
                ty: self.never_back(Q { ty, quals: 0 }),
            });
            if !self.eat(",") {
                break;
            }
        }
        self.expect(")")?;
        self.noreturn = noreturn;
        self.params -= 1;
        Ok(Op::Fn {
            params: Some(out),
            variadic,
        })
    }

    /// The type `q` with `noreturn` added if the attribute was there.
    fn never_back(&mut self, q: Q) -> Q {
        match *self.u.types.get(q.ty) {
            Ty::Ptr(f) if self.noreturn && matches!(self.u.types.get(f.ty), Ty::Fn { .. }) => {
                let quals = f.quals | NORETURN;
                let ty = self.u.types.add(Ty::Ptr(Q { quals, ..f }));
                Q { ty, ..q }
            }
            _ => q,
        }
    }

    /// Applies a declarator to `q`. Returns the resulting type and, if that's a
    /// function, its parameters.
    fn apply(&mut self, mut q: Q, ops: Vec<Op<'a>>) -> (Q, Option<Vec<Param<'a>>>) {
        let mut last = None;
        for op in ops {
            last = None;
            let ty = match op {
                Op::Ptr(quals) => {
                    let ty = self.u.types.add(Ty::Ptr(q));
                    q = Q { ty, quals };
                    continue;
                }
                Op::Array(n) => self.u.types.add(Ty::Array(q, n)),
                Op::Bad(why) => self.u.types.bad(why),
                Op::Fn { params: None, .. } => {
                    last = Some(Vec::new());
                    let why = "it says nothing about its parameters: `()`";
                    self.u.types.bad(why)
                }
                Op::Fn {
                    params: Some(ps),
                    variadic,
                } => {
                    let params = ps.iter().map(|p| p.ty).collect();
                    last = Some(ps);
                    self.u.types.add(Ty::Fn {
                        ret: q,
                        params,
                        variadic,
                    })
                }
            };
            q = Q { ty, quals: 0 };
        }
        (q, last)
    }
}

/// Keywords that only matter to the compiler and change nothing here.
fn blank(w: &str) -> bool {
    matches!(
        w,
        "__extension__"
            | "_Nonnull"
            | "_Nullable"
            | "_Nullable_result"
            | "_Null_unspecified"
            | "__nonnull"
            | "__nullable"
            | "__null_unspecified"
    )
}

/// Whether a parameter type can start with the keyword `w`.
pub fn starts_type(w: &str) -> bool {
    matches!(
        w,
        "void"
            | "char"
            | "int"
            | "float"
            | "double"
            | "long"
            | "short"
            | "signed"
            | "unsigned"
            | "__signed"
            | "__signed__"
            | "_Bool"
            | "bool"
            | "struct"
            | "union"
            | "enum"
            | "const"
            | "volatile"
            | "restrict"
            | "register"
            | "_Atomic"
            | "typeof"
    ) || (w.starts_with("__") && !w.starts_with("__attribute"))
        || w.starts_with("_Float")
}

/// The type for words like `unsigned long int`. `None` means `long double`.
fn number(base: Option<&str>, long: u32, short: u32, signed: u32, un: u32) -> R<Option<Ty>> {
    use Num::*;
    let pick = |s, u| Ok(Some(Ty::Num(if un > 0 { u } else { s })));
    if signed + un > 1 || long > 2 || short > 1 || (long > 0 && short > 0) {
        return Err("its type is not known".into());
    }
    match (base, long, short, signed + un) {
        (Some("void"), 0, 0, 0) => Ok(Some(Ty::Void)),
        (Some("_Bool"), 0, 0, 0) => Ok(Some(Ty::Bool)),
        (Some("float"), 0, 0, 0) => Ok(Some(Ty::Num(Float))),
        (Some("double"), 0, 0, 0) => Ok(Some(Ty::Num(Double))),
        (Some("double"), 1, 0, 0) => Ok(None),
        (Some("char"), 0, 0, 0) => Ok(Some(Ty::Num(Char))),
        (Some("char"), 0, 0, _) => pick(SChar, UChar),
        (None | Some("int"), 0, 0, _) => pick(Int, UInt),
        (None | Some("int"), 0, 1, _) => pick(Short, UShort),
        (None | Some("int"), 1, 0, _) => pick(Long, ULong),
        (None | Some("int"), 2, 0, _) => pick(LongLong, ULongLong),
        _ => Err("its type is not known".into()),
    }
}
