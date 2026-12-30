//! Functions: locals, blocks, statements and terminators as C.
//!
//! A function's clean-up blocks become a second C function, which
//! runs when a panic leaves the frame (`__attribute__((cleanup))`).
//! It gets a struct with the address of every local it uses, plus
//! `pos`: the clean-up block to start with at this moment, or 0 if
//! there's nothing to do. In a release build it's inlined into the
//! landing pads, where `pos` is a constant and each local is an
//! ordinary variable.

use std::collections::BTreeSet;
use std::fmt::Write;

use zex_syntax::limits;
use zex_zir::flow;
use zex_zir::ir::*;

use crate::types::{field_name, int_s, niche};
use crate::{Gen, Unit};

/// Up to this many calls that may panic times clean-up blocks, each call gets its
/// own copy of the clean-up code. The C compiler makes all those copies before it
/// throws most of them away: 300 calls and 1500 blocks took 30 seconds that way,
/// and 1 second with a function.
const LARGE_CLEANUP: usize = 4000;

/// Whether `dest` can be written piece by piece while `o` is still to be read.
fn apart(dest: &Place, o: &Operand) -> bool {
    let plain = |p: &Place| {
        let part = |x: &Proj| matches!(x, Proj::Field(_) | Proj::Variant(_));
        p.root_local().is_some() && p.proj.iter().all(part)
    };
    match o {
        Operand::Copy(p) | Operand::Move(p) => plain(dest) && plain(p) && p.root != dest.root,
        Operand::Const(..) => plain(dest),
    }
}

/// A function being generated.
pub(crate) struct Fc<'g, 'a> {
    pub g: &'g mut Gen<'a>,
    pub u: &'g mut Unit,
    pub f: &'a Func,
    /// Locals used by the clean-up code, which reaches them through `zf`.
    framed: Vec<bool>,
    /// Whether we're generating the clean-up code.
    cleaning: bool,
    has_frame: bool,
    /// The value of `zf.z_pos` at the start of each block, if it's the same on every
    /// path there, and its value now.
    pos_in: Vec<Option<u32>>,
    pos_now: Option<u32>,
    names: Vec<String>,
    pub out: String,
    next_tmp: u32,
    /// Source line each block starts on, if the C code gets `#line`.
    lines: Option<Vec<Option<(u32, u32)>>>,
    /// The line the C compiler thinks the next code is on.
    cur_line: Option<(u32, u32)>,
    /// Blocks that something jumps to.
    jumps: BTreeSet<u32>,
}

/// Charges for generated C: one step per eight bytes.
fn pay(steps: usize) {
    limits::work(steps, &limits::LOWER);
}

impl<'a> Gen<'a> {
    pub fn function(&mut self, u: &mut Unit, id: FuncId) {
        let m: &'a Module = self.m;
        let f = m.func(id);
        pay(2 * f.weight());
        let name = self.n.funcs[id.ix()].clone();
        let n = f.locals.len();
        let mut reach = vec![false; f.blocks.len()];
        let mut work = vec![0usize];
        while let Some(b) = work.pop() {
            if !std::mem::replace(&mut reach[b], true) {
                work.extend(f.blocks[b].term.successors().iter().map(|s| s.ix()));
            }
        }
        let mut framed = vec![false; n];
        let mut used = vec![false; n];
        for (b, r) in f.blocks.iter().zip(&reach) {
            if *r {
                for l in block_locals(b) {
                    used[l.ix()] = true;
                    framed[l.ix()] |= b.cleanup;
                }
            }
        }
        let has_frame = f.blocks.iter().zip(&reach).any(|(b, r)| *r && b.cleanup);
        let names = f
            .locals
            .iter()
            .enumerate()
            .map(|(i, l)| {
                let id: String = l
                    .name
                    .as_deref()
                    .unwrap_or("")
                    .chars()
                    .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
                    .collect();
                match id.is_empty() {
                    true => format!("zl_{i}"),
                    false => format!("zl_{id}_{i}"),
                }
            })
            .collect();
        for l in &f.locals {
            u.tys.push(l.ty);
        }
        let sig = self.signature(id);
        let lines = self.debug.then(|| block_lines(f));
        let mut c = Fc {
            g: self,
            u,
            f,
            framed,
            cleaning: false,
            has_frame,
            pos_in: Vec::new(),
            pos_now: None,
            names,
            out: String::new(),
            next_tmp: 0,
            lines,
            cur_line: None,
            jumps: BTreeSet::new(),
        };
        let fr = format!("zf_{}", &name[5..]);
        let void = |c: &Fc, i: usize| matches!(c.g.m.ty(f.locals[i].ty), Ty::Void | Ty::Never);
        if has_frame {
            let _ = write!(c.out, "struct {fr} {{\n    int32_t z_pos;\n");
            for i in 0..n {
                if c.framed[i] && !void(&c, i) {
                    let _ = writeln!(c.out, "    {} *{};", c.ty(f.locals[i].ty), c.names[i]);
                }
            }
            c.out.push_str("};\n");
            let calls: Vec<u32> = f
                .blocks
                .iter()
                .zip(&reach)
                .filter(|(b, r)| **r && !b.cleanup)
                .filter_map(|(b, _)| unwind_of(&b.term))
                .map(|b| b.0)
                .collect();
            let paths = f
                .blocks
                .iter()
                .zip(&reach)
                .filter(|(b, r)| **r && b.cleanup);
            let how = if calls.len() * paths.count() > LARGE_CLEANUP {
                "ZX_CLEANUP_LARGE"
            } else {
                "ZX_CLEANUP"
            };
            let _ = writeln!(c.out, "{how} void {fr}_clean(struct {fr} *zf) {{");
            let starts: BTreeSet<u32> = calls.into_iter().collect();
            c.out.push_str("    switch (zf->z_pos) {\n");
            c.jumps.extend(&starts);
            for s in &starts {
                let _ = writeln!(c.out, "    case {s}:\n        goto zj_{s};");
            }
            c.out.push_str("    default:\n        return;\n    }\n");
            c.cleaning = true;
            c.blocks(&reach, true);
            c.out.push_str("}\n\n");
            c.end_lines();
            c.cleaning = false;
        }
        c.start_line();
        let _ = writeln!(c.out, "{sig} {{");
        for (i, used) in used.iter().enumerate() {
            let given = i >= 1 && i <= f.params;
            if void(&c, i) || (!given && !used) {
                if given {
                    // Nothing can read it, and that's fine.
                    let _ = writeln!(c.out, "    (void)zp_{i};");
                }
                continue;
            }
            let t = c.ty(f.locals[i].ty);
            let sp = if t.ends_with('*') { "" } else { " " };
            if given {
                let p = c.param(id, i);
                let _ = writeln!(c.out, "    {t}{sp}{} = {p};", c.names[i]);
            } else {
                let _ = writeln!(c.out, "    {t}{sp}{};", c.names[i]);
            }
        }
        if has_frame {
            // Each local is a variable of its own, so that the C compiler can split it up even
            // though others have their address taken.
            let _ = write!(
                c.out,
                "    __attribute__((cleanup({fr}_clean))) struct {fr} zf = {{0"
            );
            for i in 0..n {
                if c.framed[i] && !void(&c, i) {
                    let _ = write!(c.out, ", &{}", c.names[i]);
                }
            }
            c.out.push_str("};\n");
            c.pos_in = c.positions();
        }
        if c.g.debug {
            c.overlaps(id);
        }
        c.blocks(&reach, false);
        let ends = |b: usize| reach[b] && matches!(f.blocks[b].term, Terminator::Return);
        if !(0..f.blocks.len()).any(ends) {
            // It only panics or loops forever.
            c.line("zx_unreachable();");
        }
        c.out.push_str("}\n\n");
        c.end_lines();
        let text = std::mem::take(&mut c.out);
        u.body.push_str(&text);
    }
}

