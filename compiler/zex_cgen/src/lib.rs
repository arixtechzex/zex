//! Generates C11 from ZIR.
//!
//! This is a plain translation. The generator decides nothing about what a program
//! means: what is dropped when, which checks run and where a panic goes is all
//! spelled out in the ZIR.

mod func;
mod intrin;
mod types;

use std::collections::BTreeMap;
use std::fmt::Write;

use types::{Names, TypeDefs};
use zex_syntax::limits;
use zex_zir::ir::*;

/// The C runtime header, part of every program.
pub const RT_H: &str = include_str!("../../../runtime/zex_rt.h");
/// Concurrency: the contexts of threads and tasks.
pub const CTX_H: &str = include_str!("../../../runtime/zex_ctx.h");
pub const RT_C: &str = include_str!("../../../runtime/zex_rt.c");
pub const WAIT_H: &str = include_str!("../../../runtime/zex_wait.h");
pub const SWITCH_H: &str = include_str!("../../../runtime/zex_switch.h");
pub const WAIT_C: &str = include_str!("../../../runtime/zex_wait.c");
pub const CHAN_C: &str = include_str!("../../../runtime/zex_chan.c");
pub const THREAD_C: &str = include_str!("../../../runtime/zex_thread.c");
pub const NET_C: &str = include_str!("../../../runtime/zex_net.c");
pub const TASK_C: &str = include_str!("../../../runtime/zex_task.c");
pub const POLL_C: &str = include_str!("../../../runtime/zex_poll.c");
pub const OS_C: &str = include_str!("../../../runtime/zex_os.c");

pub use types::fnv;
pub use zex_syntax::limits::TooMuch;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    /// One C file per module, so that only what changed gets recompiled.
    Debug,
    /// The whole program in one C file, so that calls can be inlined.
    Release,
}

/// Generated files, as (name, text).
pub type Files = Vec<(String, String)>;

/// Warnings that generated code triggers by design: temporaries nobody reads,
/// checks on constants, endless recursion in the program.
///
/// An empty list's data pointer is a small address (`lib/alloc/block.zex`). gcc
/// takes that for an object at address zero and warns that writes to it, on paths
/// that are never taken, are out of bounds.
const PRAGMAS: &str = "\
#if defined(__clang__)
#pragma clang diagnostic ignored \"-Wunused\"
#pragma clang diagnostic warning \"-Wunused-label\"
#pragma clang diagnostic ignored \"-Wtautological-compare\"
#pragma clang diagnostic ignored \"-Wself-assign\"
#pragma clang diagnostic ignored \"-Winfinite-recursion\"
#elif defined(__GNUC__)
#pragma GCC diagnostic ignored \"-Wunused-variable\"
#pragma GCC diagnostic ignored \"-Wunused-but-set-variable\"
#pragma GCC diagnostic ignored \"-Wunused-value\"
#pragma GCC diagnostic ignored \"-Wunused-parameter\"
#pragma GCC diagnostic ignored \"-Wtautological-compare\"
#pragma GCC diagnostic ignored \"-Wtype-limits\"
#pragma GCC diagnostic ignored \"-Wuninitialized\"
#pragma GCC diagnostic ignored \"-Wmaybe-uninitialized\"
#pragma GCC diagnostic ignored \"-Warray-bounds\"
#pragma GCC diagnostic ignored \"-Wstringop-overflow\"
#if __GNUC__ >= 12
#pragma GCC diagnostic ignored \"-Wstringop-overread\"
#pragma GCC diagnostic ignored \"-Winfinite-recursion\"
#endif
#endif
";

/// What one C file contains and uses.
#[derive(Default)]
pub(crate) struct Unit {
    pub body: String,
    pub tys: Vec<TyId>,
    pub ifaces: Vec<IfaceId>,
    pub funcs: Vec<FuncId>,
    pub vtables: Vec<VtableId>,
    pub globals: Vec<GlobalId>,
    pub cfuncs: Vec<CFuncId>,
    /// Functions generated on demand for a type: C name and text.
    pub helpers: BTreeMap<String, String>,
}

