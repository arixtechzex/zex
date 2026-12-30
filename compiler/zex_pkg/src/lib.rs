//! Package dependencies (spec §38.3): the graph of a build, `zex.lock`,
//! and the commands that change them. Nothing here ever runs code that
//! came with a package.

pub mod address;
mod commands;
mod edit;
pub mod git;
pub mod lock;
mod resolve;
mod scan;
pub mod sha256;
pub mod store;
pub mod tree;
pub mod trust;

use std::io::Write;
use std::path::{Path, PathBuf};

use zex_syntax::graph::PackageGraph;
use zex_syntax::manifest::Manifest;
use zex_syntax::{Diags, SourceMap};

use address::scrub;

/// Options shared by all commands.
#[derive(Clone, Debug)]
pub struct Options {
    /// Where fetched packages are kept: `ZEX_HOME`, or `.zex` in
    /// the home directory.
    pub home: PathBuf,
    /// `--offline`: never use the network.
    pub offline: bool,
    /// `--locked`: `zex.lock` must match exactly what is needed.
    pub locked: bool,
    /// Largest allowed size of a package.
    pub max_bytes: u64,
    pub max_files: usize,
    /// Time limit for a server to deliver one package.
    pub seconds: u64,
}

impl Options {
    pub fn from_env() -> Options {
        let set = |n| std::env::var_os(n).filter(|v| !v.is_empty());
        let home = match set("ZEX_HOME") {
            Some(h) => PathBuf::from(h),
            None => PathBuf::from(set("HOME").unwrap_or_default()).join(".zex"),
        };
        Options {
            home,
            offline: false,
            locked: false,
            max_bytes: 200 << 20,
            max_files: 50_000,
            seconds: 600,
        }
    }

    /// The `kind` directory of the cache. Its path must be absolute, since a relative
    /// one could be a cache that came with the project.
    fn store(&self, kind: &str) -> Result<PathBuf, Fail> {
        if !self.home.is_absolute() {
            let mut f = Fail::new("E1111", "there is no directory to keep packages in");
            f.help = Some("set `ZEX_HOME` to the full path of one".into());
            return Err(f);
        }
        // Someone else could have planted a package there, or a note that points to one.
        trust::kept_dir(&self.home, kind).map_err(|(at, why)| {
            if !why.is_security() {
                let msg = format!("cannot make {}: {why}", at.display());
                return Fail::new("E1111", msg);
            }
            let place = trust::where_kept(&at, &self.home);
            let msg = format!("zex does not keep packages in {place}: {why}");
            let mut f = Fail::new("E1122", msg);
            f.help = Some(why.fix(&at, &self.home));
            f
        })
    }
}

/// What went wrong. Never contains the part of an address before the `@`.
pub enum Problem {
    /// At specific places in `zex.toml` or `zex.lock`.
    At(SourceMap, Diags),
    /// Not tied to a place.
    Plain {
        code: &'static str,
        message: String,
        help: Option<String>,
    },
}

/// An error from below, before we know which dependency it's about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Fail {
    pub code: &'static str,
    pub message: String,
    pub notes: Vec<String>,
    pub help: Option<String>,
}

impl Fail {
    pub fn new(code: &'static str, message: impl Into<String>) -> Fail {
        Fail {
            code,
            message: message.into(),
            notes: Vec::new(),
            help: None,
        }
    }
}

impl Fail {
    /// Any of these texts may quote a name or value that someone typed, and that could
    /// be an address with a password in the wrong place.
    fn scrubbed(mut self) -> Fail {
        self.message = scrub(&self.message);
        self.notes.iter_mut().for_each(|n| *n = scrub(n));
        self.help = self.help.map(|h| scrub(&h));
        self
    }
}

impl Problem {
    /// At places in `zex.toml` or `zex.lock`, with passwords removed from all texts.
    fn at(sm: SourceMap, mut d: Diags) -> Problem {
        d.change(0, |e| {
            e.label = scrub(&e.label);
            e.notes.iter_mut().for_each(|n| *n = scrub(n));
            e.help = e.help.take().map(|h| scrub(&h));
        });
        Problem::At(sm, d)
    }
}

impl From<Fail> for Problem {
    fn from(f: Fail) -> Problem {
        let f = f.scrubbed();
        let mut message = f.message;
        for n in f.notes {
            message.push_str("\n           ");
            message.push_str(&n);
        }
        Problem::Plain {
            code: f.code,
            message,
            help: f.help,
        }
    }
}

