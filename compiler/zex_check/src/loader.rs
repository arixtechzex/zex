//! Finds the package root, reads and parses every module reachable from the entry
//! file, and detects circular imports (spec §13).

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use zex_syntax::ast::*;
use zex_syntax::build::{eval_cond, host_arch, host_os, BuildCfg, Tier};
use zex_syntax::graph::{Edge, PackageGraph, PackageNode};
use zex_syntax::manifest::{self, Manifest};
use zex_syntax::parser::parse_module_with;
use zex_syntax::{limits, Diagnostic, Diags, FileId, SourceMap, Span};

use crate::program::{ModInfo, ModRef};
use crate::tier;

/// Standard modules with items built into the compiler.
pub const STD_MODULES: &[&str] = &["math", "io", "env", "time", "test", "mem"];

/// Library modules written in Zex, from `lib/`.
pub const LIB: &[(&str, &str)] = &[
    (
        "alloc.region",
        include_str!("../../../lib/alloc/region.zex"),
    ),
    ("core.count", include_str!("../../../lib/core/count.zex")),
    ("core.mem", include_str!("../../../lib/core/mem.zex")),
    ("alloc.str", include_str!("../../../lib/alloc/str.zex")),
    ("prelude", include_str!("../../../lib/prelude.zex")),
    ("alloc.block", include_str!("../../../lib/alloc/block.zex")),
    ("alloc.list", include_str!("../../../lib/alloc/list.zex")),
    (
        "alloc.shared",
        include_str!("../../../lib/alloc/shared.zex"),
    ),
    ("alloc.text", include_str!("../../../lib/alloc/text.zex")),
    ("core.atomic", include_str!("../../../lib/core/atomic.zex")),
    ("core.char", include_str!("../../../lib/core/char.zex")),
    (
        "core.unicode",
        include_str!("../../../lib/core/unicode.zex"),
    ),
    ("alloc.map", include_str!("../../../lib/alloc/map.zex")),
    ("core.fmt", include_str!("../../../lib/core/fmt.zex")),
    ("core.int", include_str!("../../../lib/core/int.zex")),
    ("core.ops", include_str!("../../../lib/core/ops.zex")),
    ("core.parse", include_str!("../../../lib/core/parse.zex")),
    ("core.ptr", include_str!("../../../lib/core/ptr.zex")),
    ("core.value", include_str!("../../../lib/core/value.zex")),
    ("std.c", include_str!("../../../lib/std/c.zex")),
    ("std.mem", include_str!("../../../lib/std/mem.zex")),
    (
        "std.collections",
        include_str!("../../../lib/std/collections.zex"),
    ),
    ("std.env", include_str!("../../../lib/std/env.zex")),
    ("std.fs", include_str!("../../../lib/std/fs.zex")),
    ("std.hash", include_str!("../../../lib/std/hash.zex")),
    ("std.io", include_str!("../../../lib/std/io.zex")),
    ("std.path", include_str!("../../../lib/std/path.zex")),
    ("std.net", include_str!("../../../lib/std/net.zex")),
    ("std.proc", include_str!("../../../lib/std/proc.zex")),
    ("std.time", include_str!("../../../lib/std/time.zex")),
    ("std.par", include_str!("../../../lib/std/par.zex")),
    ("std.rand", include_str!("../../../lib/std/rand.zex")),
    ("std.rt", include_str!("../../../lib/std/rt.zex")),
    ("std.rt.arm", include_str!("../../../lib/std/rt/arm.zex")),
    (
        "std.rt.channel",
        include_str!("../../../lib/std/rt/channel.zex"),
    ),
    ("std.rt.job", include_str!("../../../lib/std/rt/job.zex")),
    (
        "std.rt.local",
        include_str!("../../../lib/std/rt/local.zex"),
    ),
    (
        "std.rt.spread",
        include_str!("../../../lib/std/rt/spread.zex"),
    ),
    ("std.rt.task", include_str!("../../../lib/std/rt/task.zex")),
    ("std.sync", include_str!("../../../lib/std/sync.zex")),
    (
        "std.sync_map",
        include_str!("../../../lib/std/sync_map.zex"),
    ),
    ("std.base32", include_str!("../../../lib/std/base32.zex")),
    ("std.base58", include_str!("../../../lib/std/base58.zex")),
    ("std.base64", include_str!("../../../lib/std/base64.zex")),
    ("std.base85", include_str!("../../../lib/std/base85.zex")),
    ("std.breaker", include_str!("../../../lib/std/breaker.zex")),
    ("std.cache", include_str!("../../../lib/std/cache.zex")),
    (
        "std.compress",
        include_str!("../../../lib/std/compress.zex"),
    ),
    ("std.cookie", include_str!("../../../lib/std/cookie.zex")),
    ("std.db.sql", include_str!("../../../lib/std/db/sql.zex")),
    (
        "std.db.value",
        include_str!("../../../lib/std/db/value.zex"),
    ),
    ("std.decimal", include_str!("../../../lib/std/decimal.zex")),
    ("std.hex", include_str!("../../../lib/std/hex.zex")),
    ("std.html", include_str!("../../../lib/std/html.zex")),
    ("std.http", include_str!("../../../lib/std/http.zex")),
    (
        "std.http.conditional",
        include_str!("../../../lib/std/http/conditional.zex"),
    ),
    (
        "std.http.date",
        include_str!("../../../lib/std/http/date.zex"),
    ),
    (
        "std.http.form",
        include_str!("../../../lib/std/http/form.zex"),
    ),
    (
        "std.http.jar",
        include_str!("../../../lib/std/http/jar.zex"),
    ),
    (
        "std.http.negotiate",
        include_str!("../../../lib/std/http/negotiate.zex"),
    ),
    (
        "std.http.range",
        include_str!("../../../lib/std/http/range.zex"),
    ),
    (
        "std.http.redirect",
        include_str!("../../../lib/std/http/redirect.zex"),
    ),
    (
        "std.http.router",
        include_str!("../../../lib/std/http/router.zex"),
    ),
    ("std.json", include_str!("../../../lib/std/json.zex")),
    ("std.metrics", include_str!("../../../lib/std/metrics.zex")),
    (
        "std.multipart",
        include_str!("../../../lib/std/multipart.zex"),
    ),
    (
        "std.punycode",
        include_str!("../../../lib/std/punycode.zex"),
    ),
    (
        "std.quoted_printable",
        include_str!("../../../lib/std/quoted_printable.zex"),
    ),
    (
        "std.ratelimit",
        include_str!("../../../lib/std/ratelimit.zex"),
    ),
    ("std.retry", include_str!("../../../lib/std/retry.zex")),
    ("std.steady", include_str!("../../../lib/std/steady.zex")),
    (
        "std.time_calendar",
        include_str!("../../../lib/std/time_calendar.zex"),
    ),
    ("std.url", include_str!("../../../lib/std/url.zex")),
    ("std.regex", include_str!("../../../lib/std/regex.zex")),
    ("std.toml", include_str!("../../../lib/std/toml.zex")),
    ("std.csv", include_str!("../../../lib/std/csv.zex")),
    ("std.cli", include_str!("../../../lib/std/cli.zex")),
    ("std.text", include_str!("../../../lib/std/text.zex")),
    ("std.thread", include_str!("../../../lib/std/thread.zex")),
    ("std.test", include_str!("../../../lib/std/test.zex")),
];