pub(crate) struct Gen<'a> {
    pub m: &'a Module,
    pub n: Names,
    /// Functions whose address is taken; their first parameter is `void *`.
    pub by_addr: Vec<bool>,
    pub errors: Vec<String>,
    /// Whether the code is for a debugger, with `#line` directives that say
    /// where it comes from.
    pub debug: bool,
    /// Whether the program starts threads or tasks.
    pub contexts: bool,
    /// Whether it starts tasks.
    pub tasks: bool,
}

/// Debug builds: roughly how many functions that belong to no module go in one file
/// before we split them over several. Adding one recompiles its whole file.
const PART: usize = 1000;

/// Why we couldn't generate C for a program.
pub enum Failed {
    /// It uses something the backend doesn't support yet.
    Unsupported(Vec<String>),
    TooMuch(limits::TooMuch),
}

/// Whether a single-threaded program gets the atomic refcounts of one with tasks,
/// to measure what they cost. There's no switch for the opposite.
pub fn threads_forced() -> bool {
    std::env::var_os("ZEX_FORCE_THREADS").is_some_and(|v| v == "1")
}

/// Generates the program.
pub fn generate(m: &Module, profile: Profile) -> Result<Files, Failed> {
    limits::within(limits::CODEGEN, m.bytes, || files(m, profile))
        .map_err(Failed::TooMuch)?
        .map_err(Failed::Unsupported)
}

fn files(m: &Module, profile: Profile) -> Result<Files, Vec<String>> {
    let mut g = Gen {
        m,
        n: Names::new(m),
        by_addr: addr_taken(m),
        errors: Vec::new(),
        debug: profile == Profile::Debug,
        contexts: m.has_contexts(),
        tasks: m.cfuncs.iter().any(|c| c.lib && c.name == "zx_task_start"),
    };
    // Pick a file for each function. A module's own code goes in that module's file.
    // Generic instances and compiler-generated functions go in a common one, or in one
    // of several if the program is large.
    let own = |f: &Func| f.kind != FuncKind::Glue && !f.name.contains('<') && !f.loc.is_empty();
    let common = m.funcs.iter().filter(|f| !own(f)).count();
    let parts = (common / PART).next_power_of_two().min(64) as u64;
    let mut units: BTreeMap<String, Unit> = BTreeMap::new();
    for (i, f) in m.funcs.iter().enumerate() {
        m.at(i);
        let file = if profile == Profile::Release {
            "program".to_string()
        } else if !own(f) {
            match parts {
                1 => "program".to_string(),
                _ => format!("common_{:02}", fnv(&f.name) % parts),
            }
        } else {
            let path = f.loc.rsplitn(3, ':').last().unwrap_or("");
            let base: String = path
                .rsplit('/')
                .next()
                .unwrap_or("")
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
                .collect();
            format!("m_{base}_{:08x}", fnv(path) as u32)
        };
        let u = units.entry(file).or_default();
        g.function(u, FuncId(i as u32));
    }
    let u = units.entry("program".to_string()).or_default();
    g.tables(u);
    g.c_entries(u);
    g.entry(u);
    if !g.errors.is_empty() {
        g.errors.sort();
        g.errors.dedup();
        return Err(g.errors);
    }
    let files = units
        .into_iter()
        .map(|(name, u)| {
            let name = format!("{name}.c");
            let text = own_lines(g.file(&u, &name), &name);
            (name, text)
        })
        .collect();
    Ok(files)
}

/// Placeholder for the `#line` that points back to the generated file.
pub(crate) const HERE: &str = "#line @\n";

/// Resolves the `#line`s of a file. A directive only covers the line after it, so
/// all code generated from one source line goes on one line.
fn own_lines(text: String, name: &str) -> String {
    if !text.contains(HERE) {
        return text;
    }
    let mut out = String::with_capacity(text.len());
    let mut lines = 0;
    // Whether we're in code from a source line, and whether its output line is still open.
    let (mut source, mut open) = (false, false);
    for l in text.lines() {
        let says = l.starts_with("#line ");
        if open && !says {
            out.push(' ');
            out.push_str(l.trim_start());
            continue;
        }
        if open {
            out.push('\n');
            lines += 1;
        }
        open = source && !says;
        if l == HERE.trim_end() {
            let _ = write!(out, "#line {} \"{name}\"", lines + 2);
        } else {
            out.push_str(l);
        }
        source = says && l != HERE.trim_end() || open;
        if !open {
            out.push('\n');
            lines += 1;
        }
    }
    out
}

