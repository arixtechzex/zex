//! Finds the calls that may pause the running task (spec §25.2).
//!
//! After a pause, a task may continue on another thread. If a borrow of a
//! `@thread_local static` is still alive at that point, it refers to the variable
//! of the thread that the task left. So while there's such a borrow, `borrow.rs`
//! asks us about every call and every drop (E0752). This only happens in programs
//! that start tasks and have such a variable.
//!
//! Anything that isn't known to run without a pause counts as pausing. A function pauses
//! if anything in it does, including its cleanup. The call graph covers the whole program:
//!
//! - A C function: those of the runtime in [`RESTS`] pause, the others don't. If it can call
//!   into the program (it's passed a function, belongs to the web view, or was declared by the
//!   program itself), it may do whatever any function does that C can call.
//! - A function value: anything made with this type anywhere (`MakeFn`; a value never changes
//!   its type). If the value is a parameter, the function `asks` for it and each call says what
//!   it passes. That way, a loop over a generator only pauses if its own body does. Function
//!   values passed to a function value or to an interface method count as run by that
//!   call.
//! - An interface method: the method in every vtable of the interface.
//! - Dropping a value: its glue. For a function value, the glue of all environments of its
//!   type, and for an interface value that of all its vtables.
//! - Memory: the allocator of the runtime never pauses (see below). An allocator of the program
//!   is a method of `Allocator`, which `lib/` calls like any other.
//!
//! **Where a task can move to another thread.** Stacks are only switched in `change` in
//! `runtime/zex_task.c`. Three functions call it for a task that continues afterwards:
//! `in`, `park` and `zx_task_yield`. `in` is called by the other two and at the end of
//! a task. So a task that only computes stays on its thread until it parks or yields,
//! even if a spare thread takes over its worker. Everything that parks goes through
//! `zx_rest_here`. A test below compares this with the source of the runtime.
//!
//! **What looks like a pause but isn't:**
//!
//! - `zx_wait_lock` and `zx_wait_unlock`: a spinlock held for a few instructions. So the lock
//!   of an allocator (`lib/alloc/block.zex`) doesn't pause, and neither does `malloc`.
//!   `zx_wait_unlock` calls `zx_shake`, which only yields with `ZEX_RT_CHAOS`, a switch for
//!   testing the runtime. `zx_wait_unlock_in`, for a lock inside another one, doesn't yield
//!   even then.
//! - `zx_task_start`, `zx_thread_start`: the new task or thread runs elsewhere.
//! - `task.point`, `task.resume`: they unwind the stack, or do nothing.
//! - `zx_env_lock`, `zx_thread_sleep`, `print`: these block the thread along with its task.

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};

use crate::ir::*;
use crate::pay;

/// The runtime functions that may pause the task that calls them, and why.
pub(crate) const RESTS: [(&str, &str); 37] = [
    // Lets other tasks run first.
    ("zx_task_yield", YIELDS),
    // Used by `Mutex`, `RwLock`, `Semaphore` and `Condition` to wait.
    ("zx_wait_sleep", WAITS),
    // Channels and `select`.
    ("zx_chan_send", WAITS),
    ("zx_chan_recv", WAITS),
    ("zx_chan_select", WAITS),
    // The end of a task, a thread or a group.
    ("zx_job_wait", WAITS),
    ("zx_job_group_wait", WAITS),
    ("zx_job_group_stop", WAITS),
    ("zx_job_group_end", WAITS),
    // Sockets: until they're ready, and after many operations in a row (`io_turn`).
    ("zx_io_connect", IS_READY),
    ("zx_io_accept", IS_READY),
    ("zx_io_read", IS_READY),
    ("zx_io_write", IS_READY),
    // Host names are looked up on another thread, and a server at a path sleeps
    // until it gets its turn.
    ("zx_io_listen", ELSEWHERE),
    ("zx_io_resolve", ELSEWHERE),
    // Files and standard input: on another thread, or for a pipe until it's ready.
    ("zx_open", ELSEWHERE),
    ("zx_read", ELSEWHERE),
    ("zx_write", ELSEWHERE),
    ("zx_read_stdin", IS_READY),
    ("zx_read_line", IS_READY),
    ("zx_os_open", ELSEWHERE),
    ("zx_os_sync", ELSEWHERE),
    ("zx_os_info", ELSEWHERE),
    ("zx_os_real", ELSEWHERE),
    ("zx_os_make_dir", ELSEWHERE),
    ("zx_os_remove", ELSEWHERE),
    ("zx_os_remove_all", ELSEWHERE),
    ("zx_os_rename", ELSEWHERE),
    ("zx_os_dir_open", ELSEWHERE),
    ("zx_os_dir_next", ELSEWHERE),
    // These retry in a loop and sleep in between.
    ("zx_os_lock", SLEEPS),
    ("zx_os_wait", SLEEPS),
    // Processes.
    ("zx_os_spawn", ELSEWHERE),
    ("zx_os_ready", IS_READY),
    ("zx_os_write_pipe", IS_READY),
    // Not called by `lib/`, but a program can declare them.
    ("zx_sleep", SLEEPS),
    ("zx_wait_blocking", ELSEWHERE),
];

