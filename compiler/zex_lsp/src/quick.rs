//! Answers after an edit without checking the whole program. A function
//! is checked on its own: its diagnostics depend only on the function and
//! on declarations outside of functions. So when an edit only changes the
//! bodies of some functions, we only check those again, plus the ones
//! that had diagnostics, because these can contain line numbers. The
//! others are still fine.
//!
//! There is one thing that depends on all bodies: whether a type parameter of a
//! view type is a view somewhere, since that's how the methods of the type are
//! checked. We give no answer for programs where one is.
//!
//! Ownership diagnostics depend on other bodies too: whether a call lends a
//! value containing a `Cell` by copying it (E0735) follows from what the
//! generic functions it reaches do with their values. So if ownership is
//! checked, these functions keep their bodies, and we give no answer after an
//! edit in one of them.
//!
//! ZIR needs all bodies, so we don't look for errors that only show up there
//! (E0726, E0727, and E0737 for a concrete type). We give no answer for
//! programs that had some. If an edit adds one, the check of the whole
//! program will report it.
//!
//! Whenever we have no answer the whole program is checked. That happens soon
//! after each edit anyway.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::io::{Error, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use zex_check::program::{ModInfo, ModRef, Program};
use zex_check::{only_ours, Files, Loaded, Tables};
use zex_syntax::ast::*;
use zex_syntax::token::{Tok, Token};
use zex_syntax::{lexer, Diagnostic, Diags, FileId, SourceMap, Span};

use crate::check::*;

/// A program as of its last full check, without the bodies of functions
/// that had nothing wrong.
pub struct Base {
    kept: Kept,
    stage: Stage,
    /// The epoch of the `Job` that made it. If there's a later one, files on
    /// disk may have changed.
    epoch: u64,
    opened: Arc<Opened>,
    found: Found,
    paths: Vec<Option<PathBuf>>,
    /// Per module, in order.
    bodies: Vec<Vec<Body>>,
    /// Per module: whether it had diagnostics.
    said: Vec<bool>,
    /// There were no diagnostics outside of functions.
    inside: bool,
    /// A view type of the program has a view as a type argument.
    views: bool,
    /// A view type of the program implements an interface.
    view_impls: bool,
    /// Its ZIR had errors that nothing else shows.
    refused: bool,
}

/// Items of the modules that were left out.
type Pruned = Vec<(usize, Vec<Item>)>;

/// The body of a function or `test`. Doesn't include `const fc`, because the rest
/// of the program depends on what they return.
#[derive(Clone, Copy)]
struct Body {
    /// Including the signature.
    all: Span,
    block: Span,
    /// It had no diagnostics and the rest of the program doesn't depend on its
    /// body, so that's left out.
    quiet: bool,
    /// It has a type parameter, possibly one of its type or the `Self` of an interface.
    /// The diagnostics for a call to it can depend on its body.
    generic: bool,
}

/// Replaces the body of a function that's left out: an endless loop, which is
/// valid whatever the function returns. It reuses ids from the body. If we left
/// it empty, "it gives no value" would be an error in the program. The checker
/// then wouldn't say which types are copied, and the ownership check needs to
/// know (see `Base::check`).
fn endless(b: &Block) -> Vec<Stmt> {
    let (Some(first), Some(last)) = (b.stmts.first(), b.stmts.last()) else {
        return Vec::new();
    };
    let kind = StmtKind::Loop {
        label: None,
        kind: LoopKind::Infinite,
        body: Block {
            id: last.id,
            stmts: Vec::new(),
            span: first.span,
        },
    };
    vec![Stmt {
        id: first.id,
        kind,
        span: first.span,
    }]
}