/// The glue that frees the environment of the function value made by
/// `r`, if the value owns it, and the glue that moves that
/// environment, if there is any.
pub fn env_ends(m: &Module, f: &Func, r: &Rvalue) -> Option<(FuncId, Option<FuncId>)> {
    let Rvalue::MakeFn(_, env, true) = r else {
        return None;
    };
    let t = match env {
        Operand::Copy(p) | Operand::Move(p) => m.place_ty(f, p).ok()?,
        Operand::Const(_, t) => *t,
    };
    match m.ty(t) {
        Ty::Box(x) => {
            let g = |k| m.glue.get(&(*x, k)).copied();
            Some((g(GlueKind::Free)?, g(GlueKind::Move)))
        }
        _ => None,
    }
}

fn addr_taken(m: &Module) -> Vec<bool> {
    let mut v = vec![false; m.funcs.len()];
    for vt in &m.vtables {
        let mv = m.glue.get(&(vt.ty, GlueKind::Move));
        for f in vt.methods.iter().chain([&vt.free]).chain(mv) {
            v[f.ix()] = true;
        }
    }
    for f in &m.funcs {
        for s in f.blocks.iter().flat_map(|b| &b.stmts) {
            if let Stmt::Assign(_, r) = s {
                if let Some((g, mv)) = env_ends(m, f, r) {
                    for g in mv.into_iter().chain([g]) {
                        v[g.ix()] = true;
                    }
                }
            }
        }
    }
    let mut op = |o: &Operand| {
        if let Operand::Const(Const::Func(f), _) = o {
            v[f.ix()] = true;
        }
    };
    for f in &m.funcs {
        for b in &f.blocks {
            for s in &b.stmts {
                if let Stmt::Assign(_, r) = s {
                    zex_zir::flow::rvalue_operands(r)
                        .into_iter()
                        .for_each(&mut op);
                }
            }
            zex_zir::flow::term_operands(&b.term)
                .into_iter()
                .for_each(&mut op);
        }
    }
    v
}

