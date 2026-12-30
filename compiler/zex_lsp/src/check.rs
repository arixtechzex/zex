//! Produces what `zex check` says about a program, using the open files instead
//! of the ones on disk.

use std::cell::RefCell;
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::io::{Error, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use zex_check::{only_ours, Failed, Files, Loaded, Parsed, Sources, Tables};
use zex_pkg::Problem;
use zex_syntax::ast::*;
use zex_syntax::build::BuildCfg;
use zex_syntax::graph::PackageGraph;
use zex_syntax::{codes, Diagnostic, Diags, FileId, SourceMap, Span};

use crate::ask::pos;
use crate::json::{map, Value};
use crate::text::{Pos, Text, MAX_TEXT};
use crate::Env;

/// A file that's open in the editor.
#[derive(Clone)]
pub struct Doc {
    /// As written by the editor.
    pub uri: String,
    pub version: i64,
    /// `None` after a change that made no sense. We then use the file on disk until we
    /// get the full text again.
    pub text: Option<Arc<Text>>,
    /// There's no text because it's too large. The file can't be read in this case.
    pub large: bool,
}

/// By path, with links resolved. Cheap to copy because the texts are shared.
pub type Docs = BTreeMap<PathBuf, Doc>;

/// The path with links resolved. Also works for files that aren't on disk yet.
pub fn real(p: &Path) -> PathBuf {
    let parent = || Some(p.parent()?.canonicalize().ok()?.join(p.file_name()?));
    let full = p.canonicalize().ok().or_else(parent);
    full.unwrap_or_else(|| p.to_path_buf())
}

/// Everything a program asked for: each path with the hash of the text we read. If
/// one of these changes, so does the program.
pub type Asked = BTreeMap<PathBuf, Option<u64>>;

/// The open files on top of those on disk.
pub struct Overlay<'a> {
    docs: &'a Docs,
    /// Hypothetical texts of files, which take precedence over the real ones.
    tried: &'a Tried,
    asked: RefCell<Asked>,
    found: RefCell<Found>,
    /// The last file that was too large.
    large: RefCell<Option<PathBuf>>,
}

/// Maps each path, as written by the loader, to the path with links resolved,
/// if the file exists.
pub type Found = HashMap<PathBuf, Option<PathBuf>>;

/// By path, with links resolved.
pub type Tried = BTreeMap<PathBuf, String>;

impl<'a> Overlay<'a> {
    pub fn new(docs: &'a Docs, tried: &'a Tried) -> Overlay<'a> {
        Overlay {
            docs,
            tried,
            asked: RefCell::default(),
            found: RefCell::default(),
            large: RefCell::default(),
        }
    }

    /// The text, if the file is open or has a hypothetical one.
    pub fn open(&self, path: &Path) -> Option<&'a str> {
        if let Some(t) = self.tried.get(path) {
            return Some(t);
        }
        let doc = self.docs.get(path)?;
        doc.text.as_ref().map(|t| t.as_str())
    }
}

fn read_disk(p: &Path) -> std::io::Result<String> {
    // Opening a pipe would block until someone writes to it.
    if !p.metadata()?.is_file() {
        return Err(Error::new(ErrorKind::InvalidInput, "not a file"));
    }
    let mut s = String::new();
    let f = std::fs::File::open(p)?;
    f.take(MAX_TEXT as u64 + 1).read_to_string(&mut s)?;
    if s.len() > MAX_TEXT {
        return Err(ErrorKind::FileTooLarge.into());
    }
    Ok(s)
}

impl Files for Overlay<'_> {
    fn read(&self, path: &Path) -> std::io::Result<String> {
        let p = real(path);
        let r = match self.open(&p) {
            Some(t) => Ok(t.to_string()),
            None if self.docs.get(&p).is_some_and(|d| d.large) => {
                Err(ErrorKind::FileTooLarge.into())
            }
            None => read_disk(&p),
        };
        if matches!(&r, Err(e) if e.kind() == ErrorKind::FileTooLarge) {
            self.large.replace(Some(p.clone()));
        }
        let hash = r.as_ref().ok().map(|t| {
            let mut h = DefaultHasher::new();
            t.hash(&mut h);
            h.finish()
        });
        let found = hash.map(|_| p.clone());
        self.found.borrow_mut().insert(path.into(), found);
        self.asked.borrow_mut().insert(p, hash);
        r
    }

    fn exists(&self, path: &Path) -> bool {
        let p = real(path);
        let yes = self.open(&p).is_some() || p.is_file();
        let found = yes.then(|| p.clone());
        self.found.borrow_mut().insert(path.into(), found);
        self.asked.borrow_mut().entry(p).or_default();
        yes
    }

    /// For an open file, what's on disk doesn't matter. A file that's found to be too
    /// large isn't read, but is still a dependency.
    fn len(&self, path: &Path) -> u64 {
        let p = real(path);
        let n = match self.docs.get(&p) {
            Some(d) if d.large => 0,
            _ => match self.open(&p) {
                Some(t) => t.len() as u64,
                None => std::fs::metadata(&p).map_or(0, |m| m.len()),
            },
        };
        self.asked.borrow_mut().entry(p).or_default();
        n
    }
}