/// For tests only (feature `internal-switches`): with `ZEX_LIB_IMPORTS` set,
/// programs can import the `alloc` modules, which lets a test call their functions
/// directly. The released `zex` doesn't have this switch.
#[cfg(feature = "internal-switches")]
fn library_imports() -> bool {
    std::env::var_os("ZEX_LIB_IMPORTS").is_some()
}

#[cfg(not(feature = "internal-switches"))]
fn library_imports() -> bool {
    false
}

/// Library modules that only other library modules can import.
pub const HIDDEN: &[&str] = &[
    "core.char",
    "core.count",
    "core.int",
    "core.mem",
    "core.parse",
    "core.unicode",
    "core.value",
    "alloc.block",
    "alloc.shared",
    "alloc.text",
    "std.rt.arm",
    "std.rt.channel",
    "std.rt.job",
    "std.rt.local",
    "std.rt.spread",
    "std.rt.task",
    "std.sync_map",
    "std.time_calendar",
];

/// Library modules loaded into every program. They declare types that can be
/// used without an import.
const ALWAYS: &[&str] = &[
    "prelude",
    "core.char",
    "core.int",
    "core.ptr",
    "alloc.str",
    "alloc.list",
    "alloc.map",
    "alloc.shared",
];

/// The library module with `Task` and the functions behind `spawn`. Programs that
/// use either get it without an import.
pub const TASKS: &str = "std.rt.task";

/// The library module with `Channel`, `Sender`, `Receiver` and the functions behind
/// `select`. Loaded together with [`TASKS`].
pub const CHANNELS: &str = "std.rt.channel";

const PROC: &str = "std.proc";

/// Modules that are parsed again with `build.tasks`, see [`Loader::with_tasks`].
const AGAIN: [&str; 4] = ["alloc.block", "alloc.region", "std.test", PROC];

/// A program that loads neither of these has a single thread and no tasks.
pub const STARTERS: [&str; 2] = [TASKS, "std.thread"];

/// Where source files come from: the disk or, in a language server, the editor if
/// it has the file open.
pub trait Files {
    fn read(&self, path: &Path) -> std::io::Result<String>;
    /// Whether the file exists and isn't a directory.
    fn exists(&self, path: &Path) -> bool;
    /// Size of the file in bytes, before reading it. 0 if unknown.
    fn len(&self, path: &Path) -> u64 {
        std::fs::metadata(path).map_or(0, |m| m.len())
    }
}

pub struct Disk;

impl Files for Disk {
    fn read(&self, path: &Path) -> std::io::Result<String> {
        std::fs::read_to_string(path)
    }

    fn exists(&self, path: &Path) -> bool {
        path.is_file()
    }
}

/// Previously parsed modules, for a language server. Most files haven't changed
/// since the last check.
pub trait Parsed {
    /// The module parsed from exactly this text, as this file and for the same build,
    /// if there is one. It had no errors and no warnings. `key` is the full path of the
    /// file, or `<...>` with the name of a library module.
    fn take(&self, key: &Path, text: &str, file: FileId) -> Option<Module>;
    /// The first node id that none of these modules use.
    fn next_id(&self) -> u32;
}

