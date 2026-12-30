//! ZIR types as C types: names, definitions, and how to access the
//! parts of a value.

use std::collections::{HashMap, HashSet};
use std::fmt::Write;

use zex_syntax::limits::{self, work};
use zex_zir::ir::*;
use zex_zir::tag_bytes;

/// C names for everything in a module. They depend on names in the source, never on
/// numbering, so they're stable between builds.
pub struct Names {
    /// C type of a value, by type id.
    pub tys: Vec<String>,
    pub funcs: Vec<String>,
    pub ifaces: Vec<String>,
    pub vtables: Vec<String>,
    pub globals: Vec<String>,
    pub cfuncs: Vec<String>,
    /// Written form of each type, unique within the module.
    pub keys: Vec<String>,
}

/// Turns text into part of a C identifier: ASCII letters, digits and `_`. The flag
/// says whether it came through unchanged.
fn ident(s: &str) -> (String, bool) {
    let mut out = String::new();
    let mut same = true;
    for c in s.chars() {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else {
            same = false;
            if !out.ends_with('_') {
                out.push('_');
            }
        }
    }
    if out.len() > 40 {
        out.truncate(40);
        same = false;
    }
    (out, same)
}

/// FNV-1a: same result on every machine and in every compiler version.
pub fn fnv<S: AsRef<[u8]> + ?Sized>(s: &S) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_ref() {
        h = (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// `prefix` plus a readable form of `key`, with a hash if that form could stand for
/// several keys. `used` resolves any remaining clashes.
fn c_name(prefix: &str, key: &str, used: &mut HashSet<String>) -> String {
    let (id, same) = ident(key);
    let base = if same {
        format!("{prefix}{id}")
    } else {
        format!("{prefix}{id}_{:08x}", fnv(key) as u32)
    };
    // The disambiguated name may itself already be taken.
    let mut name = base.clone();
    let mut n = 1;
    while !used.insert(name.clone()) {
        n += 1;
        name = format!("{base}__{n}");
    }
    name
}

/// The module a function was written in, taken from its `file:line:col`.
fn module_of(loc: &str) -> &str {
    let file = loc.rsplitn(3, ':').last().unwrap_or("");
    let base = file.rsplit('/').next().unwrap_or("");
    base.strip_suffix(".zex").unwrap_or(base)
}

impl Names {
    pub fn new(m: &Module) -> Names {
        let mut used = HashSet::new();
        // Keep types with the same name from different modules apart.
        let mut seen: HashMap<&str, u32> = HashMap::new();
        let adts: Vec<String> = m
            .adts
            .iter()
            .map(|a| {
                let n = seen.entry(a.name.as_str()).or_insert(0);
                *n += 1;
                if *n == 1 {
                    a.name.clone()
                } else {
                    format!("{}#{n}", a.name)
                }
            })
            .collect();
        let mut keys = HashMap::new();
        for i in 0..m.tys.len() {
            key(m, &adts, TyId(i as u32), &mut keys);
        }
        let mut tys: Vec<Option<String>> = vec![None; m.tys.len()];
        for i in 0..m.tys.len() {
            c_ty(m, TyId(i as u32), &keys, &mut tys, &mut used);
        }
        let ifaces = m
            .ifaces
            .iter()
            .map(|i| c_name("zi_", &i.name, &mut used))
            .collect();
        let vtables = m
            .vtables
            .iter()
            .map(|v| {
                let k = format!("{} as {}", keys[&v.ty], m.ifaces[v.iface.ix()].name);
                c_name("zv_", &k, &mut used)
            })
            .collect();
        let globals = m
            .globals
            .iter()
            .map(|g| c_name("zg_", &g.name, &mut used))
            .collect();
        let cfuncs = m
            .cfuncs
            .iter()
            .map(|c| c_name("zc_", &c.name, &mut used))
            .collect();
        let funcs = m
            .funcs
            .iter()
            .map(|f| {
                let mo = module_of(&f.loc);
                // Names from `lib/` already include the module.
                let k = if mo.is_empty() || f.is_lib() || f.kind == FuncKind::Glue {
                    f.name.clone()
                } else {
                    format!("{mo}_{}", f.name)
                };
                c_name("zx_f_", &k, &mut used)
            })
            .collect();
        let keys = (0..m.tys.len())
            .map(|i| keys[&TyId(i as u32)].clone())
            .collect();
        Names {
            keys,
            tys: tys.into_iter().map(Option::unwrap_or_default).collect(),
            funcs,
            ifaces,
            vtables,
            globals,
            cfuncs,
        }
    }
}

/// Written form of a type, with record and choice names made unique.
fn key(m: &Module, adts: &[String], t: TyId, keys: &mut HashMap<TyId, String>) -> String {
    if let Some(k) = keys.get(&t) {
        work(k.len() / 64, &limits::LOWER);
        return k.clone();
    }
    let mut list = |ts: &[TyId]| {
        ts.iter()
            .map(|&x| key(m, adts, x, keys))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let k = match m.ty(t) {
        Ty::Adt(a) => adts[a.ix()].clone(),
        Ty::Tuple(ts) => format!("({})", list(ts)),
        Ty::Opt(a) => format!("{}?", list(&[*a])),
        Ty::Res(a, b) => format!("{} ! {}", list(&[*a]), list(&[*b])),
        Ty::List(a) => format!("List<{}>", list(&[*a])),
        Ty::Map(a, b) => format!("Map<{}>", list(&[*a, *b])),
        Ty::Set(a) => format!("Set<{}>", list(&[*a])),
        Ty::Range(a) => format!("Range<{}>", list(&[*a])),
        Ty::Array(a, n) => format!("[{}; {n}]", list(&[*a])),
        Ty::Shared(a) => format!("shared {}", list(&[*a])),
        Ty::Weak(a) => format!("weak {}", list(&[*a])),
        Ty::Cell(a) => format!("Cell<{}>", list(&[*a])),
        Ty::Ptr(a, true) => format!("&mut {}", list(&[*a])),
        Ty::Ptr(a, false) => format!("&{}", list(&[*a])),
        Ty::Raw(a) => format!("*{}", list(&[*a])),
        Ty::Box(a) => format!("box {}", list(&[*a])),
        _ => m.ty_name(t),
    };
    work(1 + k.len() / 16, &limits::LOWER);
    keys.insert(t, k.clone());
    k
}

pub fn int_c(k: IntK) -> &'static str {
    match (k.signed(), k.bits()) {
        (true, 8) => "int8_t",
        (true, 16) => "int16_t",
        (true, 32) => "int32_t",
        (true, _) => "int64_t",
        (false, 8) => "uint8_t",
        (false, 16) => "uint16_t",
        (false, 32) => "uint32_t",
        (false, _) => "uint64_t",
    }
}

/// Suffix of the runtime's integer helpers.
pub fn int_s(k: IntK) -> &'static str {
    match (k.signed(), k.bits()) {
        (true, 8) => "i8",
        (true, 16) => "i16",
        (true, 32) => "i32",
        (true, _) => "i64",
        (false, 8) => "u8",
        (false, 16) => "u16",
        (false, 32) => "u32",
        (false, _) => "u64",
    }
}

fn tag_c(n: usize) -> &'static str {
    match tag_bytes(n) {
        1 => "uint8_t",
        2 => "uint16_t",
        _ => "uint32_t",
    }
}