/// Every local a block mentions.
fn block_locals(b: &Block) -> Vec<LocalId> {
    let mut v = Vec::new();
    fn place(p: &Place, v: &mut Vec<LocalId>) {
        v.extend(p.root_local());
        v.extend(p.proj.iter().filter_map(|x| match x {
            Proj::Index(l) => Some(*l),
            _ => None,
        }));
    }
    let op = |o: &Operand, v: &mut Vec<LocalId>| {
        if let Operand::Copy(p) | Operand::Move(p) = o {
            place(p, v);
        }
    };
    for s in &b.stmts {
        if let Stmt::Assign(p, r) = s {
            place(p, &mut v);
            for o in flow::rvalue_operands(r) {
                op(o, &mut v);
            }
            for p in flow::rvalue_places(r) {
                place(p, &mut v);
            }
        }
    }
    for o in flow::term_operands(&b.term) {
        op(o, &mut v);
    }
    match &b.term {
        Terminator::Call { dest, .. } => place(dest, &mut v),
        Terminator::Drop { place: p, flag, .. } => {
            place(p, &mut v);
            v.extend(flag);
        }
        Terminator::Return => v.push(LocalId(0)),
        _ => {}
    }
    v
}

/// The source line each block's code starts on: the line control comes from, along
/// the first path found.
fn block_lines(f: &Func) -> Vec<Option<(u32, u32)>> {
    let mut v = vec![None; f.blocks.len()];
    let mut seen = vec![false; f.blocks.len()];
    let mut work = std::collections::VecDeque::from([0usize]);
    seen[0] = true;
    while let Some(b) = work.pop_front() {
        let end = f.blocks[b].stmts.iter().rev().find_map(|s| match s {
            Stmt::Line(f, n) => Some((*f, *n)),
            _ => None,
        });
        let end = end.or(v[b]);
        for s in f.blocks[b].term.successors() {
            if !std::mem::replace(&mut seen[s.ix()], true) {
                v[s.ix()] = end;
                work.push_back(s.ix());
            }
        }
    }
    v
}

fn unwind_of(t: &Terminator) -> Option<BlockId> {
    match t {
        Terminator::Call { unwind, .. }
        | Terminator::Drop { unwind, .. }
        | Terminator::Panic { unwind, .. } => *unwind,
        _ => None,
    }
}

impl<'g, 'a> Fc<'g, 'a> {
    pub fn ty(&self, t: TyId) -> String {
        self.g.n.tys[t.ix()].clone()
    }