impl Gen<'_> {
    pub fn err(&mut self, msg: impl Into<String>) {
        self.errors.push(msg.into());
    }

    /// Whether parameter `i` is a borrow that we tell the C compiler about: the
    /// type behind it, and whether it's `mut`. Only for functions the user wrote
    /// that are called by name, because anything called through a pointer has the
    /// types of that pointer.
    pub fn borrow(&self, f: FuncId, i: usize) -> Option<(TyId, bool)> {
        let d = self.m.func(f);
        if d.kind != FuncKind::User || self.by_addr[f.ix()] {
            return None;
        }
        match self.m.ty(d.locals[i].ty) {
            Ty::Ptr(a, _) if self.m.is_empty(*a) => None,
            Ty::Ptr(a, true) => Some((*a, true)),
            Ty::Ptr(a, false) if !self.m.holds_cell(*a) => Some((*a, false)),
            _ => None,
        }
    }

    /// Whether parameter `i` is a text passed as three separate words in a release
    /// build. C passes a struct of that size through memory, which hides from the C
    /// compiler that two calls get the same text.
    pub fn in_words(&self, f: FuncId, i: usize) -> bool {
        let d = self.m.func(f);
        !self.debug
            && d.kind == FuncKind::User
            && !self.by_addr[f.ix()]
            && matches!(self.m.ty(d.locals[i].ty), Ty::Str | Ty::Bytes)
    }

    /// Whether a value of type `t` can be dropped through a copy: it's small, and its
    /// drop code is in `lib/`, which doesn't care where the value is.
    pub fn ends_as_copy(&self, t: TyId) -> bool {
        fn of_lib(m: &Module, t: TyId) -> bool {
            match m.ty(t) {
                Ty::List(_) | Ty::Map(..) | Ty::Set(_) | Ty::Str | Ty::Bytes => true,
                Ty::Opt(a) => of_lib(m, *a),
                Ty::Adt(a) => m.adts[a.ix()].lib,
                _ => false,
            }
        }
        of_lib(self.m, t) && self.m.layout(t).0 <= 64
    }

    /// The declaration, `R name(params)`.
    pub fn signature(&self, f: FuncId) -> String {
        let d = self.m.func(f);
        let ps: Vec<String> = (1..=d.params)
            .map(|i| {
                let t = d.locals[i].ty;
                if i == 1 && self.by_addr[f.ix()] {
                    return "void *zp_1".to_string();
                }
                if self.in_words(f, i) {
                    return format!("ZX_WORDS(zp_{i})");
                }
                match self.borrow(f, i) {
                    Some((a, true)) => format!("ZX_MUT({}, zp_{i})", self.n.tys[a.ix()]),
                    Some((a, false)) => format!("ZX_REF({}, zp_{i})", self.n.tys[a.ix()]),
                    None => format!("{} zp_{i}", self.n.tys[t.ix()]),
                }
            })
            .collect();
        let ret = match self.m.ty(d.ret_ty()) {
            Ty::Void | Ty::Never => "void",
            _ => &self.n.tys[d.ret_ty().ix()],
        };
        let ps = if ps.is_empty() {
            "void".to_string()
        } else {
            ps.join(", ")
        };
        format!("ZX_FN {ret} {}({ps})", self.n.funcs[f.ix()])
    }

    /// The context field that holds this static, in a program with more
    /// than one context.
    pub fn in_ctx<'g>(&self, g: &'g Global) -> Option<&'g str> {
        g.ctx.as_deref().filter(|_| g.lib && self.contexts)
    }

    fn global_decl(&self, g: &Global, i: usize) -> String {
        let mut s = String::new();
        if g.per_thread {
            s.push_str("_Thread_local ");
        }
        if let Some(n) = g.align {
            let _ = write!(s, "__attribute__((aligned({n}))) ");
        }
        let tl = if g.per_thread { "_tl" } else { "" };
        let _ = write!(s, "{} {}{tl}", self.n.tys[g.ty.ix()], self.n.globals[i]);
        s
    }

    /// A `@thread_local` static is reached through a function that's never inlined,
    /// every time. A task may resume on another thread after a suspension point, and a
    /// C compiler may keep the address of a thread-local variable across a call (spec
    /// §25.2). The static's name expands to what that function returns. `body` asks for
    /// the static's definition instead of only the declaration.
    fn thread_access(&self, g: &Global, i: usize, body: bool) -> String {
        let ty = &self.n.tys[g.ty.ix()];
        let n = &self.n.globals[i];
        let head = format!("__attribute__((noinline)) {ty} *{n}_at(void)");
        let f = if body {
            format!("ZX_DATA {head} {{\n    __asm__ volatile(\"\" ::: \"memory\");\n    return &{n}_tl;\n}}\n")
        } else {
            format!("ZX_DATA_OF {head};\n")
        };
        format!("{f}#define {n} (*{n}_at())\n")
    }

    /// Declares a C function under a name of our own, so that it can't clash with what
    /// a system header says about that function.
    fn c_signature(&self, c: CFuncId) -> String {
        let d = &self.m.cfuncs[c.ix()];
        let mut ps: Vec<String> = d
            .params
            .iter()
            .enumerate()
            .map(|(i, t)| format!("{} zp_{}", self.n.tys[t.ix()], i + 1))
            .collect();
        if d.variadic {
            ps.push("...".into());
        }
        if ps.is_empty() {
            ps.push("void".into());
        }
        let ret = match self.m.ty(d.ret) {
            Ty::Never => "__attribute__((noreturn)) void",
            Ty::Void => "void",
            _ => &self.n.tys[d.ret.ix()],
        };
        let mut s = format!("{ret} {}({})", self.n.cfuncs[c.ix()], ps.join(", "));
        if let Some(l) = &d.link {
            let _ = write!(s, " ZX_SYMBOL(\"{l}\")");
        }
        s
    }

    /// The functions through which C calls Zex. A panic ends the program there, since C
    /// has no way to propagate it (spec §23).
    fn c_entries(&mut self, u: &mut Unit) {
        for (i, c) in self.m.cfuncs.iter().enumerate() {
            let Some(f) = c.body else { continue };
            let id = CFuncId(i as u32);
            u.funcs.push(f);
            u.cfuncs.push(id);
            let g = self.m.func(f);
            let args: Vec<String> = (1..=g.params)
                .map(|k| match self.m.ty(g.locals[k].ty) {
                    Ty::Ptr(..) => format!("&zp_{k}"),
                    _ => format!("zp_{k}"),
                })
                .collect();
            let call = format!("{}({});", self.n.funcs[f.ix()], args.join(", "));
            let mut head = self.c_signature(id);
            if let Some(i) = head.find(" ZX_SYMBOL") {
                head.truncate(i);
            }
            let (enter, leave) = if self.contexts {
                (
                    "zx_entry z_e = zx_ctx_enter();\n    ",
                    "zx_ctx_leave(z_e);\n    ",
                )
            } else {
                ("", "")
            };
            let _ = write!(u.body, "{head} {{\n    ZX_FROM_C;\n    {enter}");
            let _ = match self.m.ty(c.ret) {
                Ty::Void => writeln!(u.body, "{call}\n    {leave}ZX_BACK_TO_C;"),
                Ty::Never => writeln!(u.body, "{call}\n    zx_unreachable();"),
                _ => writeln!(
                    u.body,
                    "{} z_r = {call}\n    {leave}ZX_BACK_TO_C;\n    return z_r;",
                    self.n.tys[c.ret.ix()]
                ),
            };
            u.body.push_str("}\n\n");
        }
    }

    /// The start of a vtable. Without `mv`, nothing in the program moves such a value,
    /// and `none` goes in its place.
    pub fn ends(&self, free: FuncId, mv: Option<FuncId>, none: &str) -> String {
        let free = &self.n.funcs[free.ix()];
        let mv = mv.map_or(none, |f| &self.n.funcs[f.ix()]);
        format!("{{.free = {free}, .move = {mv}}}")
    }

    /// The vtables and globals.
    fn tables(&mut self, u: &mut Unit) {
        for (i, g) in self.m.globals.iter().enumerate() {
            u.tys.push(g.ty);
            let d = self.global_decl(g, i);
            let v = match &g.data {
                // Like any global without a value; C makes it null.
                Some(Data::Addr(0)) => String::new(),
                Some(v) => format!(" = {}", data(self.m, v, g.ty)),
                None => String::new(),
            };
            if self.in_ctx(g).is_none() {
                let _ = writeln!(u.body, "ZX_DATA {d}{v};");
                if g.per_thread {
                    let a = self.thread_access(g, i, true);
                    u.body.push_str(&a);
                }
            }
        }
        for (i, v) in self.m.vtables.iter().enumerate() {
            u.ifaces.push(v.iface);
            u.funcs.push(v.free);
            let mv = self.m.glue.get(&(v.ty, GlueKind::Move)).copied();
            u.funcs.extend(mv);
            // For a view (`L::move_glue` in zex_zir): if one gets moved anyway,
            // the program stops.
            let none = if v.lent { "zx_view_moved" } else { "NULL" };
            let ends = self.ends(v.free, mv, none);
            let mut s = format!(
                "const struct {} {} = {{\n    .zm_base = {ends},\n",
                self.n.ifaces[v.iface.ix()],
                self.n.vtables[i]
            );
            for (k, f) in v.methods.iter().enumerate() {
                u.funcs.push(*f);
                let _ = writeln!(s, "    .zm_m{k} = {},", self.n.funcs[f.ix()]);
            }
            s.push_str("};\n");
            u.body.push_str(&s);
        }
    }

    /// C's `main`, and the code it runs.
    fn entry(&mut self, u: &mut Unit) {
        if !self.m.tests.is_empty() {
            return self.test_entry(u);
        }
        let mut s = String::from("static int32_t zx_run(void) {\n");
        if let Some(f) = self.m.init {
            u.funcs.push(f);
            let _ = writeln!(s, "    {}();", self.n.funcs[f.ix()]);
        }
        match (self.m.start, self.m.main) {
            (Some(f), _) => {
                u.funcs.push(f);
                let _ = writeln!(s, "    return {}();", self.n.funcs[f.ix()]);
            }
            (None, Some(f)) => {
                u.funcs.push(f);
                let _ = writeln!(s, "    {}();\n    return 0;", self.n.funcs[f.ix()]);
            }
            (None, None) => s.push_str("    return 0;\n"),
        }
        s.push_str("}\n\nint main(int z_argc, char **z_argv) {\n");
        s.push_str("    return zx_main(z_argc, z_argv, zx_run);\n}\n");
        u.body.push_str(&s);
    }

    /// C's `main` in a program built for `zex test`.
    fn test_entry(&mut self, u: &mut Unit) {
        let mut s = String::from("static int32_t zx_run(void) {\n");
        if let Some(f) = self.m.init {
            u.funcs.push(f);
            let _ = writeln!(s, "    {}();", self.n.funcs[f.ix()]);
        }
        s.push_str("    return 0;\n}\n\nstatic int32_t zx_keep(void) {\n");
        if let Some(f) = self.m.keep {
            u.funcs.push(f);
            let _ = writeln!(s, "    {}();", self.n.funcs[f.ix()]);
        }
        s.push_str("    return 0;\n}\n\nstatic const zx_test zx_tests[] = {\n");
        for t in &self.m.tests {
            u.funcs.push(t.start);
            let text = |s: &str| func::c_string(s.as_bytes());
            let _ = writeln!(
                s,
                "    {{{}, {}, {}, {}, {}}},",
                text(&t.module),
                text(&t.name),
                text(&t.loc),
                t.skip.as_deref().map_or("NULL".into(), text),
                self.n.funcs[t.start.ix()]
            );
        }
        s.push_str("};\n\nint main(int z_argc, char **z_argv) {\n");
        s.push_str("    static const zx_test_memory z_m = {zx_test_begin, zx_test_leave, zx_keep, zx_test_end};\n");
        s.push_str("    return zx_test_main(z_argc, z_argv, zx_run, &z_m, zx_tests);\n}\n");
        u.body.push_str(&s);
    }

    fn file(&self, u: &Unit, name: &str) -> String {
        let mut td = TypeDefs::new(self.m, &self.n);
        for &t in &u.tys {
            td.need(t);
        }
        let mut funcs = u.funcs.clone();
        funcs.sort();
        funcs.dedup();
        for f in &funcs {
            let d = self.m.func(*f);
            for l in &d.locals[..=d.params] {
                td.need(l.ty);
            }
        }
        let mut cs = u.cfuncs.clone();
        cs.sort();
        cs.dedup();
        for c in &cs {
            let d = &self.m.cfuncs[c.ix()];
            d.params.iter().for_each(|t| td.need(*t));
            td.need(d.ret);
        }
        let mut vts = u.vtables.clone();
        vts.sort();
        vts.dedup();
        for &i in u.ifaces.iter() {
            td.need_iface(i);
        }
        for v in &vts {
            td.need_iface(self.m.vtables[v.ix()].iface);
        }
        let mut gs = u.globals.clone();
        gs.sort();
        gs.dedup();
        for g in &gs {
            td.need(self.m.globals[g.ix()].ty);
        }
        let one = if !self.debug && !threads_forced() && self.m.one_thread() {
            "#define ZX_ONE_THREAD\n"
        } else {
            ""
        };
        let ctx = if self.contexts {
            "#include \"zex_ctx.h\"\n"
        } else {
            ""
        };
        let mut s = format!(
            "/* Generated by zex: {name}. */\n{one}{PRAGMAS}#include \"zex_rt.h\"\n{ctx}\n"
        );
        s.push_str(&td.forward);
        s.push_str(&td.defs);
        s.push_str(&td.blocks);
        s.push('\n');
        for f in &funcs {
            let d = self.m.func(*f);
            // Promises to the C compiler. Only the library may make them, so check
            // the flag again here.
            let fresh = if d.fresh && d.is_lib() {
                "ZX_FRESH "
            } else {
                ""
            };
            let how = match d.hint {
                _ if d.pure && d.is_lib() => "ZX_PURE ",
                Hint::None => "ZX_SMALL ",
                Hint::Inline => "ZX_HINT ",
                Hint::Noinline => "ZX_APART ",
                Hint::Cold => "ZX_COLD ",
            };
            let _ = writeln!(s, "{fresh}{how}{};", self.signature(*f));
        }
        for c in &cs {
            let _ = writeln!(s, "{};", self.c_signature(*c));
        }
        for v in &vts {
            let vt = &self.m.vtables[v.ix()];
            let _ = writeln!(
                s,
                "extern const struct {} {};",
                self.n.ifaces[vt.iface.ix()],
                self.n.vtables[v.ix()]
            );
        }
        for g in &gs {
            let gd = &self.m.globals[g.ix()];
            if self.in_ctx(gd).is_none() {
                let _ = writeln!(s, "ZX_DATA_OF {};", self.global_decl(gd, g.ix()));
                if gd.per_thread {
                    s.push_str(&self.thread_access(gd, g.ix(), false));
                }
            }
        }
        for h in u.helpers.values() {
            let head = h.split(" {").next().unwrap_or("");
            let _ = writeln!(s, "{head};");
        }
        s.push('\n');
        for h in u.helpers.values() {
            s.push_str(h);
        }
        s.push_str(&u.body);
        s
    }
}

