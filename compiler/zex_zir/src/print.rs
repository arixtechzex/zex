//! Stable text form of ZIR, as printed by `zex build --emit zir`.

use std::collections::HashSet;

use crate::ir::*;
use std::fmt::Write;

/// Prints the program. Library declarations are omitted, except for the names of
/// functions that get called. `lib` includes everything.
pub fn print(m: &Module, lib: bool) -> String {
    let mut out = String::new();
    for (i, a) in m.adts.iter().enumerate() {
        if a.lib && !lib {
            continue;
        }
        let _ = write!(out, "type adt{i} {} = ", a.name);
        match &a.kind {
            AdtKind::Record(fs) => {
                let _ = write!(out, "{{{}}}", fields(m, fs));
            }
            AdtKind::Choice(vs) => {
                let parts: Vec<String> = vs
                    .iter()
                    .map(|v| {
                        if v.fields.is_empty() {
                            format!("{}={}", v.name, v.value)
                        } else {
                            format!("{}={} {{{}}}", v.name, v.value, fields(m, &v.fields))
                        }
                    })
                    .collect();
                out.push_str(&parts.join(" | "));
            }
        }
        if a.layout.c {
            out.push_str(" repr(c)");
        }
        if let Some(k) = a.layout.int {
            let _ = write!(out, " repr({})", k.name());
        }
        if a.layout.packed {
            out.push_str(" packed");
        }
        if let Some(n) = a.layout.align {
            let _ = write!(out, " align {n}");
        }
        if a.own_clone {
            out.push_str(" clone");
        }
        if let Some(d) = a.user_drop {
            let _ = write!(out, " drop {}", m.func(d).name);
        }
        out.push('\n');
    }
    for (i, d) in m.ifaces.iter().enumerate() {
        // Only the library allocates through an interface.
        if d.name == "Allocator" && !lib && m.vtables.iter().all(|v| v.iface.ix() != i) {
            continue;
        }
        let ms: Vec<String> = d
            .methods
            .iter()
            .map(|x| {
                format!(
                    "{}({}{}) -> {}",
                    x.name,
                    match x.recv {
                        ItemMode::Mut => "&mut self",
                        _ => "&self",
                    },
                    x.params
                        .iter()
                        .map(|t| format!(", {}", m.ty_name(*t)))
                        .collect::<String>(),
                    m.ty_name(x.ret)
                )
            })
            .collect();
        let _ = writeln!(out, "interface iface{i} {} {{{}}}", d.name, ms.join("; "));
    }
    for (i, v) in m.vtables.iter().enumerate() {
        let ms: Vec<&str> = v.methods.iter().map(|f| m.func(*f).name.as_str()).collect();
        let _ = writeln!(
            out,
            "vtable vt{i} {} as {} = [{}] free {}",
            m.ty_name(v.ty),
            m.ifaces[v.iface.ix()].name,
            ms.join(", "),
            m.func(v.free).name
        );
    }
    for (i, g) in m.globals.iter().enumerate() {
        if g.lib && !lib {
            continue;
        }
        let _ = write!(out, "global ");
        if g.per_thread {
            out.push_str("thread_local ");
        }
        if g.mutable {
            out.push_str("var ");
        }
        let _ = write!(out, "g{i} {}: {}", g.name, m.ty_name(g.ty));
        if let Some(n) = g.align {
            let _ = write!(out, " align {n}");
        }
        if let Some(d) = &g.data {
            out.push_str(" = ");
            data(m, d, g.ty, &mut out);
        }
        out.push('\n');
    }
    for (i, c) in m.cfuncs.iter().enumerate() {
        if c.lib && !lib {
            continue;
        }
        let mut ps: Vec<String> = c.params.iter().map(|t| m.ty_name(*t)).collect();
        if c.variadic {
            ps.push("...".into());
        }
        let _ = write!(
            out,
            "extern c{i} {}({}) -> {}",
            c.name,
            ps.join(", "),
            m.ty_name(c.ret)
        );
        if let Some(n) = c.link.as_ref().filter(|n| **n != c.name) {
            let _ = write!(out, " link {n:?}");
        }
        if let Some(f) = c.body {
            let _ = write!(out, " = {}", m.func(f).name);
        }
        out.push('\n');
    }
    for l in &m.links {
        let _ = writeln!(out, "link {l:?}");
    }
    if let Some(f) = m.main {
        let _ = writeln!(out, "main {}", m.func(f).name);
    }
    if let Some(f) = m.start {
        let _ = writeln!(out, "start {}", m.func(f).name);
    }
    if let Some(f) = m.init {
        let _ = writeln!(out, "init {}", m.func(f).name);
    }
    if let Some(f) = m.keep {
        let _ = writeln!(out, "keep {}", m.func(f).name);
    }
    for t in &m.tests {
        let _ = write!(
            out,
            "test {:?} in {} = {}",
            t.name,
            t.module,
            m.func(t.func).name
        );
        if let Some(s) = &t.skip {
            let _ = write!(out, " skip {s:?}");
        }
        out.push('\n');
    }
    let mut shown = Vec::new();
    let mut called = HashSet::new();
    for f in m.funcs.iter().filter(|f| lib || !f.is_lib()) {
        called.extend(f.blocks.iter().filter_map(|b| match &b.term {
            Terminator::Call {
                callee: Callee::Func(g),
                ..
            } => Some(g.ix()),
            _ => None,
        }));
        let mut s = String::new();
        print_func(m, f, true, &mut s);
        shown.push(s);
    }
    for (i, f) in m.funcs.iter().enumerate() {
        if !lib && f.is_lib() && called.contains(&i) {
            print_func(m, f, false, &mut out);
        }
    }
    for s in &shown {
        out.push('\n');
        out.push_str(s);
    }
    out
}