const YIELDS: &str = "lets other tasks run";
const WAITS: &str = "waits for another task";
const IS_READY: &str = "waits until a file or a connection is ready";
const ELSEWHERE: &str = "waits for an operation on another thread";
const SLEEPS: &str = "sleeps";
const UNKNOWN: &str = "calls code that is not known";

/// Something that a call runs, directly or indirectly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Node {
    Func(FuncId),
    /// The same function, but called by C or when a value is dropped, so nobody says
    /// what's in the parameters that it asks for.
    Alone(FuncId),
    /// Any value of this function type.
    Any(TyId),
    /// Dropping a value of this function type.
    End(TyId),
    /// Moving such a value to the memory of another allocator (`value.move`).
    Move(TyId),
    /// What `lib/` exports to the runtime for allocating and freeing memory.
    Memory,
    /// Everything in the program and in `lib/` that C can call.
    FromC,
    /// The actual reason for a pause.
    Rest(&'static str),
}

/// What we know about a function value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Is {
    Code(FuncId),
    Param(u32),
    Unknown,
}

pub(crate) struct Pauses {
    graph: Graph,
    /// For each node that may pause, the node it runs that causes it.
    via: HashMap<Node, Node>,
    /// For each function asked about so far, which of its blocks may pause at the end.
    known: RefCell<HashMap<FuncId, Vec<bool>>>,
}

#[derive(Default)]
struct Graph {
    /// The functions that values of each type were made from.
    made: HashMap<TyId, Vec<FuncId>>,
    /// Types that have a value whose code is unknown.
    unknown: HashSet<TyId>,
    /// The drop glue of the environments owned by values of each type, `None` if unknown.
    ends: HashMap<TyId, Vec<Option<FuncId>>>,
    /// The glue that moves these environments to the memory of another allocator.
    moves: HashMap<TyId, Vec<FuncId>>,
    /// For each function, the parameters with function values that it runs, or passes
    /// to a function that runs them.
    asks: Vec<BTreeSet<u32>>,
}

/// How each local of a function gets its value, if there's only one way.
struct Defs<'f>(HashMap<LocalId, Option<&'f Rvalue>>);