/// What a program is loaded from.
#[derive(Clone, Copy)]
pub struct Sources<'a> {
    pub files: &'a dyn Files,
    /// The packages of the build. Without it, there's only the one being built.
    pub graph: Option<&'a PackageGraph>,
    pub parsed: Option<&'a dyn Parsed>,
}

impl Default for Sources<'_> {
    fn default() -> Self {
        Sources {
            files: &Disk,
            graph: None,
            parsed: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Run,
    Check,
    Test,
}

pub struct Loaded {
    pub sm: SourceMap,
    pub modules: Vec<ModInfo>,
    /// The modules where a program can start. Usually one, but `zex check` on a package
    /// has one for each of its programs, and a library has none.
    pub roots: Vec<usize>,
    pub next_id: u32,
    /// Per module: (item index, what the import refers to). `None` if the import
    /// couldn't be resolved, which has already been reported.
    pub imports: Vec<Vec<(usize, Option<ModRef>)>>,
    /// Modules whose tests run under `zex test`.
    pub test_modules: Vec<usize>,
    /// Per module: whether it belongs to a package other than the one being built.
    pub theirs: Vec<bool>,
    /// `c_char` is unsigned on the target (spec §23).
    pub c_char_unsigned: bool,
}

struct Loader<'a> {
    sm: SourceMap,
    modules: Vec<ModInfo>,
    next_id: u32,
    diags: Diags,
    imports: Vec<Vec<(usize, Option<ModRef>)>>,
    by_path: HashMap<PathBuf, usize>,
    /// Library modules loaded so far, by their name in `LIB`.
    lib_by_name: HashMap<String, usize>,
    on_stack: Vec<usize>,
    /// The package being built, followed by the others. Empty for a standalone file.
    units: Vec<Unit<'a>>,
    /// Per module: its package, as an index into `units`.
    unit_of: Vec<Option<usize>>,
    files: &'a dyn Files,
    parsed: Option<&'a dyn Parsed>,
    cwd: PathBuf,
    /// The build that `@if` and `const if` are evaluated for (spec §25.3) in files that
    /// don't belong to a package.
    cfg: BuildCfg,
}

/// A package as the loader sees it.
struct Unit<'a> {
    dir: PathBuf,
    manifest: &'a Manifest,
    deps: &'a [Edge],
    cfg: BuildCfg,
    /// Prefix for the names of its modules: empty in the package being built, name and
    /// major version in all others. `@` can't appear in a Zex name, so modules from two
    /// packages never have the same name.
    prefix: String,
    /// The directory to show for its files, if not the real one.
    shown: Option<PathBuf>,
}

impl<'a> Unit<'a> {
    fn new(dir: &Path, manifest: &'a Manifest, deps: &'a [Edge], cfg: BuildCfg) -> Unit<'a> {
        Unit {
            dir: dir.to_path_buf(),
            manifest,
            deps,
            cfg: BuildCfg {
                deny_unsafe: manifest.deny_unsafe,
                tier: manifest.tier,
                features: Some(kept(&manifest.features)),
                ..cfg
            },
            prefix: String::new(),
            shown: None,
        }
    }

    /// A dependency of the package being built. Its own tests are left out.
    fn needed(n: &'a PackageNode, cwd: &Path, cfg: BuildCfg) -> Unit<'a> {
        let (m, v) = (&n.manifest, &n.manifest.version);
        let cfg = BuildCfg {
            test: false,
            strict: false,
            ..cfg
        };
        Unit {
            prefix: format!("{}@{}", m.name, v.major),
            shown: match n.fetched {
                true => Some(format!("{}-{v}", m.name).into()),
                false => relative(&n.dir, cwd),
            },
            ..Unit::new(&n.dir, m, &n.deps, cfg)
        }
    }

    fn src(&self) -> PathBuf {
        self.dir.join("src")
    }

    fn file_of(&self, path: &[&str]) -> PathBuf {
        let mut file = self.src();
        file.extend(path);
        file.with_extension("zex")
    }
}

/// The features in the form `BuildCfg` needs. They're never freed, but equal ones
/// are stored only once, so a language server doesn't keep leaking them.
fn kept(features: &[(String, bool)]) -> &'static [(String, bool)] {
    static ALL: Mutex<Vec<&'static [(String, bool)]>> = Mutex::new(Vec::new());
    let mut all = ALL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = all.iter().find(|f| **f == features) {
        return f;
    }
    let f: &[_] = Box::leak(features.to_vec().into_boxed_slice());
    all.push(f);
    f
}

/// Path of `dir` relative to `cwd`, if they have a common ancestor
/// other than the root.
fn relative(dir: &Path, cwd: &Path) -> Option<PathBuf> {
    let up = cwd.ancestors().position(|a| dir.starts_with(a))?;
    let base = cwd.ancestors().nth(up)?;
    base.parent()?;
    let mut out: PathBuf = std::iter::repeat_n("..", up).collect();
    out.push(dir.strip_prefix(base).ok()?);
    Some(out)
}