/// Calls `f` with the span of each function, whether it's generic (see
/// `Body`), and its body.
fn each_body(m: &mut Module, f: &mut dyn FnMut(Span, bool, &mut Block)) {
    fn function(d: &mut FnDecl, generic: bool, f: &mut dyn FnMut(Span, bool, &mut Block)) {
        let generic = generic || !d.generics.is_empty();
        if let Some(b) = d.body.as_mut().filter(|_| d.qual != FnQual::Const) {
            f(d.span.to(b.span), generic, b);
        }
    }
    for it in &mut m.items {
        match &mut it.kind {
            ItemKind::Fn(d) => function(d, false, f),
            ItemKind::Interface(i) => i.methods.iter_mut().for_each(|d| function(d, true, f)),
            ItemKind::Type(t) => {
                let generic = !t.generics.is_empty();
                let TypeBody::Members(ms) = &mut t.body else {
                    continue;
                };
                for m in ms {
                    if let Member::Method(d) = m {
                        function(d, generic, f);
                    }
                }
            }
            ItemKind::Test(t) => f(it.span.to(t.body.span), false, &mut t.body),
            _ => {}
        }
    }
}

/// Whether a type parameter of a view type outside of the library is
/// a view somewhere.
fn has_view_params(p: &Program) -> bool {
    !p.view_params.is_empty()
        && p.type_info.iter().any(|(d, i)| {
            let of_lib = |m: usize| p.modules.get(m).is_some_and(|m| m.is_lib);
            i.is_view
                && i.generics.iter().any(|g| p.view_params.contains(g))
                && p.defs.get(d.0 as usize).is_some_and(|d| !of_lib(d.module))
        })
}

/// The files as they were for the base, except for open ones. If allowed to, asks
/// the disk about things the base doesn't know.
struct Frozen<'a> {
    base: &'a Base,
    open: Overlay<'a>,
    disk: bool,
    /// Someone asked for something the base doesn't have.
    strange: Cell<bool>,
}

impl Files for Frozen<'_> {
    fn read(&self, path: &Path) -> std::io::Result<String> {
        let real = self.base.found.get(path).and_then(Option::as_ref);
        let text = real.and_then(|p| {
            let i = self.base.paths.iter().position(|q| q.as_ref() == Some(p))?;
            let old = || &*self.base.kept.sm.file(FileId(i as u32)).text;
            Some(self.open.open(p).unwrap_or_else(old).to_string())
        });
        match text {
            Some(t) => Ok(t),
            None if self.disk => self.open.read(path),
            None => {
                self.strange.set(true);
                Err(Error::new(ErrorKind::NotFound, "it was not there"))
            }
        }
    }

    fn exists(&self, path: &Path) -> bool {
        match self.base.found.get(path) {
            Some(known) => known.is_some(),
            None if self.disk => self.open.exists(path),
            None => {
                self.strange.set(true);
                false
            }
        }
    }

    /// Files of the base weren't too large, and open ones are within the
    /// limit of `zex lsp`.
    fn len(&self, _: &Path) -> u64 {
        0
    }
}