impl<'f> Defs<'f> {
    fn of(f: &'f Func) -> Self {
        pay(f.weight());
        let mut d: HashMap<LocalId, Option<&'f Rvalue>> = HashMap::new();
        let mut see = |p: &Place, r: Option<&'f Rvalue>| {
            if let Root::Local(l) = p.root {
                let first = l.ix() > f.params && !d.contains_key(&l) && p.proj.is_empty();
                d.insert(l, r.filter(|_| first));
            }
        };
        for b in &f.blocks {
            for s in &b.stmts {
                match s {
                    Stmt::Assign(p, r) => {
                        see(p, Some(r));
                        // Something else may be stored there through the pointer.
                        if let Rvalue::Ref(q, true) = r {
                            see(q, None);
                        }
                    }
                    // These say who drops the value, not what it is.
                    Stmt::Init(_) | Stmt::Forget(_) | Stmt::Line(..) | Stmt::Tidy(_) => {}
                }
            }
            if let Terminator::Call { dest, .. } = &b.term {
                see(dest, None);
            }
        }
        Defs(d)
    }

    /// Resolves the function value `o`, or the one it points to.
    fn is(&self, m: &Module, f: &Func, o: &Operand) -> Is {
        let (Operand::Copy(p) | Operand::Move(p)) = o else {
            return Is::Unknown;
        };
        let mut p = p;
        // Each step leads to an earlier local, except for values that are passed around in a loop.
        for _ in 0..100 {
            pay(1);
            let Root::Local(l) = p.root else {
                return Is::Unknown;
            };
            if p.proj.iter().any(|x| *x != Proj::Deref) {
                return Is::Unknown;
            }
            p = match self.0.get(&l) {
                None if l.ix() >= 1 && l.ix() <= f.params => {
                    // Behind a `&mut` there may be a different value by now.
                    return match m.ty(f.locals[l.ix()].ty) {
                        Ty::Ptr(_, true) => Is::Unknown,
                        _ => Is::Param(l.0),
                    };
                }
                Some(Some(Rvalue::Use(Operand::Copy(q) | Operand::Move(q)))) => q,
                Some(Some(Rvalue::Ref(q, false))) => q,
                Some(Some(Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..))) => {
                    return Is::Code(*g)
                }
                _ => return Is::Unknown,
            };
        }
        Is::Unknown
    }
}

/// The function type of a value or of what a pointer leads to.
fn fn_ty(m: &Module, f: &Func, o: &Operand) -> Option<TyId> {
    let mut t = match o {
        Operand::Copy(p) | Operand::Move(p) => m.place_ty(f, p).ok()?,
        Operand::Const(_, t) => *t,
    };
    while let Ty::Ptr(x, _) = m.ty(t) {
        t = *x;
    }
    matches!(m.ty(t), Ty::Fn(..) | Ty::Seq(..)).then_some(t)
}

/// The function values that the call runs, or passes to code that we only know by
/// its type. Such code may run them, and doesn't tell us which ones it asks for.
fn runs<'t>(m: &Module, f: &Func, t: &'t Terminator) -> Vec<&'t Operand> {
    let Terminator::Call { callee, args, .. } = t else {
        return Vec::new();
    };
    let code = |o: &&Operand| fn_ty(m, f, o).is_some();
    match callee {
        // The first argument is what's called, whatever its type is.
        Callee::Value => {
            let rest = args.iter().skip(1).filter(code);
            args.first().into_iter().chain(rest).collect()
        }
        Callee::Virtual(..) => args.iter().filter(code).collect(),
        // `time.timeout` and the catch of a test call the function they're passed.
        Callee::Intrinsic(n, _) if n == "task.limited" || n == "test.catch" => {
            args.last().into_iter().collect()
        }
        _ => Vec::new(),
    }
}

