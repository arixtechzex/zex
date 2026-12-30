//! A tree-walking interpreter over the checked program. It reads the tables the
//! checker filled in and never re-derives them.

mod builtins;
mod drop;
mod eval;
mod fmt;
mod libfns;
mod map;
mod seq;
mod value;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::time::Instant;

use zex_check::program::{DefKind, Shape};
use zex_check::types::{DefId, Ty, TyId};
use zex_check::Program;
use zex_own::OwnFacts;
use zex_syntax::ast::{Expr, ItemKind, Member, NodeId, TypeBody};
use zex_syntax::span::Span;

use value::{Slot, Value};

/// The ways to leave an expression without producing a value.
pub(crate) enum Flow {
    Break(Option<String>),
    Continue(Option<String>),
    Return(Value),
    Panic(String, Span),
    /// Leaves a sequence or lending function from inside its `yield`, because the
    /// consumer either stopped (`None`) or left with a flow of its own (spec §18). Only
    /// the [`Interp::drive_gen`] with the same `target` catches it.
    Escape(u64, Option<Box<Flow>>),
}

pub(crate) type R<T> = Result<T, Flow>;

/// Stack the interpreter can use before it reports a Zex `stack overflow` panic.
const STACK_LIMIT: usize = 200 << 20;

pub(crate) struct Interp<'p> {
    pub p: &'p Program,
    /// Default values of parameters and fields, by node id.
    pub defaults: HashMap<NodeId, &'p Expr>,
    /// Closure literals evaluated so far, by expression id.
    pub closures: HashMap<NodeId, &'p Expr>,
    pub consts: HashMap<DefId, Value>,
    pub const_busy: HashSet<DefId>,
    /// The body block about to run, if its last value is unused.
    pub unused_tail: Option<*const zex_syntax::ast::Block>,
    /// The place of each `static`. Created on first use and never
    /// destroyed (spec §25.2).
    pub statics: HashMap<DefId, Slot>,
    /// Local bindings of each active call.
    pub frames: Vec<HashMap<NodeId, Slot>>,
    /// `fix b = mut place` borrows of a field or element: the place, and the slot of
    /// `b`. While `b` is in scope, it's written back after every statement.
    pub mut_borrows: Vec<(eval::Place, Slot)>,
    pub out: Vec<u8>,
    pub args: Vec<String>,
    /// Location the next panic will report.
    pub span: Span,
    pub stack_base: usize,
    pub simple_error: Option<DefId>,
    /// Results of the ownership check: owners and moves.
    pub facts: &'p OwnFacts,
    /// Types that implement `Drop`. If there are none, nobody can observe when values
    /// are destroyed, and we never do it explicitly.
    pub drop_types: HashSet<DefId>,
    pub drops_on: bool,
    /// Set if the call that's starting goes through a function value or an interface. A
    /// violated `where` on a parameter is then reported at the parameter.
    pub indirect: bool,
    /// The panic that's currently unwinding. A second one ends the program (spec §17).
    pub unwinding: Option<(String, Span)>,
    /// Whether a panic ends the program, in which case its message is printed right away,
    /// before any clean-up code runs. Tests catch panics and print them themselves.
    panics_end: bool,
    /// Number of `std.test.expect_panic` calls in progress. Panics are silent meanwhile.
    pub catching: u32,
    /// Values created by the statements that are currently running (spec §16.1). When a
    /// statement ends, it destroys the ones above its own mark.
    pub temps: RefCell<Vec<Value>>,
    /// Running sequence and lending functions, innermost last (spec §18).
    pub gens: Vec<seq::GenCx<'p>>,
    pub next_gen: u64,
    /// Values lent by running lending calls (spec §18.1), by call depth and
    /// call expression id.
    pub lent: HashMap<(usize, NodeId), Slot>,
    /// Parts of a holder that were evaluated before its lending calls started, by call
    /// depth and expression id. The holder takes each of them once.
    pub pre: HashMap<(usize, NodeId), Value>,
    /// The `a` of `a?.m(x)` once we know it's present, while lending calls in `x` are
    /// lending. By call depth and the id of `a?.m`.
    pub safe_recv: HashMap<(usize, NodeId), eval::SafeRecv>,
    /// Holders whose lending calls are lending right now, so the holder itself can just run.
    pub active: HashSet<(usize, NodeId)>,
    /// The expressions mentioned in `facts.lend_holders`.
    pub holder_exprs: HashMap<NodeId, &'p Expr>,
    /// `std.hash.Hasher`, if the program has it.
    pub hasher: Option<DefId>,
    /// `text.shown` from `alloc.text`, used for the interpreter's own messages.
    pub shown_fn: Option<DefId>,
    /// `alloc.block.OutOfMemory`, the error of `try_reserve`.
    pub out_of_memory: Option<DefId>,
    /// Library functions we implement here instead of running their bodies.
    pub lib_fns: HashMap<DefId, libfns::LibFn>,
    /// For such a call, the checker's type of the receiver, or of the result if there's
    /// no receiver. A native list of that type is what we compute sizes for.
    pub lib_ty: Option<TyId>,
    pub hash_seed: Option<std::hash::RandomState>,
    /// Constants created inside functions, by id.
    pub local_consts: HashMap<NodeId, &'p Expr>,
    /// Where each used-up sequence was first walked, by cell address. Used by the
    /// internal `sequence already used` check (spec §18.2).
    pub seq_used_at: HashMap<usize, Span>,
}