    pub fn zty(&self, t: TyId) -> &'a Ty {
        let m: &'a Module = self.g.m;
        m.ty(t)
    }

    pub fn line(&mut self, s: impl AsRef<str>) {
        self.out.push_str("    ");
        self.out.push_str(s.as_ref());
        self.out.push('\n');
    }

    pub fn tmp(&mut self) -> String {
        self.next_tmp += 1;
        format!("zs_{}", self.next_tmp)
    }

    /// A parameter as the value of its local. Outside, a read
    /// borrow is `const`.
    fn param(&self, id: FuncId, i: usize) -> String {
        if self.g.in_words(id, i) {
            return format!("{{zp_{i}_ptr, zp_{i}_len, zp_{i}_block}}");
        }
        match self.g.borrow(id, i) {
            Some((_, false)) => format!("({})zp_{i}", self.ty(self.f.locals[i].ty)),
            _ => format!("zp_{i}"),
        }
    }

    /// Debug builds check what we promise the C compiler about parameters: no `mut`
    /// borrow overlaps another borrow.
    fn overlaps(&mut self, id: FuncId) {
        let n = self.f.params;
        let bs: Vec<Option<(TyId, bool)>> = (1..=n).map(|i| self.g.borrow(id, i)).collect();
        for i in 0..n {
            for j in i + 1..n {
                let (Some((_, a)), Some((_, b))) = (bs[i], bs[j]) else {
                    continue;
                };
                if a || b {
                    let (i, j) = (i + 1, j + 1);
                    let name = c_string(self.f.name.as_bytes());
                    let loc = c_string(self.f.loc.as_bytes());
                    self.line(format!(
                        "if (zx_overlap(zp_{i}, sizeof *zp_{i}, zp_{j}, sizeof *zp_{j})) {{ zx_panic_overlap({name}, {loc}); }}"
                    ));
                }
            }
        }
    }

    /// Emits `#line` if the code moves to another source line.
    fn source_line(&mut self, l: (u32, u32)) {
        if self.lines.is_some() && self.cur_line != Some(l) {
            self.cur_line = Some(l);
            let file = c_string(self.g.m.files[l.0 as usize].as_bytes());
            let _ = writeln!(self.out, "#line {} {file}", l.1);
        }
    }

    /// The head of a function belongs to the line of its declaration.
    fn start_line(&mut self) {
        let mut it = self.f.loc.rsplitn(3, ':').skip(1);
        let n = it.next().and_then(|n| n.parse().ok());
        let file = it.next();
        pay(1 + self.g.m.files.len() / 8);
        let at = file.and_then(|x| self.g.m.files.iter().position(|y| y == x));
        if let (Some(n), Some(f)) = (n, at) {
            self.source_line((f as u32, n));
        }
    }

    /// The code after this is the generator's own.
    fn end_lines(&mut self) {
        if self.cur_line.take().is_some() {
            self.out.push_str(crate::HERE);
        }
    }

    /// The code of the blocks. Only blocks that something jumps to keep their label,
    /// and we know which only at the end.
    fn blocks(&mut self, reach: &[bool], cleanup: bool) {
        let f = self.f;
        let mut labels: Vec<(u32, std::ops::Range<usize>)> = Vec::new();
        let list: Vec<usize> = (0..f.blocks.len())
            .filter(|&b| reach[b] && f.blocks[b].cleanup == cleanup)
            .collect();
        for (k, &b) in list.iter().enumerate() {
            let next = list.get(k + 1).map(|&n| BlockId(n as u32));
            if b != 0 || cleanup {
                let at = self.out.len();
                let _ = writeln!(self.out, "zj_{b}:;");
                labels.push((b as u32, at..self.out.len()));
            }
            self.pos_now = self.pos_in.get(b).copied().flatten();
            if let Some(l) = self.lines.as_ref().and_then(|l| l[b]) {
                self.source_line(l);
            }
            let mut len = self.out.len();
            for s in &f.blocks[b].stmts {
                pay(1 + self.out.len().abs_diff(len) / 8);
                len = self.out.len();
                match s {
                    Stmt::Assign(p, r) => self.assign(p, r),
                    Stmt::Line(file, n) => self.source_line((*file, *n)),
                    Stmt::Forget(_) | Stmt::Init(_) | Stmt::Tidy(_) => {}
                }
            }
            self.terminator(b, &f.blocks[b].term, next);
            pay(1 + self.out.len().abs_diff(len) / 8);
        }
        labels.retain(|(b, _)| !self.jumps.contains(b));
        let Some((_, first)) = labels.first() else {
            return;
        };
        let kept = self.out[first.start..].to_string();
        let base = first.start;
        self.out.truncate(base);
        let mut at = 0;
        for (_, r) in &labels {
            self.out.push_str(&kept[at..r.start - base]);
            at = r.end - base;
        }
        self.out.push_str(&kept[at..]);
    }

    // ------------------------------------------------------------ places

    pub fn local(&self, l: LocalId) -> String {
        if self.cleaning {
            format!("(*zf->{})", self.names[l.ix()])
        } else {
            self.names[l.ix()].clone()
        }
    }

    pub fn place_ty(&mut self, p: &Place) -> TyId {
        match self.g.m.place_ty(self.f, p) {
            Ok(t) => t,
            Err(e) => {
                let n = &self.f.name;
                let msg = format!("internal: in `{n}`: {e}");
                self.g.err(msg);
                TyId(0)
            }
        }
    }

    /// A place as a C lvalue.
    pub fn place(&mut self, p: &Place) -> String {
        let m: &'a Module = self.g.m;
        let (mut e, mut t) = match p.root {
            Root::Local(l) => (self.local(l), self.f.locals[l.ix()].ty),
            Root::Global(g) => {
                self.u.globals.push(g);
                let d = &m.globals[g.ix()];
                let e = match self.g.in_ctx(d) {
                    Some(f) => format!("ZX_OF_CTX({}, {f})", self.g.n.tys[d.ty.ix()]),
                    None => self.g.n.globals[g.ix()].clone(),
                };
                (e, d.ty)
            }
        };
        // Set while `e` is a pointer whose fields are reached with `->`.
        let mut ptr = false;
        let mut variant: Option<u32> = None;
        for pr in &p.proj {
            let dot = if ptr { "->" } else { "." };
            let nt = match (pr, m.ty(t)) {
                (Proj::Deref, Ty::Ptr(a, _) | Ty::Raw(a) | Ty::Box(a)) => {
                    if ptr {
                        e = format!("(*{e})");
                    }
                    ptr = true;
                    t = *a;
                    continue;
                }
                (Proj::Deref, Ty::Shared(a)) => {
                    if ptr {
                        e = format!("(*{e})");
                    }
                    e = format!("{e}->zm_val");
                    *a
                }
                (Proj::Deref, Ty::Cell(a)) => {
                    e = format!("{e}{dot}zm_val");
                    *a
                }
                (Proj::Variant(v), _) => {
                    variant = Some(*v);
                    continue;
                }
                (Proj::Field(i), Ty::Tuple(ts)) => {
                    e = format!("{e}{dot}zm_f{i}");
                    ts[*i as usize]
                }
                (Proj::Field(i), Ty::Range(a)) => {
                    let n = ["zm_lo", "zm_hi", "zm_incl"][(*i as usize).min(2)];
                    e = format!("{e}{dot}{n}");
                    if *i < 2 {
                        *a
                    } else {
                        m.ty_map[&Ty::Bool]
                    }
                }
                (Proj::Field(_), Ty::Opt(a)) => {
                    variant = None;
                    if niche(m, *a).is_some() {
                        // Same bits, so `ptr` stays as it is.
                        t = *a;
                        continue;
                    }
                    e = format!("{e}{dot}zm_val");
                    *a
                }
                (Proj::Field(_), Ty::Res(a, b)) => {
                    let err = variant.take() == Some(1);
                    e = format!("{e}{dot}zm_u.{}", if err { "zm_err" } else { "zm_ok" });
                    if err {
                        *b
                    } else {
                        *a
                    }
                }
                (Proj::Field(i), Ty::Adt(id)) => {
                    let i = *i as usize;
                    match (&m.adts[id.ix()].kind, variant.take()) {
                        (AdtKind::Choice(vs), Some(v)) => {
                            let fd = &vs[v as usize].fields[i];
                            e = format!("{e}{dot}zm_u.zm_v{v}.{}", field_name(fd, i));
                            fd.ty
                        }
                        (AdtKind::Record(fs), _) => {
                            e = format!("{e}{dot}{}", field_name(&fs[i], i));
                            fs[i].ty
                        }
                        _ => t,
                    }
                }
                (Proj::Index(l), Ty::Array(a, _)) => {
                    e = format!("{e}{dot}zm_a[{}]", self.local(*l));
                    *a
                }
                (Proj::ConstIndex(k), Ty::Array(a, _)) => {
                    e = format!("{e}{dot}zm_a[{k}]");
                    *a
                }
                (Proj::Index(l), Ty::List(a)) => {
                    e = format!("{e}{dot}zm_data[{}]", self.local(*l));
                    *a
                }
                (Proj::Index(l), Ty::Raw(a)) => {
                    e = format!("{e}[{}]", self.local(*l));
                    *a
                }
                (Proj::ConstIndex(k), Ty::Raw(a)) => {
                    e = format!("{e}[{k}]");
                    *a
                }
                (Proj::Field(i), Ty::List(_) | Ty::Map(..) | Ty::Set(_)) => match m.colls.get(&t) {
                    Some(fs) => {
                        let f = &fs[*i as usize];
                        e = format!("{e}{dot}{}", field_name(f, *i as usize));
                        f.ty
                    }
                    None => t,
                },
                _ => {
                    self.g.err("internal: a projection that does not fit");
                    t
                }
            };
            ptr = false;
            t = nt;
        }
        if ptr {
            format!("(*{e})")
        } else {
            e
        }
    }

    /// The address of a place.
    pub fn addr(&mut self, p: &Place) -> String {
        let t = self.place_ty(p);
        if self.is_void(t) {
            return "&zx_nothing".into();
        }
        let e = self.place(p);
        match e.strip_prefix("(*").and_then(|x| x.strip_suffix(')')) {
            // Only if these two parentheses match each other.
            Some(x) if !x.contains('(') && !x.contains(')') => x.to_string(),
            _ => format!("&{e}"),
        }
    }

    // ------------------------------------------------------------ operands

    pub fn op_ty(&mut self, o: &Operand) -> TyId {
        match o {
            Operand::Copy(p) | Operand::Move(p) => self.place_ty(p),
            Operand::Const(_, t) => *t,
        }
    }

    pub fn is_void(&self, t: TyId) -> bool {
        matches!(self.zty(t), Ty::Void | Ty::Never)
    }

    pub fn op(&mut self, o: &Operand) -> String {
        match o {
            Operand::Copy(p) | Operand::Move(p) => {
                let t = self.place_ty(p);
                if self.is_void(t) {
                    "ZX_VOID".into()
                } else {
                    self.place(p)
                }
            }
            Operand::Const(c, t) => self.constant(c, *t),
        }
    }

    fn constant(&mut self, c: &Const, t: TyId) -> String {
        match c {
            Const::Void => "ZX_VOID".into(),
            Const::Bool(b) => b.to_string(),
            Const::Char(c) => format!("{}u", *c as u32),
            Const::Int(v, k) => int_const(*v, *k),
            Const::Float(v, is32) => float_const(*v, *is32),
            Const::Str(s) => str_const(s.as_bytes()),
            Const::Bytes(b) => str_const(b),
            Const::Duration(v) | Const::Size(v) => int_const(i128::from(*v), IntK::I64),
            Const::CStr(s) => format!("({}){}", self.ty(t), c_string(s.as_bytes())),
            Const::CFunc(c) => {
                self.u.cfuncs.push(*c);
                format!("(zx_code){}", self.g.n.cfuncs[c.ix()])
            }
            Const::Func(f) => {
                self.u.funcs.push(*f);
                format!("(zx_code){}", self.g.n.funcs[f.ix()])
            }
        }
    }

    // ------------------------------------------------------------ statements

    /// `dest = e;`. A struct literal in `e` must name its type.
    pub fn set(&mut self, dest: &Place, e: &str) {
        let t = self.place_ty(dest);
        if self.is_void(t) {
            return;
        }
        let d = self.place(dest);
        self.line(format!("{d} = {e};"));
    }

    fn assign(&mut self, dest: &Place, r: &Rvalue) {
        let m: &'a Module = self.g.m;
        let dt = self.place_ty(dest);
        if self.is_void(dt) {
            return;
        }
        match r {
            Rvalue::Use(o) => {
                let e = self.op(o);
                self.set(dest, &e);
            }
            Rvalue::Retain(p) => {
                let e = self.place(p);
                let r = self.retain(dt, &e);
                self.set(dest, &r);
            }
            Rvalue::Ref(p, _) => {
                let e = self.addr(p);
                self.set(dest, &e);
            }
            Rvalue::BinOp(op, a, b) => {
                let t = self.op_ty(a);
                let (x, y) = (self.op(a), self.op(b));
                let e = self.bin(*op, t, &x, &y);
                self.set(dest, &e);
            }
            Rvalue::CheckedBinOp(op, a, b) => {
                let t = self.op_ty(a);
                let (x, y) = (self.op(a), self.op(b));
                let d = self.place(dest);
                let s = match self.zty(t) {
                    Ty::Int(k) => int_s(*k),
                    _ => "i64",
                };
                let e = match op {
                    BinOp::Add => format!("__builtin_add_overflow({x}, {y}, &{d}.zm_f0)"),
                    BinOp::Sub => format!("__builtin_sub_overflow({x}, {y}, &{d}.zm_f0)"),
                    BinOp::Mul => format!("__builtin_mul_overflow({x}, {y}, &{d}.zm_f0)"),
                    BinOp::Div => format!("zx_div_{s}({x}, {y}, &{d}.zm_f0)"),
                    BinOp::Rem => format!("zx_rem_{s}({x}, {y}, &{d}.zm_f0)"),
                    _ => format!("zx_shl_{s}({x}, {y}, &{d}.zm_f0)"),
                };
                self.line(format!("{d}.zm_f1 = {e};"));
            }
            Rvalue::UnOp(op, a) => {
                let x = self.op(a);
                let ct = self.ty(dt);
                let e = match op {
                    UnOp::Neg => format!("-{x}"),
                    UnOp::Not => format!("!{x}"),
                    UnOp::BitNot => format!("({ct})~{x}"),
                };
                self.set(dest, &e);
            }
            Rvalue::Cast(a, t) => {
                let x = self.op(a);
                let ct = self.ty(*t);
                self.set(dest, &format!("({ct}){x}"));
            }
            Rvalue::Aggregate(k, os) => {
                let vals: Vec<String> = os.iter().map(|o| self.op(o)).collect();
                if os.iter().all(|o| apart(dest, o)) {
                    if let Some(parts) = self.parts(dt, k, &vals) {
                        let d = self.place(dest);
                        for (f, v) in parts {
                            self.line(format!("{d}{f} = {v};"));
                        }
                        return;
                    }
                }
                let e = self.aggregate(dt, k, &vals);
                self.set(dest, &e);
            }
            Rvalue::Discriminant(p) => {
                let t = self.place_ty(p);
                let e = self.place(p);
                let x = match self.zty(t) {
                    Ty::Opt(a) => self.is_some(*a, &e),
                    Ty::Res(..) => format!("{e}.zm_failed"),
                    Ty::Adt(id) if m.is_bare(*id) => self.variant_of(*id, &e),
                    _ => format!("{e}.zm_tag"),
                };
                self.set(dest, &x);
            }
            Rvalue::Len(p) => {
                let t = self.place_ty(p);
                let e = match self.zty(t) {
                    Ty::Array(_, n) => format!("{n}"),
                    Ty::List(a) => {
                        // No more values than this fit in memory.
                        let most = i64::MAX as u64 / m.layout(*a).0.max(1);
                        format!("zx_count({}.zm_count, {most})", self.place(p))
                    }
                    _ => format!("zx_len({}.len)", self.place(p)),
                };
                self.set(dest, &e);
            }
            Rvalue::BoxNew(b, o) => {
                let t = self.op_ty(o);
                let (b, x) = (self.op(b), self.op(o));
                let d = self.place(dest);
                let tmp = self.tmp();
                let ct = self.ty(t);
                let (size, _) = self.g.m.layout(t);
                let size = size.max(1);
                self.line(format!(
                    "_Static_assert(sizeof({ct}) <= {size}, \"block\");"
                ));
                self.line(format!("{ct} *{tmp} = ({ct} *)(void *){b};"));
                self.line(format!("*{tmp} = {x};"));
                self.line(format!("{d} = {tmp};"));
            }
            Rvalue::SharedNew(b, o) => {
                let t = self.op_ty(o);
                let (b, x) = (self.op(b), self.op(o));
                let d = self.place(dest);
                let tmp = self.tmp();
                let ct = self.ty(dt);
                let (size, _) = self.g.m.shared_block(t);
                self.line(format!("{ct}{tmp} = ({ct})(void *){b};"));
                self.line(format!(
                    "_Static_assert(sizeof(*{tmp}) <= {size}, \"block\");"
                ));
                self.line(format!("{tmp}->zm_strong = 1;"));
                self.line(format!("{tmp}->zm_weak = 1;"));
                self.line(format!("{tmp}->zm_val = {x};"));
                self.line(format!("{d} = {tmp};"));
            }
            Rvalue::MakeDyn(o, v) => {
                self.u.vtables.push(*v);
                let x = self.op(o);
                let vn = &self.g.n.vtables[v.ix()];
                let e = format!("(zx_dyn){{.data = {x}, .vt = &{vn}}}");
                self.set(dest, &e);
            }
            Rvalue::DynIs(p, v) => {
                self.u.vtables.push(*v);
                let p = self.place(p);
                let vn = &self.g.n.vtables[v.ix()];
                let e = format!("{p}.vt == &{vn}");
                self.set(dest, &e);
            }
            Rvalue::DynData(p, _) => {
                let p = self.place(p);
                let e = format!("{p}.data");
                self.set(dest, &e);
            }
            Rvalue::MakeFn(code, env, own) => {
                let (c, e) = (self.op(code), self.op(env));
                let own = match crate::env_ends(self.g.m, self.f, r) {
                    Some((free, mv)) => {
                        self.u.funcs.push(free);
                        self.u.funcs.extend(mv);
                        let ends = self.g.ends(free, mv, "NULL");
                        let tmp = self.tmp();
                        self.line(format!("static const zx_vt {tmp} = {ends};"));
                        format!("&{tmp}")
                    }
                    None if *own => {
                        self.g
                            .err("internal: no glue for the environment of a closure");
                        return;
                    }
                    None => "NULL".into(),
                };
                let e = format!("(zx_fn){{.code = {c}, .env = {e}, .own = {own}}}");
                self.set(dest, &e);
            }
        }
    }

    /// Whether an optional `a?` has a value.
    pub fn is_some(&self, a: TyId, e: &str) -> String {
        match niche(self.g.m, a) {
            Some(n) => format!("{e}{n} != NULL"),
            None => format!("{e}.zm_some"),
        }
    }

    /// `some(x)` of the optional type `t`, or `none` without `x`.
    pub fn opt(&self, t: TyId, x: Option<&str>) -> String {
        let Ty::Opt(a) = *self.zty(t) else {
            return "0".into();
        };
        let ct = self.ty(t);
        match (niche(self.g.m, a), x) {
            (Some(_), Some(x)) => x.to_string(),
            (Some(""), None) => "NULL".into(),
            (None, Some(x)) => format!("({ct}){{.zm_val = {x}, .zm_some = true}}"),
            (_, None) => format!("({ct}){{}}"),
        }
    }

    /// What each member of a literal gets, to write them one by one. gcc builds a whole
    /// literal in memory, with zeros for what it doesn't name, and reads it back in
    /// different pieces than it wrote.
    fn parts(&mut self, t: TyId, k: &AggKind, vals: &[String]) -> Option<Vec<(String, String)>> {
        let m: &'a Module = self.g.m;
        let fields = |pre: &str, fs: &[FieldDef]| -> Vec<(String, String)> {
            fs.iter()
                .zip(vals)
                .enumerate()
                .map(|(i, (f, v))| (format!("{pre}.{}", field_name(f, i)), v.clone()))
                .collect()
        };
        let out = match k {
            AggKind::Tuple => vals
                .iter()
                .enumerate()
                .map(|(i, v)| (format!(".zm_f{i}"), v.clone()))
                .collect(),
            AggKind::Adt(id, v) => match &m.adts[id.ix()].kind {
                AdtKind::Record(fs) => fields("", fs),
                AdtKind::Choice(_) if m.is_bare(*id) => return None,
                AdtKind::Choice(vs) => {
                    let v = v.unwrap_or(0);
                    let mut out = vec![(".zm_tag".to_string(), v.to_string())];
                    out.extend(fields(&format!(".zm_u.zm_v{v}"), &vs[v as usize].fields));
                    out
                }
            },
            AggKind::Opt => match self.zty(t) {
                Ty::Opt(a) if niche(m, *a).is_none() => {
                    let mut out: Vec<_> =
                        vals.iter().map(|v| (".zm_val".into(), v.clone())).collect();
                    out.push((".zm_some".into(), (!vals.is_empty()).to_string()));
                    out
                }
                _ => return None,
            },
            AggKind::Res(err) => {
                let mut out = Vec::new();
                if let Some(v) = vals.first() {
                    out.push((
                        format!(".zm_u.{}", if *err { "zm_err" } else { "zm_ok" }),
                        v.clone(),
                    ));
                }
                out.push((".zm_failed".into(), err.to_string()));
                out
            }
            AggKind::Range => ["zm_lo", "zm_hi", "zm_incl"]
                .iter()
                .zip(vals)
                .map(|(f, v)| (format!(".{f}"), v.clone()))
                .collect(),
            AggKind::Array | AggKind::Coll => return None,
        };
        // Nothing to write, so use the literal.
        Some(out).filter(|o: &Vec<_>| !o.is_empty())
    }

    fn aggregate(&mut self, t: TyId, k: &AggKind, vals: &[String]) -> String {
        let m: &'a Module = self.g.m;
        let ct = self.ty(t);
        let fields = |fs: &[FieldDef]| {
            fs.iter()
                .zip(vals)
                .enumerate()
                .map(|(i, (f, v))| format!(".{} = {v}", field_name(f, i)))
                .collect::<Vec<_>>()
                .join(", ")
        };
        match k {
            AggKind::Tuple => {
                let fs: Vec<String> = vals
                    .iter()
                    .enumerate()
                    .map(|(i, v)| format!(".zm_f{i} = {v}"))
                    .collect();
                format!("({ct}){{{}}}", fs.join(", "))
            }
            AggKind::Adt(id, v) => match (&m.adts[id.ix()].kind, v) {
                (AdtKind::Record(fs), _) => format!("({ct}){{{}}}", fields(fs)),
                (AdtKind::Choice(vs), Some(v)) if m.is_bare(*id) => match m.tag_int(*id) {
                    (k, true) => int_const(vs[*v as usize].value, k),
                    _ => v.to_string(),
                },
                (AdtKind::Choice(vs), v) => {
                    let v = v.unwrap_or(0);
                    let fs = &vs[v as usize].fields;
                    if fs.is_empty() {
                        format!("({ct}){{.zm_tag = {v}}}")
                    } else {
                        format!(
                            "({ct}){{.zm_tag = {v}, .zm_u.zm_v{v} = {{{}}}}}",
                            fields(fs)
                        )
                    }
                }
            },
            AggKind::Opt => self.opt(t, vals.first().map(String::as_str)),
            AggKind::Res(err) => {
                let n = if *err { "zm_err" } else { "zm_ok" };
                let v = vals.first().map_or("ZX_VOID", String::as_str);
                format!("({ct}){{.zm_u.{n} = {v}, .zm_failed = {err}}}")
            }
            AggKind::Range => format!(
                "({ct}){{.zm_lo = {}, .zm_hi = {}, .zm_incl = {}}}",
                vals[0], vals[1], vals[2]
            ),
            AggKind::Array => format!("({ct}){{.zm_a = {{{}}}}}", vals.join(", ")),
            AggKind::Coll => match m.colls.get(&t) {
                Some(fs) => format!("({ct}){{{}}}", fields(fs)),
                None => "0".into(),
            },
        }
    }

    fn bin(&mut self, op: BinOp, t: TyId, x: &str, y: &str) -> String {
        let ct = self.ty(t);
        let c = match op {
            BinOp::Add => "+",
            BinOp::Sub => "-",
            BinOp::Mul => "*",
            BinOp::Div => "/",
            BinOp::Rem => {
                return match self.zty(t) {
                    Ty::F32 => format!("fmodf({x}, {y})"),
                    Ty::F64 => format!("fmod({x}, {y})"),
                    _ => format!("({ct})({x} % {y})"),
                }
            }
            BinOp::BitAnd => "&",
            BinOp::BitOr => "|",
            BinOp::BitXor => "^",
            BinOp::Shl => "<<",
            BinOp::Shr => {
                return match self.zty(t) {
                    Ty::Int(k) => format!("zx_shr_{}({x}, {y})", int_s(*k)),
                    _ => format!("({x} >> {y})"),
                }
            }
            BinOp::Eq => "==",
            BinOp::Ne => "!=",
            BinOp::Lt => "<",
            BinOp::Le => "<=",
            BinOp::Gt => ">",
            BinOp::Ge => ">=",
        };
        if op.is_cmp() {
            return format!("{x} {c} {y}");
        }
        match self.zty(t) {
            // Narrow types are computed as `int` and truncated.
            Ty::Int(k) if k.bits() < 32 => format!("({ct})({x} {c} {y})"),
            _ => format!("{x} {c} {y}"),
        }
    }

    // ------------------------------------------------------------ control

    /// Jumps, unless the target is next anyway.
    fn goto(&mut self, b: BlockId, next: Option<BlockId>) {
        if next != Some(b) {
            let j = self.jump(b);
            self.line(j);
        }
    }

    fn jump(&mut self, b: BlockId) -> String {
        self.jumps.insert(b.0);
        format!("goto zj_{};", b.0)
    }

    /// Where the clean-up starts if `t` panics, for a `t` that can.
    fn pos_of(&self, t: &Terminator) -> Option<u32> {
        match t {
            Terminator::Return => Some(0),
            Terminator::Call { .. } | Terminator::Drop { .. } | Terminator::Panic { .. }
                if self.g.m.can_panic(self.f, t) =>
            {
                Some(unwind_of(t).map_or(0, |b| b.0))
            }
            _ => None,
        }
    }

    /// `zf.z_pos` at the start of each block, where it's known.
    fn positions(&self) -> Vec<Option<u32>> {
        let blocks = &self.f.blocks;
        // `None`: nothing has reached the block yet.
        let mut at: Vec<Option<Option<u32>>> = vec![None; blocks.len()];
        at[0] = Some(Some(0));
        let mut work = vec![0usize];
        while let Some(b) = work.pop() {
            let t = &blocks[b].term;
            let here = at[b].flatten();
            let after = match (self.pos_of(t), t) {
                (None, _) => here,
                // Only set if the value is there.
                (n, Terminator::Drop { flag: Some(_), .. }) if n != here => None,
                (n, _) => n,
            };
            for s in t.successors() {
                let s = s.ix();
                let new = match at[s] {
                    None => after,
                    Some(old) if old == after => old,
                    Some(_) => None,
                };
                if !blocks[s].cleanup && at[s] != Some(new) {
                    at[s] = Some(new);
                    work.push(s);
                }
            }
        }
        at.into_iter().map(Option::flatten).collect()
    }

    /// Records where the clean-up starts if what follows panics.
    fn pos(&mut self, t: &Terminator) {
        if !self.has_frame || self.cleaning {
            return;
        }
        if let Some(b) = self.pos_of(t).filter(|b| self.pos_now != Some(*b)) {
            self.line(format!("zf.z_pos = {b};"));
            self.pos_now = Some(b);
        }
    }

    fn terminator(&mut self, b: usize, t: &Terminator, next: Option<BlockId>) {
        match t {
            Terminator::Goto(b) => self.goto(*b, next),
            Terminator::Branch(c, a, b) => {
                let e = self.op(c);
                let hint = self.hint(*a, *b, &e);
                if next == Some(*a) {
                    let j = self.jump(*b);
                    self.line(format!("if (!{hint}) {j}"));
                } else {
                    let j = self.jump(*a);
                    self.line(format!("if ({hint}) {j}"));
                    self.goto(*b, next);
                }
            }
            Terminator::Switch(v, cases, other) => {
                let e = self.op(v);
                let t = self.op_ty(v);
                if let Some((ok, err)) = self.failure(b, v, cases, *other) {
                    let j = self.jump(err);
                    self.line(format!("if (ZX_UNLIKELY({e})) {j}"));
                    self.goto(ok, next);
                    return;
                }
                let k = match self.zty(t) {
                    Ty::Int(k) => *k,
                    _ => IntK::I64,
                };
                self.line(format!("switch ({e}) {{"));
                for (n, b) in cases {
                    let n = int_const(*n, k);
                    let j = self.jump(*b);
                    self.line(format!("case {n}: {j}"));
                }
                let j = self.jump(*other);
                self.line(format!("default: {j}"));
                self.line("}");
            }
            Terminator::Call {
                callee,
                args,
                dest,
                target,
                ..
            } => {
                self.pos(t);
                self.call(callee, args, dest);
                match target {
                    Some(b) => self.goto(*b, next),
                    None => self.line("zx_unreachable();"),
                }
            }
            Terminator::Drop {
                place,
                flag,
                target,
                ..
            } => {
                if let Some(l) = flag {
                    let n = self.local(*l);
                    self.line(format!("if ({n}) {{"));
                    self.line(format!("{n} = false;"));
                }
                self.pos(t);
                let ty = self.place_ty(place);
                let e = self.place(place);
                let a = self.addr(place);
                if place.proj.is_empty() && !self.g.debug && self.g.ends_as_copy(ty) {
                    // Drop a copy: the variable's own address isn't passed on, so the C compiler
                    // can keep it in registers.
                    let t = self.ty(ty);
                    self.line(format!("{{ {t} z_t = {e};"));
                    self.drop_value(ty, "z_t", "&z_t");
                    self.line("}");
                } else {
                    self.drop_value(ty, &e, &a);
                }
                if flag.is_some() {
                    self.line("}");
                }
                self.goto(*target, next);
            }
            Terminator::Return => {
                self.pos(t);
                if self.is_void(self.f.ret_ty()) {
                    self.line("return;");
                } else {
                    let r = self.local(LocalId(0));
                    self.line(format!("return {r};"));
                }
            }
            Terminator::Panic { msg, loc, .. } => {
                self.pos(t);
                let l = c_string(loc.as_bytes());
                // Pass constants without a struct around them: the C compiler then still sees a
                // function with such calls as small, and inlines it.
                match msg {
                    Operand::Const(Const::Str(s), _) if s == "integer overflow" => {
                        self.line(format!("zx_panic_overflow({l});"));
                    }
                    Operand::Const(Const::Str(s), _) if !s.contains('\0') => {
                        let m = c_string(s.as_bytes());
                        self.line(format!("zx_panic_at({m}, {l});"));
                    }
                    _ => {
                        let m = self.op(msg);
                        self.line(format!("zx_panic({m}, {l});"));
                    }
                }
            }
            Terminator::Resume => self.line("return;"),
            // Not a promise to the C compiler: should the check of a `match` ever miss a
            // value, the program reports it and ends here.
            Terminator::Unreachable => self.line("zx_unreachable();"),
        }
    }

    /// Both targets of a test whether a `T!` failed. Failure is the unlikely one: after
    /// a few tests without that hint, gcc treats what follows as cold code.
    fn failure(
        &mut self,
        b: usize,
        v: &Operand,
        cases: &[(i128, BlockId)],
        other: BlockId,
    ) -> Option<(BlockId, BlockId)> {
        let (Operand::Copy(p) | Operand::Move(p)) = v else {
            return None;
        };
        let l = p.as_local()?;
        let last = self.f.blocks[b].stmts.iter().rev().find_map(|s| match s {
            Stmt::Assign(d, r) if d.root == Root::Local(l) => Some(r),
            _ => None,
        });
        match last {
            Some(Rvalue::Discriminant(p)) => {
                let t = self.place_ty(p);
                if !matches!(self.zty(t), Ty::Res(..)) {
                    return None;
                }
            }
            _ => return None,
        }
        match cases {
            [(0, ok), (1, err)] => Some((*ok, *err)),
            [(1, err), (0, ok)] => Some((*ok, *err)),
            [(0, ok)] => Some((*ok, other)),
            [(1, err)] => Some((other, *err)),
            _ => None,
        }
    }

    /// A branch to a block that panics is unlikely.
    fn hint(&self, a: BlockId, b: BlockId, e: &str) -> String {
        let cold = |x: BlockId| match &self.f.blocks[x.ix()].term {
            Terminator::Panic { .. } => true,
            Terminator::Call {
                callee: Callee::Intrinsic(n, _),
                ..
            } => n.starts_with("panic."),
            _ => false,
        };
        match (cold(a), cold(b)) {
            (true, false) => format!("ZX_UNLIKELY({e})"),
            (false, true) => format!("ZX_LIKELY({e})"),
            _ => format!("({e})"),
        }
    }

    fn call(&mut self, callee: &Callee, args: &[Operand], dest: &Place) {
        let dt = self.place_ty(dest);
        let e = match callee {
            Callee::Intrinsic(name, tys) => {
                self.intrinsic(name, tys, args, dest);
                return;
            }
            Callee::Func(f) => {
                self.u.funcs.push(*f);
                let xs: Vec<String> = args
                    .iter()
                    .enumerate()
                    .map(|(i, o)| match (self.g.in_words(*f, i + 1), self.op(o)) {
                        (false, x) => x,
                        (true, x) if matches!(o, Operand::Const(..)) => {
                            let t = self.tmp();
                            self.line(format!("zx_str {t} = {x};"));
                            format!("ZX_GIVE({t})")
                        }
                        (true, x) => format!("ZX_GIVE({x})"),
                    })
                    .collect();
                format!("{}({})", self.g.n.funcs[f.ix()], xs.join(", "))
            }
            Callee::C(c) if self.g.tasks && self.g.m.foreign(*c) => {
                self.u.cfuncs.push(*c);
                let f = self.g.n.cfuncs[c.ix()].clone();
                self.on_thread_stack(&f, &f, "", args, dt)
            }
            Callee::CValue if self.g.tasks => {
                let mut ps = Vec::new();
                for o in &args[1..] {
                    let t = self.op_ty(o);
                    ps.push(self.ty(t));
                }
                if ps.is_empty() {
                    ps.push("void".into());
                }
                let r = if self.is_void(dt) {
                    "void".into()
                } else {
                    self.ty(dt)
                };
                let f = format!("(({r} (*)({}))z->f)", ps.join(", "));
                let at = self.op(&args[0]);
                self.on_thread_stack("value", &f, &at, &args[1..], dt)
            }
            Callee::C(c) => {
                self.u.cfuncs.push(*c);
                let xs: Vec<String> = args.iter().map(|o| self.op(o)).collect();
                format!("{}({})", self.g.n.cfuncs[c.ix()], xs.join(", "))
            }
            Callee::CValue => {
                let xs: Vec<String> = args.iter().map(|o| self.op(o)).collect();
                let mut ps = Vec::new();
                for o in &args[1..] {
                    let t = self.op_ty(o);
                    self.u.tys.push(t);
                    ps.push(self.ty(t));
                }
                if ps.is_empty() {
                    ps.push("void".into());
                }
                let r = if self.is_void(dt) {
                    "void".into()
                } else {
                    self.ty(dt)
                };
                format!(
                    "(({r} (*)({})){})({})",
                    ps.join(", "),
                    xs[0],
                    xs[1..].join(", ")
                )
            }
            Callee::Known(f) => {
                self.u.funcs.push(*f);
                let xs: Vec<String> = args.iter().map(|o| self.op(o)).collect();
                let env = self.g.m.func(*f).locals[1].ty;
                let env = self.ty(env);
                let mut all = vec![format!("({env})({})->env", xs[0])];
                all.extend(xs[1..].iter().cloned());
                format!("{}({})", self.g.n.funcs[f.ix()], all.join(", "))
            }
            Callee::Value => {
                let xs: Vec<String> = args.iter().map(|o| self.op(o)).collect();
                let mut ps = vec!["void *".to_string()];
                for o in &args[1..] {
                    let t = self.op_ty(o);
                    ps.push(self.ty(t));
                    self.u.tys.push(t);
                }
                let r = if self.is_void(dt) {
                    "void".into()
                } else {
                    self.ty(dt)
                };
                let fv = self.tmp();
                self.line(format!("zx_fn *{fv} = {};", xs[0]));
                let mut all = vec![format!("{fv}->env")];
                all.extend(xs[1..].iter().cloned());
                format!(
                    "(({r} (*)({})){fv}->code)({})",
                    ps.join(", "),
                    all.join(", ")
                )
            }
            Callee::Virtual(i, k) => {
                self.u.ifaces.push(*i);
                let xs: Vec<String> = args.iter().map(|o| self.op(o)).collect();
                let dv = self.tmp();
                let t = self.op_ty(&args[0]);
                match self.zty(t) {
                    // Passed by value, and the method drops its data.
                    Ty::Dyn(_) => {
                        let v = self.tmp();
                        self.line(format!("zx_dyn {v} = {}, *{dv} = &{v};", xs[0]));
                    }
                    _ => self.line(format!("zx_dyn *{dv} = {};", xs[0])),
                }
                let mut all = vec![format!("{dv}->data")];
                all.extend(xs[1..].iter().cloned());
                let st = &self.g.n.ifaces[i.ix()];
                format!(
                    "((const struct {st} *){dv}->vt)->zm_m{k}({})",
                    all.join(", ")
                )
            }
        };
        if self.is_void(dt) {
            self.line(format!("{e};"));
        } else {
            self.set(dest, &e);
        }
    }

    /// A call to the program's own C code. A task runs it on its thread's stack, as the
    /// task's own may be too small. The arguments are passed in a struct. `f` is what
    /// to call; `at` is the function if it's a value.
    fn on_thread_stack(
        &mut self,
        name: &str,
        f: &str,
        at: &str,
        args: &[Operand],
        dt: TyId,
    ) -> String {
        let mut fields = String::new();
        let mut what = name.to_string();
        let mut vals = Vec::new();
        if !at.is_empty() {
            fields.push_str("void *f; ");
            vals.push(format!("(void *){at}"));
        }
        for (i, o) in args.iter().enumerate() {
            let t = self.op_ty(o);
            self.u.tys.push(t);
            let c = self.ty(t);
            let _ = write!(fields, "{c} a{i}; ");
            let _ = write!(what, " {c}");
            vals.push(self.op(o));
        }
        let void = self.is_void(dt);
        let ret = if void { "void".into() } else { self.ty(dt) };
        let _ = write!(what, " {ret}");
        // The result comes last, since `vals` only has the others.
        let _ = write!(fields, "{} r;", if void { "char" } else { &ret });
        let mut id = String::from("zc_");
        for b in what.bytes() {
            match b {
                b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => id.push(b as char),
                _ => {
                    let _ = write!(id, "_{b:02x}");
                }
            }
        }
        if !self.u.helpers.contains_key(&id) {
            let xs: Vec<String> = (0..args.len()).map(|i| format!("z->a{i}")).collect();
            let call = format!("{f}({});", xs.join(", "));
            let call = if void { call } else { format!("z->r = {call}") };
            let text = format!(
                "struct {id} {{ {fields} }};\nstatic void {id}(void *p) {{\n    struct {id} *z = p;\n    {call}\n}}\n"
            );
            self.u.helpers.insert(id.clone(), text);
        }
        let z = self.tmp();
        vals.push("".into());
        self.line(format!("struct {id} {z};"));
        let names = (!at.is_empty())
            .then(|| "f".to_string())
            .into_iter()
            .chain((0..args.len()).map(|i| format!("a{i}")));
        for (n, v) in names.zip(&vals) {
            self.line(format!("{z}.{n} = {v};"));
        }
        self.line(format!("zx_task_on_thread({id}, &{z});"));
        if void {
            "(void)0".into()
        } else {
            format!("{z}.r")
        }
    }

    // ------------------------------------------------------------ drop and retain

    /// Drops the value at `e`, whose address is `a`.
    pub fn drop_value(&mut self, t: TyId, e: &str, a: &str) {
        let m: &'a Module = self.g.m;
        match self.zty(t) {
            Ty::Str | Ty::Bytes => self.line(format!("zx_str_drop({e});")),
            Ty::Box(x) => match m.glue.get(&(*x, GlueKind::Free)) {
                Some(f) => {
                    self.u.funcs.push(*f);
                    self.line(format!("{}({e});", self.g.n.funcs[f.ix()]));
                }
                None => {
                    let n = m.ty_name(t);
                    self.g.err(format!("internal: no glue that frees a `{n}`"));
                }
            },
            Ty::Dyn(_) => {
                self.line(format!("zx_dyn_drop({e});"));
            }
            Ty::Fn(..) => {
                self.line(format!("zx_fn_drop({e});"));
            }
            _ => match m.glue.get(&(t, GlueKind::Drop)) {
                Some(f) => {
                    self.u.funcs.push(*f);
                    self.line(format!("{}({a});", self.g.n.funcs[f.ix()]));
                }
                None if !m.needs_drop(t) => {}
                None => {
                    let n = m.ty_name(t);
                    self.g.err(format!("internal: no drop glue for `{n}`"));
                }
            },
        }
    }

    /// The index of the variant that `e` holds, for a choice without fields. One with
    /// `@repr` is stored as the variant's number instead.
    fn variant_of(&mut self, a: AdtId, e: &str) -> String {
        let m: &'a Module = self.g.m;
        let (k, true) = m.tag_int(a) else {
            return e.to_string();
        };
        let AdtKind::Choice(vs) = &m.adts[a.ix()].kind else {
            return e.to_string();
        };
        if vs.iter().enumerate().all(|(i, v)| v.value == i as i128) {
            return e.to_string();
        }
        let name = format!("zn_{}_{}", a.0, crate::types::int_s(k));
        if !self.u.helpers.contains_key(&name) {
            let mut s = format!(
                "static int64_t {name}({} z_v) {{\n    switch (z_v) {{\n",
                crate::types::int_c(k)
            );
            for (i, v) in vs.iter().enumerate() {
                let _ = writeln!(s, "    case {}: return {i};", int_const(v.value, k));
            }
            s.push_str("    default: return -1;\n    }\n}\n\n");
            self.u.helpers.insert(name.clone(), s);
        }
        format!("{name}({e})")
    }

    /// The value with its refcounts incremented.
    pub fn retain(&mut self, t: TyId, e: &str) -> String {
        match self.zty(t) {
            Ty::Str | Ty::Bytes => format!("zx_str_retain({e})"),
            _ if !self.g.m.needs_drop(t) => e.to_string(),
            _ => {
                let f = self.retainer(t);
                format!("{f}({e})")
            }
        }
    }

    /// A C function that increments the refcounts inside a value.
    fn retainer(&mut self, t: TyId) -> String {
        let m: &'a Module = self.g.m;
        let ct = self.ty(t);
        let name = format!("zx_retain_{:016x}", crate::fnv(&self.g.n.keys[t.ix()]));
        if self.u.helpers.contains_key(&name) {
            return name;
        }
        self.u.helpers.insert(name.clone(), String::new());
        self.u.tys.push(t);
        let saved = std::mem::take(&mut self.out);
        let _ = writeln!(self.out, "static {ct} {name}({ct} z_v) {{");
        let each = |c: &mut Self, t: TyId, e: String| {
            if c.g.m.needs_drop(t) {
                let r = c.retain(t, &e);
                c.line(format!("{e} = {r};"));
            }
        };
        match self.zty(t) {
            Ty::Shared(_) => {
                self.line("zx_count_add(&z_v->zm_strong);");
            }
            Ty::Weak(_) => {
                self.line("zx_count_add(&z_v->zm_weak);");
            }
            Ty::Tuple(ts) => {
                for (i, x) in ts.iter().enumerate() {
                    each(self, *x, format!("z_v.zm_f{i}"));
                }
            }
            Ty::Opt(a) => {
                let c = self.is_some(*a, "z_v");
                self.line(format!("if ({c}) {{"));
                let e = if niche(m, *a).is_some() {
                    "z_v"
                } else {
                    "z_v.zm_val"
                };
                each(self, *a, e.into());
                self.line("}");
            }
            Ty::Res(a, b) => {
                self.line("if (z_v.zm_failed) {");
                each(self, *b, "z_v.zm_u.zm_err".into());
                self.line("} else {");
                each(self, *a, "z_v.zm_u.zm_ok".into());
                self.line("}");
            }
            Ty::Range(a) => {
                each(self, *a, "z_v.zm_lo".into());
                each(self, *a, "z_v.zm_hi".into());
            }
            Ty::Array(a, n) => {
                self.line(format!("for (int64_t z_i = 0; z_i < {n}; z_i++) {{"));
                each(self, *a, "z_v.zm_a[z_i]".into());
                self.line("}");
            }
            Ty::Adt(id) => match &m.adts[id.ix()].kind {
                AdtKind::Record(fs) => {
                    for (i, f) in fs.iter().enumerate() {
                        each(self, f.ty, format!("z_v.{}", field_name(f, i)));
                    }
                }
                AdtKind::Choice(vs) => {
                    self.line("switch (z_v.zm_tag) {");
                    for (k, v) in vs.iter().enumerate() {
                        self.line(format!("case {k}:"));
                        for (i, f) in v.fields.iter().enumerate() {
                            each(self, f.ty, format!("z_v.zm_u.zm_v{k}.{}", field_name(f, i)));
                        }
                        self.line("break;");
                    }
                    self.line("}");
                }
            },
            _ => {
                let n = m.ty_name(t);
                self.g.err(format!("unsupported: copying `{n}`"));
            }
        }
        self.line("return z_v;");
        self.out.push_str("}\n\n");
        let text = std::mem::replace(&mut self.out, saved);
        self.u.helpers.insert(name.clone(), text);
        name
    }
}

