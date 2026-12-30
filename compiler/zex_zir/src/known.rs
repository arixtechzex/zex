//! Specializes functions for the function values they are called with.
//!
//! `xs.sort_by(fc(a, b) { … })` passes a function value to a library function,
//! which passes it on to others. In release builds, we make another copy of each of
//! them for this value, as if it were a type argument. In the copy, the call of the
//! value names its code directly, so the C compiler can inline it.
//!
//! `par.sum(0..n, fc(i) { … })` passes it on differently: a closure in the
//! library captures it and takes it along to the tasks. In programs with tasks,
//! we also copy that closure, specialized for the code of the function values
//! in its environment.

use std::collections::HashMap;

use crate::ir::*;
use crate::pay;

/// Stop making copies once they add up to this many statements, for the whole program.
const MOST: usize = 40_000;
/// The program's own functions are only copied if they aren't larger than this.
/// Library functions always are.
const BIG: usize = 300;

/// Parameters for which the code is known, along with that code.
type Given = Vec<(usize, FuncId)>;

/// What we know about a function: some of its parameters and some fields of its environment.
#[derive(Clone, Default, PartialEq, Eq, Hash)]
struct Has {
    params: Given,
    env: Given,
}

pub fn known(m: &mut Module) {
    let mut made: HashMap<(FuncId, Has), FuncId> = HashMap::new();
    let mut given: Vec<Has> = vec![Has::default(); m.funcs.len()];
    let tasks = m.has_contexts();
    let mut total = 0;
    let mut i = 0;
    // Copies get appended to the list, so we visit those too.
    while i < m.funcs.len() {
        m.at(i);
        pay(m.funcs[i].weight());
        if tasks && m.funcs[i].lib && given[i] != Has::default() {
            for (b, s, g, env) in closures(m, &m.funcs[i], &given[i]) {
                let has = Has {
                    params: Vec::new(),
                    env,
                };
                let Some(id) = again(m, &mut made, &mut given, &mut total, g, has) else {
                    continue;
                };
                if let Stmt::Assign(_, Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..)) =
                    &mut m.funcs[i].blocks[b].stmts[s]
                {
                    *g = id;
                }
            }
        }
        let sites = calls(m, &m.funcs[i], &given[i]);
        for (b, callee) in sites {
            let to = match callee {
                Site::Value(g) => Callee::Known(g),
                Site::Func(h, params) => {
                    let has = Has {
                        params,
                        env: Vec::new(),
                    };
                    let Some(id) = again(m, &mut made, &mut given, &mut total, h, has) else {
                        continue;
                    };
                    Callee::Func(id)
                }
            };
            if let Terminator::Call { callee, .. } = &mut m.funcs[i].blocks[b].term {
                *callee = to;
            }
        }
        i += 1;
    }
}

/// Copies `h`, specialized for what's known about it. `None` if there are too many copies.
fn again(
    m: &mut Module,
    made: &mut HashMap<(FuncId, Has), FuncId>,
    given: &mut Vec<Has>,
    total: &mut usize,
    h: FuncId,
    has: Has,
) -> Option<FuncId> {
    let key = (h, has);
    if let Some(id) = made.get(&key) {
        return Some(*id);
    }
    let n = size(m.func(h));
    if *total + n > MOST {
        return None;
    }
    *total += n;
    let id = FuncId(m.funcs.len() as u32);
    pay(4 * m.func(h).weight());
    let mut f = m.func(h).clone();
    for (_, g) in key.1.params.iter().chain(&key.1.env) {
        f.name = format!("{} with {}", f.name, m.func(*g).name);
    }
    m.funcs.push(f);
    let at = m.spans.get(h.ix()).copied().unwrap_or_default();
    m.spans.push(at);
    given.push(key.1.clone());
    if m.quiet.contains(&h) {
        m.quiet.insert(id);
    }
    made.insert(key, id);
    Some(id)
}

/// Closures created in `f` that borrow a function value with known code: block and
/// statement, the closure's code, and the known fields of its environment.
fn closures(m: &Module, f: &Func, given: &Has) -> Vec<(usize, usize, FuncId, Given)> {
    let mut out = Vec::new();
    let mut defs: Option<Vec<Def>> = None;
    for (b, blk) in f.blocks.iter().enumerate() {
        for (s, stmt) in blk.stmts.iter().enumerate() {
            let Stmt::Assign(
                _,
                Rvalue::MakeFn(Operand::Const(Const::Func(g), _), Operand::Copy(e), false),
            ) = stmt
            else {
                continue;
            };
            let Some(e) = e.as_local() else { continue };
            pay(f.blocks.len());
            let defs = defs.get_or_insert_with(|| all_defs(f));
            let Def::From(tuple) = defs[e.ix()] else {
                continue;
            };
            if !matches!(m.ty(f.locals[tuple.ix()].ty), Ty::Tuple(_)) {
                continue;
            }
            let Some(parts) = parts_of(f, tuple) else {
                continue;
            };
            let env: Given = parts
                .iter()
                .enumerate()
                .filter_map(|(k, o)| {
                    let Operand::Copy(p) = o else { return None };
                    Some((k, code_of(defs, given, p.as_local()?)?))
                })
                .collect();
            if !env.is_empty() {
                out.push((b, s, *g, env));
            }
        }
    }
    out
}