/// A package: a directory with `zex.toml` and `src/`.
pub struct Package {
    pub dir: PathBuf,
    pub manifest: Manifest,
}

impl Package {
    pub fn src(&self) -> PathBuf {
        self.dir.join("src")
    }

    /// The programs of the package, by name: `src/main.zex`, which is named after the
    /// package, and every file in `src/bin/`.
    pub fn programs(&self) -> Vec<(String, PathBuf)> {
        let main = self.src().join("main.zex");
        let mut out = Vec::new();
        if main.is_file() {
            out.push((self.manifest.name.clone(), main));
        }
        let mut bins: Vec<PathBuf> = std::fs::read_dir(self.src().join("bin"))
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "zex"))
            .collect();
        bins.sort();
        for p in bins {
            let name = p.file_stem().unwrap_or_default().to_string_lossy();
            out.push((name.into_owned(), p));
        }
        out
    }

    /// The files whose tests `zex test` runs, in order.
    pub fn test_files(&self) -> Vec<PathBuf> {
        let mut out = Vec::new();
        collect_zex_files(&self.src(), &mut out);
        collect_zex_files(&self.dir.join("tests"), &mut out);
        out
    }
}

/// Why a program couldn't be loaded.
pub enum Failed {
    Msg(String),
    /// Errors in `zex.toml`.
    Said(SourceMap, Diags),
}

impl From<String> for Failed {
    fn from(s: String) -> Failed {
        Failed::Msg(s)
    }
}

fn too_large(file: FileId, len: u64, most: u64) -> Diagnostic {
    let msg = format!("this file has {len} bytes, and it can have at most {most}");
    Diagnostic::error("E0215", Span::new(file, 0, 0), msg)
}

/// Reads a file, or returns its length if that's over `most`, without reading it
/// from disk. The limit applies to text open in an editor as well.
fn read_within(files: &dyn Files, path: &Path, most: u64) -> std::io::Result<Result<String, u64>> {
    let len = files.len(path);
    if len > most {
        return Ok(Err(len));
    }
    let text = files.read(path)?;
    match text.len() as u64 {
        len if len > most => Ok(Err(len)),
        _ => Ok(Ok(text)),
    }
}

/// The package at `target`, or the one `target` belongs to.
pub fn open_package(target: &Path) -> Result<Option<Package>, Failed> {
    open_package_from(target, &Disk)
}

pub fn open_package_from(target: &Path, files: &dyn Files) -> Result<Option<Package>, Failed> {
    let is_one = |d: &Path| d.join("zex.toml").is_file() && d.join("src").is_dir();
    let full = canon(target);
    let dir = if target.is_dir() {
        if !is_one(&full) {
            let shown = target.display();
            return Err(format!("{shown} is not a package (no zex.toml and src/)").into());
        }
        full
    } else if files.exists(target) {
        let found = full.ancestors().skip(1).find(|d| is_one(d));
        match found {
            Some(d) if full.starts_with(d.join("src")) || full.starts_with(d.join("tests")) => {
                d.to_path_buf()
            }
            _ => return Ok(None),
        }
    } else {
        return Err(format!("{} does not exist", target.display()).into());
    };
    let toml = dir.join("zex.toml");
    let text = read_within(files, &toml, limits::MANIFEST_BYTES).map_err(|e| match e.kind() {
        ErrorKind::InvalidData => format!("{} is not UTF-8", toml.display()),
        _ => format!("cannot read {}: {e}", toml.display()),
    })?;
    let text = match text {
        Ok(t) => t,
        Err(len) => {
            let (mut sm, mut diags) = (SourceMap::new(), Diags::default());
            let file = sm.add(shown_path(&toml, &cwd()), String::new());
            diags.push(too_large(file, len, limits::MANIFEST_BYTES));
            return Err(Failed::Said(sm, diags));
        }
    };
    let mut sm = SourceMap::new();
    let mut diags = Diags::default();
    let file = sm.add(shown_path(&toml, &cwd()), zex_syntax::toml::stars(&text));
    let manifest = manifest::read(&text, file, &mut diags);
    for (f, span) in &manifest.c_sources {
        // The C compiler hands the bare file name to its own frontend, which treats a
        // name starting with `@` as a response file (a file with flags). Putting `./`
        // in front doesn't help.
        let name = Path::new(f).file_name().map(|n| n.to_string_lossy());
        let msg = if !f.ends_with(".c") {
            "a C source ends in `.c`"
        } else if name.is_some_and(|n| n.starts_with(['@', '-'])) {
            "the name of a C source cannot start with `@` or `-`: the C compiler would take it for a file of flags or a flag"
        } else if !dir.join(f).is_file() {
            "there is no such file in the package"
        } else {
            continue;
        };
        diags.error("E1003", *span, msg);
    }
    for (f, span) in &manifest.c_include {
        if !dir.join(f).is_dir() {
            diags.error("E1003", *span, "there is no such directory in the package");
        }
    }
    if diags.has_errors() {
        return Err(Failed::Said(sm, diags));
    }
    let p = Package { dir, manifest };
    let names: Vec<String> = p.programs().into_iter().map(|p| p.0).collect();
    if let Some(n) = names.iter().skip(1).find(|n| **n == names[0]) {
        return Err(format!("src/main.zex and src/bin/{n}.zex are both the program `{n}`").into());
    }
    Ok(Some(p))
}