/// What a program would get if it read the file now.
pub fn now(path: &Path, docs: &Docs) -> Option<u64> {
    let tried = Tried::new();
    let o = Overlay::new(docs, &tried);
    let _ = o.read(path);
    let hash = o.asked.borrow().get(path).copied();
    hash.flatten()
}

/// Something that's checked as a unit: a package, or a program made of a single
/// file. Packages sort first.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Target {
    pub is_file: bool,
    /// Check it like `zex test` does, not `zex check`.
    pub tests: bool,
    pub path: PathBuf,
}

impl Target {
    /// What an open file is part of. `None` for one that isn't Zex. Agrees with
    /// `open_package_from`, which doesn't say where the package is if its
    /// `zex.toml` has errors.
    pub fn of(path: &Path) -> Option<Target> {
        let is_one = |d: &&Path| d.join("zex.toml").is_file() && d.join("src").is_dir();
        let package = |d: &Path| Target {
            is_file: false,
            tests: false,
            path: d.into(),
        };
        if path.file_name()? == "zex.toml" {
            return path.parent().filter(is_one).map(package);
        }
        if path.extension()? != "zex" {
            return None;
        }
        let dir = path.ancestors().skip(1).find(is_one);
        if let Some(d) = dir.filter(|d| path.starts_with(d.join("src"))) {
            return Some(package(d));
        }
        Some(Target {
            tests: dir.is_some_and(|d| path.starts_with(d.join("tests"))),
            ..Target::alone(path)
        })
    }

    pub fn mode(&self) -> zex_check::Mode {
        match self.tests {
            true => zex_check::Mode::Test,
            false => zex_check::Mode::Check,
        }
    }

    /// Whether the file could be part of it. A file outside of any package
    /// has no other files.
    pub fn may_need(&self, path: &Path) -> bool {
        let is_one = |d: &Path| d.join("zex.toml").is_file();
        self.path == path || self.path.ancestors().any(is_one)
    }

    /// The program that starts in the file.
    pub fn alone(path: &Path) -> Target {
        Target {
            is_file: true,
            tests: false,
            path: path.into(),
        }
    }
}

/// The diagnostics of a file in the protocol's format.
#[derive(Default)]
pub struct Said {
    /// Version of the open text they're about.
    pub version: Option<i64>,
    pub list: Vec<Value>,
}

/// Everything we found out about a program.
#[derive(Default)]
pub enum Known {
    #[default]
    Nothing,
    /// It has syntax errors, so it wasn't checked.
    Loaded(Box<Loaded>),
    /// There may be errors.
    Tables(Box<Tables>),
}

#[derive(Default)]
pub struct Checked {
    /// All of its files except those of the library.
    pub files: BTreeMap<PathBuf, Said>,
    /// Everything it depends on, including files that don't exist.
    pub asked: Asked,
    /// It was loaded, so `files` is complete.
    pub whole: bool,
    pub known: Known,
    /// The path of each module, except for those of the library.
    pub paths: Vec<Option<PathBuf>>,
    /// Which of them belong to other packages.
    pub theirs: Vec<bool>,
    /// For `Kept`: the build, the modules that had something wrong when they were
    /// loaded, and the first free node id.
    pub build: String,
    pub unclean: HashSet<FileId>,
    pub next_id: u32,
    /// For `Base`: how far it got, all places with an error or warning from the
    /// checker, and where the files were found.
    pub stage: Stage,
    pub said: Vec<Span>,
    /// Some of it was only found in the program's ZIR ([`in_zir`]).
    pub refused: bool,
    /// Errors located in the library, such as E0737 in a method of `Map`,
    /// each with its code.
    pub in_library: Vec<(Option<&'static str>, String)>,
    pub found: Found,
    pub opened: Arc<Opened>,
}

/// How far a check got.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Stage {
    /// Not as far as types.
    #[default]
    Loaded,
    /// There are errors, so ownership and borrows weren't checked.
    Typed,
    Whole,
}

/// The package that a program belongs to, and its dependencies.
#[derive(Default)]
pub struct Opened {
    package: Option<zex_check::Package>,
    graph: Option<PackageGraph>,
}

/// The modules from the last time the program was loaded, so that we only
/// parse what changed.
pub struct Kept {
    pub build: String,
    pub sm: SourceMap,
    pub modules: RefCell<HashMap<PathBuf, Module>>,
    pub next_id: u32,
}