/// What a package can do beyond safe Zex.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Can {
    pub unsafe_code: bool,
    /// Declares C functions, or exports some to C.
    pub extern_fns: bool,
    /// Contains C code or links a library.
    pub c_code: bool,
}

impl std::fmt::Display for Can {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let all = [
            (self.unsafe_code, "`unsafe`"),
            (self.extern_fns, "`extern`"),
            (self.c_code, "C code"),
        ];
        let has: Vec<&str> = all.iter().filter(|c| c.0).map(|c| c.1).collect();
        match &has[..] {
            [] => f.write_str("only safe Zex"),
            h => f.write_str(&h.join(", ")),
        }
    }
}

impl Can {
    /// The error for a `zex.lock` that says this while the files say otherwise.
    fn but(&self, files: &Can) -> Fail {
        let what = "`zex.lock` does not say what this package can do";
        let mut f = Fail::new("E1105", what);
        f.notes.push(format!("`zex.lock` says {self}"));
        f.notes.push(format!("the files say {files}"));
        f
    }
}

/// The packages of a build.
pub struct Resolved {
    pub graph: PackageGraph,
    /// One per package of the graph, for fetched ones as `zex.lock` has it. For the
    /// root and packages in a directory only `c_code` is valid until `scan` is called,
    /// because the rest requires reading all their files.
    pub can: Vec<Can>,
    /// Things the user should know that aren't errors: a tag that now points to a
    /// different commit than when it was locked. Only checked when a package is fetched.
    pub notes: Vec<String>,
    /// The files the graph depends on: `zex.lock` and the `zex.toml` of every package
    /// in a directory. As long as they don't change, neither does the graph.
    pub files: Vec<PathBuf>,
}

impl Resolved {
    /// Reads the files of all packages to find out what they can do. Used
    /// by `zex check --strict`, which doesn't trust `zex.lock` on this. A
    /// build doesn't need it.
    pub fn scan(&mut self) {
        for (p, can) in self.graph.packages.iter().zip(&mut self.can) {
            *can = scan::scan(&p.dir, &p.manifest);
        }
    }
}

/// The packages that the one in `dir` is built from, according to `zex.lock`.
/// Fetches those that are locked but missing, and never changes `zex.lock`. Leaves
/// out `[dev-dependencies]` unless `dev` is set.
///
/// A package in a directory is whatever its files currently say, so it needs no
/// entry in `zex.lock`. A build with only such packages needs no `zex.lock` at all.
pub fn resolve(dir: &Path, root: &Manifest, dev: bool, o: &Options) -> Result<Resolved, Problem> {
    resolve::resolve(dir, root, dev, o)
}

/// Arguments of `zex add`.
#[derive(Clone, Debug, Default)]
pub struct Add {
    /// A git address or, with `is_path`, a directory.
    pub from: String,
    pub is_path: bool,
    pub tag: Option<String>,
    pub rev: Option<String>,
    /// `sha256:...`: expected hash of the content.
    pub hash: Option<String>,
    pub features: Vec<String>,
    pub dev: bool,
    /// Packages in `zex.lock` that are allowed to start using `unsafe`,
    /// `extern` or C code.
    pub allow: Vec<String>,
}

/// `zex add`: prints to `out` which packages come in and what they can do, then
/// changes `zex.toml` and `zex.lock`.
pub fn add(dir: &Path, a: &Add, o: &Options, out: &mut dyn Write) -> Result<(), Problem> {
    commands::add(dir, a, o, out)
}

/// `zex remove`. `allow` works as in `Add`: other packages can change version when
/// this one goes, or because `zex.toml` was edited by hand.
pub fn remove(
    dir: &Path,
    name: &str,
    allow: &[String],
    o: &Options,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    commands::remove(dir, name, allow, o, out)
}

/// `zex update`: brings `zex.lock` in line with `zex.toml`. Packages with a
/// tag that already were in line go to the newest one with the same major
/// number: all of them, or just `name`. Doesn't touch `zex.toml`, where a tag
/// is the minimum version. Packages in `allow` may start using `unsafe`,
/// `extern` or C code.
pub fn update(
    dir: &Path,
    name: Option<&str>,
    allow: &[String],
    o: &Options,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    commands::update(dir, name, allow, o, out)
}

/// `zex vendor`: copies all packages into `vendor/`. With `verify`, only compares
/// `zex.lock` with what's there, in the cache and at the source.
pub fn vendor(dir: &Path, verify: bool, o: &Options, out: &mut dyn Write) -> Result<(), Problem> {
    commands::vendor(dir, verify, o, out)
}

/// The first line of `git --version`, if git is installed.
pub fn git_version() -> Option<String> {
    git::version()
}
