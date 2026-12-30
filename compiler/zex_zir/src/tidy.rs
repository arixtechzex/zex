//! Clean-up code always runs to completion (spec §17, §30.2): user-defined `drop`s
//! and the code of a `defer`. A task that's cancelled or past its deadline leaves
//! at the first suspension point after that. During unwinding the runtime takes
//! care of this. Here we do the same for blocks that end without a panic.
//!
//! Only needed where a task can be suspended, which we determine from the call
//! graph. Programs without tasks and time limits don't get any of this.

use std::collections::{HashMap, HashSet};

use crate::ir::*;
use crate::pay;

/// Runs before `elab`. Removes all `Stmt::Tidy`.
pub fn tidy(m: &mut Module) {
    let limits = m.limits();
    let rests = if limits { resting(m) } else { Vec::new() };
    let drops: HashSet<FuncId> = m.adts.iter().filter_map(|a| a.user_drop).collect();
    let word = m.intern(Ty::Int(IntK::Int));
    let void = m.intern(Ty::Void);
    let mut funcs = std::mem::take(&mut m.funcs);
    for (i, f) in funcs.iter_mut().enumerate() {
        m.at(i);
        pay(1 + f.blocks.len() / 8);
        if limits {
            let mut at = wanted(m, f, &rests);
            for b in 0..f.blocks.len() {
                let drop = matches!(&f.blocks[b].term,
                    Terminator::Call { callee: Callee::Func(g), .. }
                        if drops.contains(g) && rests[g.ix()]);
                if drop && !f.blocks[b].cleanup {
                    around(f, b, word, void);
                }
            }
            at.sort_by_key(|x| std::cmp::Reverse((x.0, x.1)));
            let mut kept = HashMap::new();
            for (b, s, n, begins) in at {
                let w = *kept.entry(n).or_insert_with(|| local(f, word));
                split(f, b, s, w, begins, void);
            }
        }
        for b in &mut f.blocks {
            b.stmts.retain(|s| !matches!(s, Stmt::Tidy(_)));
        }
    }
    m.funcs = funcs;
}

/// Marks of `defer`s that may suspend: block, statement, number, whether it begins.
fn wanted(m: &Module, f: &Func, rests: &[bool]) -> Vec<(usize, usize, usize, bool)> {
    let mut all = Vec::new();
    for b in 0..f.blocks.len() {
        for s in 0..f.blocks[b].stmts.len() {
            if f.blocks[b].stmts[s] != Stmt::Tidy(true) {
                continue;
            }
            let (mut ends, mut rest) = (Vec::new(), false);
            let mut seen = HashSet::from([b]);
            // Where to continue, and how many `defer`s deep we are there.
            let mut todo = vec![(b, s + 1, 1)];
            while let Some((b, from, mut depth)) = todo.pop() {
                pay(1 + f.blocks[b].stmts.len() / 8);
                for (i, s) in f.blocks[b].stmts.iter().enumerate().skip(from) {
                    if let Stmt::Tidy(begins) = s {
                        depth += if *begins { 1 } else { -1 };
                        if depth == 0 {
                            ends.push((b, i));
                            break;
                        }
                    }
                }
                if depth == 0 {
                    continue;
                }
                let t = &f.blocks[b].term;
                rest |= may_rest(m, f, t, rests);
                for x in t.successors() {
                    if !f.blocks[x.ix()].cleanup && seen.insert(x.ix()) {
                        todo.push((x.ix(), 0, depth));
                    }
                }
            }
            if rest {
                let n = all.len();
                all.push((b, s, n, true));
                all.extend(ends.into_iter().map(|(b, s)| (b, s, n, false)));
            }
        }
    }
    all
}

fn local(f: &mut Func, ty: TyId) -> LocalId {
    f.locals.push(LocalDecl {
        ty,
        kind: LocalKind::Plain,
        name: None,
    });
    LocalId(f.locals.len() as u32 - 1)
}

fn hold(w: LocalId, next: BlockId) -> Terminator {
    Terminator::Call {
        callee: Callee::Intrinsic("task.hold".into(), Vec::new()),
        args: Vec::new(),
        dest: Place::local(w),
        target: Some(next),
        unwind: None,
    }
}

fn free(f: &mut Func, w: LocalId, next: BlockId, void: TyId) -> Terminator {
    Terminator::Call {
        callee: Callee::Intrinsic("task.free".into(), Vec::new()),
        args: vec![Operand::Copy(Place::local(w))],
        dest: Place::local(local(f, void)),
        target: Some(next),
        unwind: None,
    }
}

fn block(f: &mut Func, stmts: Vec<Stmt>, term: Terminator, cleanup: bool) -> BlockId {
    f.blocks.push(Block {
        stmts,
        term,
        cleanup,
    });
    BlockId(f.blocks.len() as u32 - 1)
}