impl Base {
    /// Temporarily takes the functions out, so that only the rest is copied.
    pub fn of(c: &mut Checked, epoch: u64) -> Option<Base> {
        let views = match &c.known {
            Known::Tables(t) => has_view_params(&t.program),
            _ => false,
        };
        let (sm, modules) = match &mut c.known {
            Known::Nothing => return None,
            Known::Loaded(l) => (&l.sm, &mut l.modules),
            Known::Tables(t) => (&t.program.sm, &mut t.program.modules),
        };
        // Don't let the ids run out.
        if c.next_id > u32::MAX / 2 {
            return None;
        }
        let mut said: HashMap<FileId, Vec<u32>> = HashMap::new();
        for s in &c.said {
            said.entry(s.file).or_default().push(s.lo);
        }
        let mut texts = SourceMap::new();
        let mut shells = HashMap::new();
        let mut b = Base {
            kept: Kept {
                build: c.build.clone(),
                sm: SourceMap::new(),
                modules: RefCell::default(),
                next_id: c.next_id,
            },
            stage: c.stage,
            epoch,
            opened: c.opened.clone(),
            found: c.found.clone(),
            paths: c.paths.clone(),
            bodies: Vec::new(),
            said: Vec::new(),
            inside: true,
            views,
            view_impls: false,
            refused: c.refused,
        };
        for m in modules {
            b.view_impls |= !m.is_lib
                && m.ast.items.iter().any(|i| match &i.kind {
                    ItemKind::Type(t) => t.is_view && !t.impls.is_empty(),
                    _ => false,
                });
            let f = sm.file(m.ast.file);
            texts.add(f.name.clone(), f.text.clone());
            let mut said = said.remove(&m.ast.file).unwrap_or_default();
            b.said.push(!said.is_empty());
            let mut bodies = Vec::new();
            let mut taken = Vec::new();
            each_body(&mut m.ast, &mut |all, generic, block| {
                let before = said.len();
                said.retain(|at| *at < all.lo || all.hi < *at);
                // When checking ownership, whether a call lends a `Cell`
                // depends on this body.
                let needed = generic && c.stage == Stage::Whole;
                let body = Body {
                    all,
                    block: block.span,
                    quiet: before == said.len() && !needed,
                    generic,
                };
                if body.quiet {
                    let left = endless(block);
                    taken.push(std::mem::replace(&mut block.stmts, left));
                }
                bodies.push(body);
            });
            b.inside &= said.is_empty();
            if !c.unclean.contains(&m.ast.file) {
                shells.insert(m.path.clone(), m.ast.clone());
            }
            let (mut taken, mut i) = (taken.into_iter(), bodies.iter());
            each_body(&mut m.ast, &mut |_, _, block| {
                if i.next().is_some_and(|b| b.quiet) {
                    block.stmts = taken.next().unwrap_or_default();
                }
            });
            b.bodies.push(bodies);
        }
        b.kept.sm = texts;
        b.kept.modules = RefCell::new(shells);
        Some(b)
    }

    /// `None` if the base is no help.
    fn load(&self, t: &Target, docs: &Docs, tried: &Tried, disk: bool) -> Option<(Loaded, Diags)> {
        let files = Frozen {
            base: self,
            open: Overlay::new(docs, tried),
            disk,
            strange: Cell::new(false),
        };
        let (l, diags) = parse(t, &files, &self.opened, Some(&self.kept)).ok()?;
        if files.strange.get() {
            let ours = self.ours(&l);
            self.put_back(l.modules, Vec::new(), &ours);
            return None;
        }
        Some((l, diags))
    }

    /// Which modules come from the base, without the bodies. All ids in
    /// them are old ones.
    fn ours(&self, l: &Loaded) -> Vec<bool> {
        let old = |m: &Module| m.items.first().is_some_and(|i| i.id.0 < self.kept.next_id);
        l.modules.iter().map(|m| old(&m.ast)).collect()
    }

    /// Whether these are the same modules as in the base, in the same order.
    fn same_modules(&self, l: &Loaded) -> bool {
        l.modules.len() == self.paths.len()
            && l.modules
                .iter()
                .zip(&self.paths)
                .all(|(m, p)| m.is_lib || p.as_ref() == Some(&m.path))
    }

    /// Removes the bodies of functions that haven't changed and returns where those
    /// functions are. `None` if anything outside of functions is different.
    fn thin(&self, i: usize, m: &mut Module, new: &str) -> Option<Vec<Span>> {
        let known = self.bodies.get(i)?;
        let old = &*self.kept.sm.file(FileId(i as u32)).text;
        let mut now = Vec::new();
        each_body(m, &mut |_, _, b| now.push(b.span));
        if now.len() != known.len() {
            return None;
        }
        if old != new {
            let before: Vec<Span> = known.iter().map(|b| b.block).collect();
            if !same_outside((old, &before), (new, &now)) {
                return None;
            }
        }
        let inside = |text: &str, s: Span| {
            let t = text.get(s.lo as usize..s.hi as usize);
            t.map(str::to_string)
        };
        let mut out = Vec::new();
        let mut known = known.iter();
        // An edit in a generic function can change the diagnostics for calls to it in
        // any other function.
        let mut moved = false;
        each_body(m, &mut |all, _, b| {
            let Some(k) = known.next() else {
                return;
            };
            let same = inside(old, k.block) == inside(new, b.span);
            moved |= !same && k.generic && self.stage == Stage::Whole;
            if k.quiet && same {
                b.stmts = endless(b);
                out.push(all);
            }
        });
        (!moved).then_some(out)
    }