/// `c_void` from `std.c`. Behind a pointer it's C's `void`: a function with another
/// pointer in its type has a different type, and C may not call it as if it took `void *`.
fn is_c_void(m: &Module, t: TyId) -> bool {
    matches!(m.ty(t), Ty::Adt(a) if m.adts[a.ix()].lib && m.adts[a.ix()].name == "c_void")
}

fn c_ty(
    m: &Module,
    t: TyId,
    keys: &HashMap<TyId, String>,
    out: &mut Vec<Option<String>>,
    used: &mut HashSet<String>,
) -> String {
    if let Some(n) = &out[t.ix()] {
        return n.clone();
    }
    let mut named = |p: &str| c_name(p, &keys[&t], used);
    let n = match m.ty(t) {
        Ty::Void | Ty::Never => "zx_void".into(),
        Ty::Bool => "bool".into(),
        Ty::Char => "uint32_t".into(),
        Ty::Int(k) => int_c(*k).into(),
        Ty::F32 => "float".into(),
        Ty::F64 => "double".into(),
        Ty::Str | Ty::Bytes => "zx_str".into(),
        Ty::Duration | Ty::Size => "int64_t".into(),
        Ty::Fn(..) | Ty::Seq(..) => "zx_fn".into(),
        Ty::FnPtr(..) | Ty::CFn(..) => "zx_code".into(),
        Ty::Dyn(_) => "zx_dyn".into(),
        Ty::Ptr(a, _) | Ty::Raw(a) if is_c_void(m, *a) => "void *".into(),
        Ty::Ptr(a, _) | Ty::Raw(a) | Ty::Box(a) => format!("{} *", c_ty(m, *a, keys, out, used)),
        // `none` is represented by the value's own empty form.
        Ty::Opt(a) if niche(m, *a).is_some() => c_ty(m, *a, keys, out, used),
        Ty::Adt(a) if m.is_bare(*a) => int_c(m.tag_int(*a).0).into(),
        // `shared T` and `weak T` have the same block.
        Ty::Shared(a) | Ty::Weak(a) => {
            let k = format!("shared {}", keys[a]);
            let (id, _) = ident(&k);
            format!("struct zb_{id}_{:016x} *", fnv(&k))
        }
        _ => named("zt_"),
    };
    out[t.ix()] = Some(n.clone());
    n
}