impl Kept {
    fn of(c: Checked) -> Option<Kept> {
        let (sm, modules) = match c.known {
            Known::Nothing => return None,
            Known::Loaded(l) => (l.sm, l.modules),
            Known::Tables(t) => (t.program.sm, t.program.modules),
        };
        // Don't let the ids run out.
        if c.next_id > u32::MAX / 2 {
            return None;
        }
        let modules = modules.into_iter().map(|m| (m.path, m.ast));
        Some(Kept {
            build: c.build,
            sm,
            modules: RefCell::new(modules.filter(|m| !c.unclean.contains(&m.1.file)).collect()),
            next_id: c.next_id,
        })
    }
}

impl Parsed for Kept {
    fn take(&self, key: &Path, text: &str, file: FileId) -> Option<Module> {
        let mut all = self.modules.borrow_mut();
        let same = all.get(key)?.file == file && self.sm.file(file).text == text;
        same.then(|| all.remove(key)).flatten()
    }

    fn next_id(&self) -> u32 {
        self.next_id
    }
}

/// Loads and checks a program like `compile` in `zex_cli`, and stops where that
/// would stop. `last` is the previous result.
pub fn check(target: &Target, docs: &Docs, last: Option<Checked>, env: &Env) -> Checked {
    let text = docs.get(&target.path).and_then(|d| d.text.as_ref());
    if let (Some(stuck), Some(text)) = (env.stuck, text) {
        stuck(text.as_str());
    }
    let tried = Tried::new();
    let files = Overlay::new(docs, &tried);
    let mut c = Checked::default();
    // Errors without a place, or in the library, where no editor would show them. They
    // go to the start of whatever was opened.
    let mut nowhere = Vec::new();
    let mut at = match target.is_file {
        true => target.path.clone(),
        false => target.path.join("zex.toml"),
    };
    if let Err(mut message) = run(target, &files, last, env, &mut c) {
        if let Some(p) = files.large.take() {
            (at, message) = (p, too_large());
        }
        nowhere.push((None, message));
    }
    nowhere.append(&mut c.in_library);
    let start = Pos { line: 0, col: 0 };
    for (code, message) in nowhere {
        let d = said(start..start, 1, code, message);
        let all = &mut c.files.entry(at.clone()).or_default().list;
        // Beyond that, `add` has already said how many more there are.
        if all.len() < MAX_SAID {
            all.push(d);
        }
    }
    c.asked.append(&mut files.asked.borrow_mut());
    c
}

fn too_large() -> String {
    let max = MAX_TEXT >> 20;
    format!("the file is larger than {max} MiB, so `zex lsp` checks nothing that needs it")
}

fn run(
    target: &Target,
    files: &Overlay,
    last: Option<Checked>,
    env: &Env,
    c: &mut Checked,
) -> Result<(), String> {
    let start = Instant::now();
    let kept = last.and_then(Kept::of);
    let Some((loaded, mut diags)) = load(target, files, kept.as_ref(), env, c)? else {
        return Ok(());
    };
    c.found = files.found.take();
    let paths = c.paths.clone();
    if diags.has_errors() {
        c.add(&loaded.sm, &paths, diags);
        c.known = Known::Loaded(Box::new(loaded));
        return Ok(());
    }
    let loading = start.elapsed();
    let theirs = loaded.theirs.clone();
    only_ours(&mut diags, &theirs);
    let (r, more) = zex_check::check_tables(loaded, target.mode());
    let bad = more.has_errors();
    c.said = more.list().iter().map(|d| d.span).collect();
    c.stage = if bad { Stage::Typed } else { Stage::Whole };
    diags.extend(more);
    let checking = start.elapsed() - loading;
    match r {
        Ok(t) => {
            c.add(&t.program.sm, &paths, diags);
            if !bad {
                let (facts, mut diags) = zex_own::check(&t.program);
                only_ours(&mut diags, &theirs);
                let owned = !diags.has_errors();
                c.said.extend(diags.list().iter().map(|d| d.span));
                c.add(&t.program.sm, &paths, diags);
                if owned {
                    let diags = in_zir(&t.program, &facts)?;
                    c.refused = diags.has_errors();
                    c.said.extend(diags.list().iter().map(|d| d.span));
                    c.add(&t.program.sm, &paths, diags);
                }
            }
            c.known = Known::Tables(Box::new(t));
        }
        Err(sm) => c.add(&sm, &paths, diags),
    }
    if env.times {
        let owning = start.elapsed() - loading - checking;
        eprintln!("load {loading:.1?}, check {checking:.1?}, own {owning:.1?}");
    }
    Ok(())
}

/// Errors that `zex check` only finds in the ZIR of the program, where types are
/// concrete: E0726, E0727, E0737 and E0439.
fn in_zir(p: &zex_check::Program, facts: &zex_own::OwnFacts) -> Result<Diags, String> {
    use zex_zir::Failed;
    let mut diags = Diags::default();
    match zex_zir::lower(p, facts).and_then(|m| zex_zir::verify(p, &m)) {
        Ok(()) => {}
        Err(Failed::TooMuch(d)) => diags.push(*d),
        Err(Failed::Refused(ds)) => ds.into_iter().for_each(|d| diags.push(d)),
        Err(Failed::Bugs(errs)) => {
            return Err(format!("internal error: {}", errs.join("; ")));
        }
    }
    Ok(diags)
}