impl Graph {
    fn new(m: &Module) -> Self {
        let mut g = Graph {
            asks: vec![BTreeSet::new(); m.funcs.len()],
            ..Graph::default()
        };
        // Calls that pass on a parameter: (callee, its parameter) -> (caller, its parameter).
        let mut hands: HashMap<(FuncId, u32), Vec<(FuncId, u32)>> = HashMap::new();
        let mut todo = Vec::new();
        for (i, f) in m.funcs.iter().enumerate() {
            m.at(i);
            let id = FuncId(i as u32);
            for s in f.blocks.iter().flat_map(|b| &b.stmts) {
                let Stmt::Assign(p, Rvalue::MakeFn(code, env, own)) = s else {
                    continue;
                };
                let Ok(t) = m.place_ty(f, p) else { continue };
                match code {
                    Operand::Const(Const::Func(c), _) => g.made.entry(t).or_default().push(*c),
                    _ => {
                        g.unknown.insert(t);
                    }
                }
                if *own {
                    let env = match env {
                        Operand::Copy(p) | Operand::Move(p) => m.place_ty(f, p).ok(),
                        Operand::Const(_, t) => Some(*t),
                    };
                    let end = env.and_then(|t| m.drop_glue(t));
                    g.ends.entry(t).or_default().push(end);
                    if let Some(Ty::Box(x)) = env.map(|t| m.ty(t)) {
                        let mv = m.glue.get(&(*x, GlueKind::Move));
                        g.moves.entry(t).or_default().extend(mv);
                    }
                }
            }
            let defs = Defs::of(f);
            for b in &f.blocks {
                for o in runs(m, f, &b.term) {
                    if let Is::Param(l) = defs.is(m, f, o) {
                        todo.push((id, l));
                    }
                }
                let Terminator::Call { callee, args, .. } = &b.term else {
                    continue;
                };
                let (Callee::Func(to) | Callee::Known(to)) = callee else {
                    continue;
                };
                for (k, o) in args.iter().enumerate() {
                    if let Is::Param(l) = defs.is(m, f, o) {
                        hands.entry((*to, k as u32 + 1)).or_default().push((id, l));
                    }
                }
            }
        }
        while let Some((f, l)) = todo.pop() {
            pay(1);
            if g.asks[f.ix()].insert(l) {
                todo.extend(hands.get(&(f, l)).into_iter().flatten());
            }
        }
        g
    }

    /// What the terminator runs. If `inside` is set, we're asking on behalf of `f` itself, and its
    /// callers say what its parameters are. Otherwise a parameter can be anything of its type.
    fn runs(&self, m: &Module, f: &Func, defs: &Defs, t: &Terminator, inside: bool) -> Vec<Node> {
        let mut out = Vec::new();
        let value = |o: &Operand, out: &mut Vec<Node>| match defs.is(m, f, o) {
            // A function that's called answers for the function values it's passed.
            Is::Code(g) => out.push(Node::Func(g)),
            Is::Param(_) if inside => {}
            _ => out.push(fn_ty(m, f, o).map_or(Node::Rest(UNKNOWN), Node::Any)),
        };
        for o in runs(m, f, t) {
            value(o, &mut out);
        }
        match t {
            Terminator::Call { callee, args, .. } => match callee {
                Callee::Func(g) | Callee::Known(g) => {
                    out.push(Node::Func(*g));
                    for l in &self.asks[g.ix()] {
                        match args.get(*l as usize - 1) {
                            Some(o) => value(o, &mut out),
                            None => out.push(Node::Rest(UNKNOWN)),
                        }
                    }
                }
                Callee::Value => {}
                Callee::C(c) => out.push(of_c(m, *c)),
                Callee::CValue => out.push(Node::FromC),
                Callee::Virtual(i, k) => {
                    for v in m.vtables.iter().filter(|v| v.iface == *i) {
                        pay(1);
                        let g = v.methods.get(*k as usize);
                        out.push(g.map_or(Node::Rest(UNKNOWN), |g| Node::Func(*g)));
                    }
                }
                Callee::Intrinsic(n, ts) => out.extend(intrinsic(m, n, ts)),
            },
            Terminator::Drop { place, .. } => {
                out.push(Node::Memory);
                let Ok(t) = m.place_ty(f, place) else {
                    out.push(Node::Rest(UNKNOWN));
                    return out;
                };
                match m.ty(t) {
                    Ty::Str | Ty::Bytes => {}
                    Ty::Fn(..) | Ty::Seq(..) => out.push(Node::End(t)),
                    Ty::Dyn(i) => {
                        let vs = m.vtables.iter().filter(|v| v.iface == *i);
                        out.extend(vs.map(|v| Node::Alone(v.free)));
                    }
                    _ => match m.drop_glue(t) {
                        Some(g) => out.push(Node::Alone(g)),
                        None if m.drop_runs_code(t) => out.push(Node::Rest(UNKNOWN)),
                        None => {}
                    },
                }
            }
            Terminator::Goto(_)
            | Terminator::Branch(..)
            | Terminator::Switch(..)
            | Terminator::Return
            | Terminator::Panic { .. }
            | Terminator::Resume
            | Terminator::Unreachable => {}
        }
        out
    }