fn cwd() -> PathBuf {
    std::env::current_dir()
        .map(|c| canon(&c))
        .unwrap_or_default()
}

fn shown_path(path: &Path, cwd: &Path) -> String {
    let full = canon(path);
    let rel = full.strip_prefix(cwd).unwrap_or(path);
    rel.to_string_lossy().to_string()
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

impl Loader<'_> {
    fn module_name(&self, full: &Path, unit: Option<usize>) -> String {
        let Some(u) = unit.map(|u| &self.units[u]) else {
            return match full.file_stem() {
                Some(s) => s.to_string_lossy().into_owned(),
                None => String::new(),
            };
        };
        // Files in `tests/` keep the directory in their name.
        let rel = full
            .strip_prefix(u.src())
            .or_else(|_| full.strip_prefix(&u.dir))
            .unwrap_or(full);
        let name = rel.with_extension("").to_string_lossy().replace('/', ".");
        match (u.prefix.as_str(), name.as_str()) {
            ("", _) => name,
            (p, "lib") => p.to_string(),
            (p, _) => format!("{p}.{name}"),
        }
    }

    /// Loads the library module `name`, unless it's already loaded. Returns its index,
    /// or `None` if there's no library module of that name written in Zex.
    fn lib(&mut self, name: &str) -> Result<Option<usize>, String> {
        let Some((_, src)) = LIB.iter().find(|(n, _)| *n == name) else {
            return Ok(None);
        };
        // Looked up by its name in the table rather than by path, since a file of the
        // program can have any name, even `<alloc.list>`.
        if let Some(&i) = self.lib_by_name.get(name) {
            return Ok(Some(i));
        }
        let shown = format!("<{name}>");
        let key = PathBuf::from(&shown);
        let file = self.sm.add_lib(shown, src.to_string());
        let ast = self.parse_lib(name, &key, src, file)?;
        let i = self.add(ast, name.to_string(), key, None, true)?;
        Ok(Some(i))
    }

    fn parse_lib(
        &mut self,
        name: &str,
        key: &Path,
        src: &str,
        file: FileId,
    ) -> Result<Module, String> {
        let mut d = Diags::default();
        let cfg = BuildCfg {
            lib: true,
            deny_unsafe: false,
            strict: false,
            features: None,
            ..self.cfg
        };
        // The cached one may have been parsed with the other value of `build.tasks`.
        let before = match AGAIN.contains(&name) {
            true => None,
            false => self.parsed.and_then(|p| p.take(key, src, file)),
        };
        let ast =
            before.unwrap_or_else(|| parse_module_with(src, file, &mut self.next_id, &mut d, cfg));
        match d.list().iter().find(|e| e.is_error()) {
            Some(e) => Err(format!(
                "the library module {name} does not parse: {}: {}",
                self.sm.location(e.span),
                e.label
            )),
            None => Ok(ast),
        }
    }

    /// If the program has loaded a module that starts tasks or threads, parses the
    /// modules in `AGAIN` once more, with `build.tasks` set. All other programs keep
    /// the version without task support and don't pay for it.
    fn with_tasks(&mut self) -> Result<(), String> {
        // `proc.signals` runs a task. Programs that only start another program or exit
        // shouldn't pay for that, so `std.proc` only has it with `build.tasks`.
        if self.lib_by_name.contains_key(PROC)
            && self.modules.iter().any(|m| !m.is_lib && m.ast.signals)
        {
            self.lib(TASKS)?;
        }
        if !STARTERS.iter().any(|m| self.lib_by_name.contains_key(*m)) {
            return Ok(());
        }
        self.cfg.tasks = true;
        for name in AGAIN {
            let (Some(&i), Some((_, src))) = (
                self.lib_by_name.get(name),
                LIB.iter().find(|(n, _)| *n == name),
            ) else {
                continue;
            };
            // Same text, same file. File ids match module indices.
            let file = FileId(i as u32);
            let key = self.modules[i].path.clone();
            self.modules[i].ast = self.parse_lib(name, &key, src, file)?;
            self.imports[i].clear();
            self.load_imports(i)?;
        }
        Ok(())
    }

    /// Adds a parsed module and loads what it imports.
    fn add(
        &mut self,
        ast: Module,
        name: String,
        key: PathBuf,
        unit: Option<usize>,
        is_lib: bool,
    ) -> Result<usize, String> {
        let idx = self.modules.len();
        if is_lib {
            self.lib_by_name.insert(name.clone(), idx);
        }
        let own = unit.is_some_and(|u| self.units[u].prefix.is_empty());
        let shown = match is_lib || !own || self.is_outside(&key, unit) {
            true => name.clone(),
            false => format!("app.{name}"),
        };
        self.modules.push(ModInfo {
            shown,
            is_prelude: is_lib && name == "prelude",
            name,
            is_lib,
            tier: match is_lib || self.is_outside(&key, unit) {
                true => Tier::Std,
                false => self.cfg_of(unit).tier,
            },
            only_tests: only_tests(&ast, self.cfg_of(unit)),
            ast,
            path: key.clone(),
        });
        self.unit_of.push(unit);
        self.imports.push(Vec::new());
        if !is_lib {
            self.by_path.insert(key, idx);
        }
        self.load_imports(idx)?;
        if self.modules[idx].ast.tasks && !is_lib {
            self.lib(TASKS)?;
            self.lib(CHANNELS)?;
        }
        Ok(idx)
    }

    fn load_imports(&mut self, idx: usize) -> Result<(), String> {
        self.on_stack.push(idx);
        for i in 0..self.modules[idx].ast.items.len() {
            let imp = match &self.modules[idx].ast.items[i].kind {
                ItemKind::Import(imp) => imp.clone(),
                _ => continue,
            };
            let target = self.resolve_import(&imp)?;
            self.imports[idx].push((i, target));
        }
        self.on_stack.pop();
        Ok(())
    }

    /// E0215, reported at the start of a file that we didn't read.
    fn too_large(&mut self, file: FileId, len: u64) {
        self.diags.push(
            too_large(file, len, limits::FILE_BYTES).with_help(
                "divide it into modules, or read data from a file when the program runs",
            ),
        );
    }

    fn cfg_of(&self, unit: Option<usize>) -> BuildCfg {
        unit.map_or(self.cfg, |u| self.units[u].cfg)
    }
    /// Loads one module and, recursively, its imports. Returns its index.
    fn load(&mut self, path: &Path, unit: Option<usize>) -> Result<usize, String> {
        let key = canon(path);
        if let Some(&i) = self.by_path.get(&key) {
            return Ok(i);
        }
        let u = unit.map(|u| &self.units[u]);
        let shown = u.and_then(|u| Some(u.shown.as_ref()?.join(key.strip_prefix(&u.dir).ok()?)));
        let shown = match shown {
            Some(s) => s.to_string_lossy().into_owned(),
            None => shown_path(path, &self.cwd),
        };
        let name = self.module_name(&key, unit);
        let text = read_within(self.files, path, limits::FILE_BYTES)
            .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
        let text = match text {
            Ok(t) => t,
            Err(len) => {
                let file = self.sm.add(shown, String::new());
                self.too_large(file, len);
                let none = Module {
                    file,
                    items: Vec::new(),
                    code: 0,
                    tasks: false,
                    signals: false,
                    own_threads: Vec::new(),
                };
                return self.add(none, name, key, unit, false);
            }
        };
        let file = self.sm.add(shown, text.clone());
        let cfg = self.cfg_of(unit);
        let before = self.parsed.and_then(|p| p.take(&key, &text, file));
        let mut ast = before.unwrap_or_else(|| {
            parse_module_with(&text, file, &mut self.next_id, &mut self.diags, cfg)
        });
        self.sm.set_code(file, ast.code);
        if unit.is_some_and(|u| u > 0) {
            ast.items.retain(|i| !matches!(i.kind, ItemKind::Test(_)));
        }
        self.add(ast, name, key, unit, false)
    }

    fn resolve_import(&mut self, imp: &Import) -> Result<Option<ModRef>, String> {
        let first = &imp.path[0];
        let span = imp.path[0].span.to(imp.path[imp.path.len() - 1].span);
        let names: Vec<&str> = imp.path.iter().map(|i| i.name.as_str()).collect();
        let from = self.on_stack.last().map(|i| &self.modules[*i]);
        let unit = self.on_stack.last().and_then(|i| self.unit_of[*i]);
        let in_lib = from.is_some_and(|m| m.is_lib);
        let outside = from.is_some_and(|m| self.is_outside(&m.path, unit));
        let have = from.map_or(Tier::Std, |m| m.tier);
        let only = from.map_or(&[][..], |m| &m.only_tests);
        let free = only.iter().any(|s| s.lo <= span.lo && span.hi <= s.hi);
        if from.is_some_and(|m| !m.is_lib) {
            let full = names.join(".");
            let need = tier::of_module(&full);
            // Only tests can use what's in `std.test`.
            if need > have && !free && full != "std.test" {
                let what = format!("`{full}`");
                self.diags.push(tier::too_high(span, &what, need, have));
                return Ok(None);
            }
        }
        match names[0] {
            "alloc" if in_lib || library_imports() => {
                Ok(self.lib(&names.join("."))?.map(ModRef::User))
            }
            "std" | "core" => {
                let full = names.join(".");
                let lib = match !in_lib && HIDDEN.contains(&full.as_str()) {
                    true => None,
                    false => self.lib(&full)?,
                };
                if names.len() == 2 && names[0] == "std" {
                    if let Some(s) = STD_MODULES.iter().find(|s| **s == names[1]) {
                        return Ok(Some(ModRef::Std(s)));
                    }
                }
                if let Some(i) = lib {
                    return Ok(Some(ModRef::User(i)));
                }
                self.diags.push(
                    Diagnostic::error(
                        "E0906",
                        span,
                        format!("this version has no module `{}`", names.join(".")),
                    )
                    .with_help("`zex explain E0906` lists the modules it has"),
                );
                Ok(None)
            }
            "app" if outside => {
                let name = &self.units[0].manifest.name;
                self.diags.push(
                    Diagnostic::error("E0308", first.span, "a file in `tests/` is not in `app`")
                        .with_help(format!(
                            "it sees the package as others do: import `{name}`, or a module of it such as `{name}.x`"
                        )),
                );
                Ok(None)
            }
            n if outside && self.units[0].manifest.name == n => self.published(0, &names, span),
            "app" => {
                let Some(u) = unit else {
                    self.diags.push(
                        Diagnostic::error("E0308", first.span, "`app` import outside a package")
                            .with_help(
                                "`app.*` paths need a package directory with zex.toml and src/",
                            ),
                    );
                    return Ok(None);
                };
                if names.len() < 2 {
                    self.diags
                        .push(Diagnostic::error("E0304", span, "module path is missing"));
                    return Ok(None);
                }
                self.load_named(&self.units[u].file_of(&names[1..]), u, &names, span)
            }
            n => {
                let deps = unit.map_or(&[][..], |u| self.units[u].deps);
                let found = deps.iter().find(|e| e.name == n);
                let Some(e) = found.filter(|e| !e.dev || outside || free) else {
                    self.not_asked_for(n, unit, found.is_some(), first.span);
                    return Ok(None);
                };
                let need = self.units[e.to].manifest.tier;
                if need > have && !free {
                    let (need, have) = (need.name(), have.name());
                    let msg = format!("`{n}` is of tier `{need}`");
                    self.diags.push(
                        Diagnostic::error("E1112", span, msg)
                            .with_note(format!("this package is of tier `{have}` (`zex.toml`)")),
                    );
                    return Ok(None);
                }
                self.published(e.to, &names, span)
            }
        }
    }

    /// E1119 for the package `name`. With `dev` the package exists, but only for tests.
    fn not_asked_for(&mut self, name: &str, unit: Option<usize>, dev: bool, span: Span) {
        let dep = unit.and_then(|u| {
            let all = &self.units[u].manifest.dependencies;
            all.iter().find(|d| d.name == name)
        });
        let (msg, help) = match (unit, dep) {
            (None, _) => (
                format!("`{name}`: a file on its own has no packages"),
                "packages are asked for in `zex.toml`; `zex new` makes a package".to_string(),
            ),
            (_, Some(d)) if dev || d.dev => (
                format!("`{name}` is there only for tests"),
                "it is in `[dev-dependencies]` of `zex.toml`, for the files in `tests/`: for others \
                 it has to be in `[dependencies]`"
                    .to_string(),
            ),
            (_, Some(d)) if d.optional => (
                format!("`{name}` is not in this build"),
                format!(
                    "it is `optional` in `zex.toml`: write `@if(build.feature(\"...\"))` before the \
                     import, with a feature that has `dep:{name}`"
                ),
            ),
            _ => (
                format!("no package `{name}`"),
                "`zex add <address>` adds a package to `[dependencies]` of `zex.toml`; modules of \
                 this one are under `app`"
                    .to_string(),
            ),
        };
        self.diags
            .push(Diagnostic::error("E1119", span, msg).with_help(help));
    }

    fn load_named(
        &mut self,
        file: &Path,
        unit: usize,
        names: &[&str],
        span: Span,
    ) -> Result<Option<ModRef>, String> {
        let shown = names.join(".");
        if !self.files.exists(file) {
            let msg = format!("module `{shown}` not found");
            self.diags.push(Diagnostic::error("E0304", span, msg));
            return Ok(None);
        }
        if let Some(&i) = self.by_path.get(&canon(file)) {
            if self.on_stack.contains(&i) {
                let msg = format!("circular import of `{shown}`");
                self.diags.push(Diagnostic::error("E0305", span, msg));
                return Ok(None);
            }
            return Ok(Some(ModRef::User(i)));
        }
        self.load(file, Some(unit)).map(|i| Some(ModRef::User(i)))
    }

    /// Whether the file is in `tests/` of the package being built. From there, only the
    /// public part of the package is visible.
    fn is_outside(&self, path: &Path, unit: Option<usize>) -> bool {
        unit == Some(0) && path.starts_with(self.units[0].dir.join("tests"))
    }

    /// A module of a package as others see it (spec §38.1): `lib.zex`, plus the modules
    /// it publishes with `pub import`. If the package has no `lib.zex`, its tests can
    /// see all of its modules.
    fn published(
        &mut self,
        unit: usize,
        names: &[&str],
        span: Span,
    ) -> Result<Option<ModRef>, String> {
        let root = self.units[unit].file_of(&["lib"]);
        if names.len() == 1 {
            return self.load_named(&root, unit, names, span);
        }
        let file = self.units[unit].file_of(&names[1..]);
        let files = self.files;
        if unit > 0 || files.exists(&root) && files.exists(&file) {
            let Some(ModRef::User(i)) = self.load_named(&root, unit, &names[..1], span)? else {
                return Ok(None);
            };
            let shown = self.modules[i].ast.items.iter().any(|it| {
                matches!(&it.kind, ItemKind::Import(m)
                    if it.is_pub
                        && !matches!(m.kind, ImportKind::Names(_))
                        && m.path[0].name == "app"
                        && m.path[1..].iter().map(|p| &p.name).eq(&names[1..]))
            });
            if !shown {
                let msg = format!("`{}` is not a public module", names.join("."));
                let help = format!(
                    "`src/lib.zex` publishes it with `pub import app.{}`",
                    names[1..].join(".")
                );
                self.diags
                    .push(Diagnostic::error("E0306", span, msg).with_help(help));
                return Ok(None);
            }
        }
        self.load_named(&file, unit, names, span)
    }
}