    /// Leaves out the modules that aren't visible from the given ones.
    fn prune(&self, l: &mut Loaded, from: &[usize]) -> Pruned {
        let mut seen: Vec<bool> = l.modules.iter().map(|m| m.is_lib).collect();
        let mut todo = from.to_vec();
        while let Some(i) = todo.pop() {
            if !std::mem::replace(&mut seen[i], true) {
                let all = l.imports[i].iter();
                todo.extend(all.filter_map(|(_, to)| match to {
                    Some(ModRef::User(i)) => Some(*i),
                    _ => None,
                }));
            }
        }
        let mut out = Vec::new();
        for (i, m) in l.modules.iter_mut().enumerate().filter(|(i, _)| !seen[*i]) {
            out.push((i, std::mem::take(&mut m.ast.items)));
            l.imports[i].clear();
        }
        out
    }

    /// Puts back what was taken for a check.
    fn put_back(&self, mut modules: Vec<ModInfo>, pruned: Pruned, ours: &[bool]) {
        for (i, items) in pruned {
            modules[i].ast.items = items;
        }
        let ours = modules.into_iter().zip(ours).filter(|(_, o)| **o);
        let ours = ours.map(|(m, _)| (m.path, m.ast));
        self.kept.modules.borrow_mut().extend(ours);
    }

    /// The diagnostics of all files, same as from a check of the whole program.
    fn check(&self, t: &Target, docs: &Docs) -> Option<Checked> {
        let (mut l, mut diags) = self.load(t, docs, &Tried::new(), false)?;
        let mut c = Checked::default();
        let paths = l.modules.iter();
        c.paths = paths.map(|m| (!m.is_lib).then(|| m.path.clone())).collect();
        c.loaded(&l, &diags);
        let paths = c.paths.clone();
        let ours = self.ours(&l);
        if diags.has_errors() {
            c.add(&l.sm, &paths, diags);
            self.put_back(l.modules, Vec::new(), &ours);
            return Some(c);
        }
        let known =
            self.stage != Stage::Loaded && !self.views && !self.refused && self.same_modules(&l);
        let Some(emptied) = known.then(|| self.empty(&mut l, &ours)).flatten() else {
            self.put_back(l.modules, Vec::new(), &ours);
            return None;
        };
        // A diagnostic for one declaration can affect another one too.
        let mut pruned = Pruned::new();
        // A method body in an interface depends on the types that implement it.
        if self.inside && !self.view_impls {
            let from = (0..ours.len()).filter(|i| !ours[*i] || self.said[*i]);
            pruned = self.prune(&mut l, &from.collect::<Vec<_>>());
        }
        only_ours(&mut diags, &l.theirs);
        let theirs = l.theirs.clone();
        // We know that a function without its body returns no value.
        let is_news = |d: &Diagnostic| {
            let all = emptied.get(d.span.file.0 as usize);
            let inside = |s: &Span| s.lo <= d.span.lo && d.span.hi <= s.hi;
            !all.is_some_and(|all| all.iter().any(inside))
        };
        let (r, mut more) = zex_check::check_tables(l, t.mode());
        let tables = r.ok()?;
        if has_view_params(&tables.program) {
            self.put_back(tables.program.modules, pruned, &ours);
            return None;
        }
        let any = more.has_errors();
        more.retain(is_news);
        let bad = more.has_errors();
        if any && !bad && self.stage == Stage::Whole {
            // Without its body the function has a different error, for example because it has
            // to `yield`. If there's an error, the checker leaves out things that the
            // ownership check needs.
            self.put_back(tables.program.modules, pruned, &ours);
            return None;
        }
        diags.extend(more);
        c.add(&tables.program.sm, &paths, diags);
        if !bad && self.stage == Stage::Whole {
            let mut diags = zex_own::check(&tables.program).1;
            diags.retain(is_news);
            only_ours(&mut diags, &theirs);
            c.add(&tables.program.sm, &paths, diags);
        }
        self.put_back(tables.program.modules, pruned, &ours);
        // Nobody has checked ownership in the other functions yet.
        let all = (bad || self.stage == Stage::Whole) && c.in_library.is_empty();
        all.then_some(c)
    }