/// Puts the call at the end of block `b` between `task.hold` and `task.free`.
fn around(f: &mut Func, b: usize, word: TyId, void: TyId) {
    let w = local(f, word);
    let mut call = std::mem::replace(&mut f.blocks[b].term, Terminator::Unreachable);
    if let Terminator::Call {
        target: Some(to), ..
    } = &mut call
    {
        let t = free(f, w, *to, void);
        *to = block(f, Vec::new(), t, false);
    }
    let next = block(f, Vec::new(), call, false);
    f.blocks[b].term = hold(w, next);
}

/// Replaces the mark at statement `s` of block `b` by `task.hold` or `task.free`.
/// Any marks after it in the block have to be done already.
fn split(f: &mut Func, b: usize, s: usize, w: LocalId, begins: bool, void: TyId) {
    let tail = f.blocks[b].stmts.split_off(s);
    let term = std::mem::replace(&mut f.blocks[b].term, Terminator::Unreachable);
    let cleanup = f.blocks[b].cleanup;
    let next = block(f, tail, term, cleanup);
    f.blocks[b].term = if begins {
        hold(w, next)
    } else {
        free(f, w, next, void)
    };
}

/// For each function, whether a task may leave from inside it because it was
/// cancelled or is past its deadline. If unknown, assume so.
fn resting(m: &Module) -> Vec<bool> {
    let mut glue: HashMap<TyId, Vec<FuncId>> = HashMap::new();
    for ((t, _), g) in &m.glue {
        glue.entry(*t).or_default().push(*g);
    }
    let n = m.funcs.len();
    let mut callers: Vec<Vec<usize>> = vec![Vec::new(); n];
    let mut out = vec![false; n];
    for (i, f) in m.funcs.iter().enumerate() {
        m.at(i);
        pay(1 + f.blocks.len() / 2);
        for b in f.blocks.iter().filter(|b| !b.cleanup) {
            match callees(m, f, &b.term, &glue) {
                None => out[i] = true,
                Some(gs) => gs.iter().for_each(|g| callers[g.ix()].push(i)),
            }
        }
    }
    let mut todo: Vec<usize> = (0..n).filter(|&i| out[i]).collect();
    while let Some(i) = todo.pop() {
        for c in std::mem::take(&mut callers[i]) {
            if !out[c] {
                out[c] = true;
                todo.push(c);
            }
        }
    }
    out
}

fn may_rest(m: &Module, f: &Func, t: &Terminator, rests: &[bool]) -> bool {
    let mut glue: HashMap<TyId, Vec<FuncId>> = HashMap::new();
    if let Terminator::Call {
        callee: Callee::Intrinsic(_, ts),
        ..
    } = t
    {
        for ((x, _), g) in m.glue.iter().filter(|g| ts.contains(&g.0 .0)) {
            glue.entry(*x).or_default().push(*g);
        }
    }
    callees(m, f, t, &glue).is_none_or(|gs| gs.iter().any(|g| rests[g.ix()]))
}

