//! ZIR, the typed and fully explicit intermediate representation between the
//! checker and the native backend.

pub mod adt;
mod again;
mod borrow;
pub mod call;
mod carry;
pub mod clos;
pub mod elab;
pub mod expr;
pub mod flow;
pub mod fx;
pub mod glue;
mod inline;
pub mod ir;
mod last;
mod layout;
pub use layout::tag_bytes;
pub mod jobs;
mod known;
mod known_way;
pub mod lend;
pub mod lw;
pub mod method;
pub mod pat;
mod pause;
pub mod print;
mod range;
pub mod region;
mod rights;
mod sel;
mod send;
pub mod seq;
mod start;
pub mod stmt;
mod sure;
pub mod text;
mod tidy;
pub mod verify;
pub mod view;
mod views;

pub use ir::Module;
pub use print::print;

use zex_check::program::Program;
use zex_own::OwnFacts;
use zex_syntax::span::{FileId, Span};
use zex_syntax::{limits, Diagnostic};

/// Why a program couldn't be lowered.
pub enum Failed {
    /// Compiler bugs
    Bugs(Vec<String>),
    /// Exceeded the work limit (E0439)
    TooMuch(Box<Diagnostic>),
    /// Errors in the program that only show up with concrete types: a view where none
    /// is allowed (`views.rs`), or something the second borrow check rejects because it
    /// knows too little about what's behind a `shared` (E0737, see `borrows`)
    Refused(Vec<Diagnostic>),
}

/// Runs a step that creates or modifies code, under its work limit.
fn within<T>(p: &Program, f: impl FnOnce() -> T) -> Result<T, Failed> {
    limits::within(limits::CODEGEN, p.sm.bytes(), f)
        .map_err(|t| Failed::TooMuch(Box::new(t.diagnostic())))
}

/// Pays for work on creating or checking code.
#[inline]
pub(crate) fn pay(steps: usize) {
    limits::work(steps, &limits::LOWER);
}

/// Whether this `zex` was built with the test switches (feature
/// `internal-switches`). `zex --version` shows it, and release
/// builds never have them.
pub const INTERNAL_SWITCHES: bool = cfg!(feature = "internal-switches");

/// Whether one of the switch variables is set (feature `internal-switches`). If so,
/// `zex` bypasses its build cache in both directions.
#[cfg(feature = "internal-switches")]
pub fn switch_set() -> bool {
    ["ZEX_ZIR_BORROW", "ZEX_ZIR_BORROW_AT", "ZEX_LIB_IMPORTS"]
        .iter()
        .any(|v| std::env::var_os(v).is_some())
}

/// For tests only: turns off inlining for whatever this thread lowers from now on.
/// Lets a test verify that inlining decisions never affect the outcome of the
/// second borrow check. Needs the feature `internal-switches`, which only tests
/// enable, so the release `zex` has no such switch.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
pub fn inline_nothing(on: bool) {
    inline::set_nothing(on);
}

/// For tests only: from now on, calls that this thread lowers to run later than
/// where they're written evaluate their arguments at that later point. That's wrong
/// (see `Fx::pending` in `region.rs`); the tests check that the second borrow check
/// notices. Needs the feature `internal-switches`.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
pub fn late_arguments(on: bool) {
    region::set_late(on);
}

/// For tests only: from now on, the copy that the second borrow check reads has the
/// wrong paths removed (`known_way.rs`) in whatever this thread lowers. The tests
/// check whether it then accepts something it must reject. Needs the feature
/// `internal-switches`.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
pub fn join_wrongly(on: bool) {
    known_way::set_wrongly(on);
}