    /// Where the functions without bodies are, per module.
    fn empty(&self, l: &mut Loaded, ours: &[bool]) -> Option<Vec<Vec<Span>>> {
        let mut out = Vec::new();
        for (i, m) in l.modules.iter_mut().enumerate() {
            out.push(if ours[i] {
                let quiet = self.bodies[i].iter().filter(|b| b.quiet);
                quiet.map(|b| b.all).collect()
            } else {
                let text = &l.sm.file(m.ast.file).text;
                self.thin(i, &mut m.ast, text)?
            });
        }
        Some(out)
    }

    /// Asks about a position in a file whose text is different. `f` also gets the
    /// index of its module.
    fn look<T>(
        &self,
        t: &Target,
        (path, text, at): (&Path, &str, u32),
        docs: &Docs,
        f: impl FnOnce(&Tables, usize) -> T,
    ) -> Option<T> {
        let tried = Tried::from([(path.to_path_buf(), text.to_string())]);
        let (mut l, _) = self.load(t, docs, &tried, true)?;
        let here = l.modules.iter().position(|m| !m.is_lib && m.path == path)?;
        let ours = self.ours(&l);
        for (i, m) in l.modules.iter_mut().enumerate() {
            if !ours[i] {
                each_body(&mut m.ast, &mut |_, _, b| {
                    if i != here || at < b.span.lo || b.span.hi < at {
                        b.stmts.clear();
                    }
                });
            }
        }
        let pruned = self.prune(&mut l, &[here]);
        let tables = zex_check::check_tables(l, t.mode()).0.ok()?;
        let r = f(&tables, here);
        self.put_back(tables.program.modules, pruned, &ours);
        Some(r)
    }
}

/// Whether two texts only differ inside the given spans, which are in order, or in
/// whitespace and comments.
fn same_outside(a: (&str, &[Span]), b: (&str, &[Span])) -> bool {
    let outside = |(text, spans): (&str, &[Span])| -> Vec<Tok> {
        let all = lexer::lex(text, FileId(0), &mut Diags::default());
        let mut spans = spans.iter().peekable();
        let out = |t: &Token| {
            while spans.next_if(|s| s.hi <= t.span.lo).is_some() {}
            spans.peek().is_none_or(|s| t.span.lo < s.lo)
        };
        let mut out = out;
        all.into_iter().filter(|t| out(t)).map(|t| t.tok).collect()
    };
    outside(a) == outside(b)
}

/// The bases of one program: the latest, and the latest without errors. The second
/// one lets us answer after an edit that fixes an error too.
#[derive(Default)]
pub struct Bases {
    whole: Option<Base>,
    last: Option<Base>,
}

impl Bases {
    pub fn add(&mut self, b: Base) {
        match b.stage {
            Stage::Whole => {
                *self = Bases {
                    whole: Some(b),
                    last: None,
                }
            }
            _ => self.last = Some(b),
        }
    }

    pub fn check(&self, t: &Target, docs: &Docs, epoch: u64) -> Option<Checked> {
        let all = [&self.whole, &self.last].into_iter().flatten();
        let mut all = all.filter(|b| b.epoch == epoch);
        all.find_map(|b| b.check(t, docs))
    }

    pub fn look<T>(
        &self,
        t: &Target,
        place: (&Path, &str, u32),
        docs: &Docs,
        mut f: impl FnMut(&Tables, usize) -> T,
    ) -> Option<T> {
        let mut all = [&self.last, &self.whole].into_iter().flatten();
        all.find_map(|b| b.look(t, place, docs, &mut f))
    }
}