/// The functions that the terminator may call. `None` if a task may leave there.
fn callees(
    m: &Module,
    f: &Func,
    t: &Terminator,
    glue: &HashMap<TyId, Vec<FuncId>>,
) -> Option<Vec<FuncId>> {
    let one = |c: bool| if c { None } else { Some(Vec::new()) };
    match t {
        Terminator::Call { callee, .. } => match callee {
            Callee::Func(g) | Callee::Known(g) => Some(vec![*g]),
            Callee::C(c) => one(m.leaves(*c)),
            // Tasks never leave through C frames.
            Callee::CValue => Some(Vec::new()),
            Callee::Intrinsic(n, ts) => {
                let waits = match n.as_str() {
                    "task.group_panic" | "task.hold" | "task.free" => false,
                    "time.sleep" | "test.catch" => true,
                    _ => n.starts_with("task."),
                };
                if waits {
                    return None;
                }
                let of = |t| glue.get(t).into_iter().flatten().copied();
                let code = |&t: &TyId| matches!(m.ty(t), Ty::Dyn(_) | Ty::Fn(..) | Ty::Seq(..));
                if ts.iter().any(code) && !no_panic(n) {
                    return None;
                }
                Some(ts.iter().flat_map(of).collect())
            }
            Callee::Value | Callee::Virtual(..) => None,
        },
        Terminator::Drop { place, .. } => {
            let t = m.place_ty(f, place).ok()?;
            match m.ty(t) {
                Ty::Str | Ty::Bytes => Some(Vec::new()),
                Ty::Dyn(_) | Ty::Fn(..) | Ty::Seq(..) => one(m.drop_runs_code(t)),
                _ => match m.drop_glue(t) {
                    Some(g) => Some(vec![g]),
                    None => one(m.drop_runs_code(t)),
                },
            }
        }
        _ => Some(Vec::new()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};

    fn files(dir: &Path, end: &str, out: &mut Vec<PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                files(&p, end, out);
            } else if p.extension().is_some_and(|x| x == end) {
                out.push(p);
            }
        }
    }

    fn words(s: &str) -> HashSet<String> {
        s.split(|c: char| !c.is_alphanumeric() && c != '_' && c != '.')
            .filter(|w| !w.is_empty())
            .map(str::to_string)
            .collect()
    }

    /// The words directly before an opening parenthesis.
    fn called(s: &str) -> impl Iterator<Item = String> + '_ {
        let ends = s.match_indices('(').map(|(i, _)| &s[..i]);
        let word = |c: char| c.is_alphanumeric() || c == '_' || c == '.';
        ends.filter_map(move |t| {
            let w = &t[t.trim_end_matches(word).len()..];
            (!w.is_empty()).then(|| w.to_string())
        })
    }

    fn without_comments(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some((a, b)) = rest.split_once("/*") {
            out.push_str(a);
            rest = b.split_once("*/").unwrap().1;
        }
        out + rest
    }

    /// For each function of the runtime, the names in it. The runtime calls some functions
    /// through a variable set by another file (`zx_io.leave`), which then has the names from
    /// there. With `calls`, only includes the names of what's called, and those variables.
    pub(crate) fn runtime(calls: bool) -> HashMap<String, HashSet<String>> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut cs = Vec::new();
        files(&root.join("runtime"), "c", &mut cs);
        let mut defs: HashMap<String, HashSet<String>> = HashMap::new();
        for c in cs {
            let text = without_comments(&std::fs::read_to_string(c).unwrap());
            let (mut head, mut name) = (String::new(), None::<String>);
            let mut body = String::new();
            for l in text.lines() {
                if name.is_some() && l != "}" {
                    body.push_str(l);
                    body.push('\n');
                    continue;
                }
                if let Some(n) = name.take() {
                    let mut own = HashSet::new();
                    for s in std::mem::take(&mut body).split(';') {
                        let ws = words(s);
                        let fills = ws.contains("__atomic_store_n")
                            || ws.contains("__atomic_compare_exchange_n");
                        let place = |w: &&String| w.starts_with("zx_io.") || *w == "zx_sleeper";
                        match ws.iter().find(place).cloned() {
                            Some(p) if fills => defs.entry(p).or_default().extend(ws),
                            p if calls => own.extend(called(s).chain(p)),
                            _ => own.extend(ws),
                        }
                    }
                    defs.entry(n).or_default().extend(own);
                    continue;
                }
                // A function header starts in the first column and may span several lines.
                if !l.starts_with(' ') {
                    head.clear();
                }
                head.push_str(l);
                if l.ends_with('{') && head.contains('(') && !head.contains('=') {
                    // The name is right before the first parenthesis, not counting an
                    // `__attribute__((...))` in front.
                    let h = match head.strip_prefix("__attribute__") {
                        Some(x) => x.split_once("))").map_or(x, |x| x.1),
                        None => &head,
                    };
                    let n = h.split('(').next().unwrap();
                    let n = n.rsplit(|c: char| !c.is_alphanumeric() && c != '_').next();
                    name = n.filter(|n| !n.is_empty()).map(str::to_string);
                }
            }
        }
        defs
    }

    /// The runtime functions declared in `lib/`.
    pub(crate) fn called_by_lib() -> HashSet<String> {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib");
        let mut zs = Vec::new();
        files(&root, "zex", &mut zs);
        let mut called = HashSet::new();
        for z in zs {
            let text = std::fs::read_to_string(z).unwrap();
            for part in text.split("fc zx_").skip(1) {
                called.insert(format!("zx_{}", part.split('(').next().unwrap()));
            }
        }
        called
    }

    /// `LEAVES` lists every runtime function called by `lib/` from which a task may
    /// leave. If one were missing, cancelling a task could cut a `drop` short.
    #[test]
    fn every_function_that_leaves_is_known() {
        let defs = runtime(false);
        assert!(defs.len() > 300, "only {} functions found", defs.len());
        let mut reach = HashSet::from(["zx_leave".to_string()]);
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
        // Only passes on the code of the new task.
        called.remove("zx_task_start");
        let mut found: Vec<&str> = called
            .iter()
            .filter(|f| reach.contains(*f))
            .map(String::as_str)
            .collect();
        found.sort_unstable();
        let mut known = crate::ir::LEAVES;
        known.sort_unstable();
        assert_eq!(found, known);
    }
}