/// Reads and parses. `None` if there's nothing to check, in which case the
/// errors have been reported.
fn load(
    target: &Target,
    files: &Overlay,
    kept: Option<&Kept>,
    env: &Env,
    c: &mut Checked,
) -> Result<Option<(Loaded, Diags)>, String> {
    let Some(opened) = open(target, files, env, c)? else {
        return Ok(None);
    };
    c.opened = Arc::new(opened);
    c.build = c.opened.build();
    let kept = kept.filter(|k| k.build == c.build);
    let (loaded, diags) = parse(target, files, &c.opened, kept)?;
    // The loader adds a file and its module at the same time, so they
    // have the same index.
    let paths = loaded.modules.iter();
    let paths = paths.map(|m| (!m.is_lib).then(|| real(&m.path)));
    c.paths = paths.collect();
    c.loaded(&loaded, &diags);
    Ok(Some((loaded, diags)))
}

impl Opened {
    /// Equal for equal builds.
    fn build(&self) -> String {
        let manifest = self.package.as_ref().map(|p| &p.manifest);
        format!("{manifest:?} {:?}", self.graph)
    }
}

/// `None` if there was an error, which has been reported.
fn open(
    target: &Target,
    files: &Overlay,
    env: &Env,
    c: &mut Checked,
) -> Result<Option<Opened>, String> {
    let toml = target.path.join("zex.toml");
    let package = match zex_check::open_package_from(&target.path, files) {
        Ok(p) => p,
        Err(Failed::Msg(m)) => return Err(m),
        Err(Failed::Said(sm, diags)) => {
            let toml = match target.is_file {
                true => files
                    .asked
                    .borrow()
                    .keys()
                    .find(|p| p.ends_with("zex.toml"))
                    .cloned(),
                false => Some(toml),
            };
            c.add(&sm, &[toml], diags);
            return Ok(None);
        }
    };
    let mut graph = None;
    if let Some(p) = package
        .as_ref()
        .filter(|p| !p.manifest.dependencies.is_empty())
    {
        match zex_pkg::resolve(&p.dir, &p.manifest, target.tests, &env.packages) {
            Ok(r) => {
                let hash = |f: &PathBuf| (real(f), None);
                c.asked.extend(r.files.iter().map(hash));
                graph = Some(r.graph);
            }
            Err(e) => {
                no_packages(p, e, files, c);
                return Ok(None);
            }
        }
    }
    Ok(Some(Opened { package, graph }))
}

pub fn parse(
    target: &Target,
    files: &dyn Files,
    opened: &Opened,
    kept: Option<&Kept>,
) -> Result<(Loaded, Diags), String> {
    let from = Sources {
        files,
        graph: opened.graph.as_ref(),
        parsed: kept.map(|k| k as &dyn Parsed),
    };
    let (path, cfg) = (&target.path, BuildCfg::default());
    zex_check::load_program(path, opened.package.as_ref(), from, target.mode(), cfg)
}

/// What a program would be with some texts replaced.
pub struct Looked {
    pub tables: Tables,
    pub paths: Vec<Option<PathBuf>>,
    pub theirs: Vec<bool>,
    /// The code of each error, with its module and place.
    pub errors: Vec<(&'static str, Span)>,
    /// It has syntax errors.
    pub broken: bool,
}

/// Checks a program to answer a request, not to report its errors.
pub fn look(target: &Target, docs: &Docs, tried: &Tried, env: &Env) -> Option<Looked> {
    let files = Overlay::new(docs, tried);
    let mut c = Checked::default();
    let (loaded, diags) = load(target, &files, None, env, &mut c).ok()??;
    let (t, more) = zex_check::check_tables(loaded, target.mode());
    let all = diags.list().iter().chain(more.list());
    let errors = all.filter(|d| d.is_error()).map(|d| (d.code, d.span));
    Some(Looked {
        tables: t.ok()?,
        paths: c.paths,
        theirs: c.theirs,
        errors: errors.collect(),
        broken: diags.has_errors(),
    })
}

/// The packages it needs aren't available, or `zex.lock` is wrong.
fn no_packages(p: &zex_check::Package, e: Problem, files: &Overlay, c: &mut Checked) {
    let toml = p.dir.join("zex.toml");
    let (code, message, help) = match e {
        Problem::At(sm, diags) => {
            // The files are `zex.toml` and `zex.lock`, in either order.
            let one = |d: &Diagnostic| d.span.file;
            let last = diags.list().iter().map(one).max().unwrap_or_default();
            let paths: Vec<_> = (0..=last.0)
                .map(|i| sm.file(FileId(i)).name.ends_with("zex.lock"))
                .map(|lock| {
                    Some(if lock {
                        p.dir.join("zex.lock")
                    } else {
                        toml.clone()
                    })
                })
                .collect();
            return c.add(&sm, &paths, diags);
        }
        Problem::Plain {
            code,
            message,
            help,
        } => (code, message, help),
    };
    // At the package mentioned in the message.
    let deps = &p.manifest.dependencies;
    let named = deps
        .iter()
        .find(|d| message.contains(&format!("`{}`", d.name)));
    let span = named
        .or(deps.first())
        .map_or(Span::default(), |d| d.name_span);
    let mut sm = SourceMap::new();
    sm.add(String::new(), files.read(&toml).unwrap_or_default());
    let mut d = Diagnostic::error(code, span, message);
    d.help = help;
    let mut diags = Diags::default();
    diags.push(d);
    c.add(&sm, &[Some(toml)], diags);
}

/// More than anyone would read. A file can have an error in every place.
const MAX_SAID: usize = 1000;

impl Checked {
    /// `paths` must be set already.
    pub fn loaded(&mut self, l: &Loaded, diags: &Diags) {
        self.whole = true;
        self.next_id = l.next_id;
        self.theirs = l.theirs.clone();
        self.unclean = diags.list().iter().map(|d| d.span.file).collect();
        for p in self.paths.iter().flatten() {
            self.files.entry(p.clone()).or_default();
        }
    }