    /// What a node runs.
    fn of(&self, m: &Module, n: Node) -> Vec<Node> {
        match n {
            Node::Rest(_) => Vec::new(),
            Node::Func(g) => {
                let f = m.func(g);
                m.at(g.ix());
                if f.blocks.is_empty() {
                    return vec![Node::Rest(UNKNOWN)];
                }
                let defs = Defs::of(f);
                let mut seen = HashSet::new();
                let all = f.blocks.iter();
                all.flat_map(|b| self.runs(m, f, &defs, &b.term, true))
                    .filter(|n| seen.insert(*n))
                    .collect()
            }
            Node::Alone(g) => {
                let f = m.func(g);
                let mut out = vec![Node::Func(g)];
                for l in &self.asks[g.ix()] {
                    let o = Operand::Copy(Place::local(LocalId(*l)));
                    out.push(fn_ty(m, f, &o).map_or(Node::Rest(UNKNOWN), Node::Any));
                }
                out
            }
            Node::Any(t) => match self.made.get(&t) {
                Some(gs) if !self.unknown.contains(&t) => {
                    gs.iter().map(|g| Node::Func(*g)).collect()
                }
                _ => vec![Node::Rest(UNKNOWN)],
            },
            Node::End(t) => {
                let ends = self.ends.get(&t).into_iter().flatten();
                let end = |g: &Option<FuncId>| g.map_or(Node::Rest(UNKNOWN), Node::Alone);
                ends.map(end).collect()
            }
            Node::Move(t) => {
                let moves = self.moves.get(&t).into_iter().flatten();
                moves.map(|g| Node::Alone(*g)).collect()
            }
            Node::Memory => {
                let cs = m.cfuncs.iter().filter(|c| c.lib && c.link.is_some());
                cs.filter_map(|c| c.body.map(Node::Alone)).collect()
            }
            Node::FromC => {
                let mut out = vec![Node::Memory];
                out.extend(m.cfuncs.iter().filter_map(|c| c.body.map(Node::Alone)));
                // C could also call these, using an address that it got from the program.
                let named = m.cfuncs.iter().filter(|c| !c.lib);
                out.extend(named.filter_map(|c| rests(&c.name)).map(Node::Rest));
                out
            }
        }
    }
}

fn rests(name: &str) -> Option<&'static str> {
    RESTS.iter().find(|r| r.0 == name).map(|r| r.1)
}

/// What a call of the C function `c` runs.
fn of_c(m: &Module, c: CFuncId) -> Node {
    let d = &m.cfuncs[c.ix()];
    if let Some(g) = d.body {
        return Node::Alone(g);
    }
    if let Some(why) = rests(&d.name) {
        return Node::Rest(why);
    }
    let gets_code = d.params.iter().any(|t| matches!(m.ty(*t), Ty::CFn(..)));
    match d.lib && !gets_code && !d.name.starts_with("zx_wv_") {
        true => Node::Memory,
        false => Node::FromC,
    }
}