/// Lowers a checked program to ZIR.
pub fn lower(p: &Program, facts: &OwnFacts) -> Result<Module, Failed> {
    within(p, || {
        let mut l = lw::L::new(p, facts);
        l.roots();
        l.run();
        l.say_records();
        l.m.bytes = p.sm.bytes();
        if !l.errors.is_empty() {
            return Err(Failed::Bugs(l.errors));
        }
        let adts: Vec<_> = l.adt_src.iter().map(|(d, _)| p.def(*d).span).collect();
        let mut statics = vec![zex_syntax::span::Span::default(); l.m.globals.len()];
        for (d, g) in &l.statics {
            if let Some(s) = statics.get_mut(g.ix()) {
                *s = p.def(*d).span;
            }
        }
        let mut wrong = views::check(&l.m, &adts, &statics, &|t| l.written_name(t));
        wrong.extend(start::check(&l.m, &statics));
        if !wrong.is_empty() {
            return Err(Failed::Refused(wrong));
        }
        // Maps each file of the module to its source file.
        let mut files = vec![None; l.m.files.len()];
        for (f, i) in &l.files {
            if let Some(s) = files.get_mut(*i as usize) {
                *s = Some(*f);
            }
        }
        let promised = l.promised();
        let starts = std::mem::take(&mut l.starts);
        let side = std::mem::take(&mut l.side_by_side);
        let mut m = l.m;
        limits::say_left("lowering");
        let mut wrong = rights::check(&m);
        wrong.extend(send::check(&m, &starts, &side, &l.blocking, &promised));
        if !wrong.is_empty() {
            let mut errs: Vec<String> = wrong
                .into_iter()
                .map(|e| format!("ZIR verify: {e}"))
                .collect();
            errs.push(LET_THROUGH.into());
            return Err(Failed::Bugs(errs));
        }
        m.sends = starts.union(&side).copied().collect();
        sure::mark(&mut m, &l.sure);
        tidy::tidy(&mut m);
        elab::elab(&mut m);
        limits::say_left("elab");
        inline::inline(&mut m);
        limits::say_left("inline");
        // The check runs on a copy of some functions, with paths removed that are never taken.
        let before = known_way::leave_out(&mut m);
        let (tys, ct_of) = (&l.tys, &l.ct_of);
        let name = |m: &Module, t| lw::written(p, tys, ct_of, m, t);
        let checked = borrows(&mut m, p, &files, &name);
        known_way::put_back(&mut m, before);
        checked?;
        limits::say_left("borrows");
        again::again(&mut m);
        Ok(m)
    })?
}

/// Second line of defence for the ownership check. Anything it finds is a bug in
/// `zex_own` or in this crate and stops the build, and so does a function it can't
/// analyse completely. Only in a `zex` built with the feature `internal-switches`
/// (for tests) can `ZEX_ZIR_BORROW=report` turn that into a mere report, or `off`
/// skip the check, and neither happens silently.
///
/// There's one exception. The check assumes that whatever is behind a `shared` or
/// `weak` holds a borrow unless it knows otherwise, and that memory there is kept
/// forever. If something is rejected for that reason alone, i.e. the same check
/// without these assumptions (`borrow::check_with`) finds nothing, then it's not a
/// bug but an error in the program, E0737: we lack the facts to accept it.
fn borrows(
    m: &mut Module,
    p: &Program,
    files: &[Option<FileId>],
    name: Names,
) -> Result<(), Failed> {
    #[cfg(feature = "internal-switches")]
    let report = match std::env::var("ZEX_ZIR_BORROW").unwrap_or_default().as_str() {
        "off" => {
            eprintln!("warning: ZEX_ZIR_BORROW=off: the second check of borrows does not run");
            return Ok(());
        }
        "report" => {
            eprintln!("warning: ZEX_ZIR_BORROW=report: the second check of borrows stops no build");
            true
        }
        _ => false,
    };
    // A release `zex` has no switches. It always checks, and any
    // finding stops the build.
    #[cfg(not(feature = "internal-switches"))]
    let report = false;
    let mut found = borrow::check(m);
    if !report && found.wrong.is_empty() && found.large.is_empty() && !found.paused.is_empty() {
        let paused = std::mem::take(&mut found.paused);
        return Err(Failed::Refused(over_pause(m, p, files, paused, name)));
    }
    if !report && !found.wrong.is_empty() && found.large.is_empty() {
        let without = borrow::check_with(m, true);
        if without.wrong.is_empty() && without.large.is_empty() {
            if let Some(ds) = behind_shared(p, files, &found) {
                return Err(Failed::Refused(ds));
            }
        }
    }
    let mut errs: Vec<String> = found
        .wrong
        .into_iter()
        .map(|e| format!("ZIR verify: {e}"))
        .collect();
    if !errs.is_empty() {
        errs.push(LET_THROUGH.into());
    }
    if !found.large.is_empty() {
        errs.extend(found.large);
        errs.push(TOO_LARGE.into());
    }
    if errs.is_empty() {
        return Ok(());
    }
    if report {
        for e in &errs {
            eprintln!("borrow: {e}");
        }
        return Ok(());
    }
    Err(Failed::Bugs(errs))
}

/// How messages spell a type (`lw::written`).
type Names<'a> = &'a dyn Fn(&Module, ir::TyId) -> String;