fn fields(m: &Module, fs: &[FieldDef]) -> String {
    fs.iter()
        .map(|f| format!("{}: {}", f.name, m.ty_name(f.ty)))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn print_func(m: &Module, f: &Func, body: bool, out: &mut String) {
    let kind = match f.kind {
        FuncKind::User => "fn",
        FuncKind::Test => "test fn",
        FuncKind::Closure => "closure fn",
        FuncKind::Body => "body fn",
        FuncKind::Generator => "generator fn",
        FuncKind::Glue => "glue fn",
    };
    let params: Vec<String> = (1..=f.params)
        .map(|i| format!("_{i}: {}", m.ty_name(f.locals[i].ty)))
        .collect();
    let kind = match f.hint {
        Hint::None => kind.to_string(),
        Hint::Inline => format!("inline {kind}"),
        Hint::Noinline => format!("noinline {kind}"),
        Hint::Cold => format!("cold {kind}"),
    };
    let loc = if f.loc.is_empty() {
        String::new()
    } else {
        format!("  // {}", f.loc)
    };
    if !body {
        let (n, r) = (&f.name, m.ty_name(f.ret_ty()));
        let fresh = if f.fresh { "fresh " } else { "" };
        let kind = if f.pure {
            format!("pure {kind}")
        } else {
            kind.to_string()
        };
        let _ = writeln!(out, "lib {kind} {n}({}) -> {fresh}{r}", params.join(", "));
        return;
    }
    let _ = writeln!(
        out,
        "{kind} {}({}) -> {} {{{loc}",
        f.name,
        params.join(", "),
        m.ty_name(f.ret_ty()),
    );
    for (i, l) in f.locals.iter().enumerate() {
        let kind = match l.kind {
            LocalKind::Ret => "ret",
            LocalKind::Owner => "own",
            LocalKind::Plain => "let",
            LocalKind::Flag => "flag",
        };
        let _ = write!(out, "    {kind} _{i}: {}", m.ty_name(l.ty));
        if let Some(n) = &l.name {
            let _ = write!(out, "  // {n}");
        }
        out.push('\n');
    }
    for (i, b) in f.blocks.iter().enumerate() {
        let _ = writeln!(out, "  bb{i}{}:", if b.cleanup { " (cleanup)" } else { "" });
        for s in &b.stmts {
            match s {
                Stmt::Assign(p, r) => {
                    let _ = writeln!(out, "    {} = {}", place(p), rvalue(m, r));
                }
                Stmt::Forget(l) => {
                    let _ = writeln!(out, "    forget _{}", l.0);
                }
                Stmt::Init(l) => {
                    let _ = writeln!(out, "    init _{}", l.0);
                }
                Stmt::Tidy(begins) => {
                    let _ = writeln!(out, "    tidy {begins}");
                }
                Stmt::Line(file, n) => {
                    let file = &m.files[*file as usize];
                    let _ = if f.loc.rsplitn(3, ':').last() == Some(file) {
                        writeln!(out, "    line {n}")
                    } else {
                        writeln!(out, "    line \"{file}:{n}\"")
                    };
                }
            }
        }
        let _ = writeln!(out, "    {}", term(m, &b.term));
    }
    out.push_str("}\n");
}

pub fn place(p: &Place) -> String {
    let mut s = match p.root {
        Root::Local(l) => format!("_{}", l.0),
        Root::Global(g) => format!("g{}", g.0),
    };
    for pr in &p.proj {
        match pr {
            Proj::Field(i) => {
                let _ = write!(s, ".{i}");
            }
            Proj::Variant(v) => {
                let _ = write!(s, "@{v}");
            }
            Proj::Index(l) => {
                let _ = write!(s, "[_{}]", l.0);
            }
            Proj::ConstIndex(k) => {
                let _ = write!(s, "[{k}]");
            }
            Proj::Deref => s.push_str(".*"),
        }
    }
    s
}

fn data(m: &Module, d: &Data, t: TyId, out: &mut String) {
    let list = |ds: &[Data], ends: [char; 2], out: &mut String| {
        out.push(ends[0]);
        for (i, d) in ds.iter().enumerate() {
            out.push_str(if i > 0 { ", " } else { "" });
            data(m, d, t, out);
        }
        out.push(ends[1]);
    };
    match d {
        Data::One(c) => out.push_str(&konst(m, c, t)),
        Data::Many(ds) => list(ds, ['[', ']'], out),
        Data::Repeat(d) => {
            out.push('[');
            data(m, d, t, out);
            out.push_str("; ..]");
        }
        Data::Fields(ds) => list(ds, ['{', '}'], out),
        Data::Variant(v, ds) => {
            let _ = write!(out, "variant {v} ");
            list(ds, ['{', '}'], out);
        }
        Data::Opt(None) => out.push_str("none"),
        Data::Opt(Some(d)) => {
            out.push_str("some(");
            data(m, d, t, out);
            out.push(')');
        }
        Data::Addr(n) => {
            let _ = write!(out, "address {n}");
        }
    }
}

pub fn konst(m: &Module, c: &Const, t: TyId) -> String {
    match c {
        Const::Void => "void".into(),
        Const::Bool(b) => b.to_string(),
        Const::Char(c) => format!("{c:?}"),
        Const::Int(v, k) => format!("{v}_{}", k.name()),
        Const::Float(x, f32) => format!("{x:?}_{}", if *f32 { "f32" } else { "f64" }),
        Const::Str(s) => format!("{s:?}"),
        Const::Bytes(b) => format!("b{:?}", String::from_utf8_lossy(b)),
        Const::Duration(n) => format!("{n}ns"),
        Const::Size(n) => format!("{n}B"),
        Const::CFunc(c) => format!("extern {}", m.cfuncs[c.ix()].name),
        Const::CStr(s) => format!("c{s:?}"),
        Const::Func(f) => format!("fn {}: {}", m.func(*f).name, m.ty_name(t)),
    }
}

pub fn operand(m: &Module, o: &Operand) -> String {
    match o {
        Operand::Copy(p) => format!("copy {}", place(p)),
        Operand::Move(p) => format!("move {}", place(p)),
        Operand::Const(c, t) => konst(m, c, *t),
    }
}

fn ops(m: &Module, os: &[Operand]) -> String {
    os.iter()
        .map(|o| operand(m, o))
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn rvalue(m: &Module, r: &Rvalue) -> String {
    match r {
        Rvalue::Use(o) => operand(m, o),
        Rvalue::Retain(p) => format!("retain {}", place(p)),
        Rvalue::Ref(p, mt) => format!("&{}{}", if *mt { "mut " } else { "" }, place(p)),
        Rvalue::BinOp(op, a, b) => format!("{}({}, {})", op.name(), operand(m, a), operand(m, b)),
        Rvalue::CheckedBinOp(op, a, b) => {
            format!(
                "checked_{}({}, {})",
                op.name(),
                operand(m, a),
                operand(m, b)
            )
        }
        Rvalue::UnOp(op, a) => format!(
            "{}({})",
            match op {
                UnOp::Neg => "neg",
                UnOp::Not => "not",
                UnOp::BitNot => "bitnot",
            },
            operand(m, a)
        ),
        Rvalue::Cast(a, t) => format!("cast({}) as {}", operand(m, a), m.ty_name(*t)),
        Rvalue::Aggregate(k, os) => match k {
            AggKind::Tuple => format!("({})", ops(m, os)),
            AggKind::Adt(a, None) => format!("{} {{{}}}", m.adts[a.ix()].name, ops(m, os)),
            AggKind::Adt(a, Some(v)) => {
                let d = &m.adts[a.ix()];
                let vn = match &d.kind {
                    AdtKind::Choice(vs) => vs[*v as usize].name.clone(),
                    _ => v.to_string(),
                };
                format!("{}.{} {{{}}}", d.name, vn, ops(m, os))
            }
            AggKind::Opt => {
                if os.is_empty() {
                    "none".into()
                } else {
                    format!("some({})", ops(m, os))
                }
            }
            AggKind::Res(false) => format!("ok({})", ops(m, os)),
            AggKind::Res(true) => format!("err({})", ops(m, os)),
            AggKind::Range => format!("range({})", ops(m, os)),
            AggKind::Array => format!("[{}]", ops(m, os)),
            AggKind::Coll => format!("coll({})", ops(m, os)),
        },
        Rvalue::Discriminant(p) => format!("discriminant({})", place(p)),
        Rvalue::Len(p) => format!("len({})", place(p)),
        Rvalue::BoxNew(b, o) => format!("box({} in {})", operand(m, o), operand(m, b)),
        Rvalue::MakeDyn(o, v) => format!("dyn({}, vt{})", operand(m, o), v.0),
        Rvalue::DynIs(p, v) => format!("{} is vt{}", place(p), v.0),
        Rvalue::DynData(p, v) => format!("data({} as vt{})", place(p), v.0),
        Rvalue::MakeFn(c, e, own) => format!(
            "{}fn({}, {})",
            if *own { "own " } else { "" },
            operand(m, c),
            operand(m, e)
        ),
        Rvalue::SharedNew(b, o) => format!("shared({} in {})", operand(m, o), operand(m, b)),
    }
}

fn callee(m: &Module, c: &Callee) -> String {
    match c {
        Callee::Func(f) => m.func(*f).name.clone(),
        Callee::Intrinsic(n, ts) => {
            if ts.is_empty() {
                format!("intrinsic {n}")
            } else {
                format!(
                    "intrinsic {n}<{}>",
                    ts.iter()
                        .map(|t| m.ty_name(*t))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        }
        Callee::C(c) => format!("extern {}", m.cfuncs[c.ix()].name),
        Callee::CValue => "extern value".into(),
        Callee::Value => "value".into(),
        Callee::Known(f) => format!("value {}", m.func(*f).name),
        Callee::Virtual(i, k) => {
            let d = &m.ifaces[i.ix()];
            format!("virtual {}.{}", d.name, d.methods[*k as usize].name)
        }
    }
}

fn unwind(u: &Option<BlockId>) -> String {
    match u {
        Some(b) => format!(", unwind bb{}", b.0),
        None => String::new(),
    }
}

pub fn term(m: &Module, t: &Terminator) -> String {
    match t {
        Terminator::Goto(b) => format!("goto bb{}", b.0),
        Terminator::Branch(c, a, b) => format!("branch {} [bb{}, bb{}]", operand(m, c), a.0, b.0),
        Terminator::Switch(v, cs, d) => {
            let cs: Vec<String> = cs.iter().map(|(k, b)| format!("{k}: bb{}", b.0)).collect();
            format!(
                "switch {} [{}, else: bb{}]",
                operand(m, v),
                cs.join(", "),
                d.0
            )
        }
        Terminator::Call {
            callee: c,
            args,
            dest,
            target,
            unwind: u,
        } => {
            let to = match target {
                Some(b) => format!("bb{}", b.0),
                None => "noreturn".into(),
            };
            format!(
                "{} = call {}({}) -> [{to}{}]",
                place(dest),
                callee(m, c),
                ops(m, args),
                unwind(u)
            )
        }
        Terminator::Drop {
            place: p,
            flag,
            target,
            unwind: u,
        } => {
            let f = match flag {
                Some(f) => format!(" if _{}", f.0),
                None => String::new(),
            };
            format!("drop {}{f} -> [bb{}{}]", place(p), target.0, unwind(u))
        }
        Terminator::Return => "return".into(),
        Terminator::Panic {
            msg,
            loc,
            never,
            unwind: u,
        } => {
            let never = if *never { "never " } else { "" };
            format!("{never}panic({}) at {loc:?}{}", operand(m, msg), unwind(u))
        }
        Terminator::Resume => "resume".into(),
        Terminator::Unreachable => "unreachable".into(),
    }
}