/// What a runtime intrinsic runs, apart from the function values it's passed.
fn intrinsic(m: &Module, name: &str, ts: &[TyId]) -> Vec<Node> {
    let rest = match name {
        "time.sleep" => Some(SLEEPS),
        "task.blocking" => Some(ELSEWHERE),
        "task.limited" | "task.point" | "task.resume" | "task.group_panic" | "task.hold"
        | "task.free" | "test.catch" | "test.failed" | "time.now_ms" => None,
        _ if ["task.", "test.", "time."]
            .iter()
            .any(|g| name.starts_with(g)) =>
        {
            Some(UNKNOWN)
        }
        _ => None,
    };
    if let Some(why) = rest {
        return vec![Node::Rest(why)];
    }
    if no_panic(name) {
        return Vec::new();
    }
    let mut out = vec![Node::Memory];
    for t in ts {
        match m.ty(*t) {
            Ty::Dyn(i) if name == "value.move" => {
                let vs = m.vtables.iter().filter(|v| v.iface == *i);
                let mv = vs.filter_map(|v| m.glue.get(&(v.ty, GlueKind::Move)));
                out.extend(mv.map(|g| Node::Alone(*g)));
            }
            Ty::Fn(..) | Ty::Seq(..) if name == "value.move" => out.push(Node::Move(*t)),
            // We don't know of any other intrinsic that works on what's behind a vtable.
            Ty::Dyn(_) | Ty::Fn(..) | Ty::Seq(..) => out.push(Node::Rest(UNKNOWN)),
            _ => {
                let glue = m.glue.iter().filter(|g| g.0 .0 == *t);
                let mut glue: Vec<Node> = glue.map(|g| Node::Alone(*g.1)).collect();
                glue.sort_unstable();
                out.extend(glue);
            }
        }
    }
    out
}

impl Pauses {
    /// Returns `None` if pauses don't matter, because the program doesn't start any
    /// tasks or has no thread-local variables.
    pub(crate) fn of(m: &Module) -> Option<Self> {
        if !m.has_tasks() || !m.globals.iter().any(|g| g.per_thread) {
            return None;
        }
        let graph = Graph::new(m);
        // Find everything that's run by something, starting from all functions.
        let mut by: HashMap<Node, Vec<Node>> = HashMap::new();
        let mut seen = HashSet::new();
        let mut todo: Vec<Node> = (0..m.funcs.len() as u32)
            .map(|i| Node::Func(FuncId(i)))
            .collect();
        // A call site may need these even if no function leads to them.
        todo.extend(graph.made.keys().map(|t| Node::Any(*t)));
        // Maps aren't ordered, but the messages have to be the same every time.
        todo.sort_unstable();
        let mut ends = Vec::new();
        while let Some(n) = todo.pop() {
            if !seen.insert(n) {
                continue;
            }
            pay(1);
            if matches!(n, Node::Rest(_)) {
                ends.push(n);
            }
            for x in graph.of(m, n) {
                pay(1);
                by.entry(x).or_default().push(n);
                todo.push(x);
            }
        }
        // Breadth-first from the reasons, to keep the explanations short.
        let mut via = HashMap::new();
        let mut work: VecDeque<Node> = ends.into();
        while let Some(n) = work.pop_front() {
            for x in by.remove(&n).into_iter().flatten() {
                pay(1);
                if let Entry::Vacant(e) = via.entry(x) {
                    e.insert(n);
                    work.push_back(x);
                }
            }
        }
        Some(Pauses {
            graph,
            via,
            known: RefCell::default(),
        })
    }

    /// Whether the node `n` may pause.
    fn hit(&self, n: &Node) -> bool {
        match n {
            Node::Rest(_) => true,
            // The program never makes a value of this type.
            Node::Any(t) if !self.graph.made.contains_key(t) => true,
            _ => self.via.contains_key(n),
        }
    }

    /// Whether the call or drop at the end of block `b` may pause.
    pub(crate) fn may(&self, m: &Module, id: FuncId, b: usize) -> bool {
        let mut known = self.known.borrow_mut();
        let blocks = known.entry(id).or_insert_with(|| {
            let f = m.func(id);
            let defs = Defs::of(f);
            let runs = |b: &Block| self.graph.runs(m, f, &defs, &b.term, false);
            f.blocks
                .iter()
                .map(|b| runs(b).iter().any(|n| self.hit(n)))
                .collect()
        });
        blocks.get(b).copied().unwrap_or(true)
    }