/// The elements of the tuple `l`, provided it's created only once and never modified.
fn parts_of(f: &Func, l: LocalId) -> Option<&[Operand]> {
    let mut found = None;
    for b in &f.blocks {
        for s in &b.stmts {
            match s {
                Stmt::Assign(p, r) => {
                    if matches!(r, Rvalue::Ref(q, true) if q.root_local() == Some(l)) {
                        return None;
                    }
                    if p.root_local() != Some(l) {
                        continue;
                    }
                    match r {
                        Rvalue::Aggregate(AggKind::Tuple, os)
                            if p.proj.is_empty() && found.is_none() =>
                        {
                            found = Some(&os[..]);
                        }
                        _ => return None,
                    }
                }
                Stmt::Init(x) if *x == l => return None,
                _ => {}
            }
        }
        if matches!(&b.term, Terminator::Call { dest, .. } if dest.root_local() == Some(l)) {
            return None;
        }
    }
    found
}

enum Site {
    Value(FuncId),
    Func(FuncId, Given),
}

/// Calls in a function that could name their target more precisely, by block.
fn calls(m: &Module, f: &Func, given: &Has) -> Vec<(usize, Site)> {
    let mut defs: Option<Vec<Def>> = None;
    let mut sites = Vec::new();
    for (b, blk) in f.blocks.iter().enumerate() {
        let Terminator::Call { callee, args, .. } = &blk.term else {
            continue;
        };
        let code = |defs: &mut Option<Vec<Def>>, o: &Operand| {
            let Operand::Copy(p) = o else {
                return None;
            };
            let l = p.as_local()?;
            let Ty::Ptr(t, false) = m.ty(f.locals[l.ix()].ty) else {
                return None;
            };
            if !matches!(m.ty(*t), Ty::Fn(..)) {
                return None;
            }
            pay(1);
            let defs = defs.get_or_insert_with(|| all_defs(f));
            code_of(defs, given, l)
        };
        match callee {
            Callee::Value => {
                if let Some(g) = args.first().and_then(|a| code(&mut defs, a)) {
                    sites.push((b, Site::Value(g)));
                }
            }
            Callee::Func(h) => {
                let g = m.func(*h);
                let again = g.kind == FuncKind::User
                    && !g.blocks.is_empty()
                    && (g.is_lib() || g.at_most(BIG));
                if !again {
                    continue;
                }
                let with: Given = args
                    .iter()
                    .enumerate()
                    .filter_map(|(i, a)| Some((i + 1, code(&mut defs, a)?)))
                    .collect();
                if !with.is_empty() {
                    sites.push((b, Site::Func(*h, with)));
                }
            }
            _ => {}
        }
    }
    sites
}

/// Where a local gets its value from.
#[derive(Clone, Copy)]
enum Def {
    None,
    /// The address of another local, or a copy of it.
    From(LocalId),
    Code(FuncId),
    /// A field of what the first parameter points to.
    Env(usize),
    Other,
}

fn all_defs(f: &Func) -> Vec<Def> {
    let mut defs = vec![Def::None; f.locals.len()];
    let mut see = |p: &Place, d: Def| {
        let Some(l) = p.root_local() else {
            return;
        };
        let old = &mut defs[l.ix()];
        *old = match old {
            Def::None if p.proj.is_empty() => d,
            // A lent function value is never written through a pointer.
            _ => Def::Other,
        };
    };
    for b in &f.blocks {
        for s in &b.stmts {
            match s {
                Stmt::Assign(p, r) => {
                    if let Rvalue::Ref(q, true) = r {
                        see(q, Def::Other);
                        see(q, Def::Other);
                    }
                    let d = match r {
                        Rvalue::MakeFn(Operand::Const(Const::Func(g), _), ..) => Def::Code(*g),
                        Rvalue::Ref(q, false) | Rvalue::Use(Operand::Copy(q)) => {
                            match (q.root_local(), &q.proj[..]) {
                                (Some(l), [] | [Proj::Deref]) => Def::From(l),
                                (
                                    Some(LocalId(1)),
                                    [Proj::Deref, Proj::Field(k)]
                                    | [Proj::Deref, Proj::Field(k), Proj::Deref],
                                ) if f.kind == FuncKind::Closure => Def::Env(*k as usize),
                                _ => Def::Other,
                            }
                        }
                        _ => Def::Other,
                    };
                    see(p, d);
                }
                Stmt::Init(l) => see(&Place::local(*l), Def::Other),
                _ => {}
            }
        }
        if let Terminator::Call { dest, .. } = &b.term {
            see(dest, Def::Other);
        }
    }
    defs
}

fn code_of(defs: &[Def], given: &Has, mut l: LocalId) -> Option<FuncId> {
    for _ in 0..100 {
        pay(1);
        match defs[l.ix()] {
            Def::None => return found(&given.params, l.ix()),
            // The environment of a borrowing closure is never written to.
            Def::Env(k) => return found(&given.env, k),
            Def::From(x) => l = x,
            Def::Code(g) => return Some(g),
            Def::Other => return None,
        }
    }
    None
}

fn found(given: &Given, at: usize) -> Option<FuncId> {
    given.iter().find(|(i, _)| *i == at).map(|(_, g)| *g)
}

fn size(f: &Func) -> usize {
    f.blocks.iter().map(|b| b.stmts.len() + 1).sum()
}