/// How a type says "no value" without a tag: the part to compare with zero.
pub fn niche(m: &Module, t: TyId) -> Option<&'static str> {
    Some(match m.ty(t) {
        Ty::Ptr(..) | Ty::Box(_) | Ty::Shared(_) | Ty::Weak(_) | Ty::FnPtr(..) | Ty::CFn(..) => "",
        Ty::Str | Ty::Bytes => ".ptr",
        Ty::List(_) => ".zm_data",
        Ty::Map(..) => ".zm_entries",
        Ty::Set(_) => ".zm_map.zm_entries",
        Ty::Dyn(_) => ".vt",
        Ty::Fn(..) | Ty::Seq(..) => ".code",
        _ => return None,
    })
}

/// C name of field `i`.
pub fn field_name(f: &FieldDef, i: usize) -> String {
    let (id, same) = ident(&f.name);
    if same {
        format!("zm_{id}")
    } else {
        format!("zm{i}")
    }
}

/// Definitions of the types a C file uses.
pub struct TypeDefs<'a> {
    m: &'a Module,
    n: &'a Names,
    done: HashSet<TyId>,
    open: HashSet<TyId>,
    ifaces: HashSet<IfaceId>,
    /// Forward declarations of all structs, so definitions can come in any order.
    pub forward: String,
    pub defs: String,
    /// The blocks behind `shared T`; nothing stores one in place.
    pub blocks: String,
    later: Vec<TyId>,
    /// Names of the blocks already written.
    shared: HashSet<&'a str>,
}

impl<'a> TypeDefs<'a> {
    pub fn new(m: &'a Module, n: &'a Names) -> Self {
        TypeDefs {
            m,
            n,
            done: HashSet::new(),
            open: HashSet::new(),
            ifaces: HashSet::new(),
            forward: String::new(),
            defs: String::new(),
            blocks: String::new(),
            later: Vec::new(),
            shared: HashSet::new(),
        }
    }

    /// Writes the definitions needed for a value of type `t`, including those
    /// behind its pointers.
    pub fn need(&mut self, t: TyId) {
        self.value(t);
        while let Some(x) = self.later.pop() {
            self.value(x);
        }
    }