    /// What we know about names, even if there are errors.
    pub fn tables(&mut self, mode: zex_check::Mode) -> Option<&Tables> {
        self.known = match std::mem::take(&mut self.known) {
            Known::Loaded(l) => match zex_check::check_tables(*l, mode).0 {
                Ok(t) => Known::Tables(Box::new(t)),
                Err(_) => Known::Nothing,
            },
            k => k,
        };
        match &self.known {
            Known::Tables(t) => Some(t),
            _ => None,
        }
    }

    /// `paths` has the path of each file in `sm`, except for the library.
    pub fn add(&mut self, sm: &SourceMap, paths: &[Option<PathBuf>], mut diags: Diags) {
        let mut left: HashMap<FileId, usize> = HashMap::new();
        for d in diags.list() {
            *left.entry(d.span.file).or_default() += 1;
        }
        // If there are too many, leave out the warnings first.
        let many = |f: FileId| left.get(&f).is_some_and(|n| *n > MAX_SAID);
        diags.sort_by_key(|d| {
            let last = many(d.span.file) && !d.is_error();
            (d.span.file, last, d.span.lo)
        });
        let mut texts: HashMap<FileId, Text> = HashMap::new();
        let mut count: HashMap<FileId, usize> = HashMap::new();
        for d in diags.list() {
            let file = d.span.file;
            let Some(Some(path)) = paths.get(file.0 as usize) else {
                if d.is_error() {
                    let (f, (line, col)) = (sm.file(file), sm.file(file).line_col(d.span.lo));
                    let at = format!(
                        "\nnote: the place is in the library, {}:{line}:{col}",
                        f.name
                    );
                    self.in_library.push((Some(d.code), told(d) + &at));
                }
                continue;
            };
            let n = count.entry(file).or_default();
            *n += 1;
            if *n > MAX_SAID {
                continue;
            }
            let t = texts
                .entry(file)
                .or_insert_with(|| Text::new(sm.file(file).text.clone()).unwrap_or_default());
            let range = t.pos(d.span.lo as usize)..t.pos(d.span.hi as usize);
            let mut message = told(d);
            let more = left.get(&file).map_or(0, |all| all - *n);
            if *n == MAX_SAID && more > 0 {
                message.push_str(&format!("\nand {more} more in this file"));
            }
            let severity = if d.is_error() { 1 } else { 2 };
            let v = said(range, severity, Some(d.code), message);
            self.files.entry(path.clone()).or_default().list.push(v);
        }
    }
}

/// The text of a diagnostic, including its notes and help.
fn told(d: &Diagnostic) -> String {
    // `zex check` prints these on two lines, and some start the same way.
    let title = codes::title(d.code);
    let mut message = match &*d.label {
        "" => title.to_string(),
        l if l.starts_with(title) => l.to_string(),
        l => format!("{title}: {l}"),
    };
    for n in &d.notes {
        message.push_str(&format!("\nnote: {n}"));
    }
    if let Some(h) = &d.help {
        message.push_str(&format!("\nhelp: {h}"));
    }
    message
}

fn said(range: std::ops::Range<Pos>, severity: i64, code: Option<&str>, message: String) -> Value {
    let (start, end) = (pos(range.start), pos(range.end));
    let mut v = map([
        ("range", map([("start", start), ("end", end)])),
        ("severity", severity.into()),
        ("source", "zex".into()),
        ("message", message.into()),
    ]);
    if let (Value::Map(m), Some(c)) = (&mut v, code) {
        m.insert("code".into(), c.into());
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::quick::{Base, Bases};
    use crate::{complete, names::Names};

    /// Pseudorandom numbers, always the same sequence.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 >> 11) as usize % n.max(1)
        }
    }