/// A value as a C initializer.
fn data(m: &Module, d: &Data, t: TyId) -> String {
    let fields = |fs: &[FieldDef], ds: &[Data]| -> String {
        let one = |(i, (f, d)): (usize, (&FieldDef, &Data))| {
            format!(".{} = {}", types::field_name(f, i), data(m, d, f.ty))
        };
        let all: Vec<String> = fs.iter().zip(ds).enumerate().map(one).collect();
        format!("{{{}}}", all.join(", "))
    };
    match (d, m.ty(t)) {
        (Data::One(c), _) => func::data_const(c),
        (Data::Many(ds), Ty::Array(a, _)) => {
            let ds: Vec<String> = ds.iter().map(|d| data(m, d, *a)).collect();
            format!("{{{{{}}}}}", ds.join(", "))
        }
        // All zeros take no space in the executable.
        (Data::Repeat(d), _) if d.is_zero() => "{0}".into(),
        (Data::Repeat(d), Ty::Array(a, n)) if *n > 0 => {
            format!("{{{{[0 ... {}] = {}}}}}", n - 1, data(m, d, *a))
        }
        (Data::Fields(ds), Ty::Adt(id)) => match &m.adts[id.ix()].kind {
            AdtKind::Record(fs) => fields(fs, ds),
            AdtKind::Choice(_) => "{0}".into(),
        },
        (Data::Fields(ds), Ty::Tuple(ts)) => {
            let one =
                |(i, (d, t)): (usize, (&Data, &TyId))| format!(".zm_f{i} = {}", data(m, d, *t));
            let all: Vec<String> = ds.iter().zip(ts).enumerate().map(one).collect();
            format!("{{{}}}", all.join(", "))
        }
        (Data::Fields(ds), Ty::Range(a)) => {
            let one = |(n, d): (&str, &Data)| format!(".{n} = {}", data(m, d, *a));
            let all: Vec<String> = ["zm_lo", "zm_hi", "zm_incl"]
                .into_iter()
                .zip(ds)
                .map(one)
                .collect();
            format!("{{{}}}", all.join(", "))
        }
        (Data::Fields(ds), _) => match m.colls.get(&t) {
            Some(fs) => fields(fs, ds),
            None => "{0}".into(),
        },
        (Data::Variant(v, ds), Ty::Adt(id)) => match &m.adts[id.ix()].kind {
            AdtKind::Choice(vs) if m.is_bare(*id) => match m.tag_int(*id) {
                (k, true) => func::int_const(vs[*v as usize].value, k),
                _ => v.to_string(),
            },
            AdtKind::Choice(_) if ds.is_empty() => format!("{{.zm_tag = {v}}}"),
            AdtKind::Choice(vs) => {
                let of = fields(&vs[*v as usize].fields, ds);
                format!("{{.zm_tag = {v}, .zm_u.zm_v{v} = {of}}}")
            }
            AdtKind::Record(_) => "{0}".into(),
        },
        (Data::Opt(None), Ty::Opt(a)) if types::niche(m, *a) == Some("") => "NULL".into(),
        (Data::Opt(None), _) => "{0}".into(),
        (Data::Opt(Some(d)), Ty::Opt(a)) => match types::niche(m, *a) {
            Some(_) => data(m, d, *a),
            None => format!("{{.zm_val = {}, .zm_some = true}}", data(m, d, *a)),
        },
        (Data::Addr(0), _) => "NULL".into(),
        (Data::Addr(n), _) => format!("(void *)(uintptr_t){n}"),
        (Data::Many(_) | Data::Repeat(_) | Data::Variant(..) | Data::Opt(_), _) => "{0}".into(),
    }
}