// ------------------------------------------------------------ constants

/// A constant as the value of a global.
pub fn data_const(c: &Const) -> String {
    match c {
        Const::Bool(b) => b.to_string(),
        Const::Char(c) => format!("{}u", *c as u32),
        Const::Int(v, k) => int_const(*v, *k),
        Const::Float(v, is32) => float_const(*v, *is32),
        Const::Duration(v) | Const::Size(v) => int_const(i128::from(*v), IntK::I64),
        Const::Str(s) => {
            let (n, s) = (s.len(), c_string(s.as_bytes()));
            format!("{{(const uint8_t *){s}, {n}, NULL}}")
        }
        _ => "{0}".into(),
    }
}

pub fn int_const(v: i128, k: IntK) -> String {
    match (k.signed(), k.bits()) {
        (true, 64) => {
            if v == i128::from(i64::MIN) {
                "INT64_MIN".into()
            } else if v < 0 {
                format!("(-INT64_C({}))", -v)
            } else {
                format!("INT64_C({v})")
            }
        }
        (false, 64) => format!("UINT64_C({v})"),
        (true, 32) => {
            if v == i128::from(i32::MIN) {
                "INT32_MIN".into()
            } else {
                format!("({v})")
            }
        }
        (false, 32) => format!("{v}u"),
        _ => format!("(({})({v}))", crate::types::int_c(k)),
    }
}

fn float_const(v: f64, is32: bool) -> String {
    if v.is_nan() {
        "NAN".into()
    } else if v.is_infinite() {
        if v > 0.0 { "INFINITY" } else { "(-INFINITY)" }.into()
    } else if is32 {
        format!("({:e}f)", v as f32)
    } else {
        format!("({v:e})")
    }
}

/// The bytes as a C string literal.
pub fn c_string(b: &[u8]) -> String {
    let mut s = String::from("\"");
    for &c in b {
        match c {
            b'"' => s.push_str("\\\""),
            b'\\' => s.push_str("\\\\"),
            b'\n' => s.push_str("\\n"),
            // `?` could start a trigraph.
            b' '..=b'~' if c != b'?' => s.push(c as char),
            _ => {
                let _ = write!(s, "\\{c:03o}");
            }
        }
    }
    s.push('"');
    s
}

fn str_const(b: &[u8]) -> String {
    format!("ZX_STR({}, {})", c_string(b), b.len())
}