fn stack_addr() -> usize {
    let x = 0u8;
    std::hint::black_box(&x) as *const u8 as usize
}

impl<'p> Interp<'p> {
    fn new(p: &'p Program, facts: &'p OwnFacts, args: Vec<String>) -> Interp<'p> {
        let mut defaults = HashMap::new();
        let add_fn = |f: &'p zex_syntax::ast::FnDecl, d: &mut HashMap<NodeId, &'p Expr>| {
            for prm in &f.params {
                if let Some(e) = &prm.default {
                    d.insert(prm.id, e);
                }
            }
        };
        for m in &p.modules {
            for it in &m.ast.items {
                match &it.kind {
                    ItemKind::Fn(f) => add_fn(f, &mut defaults),
                    ItemKind::Interface(i) => {
                        for f in &i.methods {
                            add_fn(f, &mut defaults);
                        }
                    }
                    ItemKind::Type(t) => {
                        if let TypeBody::Members(ms) = &t.body {
                            for mem in ms {
                                match mem {
                                    Member::Field(f) => {
                                        if let Some(e) = &f.default {
                                            defaults.insert(f.id, e);
                                        }
                                    }
                                    Member::Variant(v) => {
                                        for f in v.fields.iter().flatten() {
                                            if let Some(e) = &f.default {
                                                defaults.insert(f.id, e);
                                            }
                                        }
                                    }
                                    Member::Method(f) => add_fn(f, &mut defaults),
                                }
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let simple_error = p
            .defs
            .iter()
            .position(|d| {
                d.name == "SimpleError"
                    && matches!(d.kind, DefKind::Type { .. })
                    && p.modules[d.module].is_prelude
            })
            .map(|i| DefId(i as u32));
        let drop_types: HashSet<DefId> = p
            .type_info
            .iter()
            .filter(|(_, ti)| ti.impls.contains(&p.wk.drop))
            .map(|(d, _)| *d)
            .collect();
        let drops_on = !drop_types.is_empty();
        let mut want = HashSet::new();
        for (h, steps) in &facts.lend_holders {
            want.insert(*h);
            for st in steps {
                want.insert(st.call);
                want.extend(st.pre.iter().copied());
            }
        }
        want.extend(facts.early.values().flatten().copied());
        want.extend(facts.early_safe.values().flatten().copied());
        let holder_exprs = if want.is_empty() {
            HashMap::new()
        } else {
            zex_own::exprs_by_id(p, &want)
        };
        let mut it = Interp {
            p,
            defaults,
            closures: HashMap::new(),
            consts: HashMap::new(),
            const_busy: HashSet::new(),
            unused_tail: None,
            statics: HashMap::new(),
            frames: vec![HashMap::new()],
            mut_borrows: Vec::new(),
            out: Vec::new(),
            args,
            span: Span::default(),
            stack_base: stack_addr(),
            simple_error,
            facts,
            drop_types,
            drops_on,
            indirect: false,
            unwinding: None,
            panics_end: false,
            catching: 0,
            temps: RefCell::new(Vec::new()),
            gens: Vec::new(),
            next_gen: 0,
            lent: HashMap::new(),
            pre: HashMap::new(),
            safe_recv: HashMap::new(),
            active: HashSet::new(),
            holder_exprs,
            seq_used_at: HashMap::new(),
            hasher: None,
            shown_fn: None,
            out_of_memory: None,
            lib_fns: HashMap::new(),
            lib_ty: None,
            hash_seed: None,
            local_consts: HashMap::new(),
        };
        it.find_lib_fns();
        it
    }

    // ---- output

    pub fn write_out(&mut self, s: &str) {
        self.out.extend_from_slice(s.as_bytes());
        if self.out.len() > 1 << 16 {
            self.flush();
        }
    }

    pub fn flush(&mut self) {
        let mut so = std::io::stdout();
        let _ = so.write_all(&self.out);
        let _ = so.flush();
        self.out.clear();
    }

    pub fn write_err(&mut self, s: &str) {
        self.flush();
        let mut se = std::io::stderr();
        let _ = se.write_all(s.as_bytes());
        let _ = se.flush();
    }

    // ---- helpers

    pub fn panic<T>(&mut self, msg: impl Into<String>) -> R<T> {
        let (msg, span) = (msg.into(), self.span);
        let text = format!("{msg}\n  at {}\n", self.p.location(span));
        if let Some((m1, s1)) = self.unwinding.take() {
            if !self.panics_end {
                let l1 = self.p.location(s1);
                self.write_err(&format!("panic: {m1}\n  at {l1}\n"));
            }
            self.write_err(&format!(
                "panic while unwinding: {text}abort: a second panic during clean-up\n"
            ));
            std::process::exit(101)
        }
        if self.panics_end && self.catching == 0 {
            self.write_err(&format!("panic: {text}"));
        }
        self.unwinding = Some((msg.clone(), span));
        Err(Flow::Panic(msg, span))
    }

    pub fn check_stack(&mut self) -> R<()> {
        let here = stack_addr();
        if self.stack_base.abs_diff(here) > STACK_LIMIT {
            return self.panic("stack overflow");
        }
        self.check_memory()
    }

    /// The memory used by `zex` is counted. Near the limit the program panics, like a
    /// native one that runs out of memory, and unwinding frees what it holds. During
    /// unwinding only the hard limit applies (`zex_guard::mem`), because a second panic
    /// would end the program.
    pub fn check_memory(&mut self) -> R<()> {
        if zex_guard::mem::over() && self.unwinding.is_none() {
            return self.panic("out of memory");
        }
        Ok(())
    }

    /// Whether `n` more values fit under the memory limit. A native program panics if
    /// it asks for a block that's too large. We have to do the same, and before the
    /// interpreter tries to allocate it.
    pub fn fits_memory(n: i128, each: usize) -> bool {
        n.saturating_mul(each as i128) <= zex_syntax::limits::memory_room() as i128
    }

    /// Lower bound on the native size of a `t` in the generated C (see `size_of` in
    /// `zex_check`'s `sizes.rs`). `env` has the type parameters of the records it's
    /// in. Anything the interpreter doesn't know, such as a parameter of the
    /// running generic function, counts as one byte. So we may find room where a
    /// native list wouldn't.
    pub fn native_bytes(&self, t: TyId, env: &HashMap<NodeId, TyId>, depth: u32) -> u128 {
        use zex_check::types::CV;
        if depth > zex_syntax::limits::TYPE_DEPTH as u32 {
            return 0;
        }
        let at = |x: TyId| self.native_bytes(x, env, depth + 1);
        match self.ty(t) {
            Ty::Error | Ty::Void | Ty::Never | Ty::Val(_) | Ty::Poly(_) | Ty::Lend(..) => 0,
            Ty::Param(q) => match env.get(q) {
                Some(&x) => self.native_bytes(x, &HashMap::new(), depth + 1),
                None => 1,
            },
            Ty::SelfTy => 1,
            Ty::Bool => 1,
            Ty::Char | Ty::F32 => 4,
            Ty::Int(k) => u128::from(k.bits() / 8),
            Ty::F64 | Ty::Duration | Ty::Size => 8,
            Ty::Str
            | Ty::Bytes
            | Ty::Fn(..)
            | Ty::Iface(..)
            | Ty::CFn(..)
            | Ty::List(_)
            | Ty::Set(_)
            | Ty::Seq(..)
            | Ty::Shared(_)
            | Ty::Weak(_)
            | Ty::Raw(_)
            | Ty::Map(..) => 8,
            Ty::Opt(a) | Ty::Cell(a) => at(*a),
            Ty::Range(a) => at(*a).saturating_mul(2),
            Ty::Res(a, b) => at(*a).max(at(*b)),
            Ty::Tuple(ts) => ts.iter().fold(0u128, |n, &x| n.saturating_add(at(x))),
            Ty::Array(a, n) => {
                let len = match self.ty(*n) {
                    Ty::Val(CV::Int(v)) => u128::try_from(*v).unwrap_or(0),
                    _ => 0,
                };
                at(*a).saturating_mul(len)
            }
            Ty::Adt(d, args) => {
                let Some(ti) = self.p.type_info.get(d) else {
                    return 0;
                };
                // The arguments, in terms of the type they're written in.
                let args: Vec<TyId> = args
                    .iter()
                    .map(|&a| match self.ty(a) {
                        Ty::Param(q) => env.get(q).copied().unwrap_or(a),
                        _ => a,
                    })
                    .collect();
                let inner: HashMap<NodeId, TyId> = ti.generics.iter().copied().zip(args).collect();
                let sum = |fs: &[zex_check::program::FieldInfo]| {
                    (fs.iter()).fold(0u128, |n, f| {
                        n.saturating_add(self.native_bytes(f.ty, &inner, depth + 1))
                    })
                };
                match &ti.shape {
                    Shape::Record(fs) => sum(fs),
                    Shape::Choice(vs) => (vs.iter())
                        .map(|v| sum(v.fields.as_deref().unwrap_or(&[])))
                        .max()
                        .unwrap_or(0),
                    Shape::Refined(b) => self.native_bytes(*b, &inner, depth + 1),
                    Shape::Opaque | Shape::Pending => 0,
                }
            }
        }
    }

    /// Lower bound on the element size of the list that the running library call works
    /// on or returns (`lib_ty`).
    pub fn elem_bytes(&mut self) -> u128 {
        let Some(t) = self.lib_ty.take() else {
            return 1;
        };
        match self.ty(self.base_ty(t)) {
            Ty::List(a) => self.native_bytes(*a, &HashMap::new(), 0),
            _ => 1,
        }
    }

    pub fn want_memory(&mut self, n: i128, each: usize) -> R<()> {
        match Self::fits_memory(n, each) {
            true => Ok(()),
            false => self.panic("out of memory"),
        }
    }

    pub fn ty(&self, t: TyId) -> &'p Ty {
        self.p.types.get(t)
    }

    /// Strips `?`, `!` and refinements from a type.
    pub fn base_ty(&self, mut t: TyId) -> TyId {
        for _ in 0..32 {
            match self.ty(t) {
                Ty::Opt(a) | Ty::Res(a, _) => t = *a,
                Ty::Adt(d, _) => match self.p.type_info.get(d).map(|ti| &ti.shape) {
                    Some(Shape::Refined(b)) => t = *b,
                    _ => return t,
                },
                _ => return t,
            }
        }
        t
    }

    pub fn expr_base_ty(&self, e: &Expr) -> Option<&'p Ty> {
        self.p.expr_ty.get(&e.id).map(|&t| self.ty(self.base_ty(t)))
    }

    pub fn is_copy(&self, d: DefId) -> bool {
        self.p.type_info.get(&d).is_some_and(|ti| ti.is_copy)
    }

    pub fn fresh(&self, v: Value) -> Value {
        value::fresh(v, &|d| self.is_copy(d))
    }

    /// Finds a user method with a body by the type of a value.
    pub fn user_method(&self, ty: DefId, name: &str) -> Option<DefId> {
        let m = *self.p.type_info.get(&ty)?.methods.get(name)?;
        match self.p.def(m).kind {
            DefKind::Method { .. } | DefKind::IfaceMethod { .. } => {
                self.p.fn_decl(m).body.as_ref().map(|_| m)
            }
            _ => None,
        }
    }

    pub fn lookup(&self, id: NodeId) -> Option<Slot> {
        self.frames.last().and_then(|f| f.get(&id).cloned())
    }

    pub fn bind(&mut self, id: NodeId, v: Value) {
        if let Some(f) = self.frames.last_mut() {
            f.insert(id, value::slot(v));
        }
    }

    /// Text of an error value (`e.message()`).
    pub fn error_message(&mut self, e: &Value) -> R<String> {
        let v = self.call_method_by_name(e.clone(), "message", Vec::new())?;
        Ok(v.as_str().to_string())
    }

    /// A `SimpleError`, as created by `error(msg)`.
    pub fn simple_error(&self, msg: &str) -> Value {
        match self.simple_error {
            Some(d) => Value::Adt(std::rc::Rc::new(std::cell::RefCell::new(value::AdtObj {
                ty: d,
                variant: None,
                fields: vec![Value::str(msg)],
                of: None,
            }))),
            None => Value::str(msg),
        }
    }

    pub fn fail_simple(&self, msg: &str) -> Value {
        Value::Fail(std::rc::Rc::new(self.simple_error(msg)))
    }

    fn report(&mut self, f: Flow) -> u8 {
        match f {
            // Its message has been printed already.
            Flow::Panic(..) => 101,
            _ => 0,
        }
    }
}

/// Runs `main` and returns the exit code of the process.
pub fn run_main(p: &Program, facts: &OwnFacts, args: Vec<String>) -> u8 {
    let Some(main) = p.main else {
        eprintln!("error: no `main` function");
        return 2;
    };
    // From here on, exceeding the memory limit is a panic (exit 101).
    zex_guard::mem::running(true);
    let mut it = Interp::new(p, facts, args);
    it.panics_end = true;
    let r = it.call_user(main, None, Vec::new());
    let code = match r {
        Ok(Value::Fail(e)) => match it.error_message(&e) {
            Ok(m) => {
                it.write_err(&format!("error: {m}\n"));
                1
            }
            Err(f) => it.report(f),
        },
        Ok(_) => 0,
        Err(f) => it.report(f),
    };
    it.flush();
    code
}

/// Runs the `test` blocks (spec §36) listed in `which`.
pub fn run_tests(p: &Program, facts: &OwnFacts, which: &[usize]) -> u8 {
    zex_guard::mem::running(true);
    let mut it = Interp::new(p, facts, Vec::new());
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    for &i in which {
        let t = &p.tests[i];
        let m = &p.modules[t.module];
        if let Some(reason) = &t.skip {
            it.write_out(&format!("skip  {} :: {} ({reason})\n", m.name, t.name));
            skipped += 1;
            continue;
        }
        let ItemKind::Test(decl) = &p.item(t.module, t.item).kind else {
            continue;
        };
        let start = Instant::now();
        it.frames = vec![HashMap::new()];
        it.unwinding = None;
        let r = match it.eval_block(&decl.body) {
            Ok(v) | Err(Flow::Return(v)) => Ok(v),
            Err(f) => Err(f),
        };
        let failure: Option<(String, Span)> = match r {
            Ok(Value::Fail(e)) => match it.error_message(&e) {
                Ok(msg) => Some((msg, decl.name_span)),
                Err(Flow::Panic(m, s)) => Some((m, s)),
                Err(_) => Some(("error".into(), decl.name_span)),
            },
            Ok(_) => None,
            Err(Flow::Panic(m, s)) => Some((m, s)),
            Err(_) => None,
        };
        match failure {
            None => {
                let ms = start.elapsed().as_millis();
                it.write_out(&format!("ok    {} :: {} ({ms}ms)\n", m.name, t.name));
                passed += 1;
            }
            Some((msg, span)) => {
                let loc = p.location(span);
                it.write_out(&format!(
                    "FAIL  {} :: {}\n      {msg}\n      at {loc}\n",
                    m.name, t.name
                ));
                failed += 1;
            }
        }
    }
    it.write_out(&format!(
        "{passed} passed, {failed} failed, {skipped} skipped\n"
    ));
    it.flush();
    if failed > 0 {
        1
    } else {
        0
    }
}