    fn env() -> Env {
        Env {
            version: String::new(),
            packages: zex_pkg::Options::from_env(),
            stack: zex_syntax::limits::STACK,
            quiet: crate::QUIET,
            calm: crate::CALM,
            slow: crate::SLOW,
            times: false,
            stuck: None,
        }
    }

    /// Moves, duplicates or removes a line, or removes or duplicates a word. Half
    /// of the time, replaces a name with another one instead, and the result
    /// usually still parses.
    fn edited(text: &str, r: &mut Rng) -> String {
        let part = |c: char| c.is_alphanumeric() || c == '_';
        let names: Vec<&str> = text.split(|c| !part(c)).filter(|w| !w.is_empty()).collect();
        if !names.is_empty() && r.below(2) == 0 {
            let (old, new) = (names[r.below(names.len())], names[r.below(names.len())]);
            let at = old.as_ptr() as usize - text.as_ptr() as usize;
            return format!("{}{new}{}", &text[..at], &text[at + old.len()..]);
        }
        let mut lines: Vec<String> = text.lines().map(String::from).collect();
        if lines.is_empty() {
            return "fc main() {}\n".into();
        }
        let (i, j) = (r.below(lines.len()), r.below(lines.len()));
        match r.below(6) {
            0 => drop(lines.remove(i)),
            1 => lines.insert(j, lines[i].clone()),
            2 => lines.swap(i, j),
            3 => lines.insert(i, "// 😀".into()),
            k => {
                let words: Vec<&str> = lines[i].split_inclusive(' ').collect();
                let w = r.below(words.len());
                let mut words: Vec<&str> = words;
                match (k, words.get(w).copied()) {
                    (_, None) => {}
                    (4, _) => drop(words.remove(w)),
                    (_, Some(x)) => words.insert(w, x),
                }
                lines[i] = words.concat();
            }
        }
        lines.join("\n") + "\n"
    }

    fn files(target: &Target) -> Vec<PathBuf> {
        if target.is_file {
            return vec![target.path.clone()];
        }
        let src = std::fs::read_dir(target.path.join("src")).unwrap();
        let all = src.map(|e| real(&e.unwrap().path()));
        let mut all: Vec<PathBuf> = all.filter(|p| p.is_file()).collect();
        // The order of a directory depends on the system, and with a different order the
        // same seed would produce different edits.
        all.sort();
        all
    }

    #[derive(Default, Debug)]
    struct Count {
        with_errors: usize,
        without: usize,
        /// Edits answered by checking only the functions they're in, and how many of those
        /// changed the diagnostics.
        quick: usize,
        news: usize,
        not_quick: usize,
    }