    /// Explains why that call or drop may pause.
    pub(crate) fn why(&self, m: &Module, id: FuncId, b: usize) -> Option<Why> {
        let f = m.func(id);
        let t = &f.blocks.get(b)?.term;
        let runs = self.graph.runs(m, f, &Defs::of(f), t, false);
        let first = runs.into_iter().find(|n| self.hit(n))?;
        let mut steps = Vec::new();
        let mut n = first;
        let because = loop {
            if let Node::Rest(why) = n {
                break why;
            }
            let name = match n {
                Node::Func(g) => Some(m.func(g).name.clone()),
                _ => None,
            };
            if let Some(name) = name.filter(|x| steps.last() != Some(x)) {
                steps.push(name);
            }
            n = self.via.get(&n).copied().unwrap_or(Node::Rest(UNKNOWN));
        };
        let what = match t {
            Terminator::Drop { place, .. } => What::End(m.place_ty(f, place).ok()),
            Terminator::Call { callee, .. } => What::Words(match callee {
                Callee::Func(g) | Callee::Known(g) => format!("`{}`", m.func(*g).name),
                Callee::C(c) => format!("`{}`", m.cfuncs[c.ix()].name),
                Callee::Intrinsic(n, _) => format!("`{n}`"),
                Callee::Virtual(i, k) => {
                    let i = &m.ifaces[i.ix()];
                    let k = i.methods.get(*k as usize).map_or("?", |x| &x.name);
                    format!("`{}.{k}`", i.name)
                }
                Callee::Value | Callee::CValue => "the call of a function value".into(),
            }),
            _ => What::Words(String::new()),
        };
        Some(Why {
            what,
            steps,
            because,
        })
    }
}

/// The thing that may pause.
#[derive(Clone, Debug)]
pub(crate) enum What {
    /// A call, described in words.
    Words(String),
    /// Dropping a value of this type.
    End(Option<TyId>),
}

/// Why a call may pause.
#[derive(Clone, Debug)]
pub(crate) struct Why {
    pub what: What,
    /// The functions on the way to the pause, in call order.
    pub steps: Vec<String>,
    /// What the last of them does.
    pub because: &'static str,
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::RESTS;
    use crate::tidy::tests::{called_by_lib, runtime};

    /// `RESTS` has to list every runtime function that `lib/` calls and in which a task may
    /// move to another thread. If one is missing, E0752 isn't reported where it should be.
    #[test]
    fn every_function_that_pauses_is_known() {
        let defs = runtime(true);
        assert!(defs.len() > 300, "only {} functions found", defs.len());
        // The places that switch stacks, and the functions that may ask for it.
        let who = |w: &str| {
            let mut v: Vec<&str> = defs
                .iter()
                .filter(|(f, ws)| ws.contains(w) && *f != w)
                .map(|(f, _)| f.as_str())
                .collect();
            v.sort_unstable();
            v
        };
        assert_eq!(
            who("change"),
            ["in", "loop", "park", "zx_task_begin", "zx_task_yield"],
            "`change` in runtime/zex_task.c: does a task go on in another thread there?"
        );
        assert_eq!(who("zx_tasks.park"), ["zx_rest_here"]);
        // Without `zx_shake`, which only yields with `ZEX_RT_CHAOS`. `AWAY` is a macro for
        // `zx_away` in runtime/zex_os.c.
        let mut reach: HashSet<String> = ["zx_rest_here", "zx_task_yield", "zx_away", "AWAY"]
            .map(str::to_string)
            .into();
        reach.insert("zx_tasks.blocking".into());
        loop {
            let more: Vec<String> = defs
                .iter()
                .filter(|(f, ws)| !reach.contains(*f) && !ws.is_disjoint(&reach))
                .map(|(f, _)| f.clone())
                .collect();
            if more.is_empty() {
                break;
            }
            reach.extend(more);
        }
        let mut called = called_by_lib();
        // It only checks whether there's anything to wait with (`zx_wait_leaving`).
        called.remove("zx_thread_start");
        let mut found: Vec<&str> = called
            .iter()
            .filter(|f| reach.contains(*f))
            .map(String::as_str)
            .collect();
        // In `lib/`, these are `time.sleep` and `task.blocking`.
        found.extend(["zx_sleep", "zx_wait_blocking"]);
        found.sort_unstable();
        let mut known = RESTS.map(|r| r.0);
        known.sort_unstable();
        assert_eq!(found, known);
    }
}