/// Reports E0752 for each borrow of a thread-local variable that's alive while the
/// task may pause, at the first call after the borrow that may do so.
fn over_pause(
    m: &Module,
    p: &Program,
    files: &[Option<FileId>],
    mut found: Vec<borrow::Paused>,
    name: Names,
) -> Vec<Diagnostic> {
    // If the call precedes the borrow, it's in the next iteration of a loop.
    found.sort_by_key(|x| (x.func, x.from, x.call < x.from, x.call));
    let mut said = std::collections::HashSet::new();
    let mut lines = std::collections::HashSet::new();
    let mut out = Vec::new();
    for x in found {
        // Report each borrow once, and each variable once per call.
        let first = said.insert((x.func, x.from, x.what.clone()));
        if !first || !lines.insert((x.call, x.what.clone())) {
            continue;
        }
        let what = &x.what;
        let at = line_span(p, files, x.call);
        let span = at.unwrap_or_else(|| m.spans.get(x.func.ix()).copied().unwrap_or_default());
        let pauses = match &x.why.what {
            pause::What::Words(w) => w.clone(),
            pause::What::End(t) => {
                let t = t.map(|t| name(m, t)).unwrap_or_default();
                format!("the end of a value of type `{t}`")
            }
        };
        let label = format!("{what} is still borrowed while {pauses} may pause the task");
        let mut d = Diagnostic::error("E0752", span, label);
        if let Some(f) = m.files.get(x.from.0 as usize).filter(|_| x.from != x.call) {
            d = d.with_note(format!("{what} is borrowed at {f}:{}", x.from.1));
        }
        let steps: Vec<String> = x.why.steps.iter().map(|s| format!("`{s}`")).collect();
        d = d.with_note(match &steps[..] {
            [] => format!("it {}", x.why.because),
            _ => format!("{}, which {}", steps.join(" calls "), x.why.because),
        });
        out.push(d.with_note(OVER_PAUSE).with_help(OVER_PAUSE_HELP));
    }
    out
}

const OVER_PAUSE: &str =
    "each thread has this variable for itself, and after a pause the task may \
     go on in another thread: the borrow would still show the variable of the thread it left";

const OVER_PAUSE_HELP: &str = "copy the value out before the call, or end the use of the borrow \
     before it and borrow again after it; see `zex explain E0752`";

/// Line `at` of one of the module's files, starting at its first word.
fn line_span(p: &Program, files: &[Option<FileId>], at: (u32, u32)) -> Option<Span> {
    let f = (*files.get(at.0 as usize)?)?;
    let n = at.1 as usize;
    let src = p.sm.file(f);
    if n == 0 || n > src.line_count() {
        return None;
    }
    let text = src.line_text(n);
    let lo = src.line_start(n) + text.len() - text.trim_start().len();
    let hi = src.line_start(n) + text.len();
    Some(Span::new(f, lo as u32, hi as u32))
}

/// Reports E0737 for each line in `found`, listing everything wrong there. Returns
/// nothing if any of the places isn't in the source.
fn behind_shared(
    p: &Program,
    files: &[Option<FileId>],
    found: &borrow::Found,
) -> Option<Vec<Diagnostic>> {
    let mut lines: Vec<(Span, Vec<&String>)> = Vec::new();
    for (file, line, said) in &found.at {
        let span = line_span(p, files, (*file, *line))?;
        match lines.iter_mut().find(|(s, _)| *s == span) {
            Some((_, all)) if !all.contains(&said) => all.push(said),
            Some(_) => {}
            None => lines.push((span, vec![said])),
        }
    }
    let mut out = Vec::new();
    for (span, all) in lines {
        let mut d = Diagnostic::error("E0737", span, all[0].clone());
        for said in &all[1..] {
            d = d.with_note(format!("and: {said}"));
        }
        out.push(d.with_note(BEHIND_SHARED).with_help(BEHIND_SHARED_HELP));
    }
    Some(out)
}

const BEHIND_SHARED: &str = "the second check of borrows counts what is behind a `shared` or a \
     `weak` as holding a borrow unless it knows that it holds none, and what goes into memory \
     that others may own too as kept for ever; without those rules it finds nothing \
     wrong in this program";

const BEHIND_SHARED_HELP: &str = "give the handle itself to the code that needs what is behind it, by \
     value (`fc run(reg: shared Cell<T>)`), and read the value out there, instead of reading it out \
     of memory reached through a borrow (`self`, a parameter without `own`, a `with`); see `zex \
     explain E0737`";

const LET_THROUGH: &str = "internal: the ownership check let through a borrow that does not hold: \
     the compiler has an error, not (or not only) this program; please report it";

const TOO_LARGE: &str = "this function is too large for the second check of borrows, so nothing \
     is known to be wrong, but the program is not built either: make it smaller, for instance \
     by moving the body of a loop or of a `with` into a function of its own";

/// Optimizations that only pay off in a release build.
pub fn release(p: &Program, m: &mut Module) -> Result<(), Failed> {
    within(p, || {
        known::known(m);
        range::range(m);
        sure::leave_out(m);
    })
}

/// Verifies that a module is well-formed ZIR.
pub fn verify(p: &Program, m: &Module) -> Result<(), Failed> {
    within(p, || verify::verify(m))?.map_err(Failed::Bugs)
}