    /// Reusing modules, or checking only the functions that an edit is in,
    /// must give the same diagnostics as checking from scratch, whatever
    /// was typed before.
    #[test]
    fn what_was_kept_changes_nothing() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
        let mut targets: Vec<Target> = Vec::new();
        for d in ["run", "fail", "zir_borrow", "lsp"] {
            for e in std::fs::read_dir(dir.join(d)).unwrap() {
                let path = real(&e.unwrap().path());
                let is_file = path.extension().is_some_and(|e| e == "zex");
                if is_file || path.join("zex.toml").is_file() && path.join("src").is_dir() {
                    let text = std::fs::read_to_string(&path).unwrap_or_default();
                    for tests in [false, true] {
                        // Makes no difference for a file without tests.
                        if !tests || !is_file || text.contains("\ntest ") {
                            targets.push(Target {
                                is_file,
                                tests,
                                path: path.clone(),
                            });
                        }
                    }
                }
            }
        }
        targets.sort();
        let targets = &targets;
        let number = |k: &str, or: u64| {
            let v = std::env::var(k).ok();
            v.map_or(or, |v| v.parse().unwrap())
        };
        let (first, count) = (number("ZEX_SEED", 1), number("ZEX_EDITS", 400) / 8);
        let all = std::thread::scope(|s| {
            let one = |seed| s.spawn(move || sequences(targets, seed, count as usize));
            let all: Vec<_> = (first..first + 8).map(one).collect();
            let all = all.into_iter().map(|t| t.join().unwrap());
            all.fold(Count::default(), |a, b| Count {
                with_errors: a.with_errors + b.with_errors,
                without: a.without + b.without,
                quick: a.quick + b.quick,
                news: a.news + b.news,
                not_quick: a.not_quick + b.not_quick,
            })
        });
        println!("{all:?}");
        let n = count as usize;
        assert!(all.with_errors > 4 * n && all.without > 3 * n / 2);
        assert!(all.quick > 12 * n && all.news > 2 * n && all.not_quick > n);
    }

    /// An edit in one function affects whether another one is correct if it turns a
    /// type parameter into a view. Only a full check finds that.
    #[test]
    fn what_depends_on_all_functions() {
        let start = "fc mk(): [int] { [1, 2] }\n";
        let params = "view type V<T> {\n    mut x: T?\n    fc set(mut self, y: T) { self.x = y }\n}\n\
            fc main() {\n    fix ys = mk()\n    var a: int? = none\n    fix n = 1\n    var v = V<int>(x: mut a)\n    v.set(n)\n    print(ys.len())\n}\n";
        let dir = std::env::temp_dir().join(format!("zex-all-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = real(&dir).join("a.zex");
        let views = params
            .replace("var a: int?", "var a: Slice<int>?")
            .replace("V<int>", "V<Slice<int>>")
            .replace("set(n)", "set(ys.view())");
        let t = Target {
            is_file: true,
            tests: false,
            path: path.clone(),
        };
        let docs = |text: &str| {
            let doc = Doc {
                uri: String::new(),
                version: 1,
                large: false,
                text: Text::new(text.into()).map(Arc::new),
            };
            Docs::from([(path.clone(), doc)])
        };
        let said =
            |c: &Checked| -> Vec<Vec<Value>> { c.files.values().map(|s| s.list.clone()).collect() };
        let texts = [params, &views].map(|t| format!("{start}{t}"));
        std::fs::write(&path, &texts[0]).unwrap();
        let mut differ = 0;
        for (a, b) in [(0, 1), (1, 0), (0, 0), (1, 1)] {
            let (a, b) = (docs(&texts[a]), docs(&texts[b]));
            let mut first = check(&t, &a, None, &env());
            let mut bases = Bases::default();
            bases.add(Base::of(&mut first, 0).unwrap());
            let anew = check(&t, &b, None, &env());
            differ += usize::from(said(&first) != said(&anew));
            match bases.check(&t, &b, 0) {
                Some(q) => assert_eq!(said(&q), said(&anew)),
                None => differ += 100,
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        // Three of the four have a view for `T`.
        assert_eq!(differ, 302);
    }

    /// Whether a call lends a value containing a `Cell` by copying it (E0735) depends
    /// on the bodies of the generic functions it reaches. So these keep their bodies
    /// when another function is edited, and an edit in one of them can't be answered by
    /// checking only the function it's in.
    #[test]
    fn what_depends_on_generic_functions() {
        let lends = "type Node {\n    c: Cell<int>\n}\n\
            fc is<T>(x: T?): bool { x != none }\n\
            fc one<T>(x: T): bool { is(x) }\n\
            fc main() {\n    fix x = Node(c: Cell(1))\n    print(one(x))\n}\n";
        let more = lends.replace("print(one(x))", "print(one(x))\n    print(2)");
        let not = lends.replace("{ is(x) }", "{ false }");
        let dir = std::env::temp_dir().join(format!("zex-generic-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = real(&dir).join("a.zex");
        let t = Target::alone(&path);
        let docs = |text: &str| {
            let doc = Doc {
                uri: String::new(),
                version: 1,
                large: false,
                text: Text::new(text.into()).map(Arc::new),
            };
            Docs::from([(path.clone(), doc)])
        };
        let said =
            |c: &Checked| -> Vec<Vec<Value>> { c.files.values().map(|s| s.list.clone()).collect() };
        let texts = [lends, &more, &not];
        std::fs::write(&path, texts[0]).unwrap();
        let mut answered = Vec::new();
        for (a, b) in [(0, 1), (1, 0), (0, 2), (2, 0), (1, 2), (2, 1)] {
            let (da, db) = (docs(texts[a]), docs(texts[b]));
            let mut first = check(&t, &da, None, &env());
            let mut bases = Bases::default();
            bases.add(Base::of(&mut first, 0).unwrap());
            let anew = check(&t, &db, None, &env());
            let errors = |c: &Checked| format!("{:?}", said(c)).matches("E0735").count();
            assert_eq!(errors(&anew), if b == 2 { 0 } else { 1 }, "{a} {b}");
            if let Some(q) = bases.check(&t, &db, 0) {
                assert_eq!(said(&q), said(&anew), "{a} {b}");
                answered.push((a, b));
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        // An edit in `main` alone gets an answer, one in `one` doesn't.
        assert_eq!(answered, [(0, 1), (1, 0)]);
    }

    /// Prints what only one of them has, and the texts for inspection.
    fn differ(t: &Target, docs: &Docs, a: &[(PathBuf, Vec<Value>)], b: &[(PathBuf, Vec<Value>)]) {
        let flat = |x: &[(PathBuf, Vec<Value>)]| -> Vec<String> {
            let one = |(p, l): &(PathBuf, Vec<Value>)| {
                let p = p.display().to_string();
                l.iter()
                    .map(move |d| format!("{p} {d}"))
                    .collect::<Vec<_>>()
            };
            x.iter().flat_map(one).collect()
        };
        let (a, b) = (flat(a), flat(b));
        for d in a.iter().filter(|d| !b.contains(d)) {
            println!("{}: only here {d}", t.path.display());
        }
        for d in b.iter().filter(|d| !a.contains(d)) {
            println!("{}: missing {d}", t.path.display());
        }
        for (p, d) in docs {
            let text = d.text.as_ref().map(|t| t.as_str()).unwrap_or_default();
            println!("--- {}\n{text}", p.display());
        }
    }

    fn sequences(targets: &[Target], seed: u64, count: usize) -> Count {
        let env = env();
        let mut r = Rng(seed * 7);
        let mut counted = Count::default();
        let in_run = |t: &&Target| t.path.parent().is_some_and(|d| d.ends_with("tests/run"));
        let right: Vec<&Target> = targets.iter().filter(in_run).collect();
        for n in 0..count {
            // Weight the few packages higher than the many files, most of
            // which have errors.
            let packages = targets.partition_point(|t| !t.is_file);
            let t = match n % 4 {
                0 => &targets[r.below(packages)],
                1 => right[r.below(right.len())],
                _ => &targets[r.below(targets.len())],
            };
            // Uses the same stack size as `zex lsp`, which some files in tests/fail
            // need. If the stack is too small the process dies with a message that
            // includes the thread's name.
            let name = format!("{} {seed} {n}", t.path.display());
            let thread = std::thread::Builder::new().name(name);
            let (env, r, counted) = (&env, &mut r, &mut counted);
            let done = std::thread::scope(|s| {
                let run = move || sequence(t, (seed, n), env, r, counted);
                let run = thread.stack_size(env.stack).spawn_scoped(s, run);
                run.unwrap().join()
            });
            done.unwrap_or_else(|e| std::panic::resume_unwind(e));
        }
        counted
    }

    /// Applies eight edits to one target.
    fn sequence(t: &Target, (seed, n): (u64, usize), env: &Env, r: &mut Rng, counted: &mut Count) {
        let files = files(t);
        let mut docs = Docs::new();
        let mut last = None;
        let mut bases = Bases::default();
        let mut before = Vec::new();
        let mut disk = 0;
        for step in 0..8 {
            let path = &files[r.below(files.len())];
            let old = docs.get(path).and_then(|d: &Doc| d.text.as_ref());
            let old = old.map_or_else(
                || std::fs::read_to_string(path).unwrap(),
                |t| t.as_str().to_string(),
            );
            // Go back to the file on disk every now and then.
            if step == 3 && docs.remove(path).is_some() {
                disk += 1;
            } else {
                let doc = Doc {
                    uri: String::new(),
                    version: step,
                    large: false,
                    text: Text::new(edited(&old, r)).map(Arc::new),
                };
                docs.insert(path.clone(), doc);
            }
            let anew = check(t, &docs, None, env);
            let said = |c: &Checked| -> Vec<(PathBuf, Vec<Value>)> {
                let all = c.files.iter();
                all.map(|(p, s)| (p.clone(), s.list.clone())).collect()
            };
            let now = said(&anew);
            if step > 0 {
                match bases.check(t, &docs, disk) {
                    Some(q) => {
                        let q = said(&q);
                        if q != now {
                            differ(t, &docs, &q, &now);
                            panic!("quick: {seed} {n}.{step} {t:?}");
                        }
                        counted.quick += 1;
                        counted.news += usize::from(now != before);
                    }
                    None => counted.not_quick += 1,
                }
            }
            before = now.clone();
            // We don't check the whole program after every edit.
            if step > 0 && r.below(3) > 0 {
                continue;
            }
            let kept = check(t, &docs, last, env);
            assert_eq!(said(&kept), now, "{seed} {n}.{step} {t:?}");
            let errors = kept.files.values().any(|s| !s.list.is_empty());
            *(if errors {
                &mut counted.with_errors
            } else {
                &mut counted.without
            }) += 1;
            let mut kept = kept;
            if let Some(b) = Base::of(&mut kept, disk) {
                bases.add(b);
            }
            // Requests in between must not change anything either.
            if r.below(2) == 0 {
                ask(t, &mut kept, &bases, path, &docs, r);
            }
            last = Some(kept);
        }
    }

    fn ask(t: &Target, c: &mut Checked, b: &Bases, path: &Path, docs: &Docs, r: &mut Rng) {
        let Some(text) = docs.get(path).and_then(|d| d.text.as_ref()) else {
            return;
        };
        let text = text.as_str();
        let at = (0..=r.below(text.len())).rev();
        let at = { at }.find(|i| text.is_char_boundary(*i)).unwrap();
        if let Some(a) = complete::at_name(text, at) {
            for _ in 0..2 {
                b.look(t, (path, &a.text, a.at), docs, |t, m| {
                    complete::items(t, m, &a.name, path)
                });
            }
        }
        if let Some(t) = c.tables(t.mode()) {
            Names::new(t);
        }
    }
}