    /// A function's C return type.
    pub fn ret(&self, t: TyId) -> &'a str {
        match self.m.ty(t) {
            Ty::Void | Ty::Never => "void",
            _ => &self.n.tys[t.ix()],
        }
    }

    /// An interface's methods as a C struct.
    pub fn need_iface(&mut self, i: IfaceId) {
        if !self.ifaces.insert(i) {
            return;
        }
        let d = &self.m.ifaces[i.ix()];
        for x in &d.methods {
            for &p in &x.params {
                self.need(p);
            }
            self.need(x.ret);
        }
        let name = &self.n.ifaces[i.ix()];
        let mut s = format!("struct {name} {{\n    zx_vt zm_base;\n");
        for (k, x) in d.methods.iter().enumerate() {
            let mut ps = vec!["void *".to_string()];
            ps.extend(x.params.iter().map(|p| self.n.tys[p.ix()].clone()));
            let _ = writeln!(s, "    {} (*zm_m{k})({});", self.ret(x.ret), ps.join(", "));
        }
        s.push_str("};\n");
        self.defs.push_str(&s);
    }

    fn value(&mut self, t: TyId) {
        if self.done.contains(&t) || !self.open.insert(t) {
            return;
        }
        let m = self.m;
        let name = self.n.tys[t.ix()].clone();
        let c = |x: &TyId| self.n.tys[x.ix()].clone();
        let mut body = String::new();
        let mut attrs = String::new();
        // Anything stored in place must be defined first. What's behind a pointer only
        // needs its name and gets defined later.
        let mut inside = Vec::new();
        match m.ty(t) {
            Ty::Ptr(a, _) | Ty::Raw(a) | Ty::Box(a) => self.later.push(*a),
            Ty::Shared(a) | Ty::Weak(a) => {
                self.later.push(*a);
                let st = self.n.tys[t.ix()].trim_end_matches(" *");
                if self.shared.insert(st) {
                    let _ = writeln!(self.forward, "{st};");
                    let _ = writeln!(
                        self.blocks,
                        "{} {{\n    int64_t zm_strong, zm_weak;\n    {} zm_val;\n}};",
                        st,
                        c(a)
                    );
                }
            }
            Ty::Tuple(ts) => {
                inside.extend(ts);
                for (i, x) in m.by_align(ts) {
                    let _ = writeln!(body, "    {} zm_f{i};", c(&x));
                }
            }
            Ty::Opt(a) => {
                inside.push(*a);
                let _ = writeln!(body, "    {} zm_val;\n    bool zm_some;", c(a));
            }
            Ty::Res(a, b) => {
                inside.extend([*a, *b]);
                let _ = writeln!(
                    body,
                    "    union {{\n        {} zm_ok;\n        {} zm_err;\n    }} zm_u;\n    bool zm_failed;",
                    c(a),
                    c(b)
                );
            }
            Ty::Range(a) => {
                inside.push(*a);
                let _ = writeln!(
                    body,
                    "    {0} zm_lo;\n    {0} zm_hi;\n    bool zm_incl;",
                    c(a)
                );
            }
            Ty::Array(a, n) => {
                inside.push(*a);
                let _ = writeln!(body, "    {} zm_a[{}];", c(a), n);
            }
            Ty::Cell(a) => {
                inside.push(*a);
                let _ = writeln!(body, "    {} zm_val;\n    int32_t zm_lent;", c(a));
            }
            Ty::List(_) | Ty::Map(..) | Ty::Set(_) => {
                for (i, f) in m.colls.get(&t).into_iter().flatten().enumerate() {
                    inside.push(f.ty);
                    let _ = writeln!(body, "    {} {};", c(&f.ty), field_name(f, i));
                }
            }
            Ty::Adt(id) => {
                let d = &m.adts[id.ix()];
                match &d.kind {
                    AdtKind::Record(fs) => {
                        let ts: Vec<TyId> = fs.iter().map(|f| f.ty).collect();
                        inside.extend(&ts);
                        for (i, x) in m.field_order(*id, fs) {
                            let _ = writeln!(body, "    {} {};", c(&x), field_name(&fs[i], i));
                        }
                        if d.layout.packed {
                            attrs.push_str(" __attribute__((packed))");
                        }
                        if let Some(n) = d.layout.align {
                            let _ = write!(attrs, " __attribute__((aligned({n})))");
                        }
                    }
                    AdtKind::Choice(_) if m.is_bare(*id) => {}
                    AdtKind::Choice(vs) => {
                        let _ = writeln!(body, "    {} zm_tag;\n    union {{", tag_c(vs.len()));
                        for (k, v) in vs.iter().enumerate() {
                            if v.fields.is_empty() {
                                continue;
                            }
                            let ts: Vec<TyId> = v.fields.iter().map(|f| f.ty).collect();
                            inside.extend(&ts);
                            body.push_str("        struct {\n");
                            for (i, x) in m.by_align(&ts) {
                                let f = field_name(&v.fields[i], i);
                                let _ = writeln!(body, "            {} {f};", c(&x));
                            }
                            let _ = writeln!(body, "        }} zm_v{k};");
                        }
                        body.push_str("    } zm_u;\n");
                    }
                }
            }
            _ => {}
        }
        for x in inside {
            self.value(x);
        }
        match m.ty(t) {
            Ty::Adt(id) if m.is_bare(*id) => {}
            Ty::Opt(a) if niche(m, *a).is_some() => {}
            Ty::Tuple(_)
            | Ty::Opt(_)
            | Ty::Res(..)
            | Ty::Range(_)
            | Ty::Array(..)
            | Ty::Cell(_)
            | Ty::List(_)
            | Ty::Map(..)
            | Ty::Set(_)
            | Ty::Adt(_) => {
                let _ = writeln!(self.forward, "typedef struct {name} {name};");
                let _ = write!(self.defs, "struct {name} {{\n{body}}}{attrs};\n");
                let (size, align) = m.layout(t);
                let _ = writeln!(self.defs, "ZX_LAYOUT({name}, {size}, {align});");
            }
            _ => {}
        }
        self.done.insert(t);
    }
}