/// The parts of a module that only exist for tests: `test` blocks, and items under
/// an `@if` that's true because of `build.test`.
fn only_tests(ast: &Module, cfg: BuildCfg) -> Vec<Span> {
    let plain = BuildCfg { test: false, ..cfg };
    let off = |a: &Annotation| {
        a.is("if")
            && a.args
                .iter()
                .flatten()
                .any(|x| eval_cond(&x.value.expr, &plain).is_ok_and(|yes| !yes))
    };
    let only = |i: &&Item| matches!(i.kind, ItemKind::Test(_)) || i.annotations.iter().any(off);
    ast.items.iter().filter(only).map(|i| i.span).collect()
}

/// Collects the `.zex` files in `dir` and its subdirectories, in order.
fn collect_zex_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = rd.filter_map(|e| e.ok().map(|e| e.path())).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_zex_files(&p, out);
        } else if p.extension().and_then(|e| e.to_str()) == Some("zex") {
            out.push(p);
        }
    }
}

/// Loads the program that starts in the file `target`, or a whole package. To check
/// a package, that means all of its programs and its library, with everything they
/// import. To test it, it means every file.
pub fn load_program(
    target: &Path,
    package: Option<&Package>,
    from: Sources<'_>,
    mode: Mode,
    cfg: BuildCfg,
) -> Result<(Loaded, Diags), String> {
    let cwd = cwd();
    let cfg = BuildCfg {
        test: mode == Mode::Test,
        ..cfg
    };
    let units = match (package, from.graph.map_or(&[][..], |g| &g.packages)) {
        (Some(p), [root, others @ ..]) => {
            let mut v = vec![Unit::new(&p.dir, &p.manifest, &root.deps, cfg)];
            v.extend(others.iter().map(|n| Unit::needed(n, &cwd, cfg)));
            v
        }
        (Some(p), []) => vec![Unit::new(&p.dir, &p.manifest, &[], cfg)],
        (None, _) => Vec::new(),
    };
    let own = (!units.is_empty()).then_some(0);
    let mut l = Loader {
        sm: SourceMap::new(),
        modules: Vec::new(),
        next_id: from.parsed.map_or(0, |p| p.next_id()),
        diags: Diags::default(),
        imports: Vec::new(),
        by_path: HashMap::new(),
        lib_by_name: HashMap::new(),
        on_stack: Vec::new(),
        units,
        unit_of: Vec::new(),
        files: from.files,
        parsed: from.parsed,
        cwd,
        cfg,
    };
    for m in ALWAYS {
        l.lib(m)?;
    }
    let mut roots = Vec::new();
    let mut test_modules = Vec::new();
    match package.filter(|_| target.is_dir()) {
        None => {
            roots.push(l.load(target, own)?);
            test_modules.clone_from(&roots);
        }
        Some(p) => {
            for (_, f) in p.programs() {
                roots.push(l.load(&f, own)?);
            }
            let lib = p.src().join("lib.zex");
            if from.files.exists(&lib) {
                l.load(&lib, own)?;
            } else if roots.is_empty() {
                return Err(format!(
                    "{} has no src/main.zex, src/lib.zex or src/bin/",
                    target.display()
                ));
            }
            if mode == Mode::Test {
                for f in p.test_files() {
                    test_modules.push(l.load(&f, own)?);
                }
            }
        }
    }
    l.with_tasks()?;
    let diags = std::mem::take(&mut l.diags);
    Ok((
        Loaded {
            sm: l.sm,
            modules: l.modules,
            roots,
            next_id: l.next_id,
            imports: l.imports,
            test_modules,
            theirs: l.unit_of.iter().map(|u| u.is_some_and(|u| u > 0)).collect(),
            c_char_unsigned: cfg.os.unwrap_or_else(host_os) == "linux"
                && cfg.arch.unwrap_or_else(host_arch) == "aarch64",
        },
        diags,
    ))
}

/// Span covering the whole path of an import.
pub fn import_span(imp: &Import) -> Span {
    imp.path[0].span.to(imp.path[imp.path.len() - 1].span)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The library parses without errors or warnings, so every annotation in `lib/` is
    /// in the table of `annots` and used where it's allowed.
    #[test]
    fn lib_annotations_are_in_the_table() {
        for (name, src) in LIB {
            let mut d = Diags::default();
            let cfg = BuildCfg {
                lib: true,
                ..BuildCfg::default()
            };
            parse_module_with(src, FileId(0), &mut 0, &mut d, cfg);
            let said: Vec<String> = d.list().iter().map(|x| format!("{x:?}")).collect();
            assert!(said.is_empty(), "lib module {name}: {said:#?}");
        }
    }
}
