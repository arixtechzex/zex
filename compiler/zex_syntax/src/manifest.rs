//! `zex.toml` (spec §38.2): the subset of TOML it uses, and what each key means.
//! Unknown keys are an error.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::build::Tier;
use crate::diag::{Diagnostic, Diags};
use crate::span::{FileId, Span};
use crate::toml::{self, Key, Table, Val, Value};

/// The language version this compiler implements.
pub const LANGUAGE: (u32, u32) = (0, 2);

/// The contents of a package manifest.
#[derive(Clone, Debug, Default)]
pub struct Manifest {
    pub name: String,
    /// Span of the `name` value, or the start of the file if there is none.
    pub name_span: Span,
    pub version: Version,
    pub version_span: Span,
    pub tier: Tier,
    pub deny_unsafe: bool,
    /// `panic = "abort"` is set, or the tier is `core`.
    pub abort: bool,
    /// Every feature and whether it's enabled.
    pub features: Vec<(String, bool)>,
    /// Every feature and what it enables, as written.
    pub feature_table: Vec<(String, Vec<String>)>,
    /// From both dependency tables, in source order.
    pub dependencies: Vec<Dependency>,
    pub libs: Vec<String>,
    pub c_sources: Vec<(String, Span)>,
    pub c_include: Vec<(String, Span)>,
    /// `[ui]`: the pages of a `std.ui.webview` app.
    pub ui: Option<Ui>,
    /// `[bundle]` as (key, value, span).
    pub bundle: Vec<(String, String, Span)>,
    pub runtime: Runtime,
}

/// `[runtime]` (spec §32.1).
#[derive(Clone, Debug)]
pub struct Runtime {
    /// `None` means one per processor.
    pub workers: Option<u32>,
    pub blocking_threads: u32,
    /// In bytes; applies to release builds.
    pub stack: u64,
    /// In nanoseconds.
    pub exit_grace: u64,
}

impl Default for Runtime {
    fn default() -> Runtime {
        Runtime {
            workers: None,
            blocking_threads: 64,
            stack: 256 << 10,
            exit_grace: 5_000_000_000,
        }
    }
}

/// Parses a whole number followed by one of `units`, e.g. `64kb`.
fn with_unit(s: &str, units: &[(&str, u64)]) -> Option<u64> {
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    let (n, unit) = s.split_at(digits);
    let by = units.iter().find(|u| u.0 == unit)?.1;
    n.parse::<u64>().ok()?.checked_mul(by)
}

/// `[ui]` in `zex.toml`. The strings are kept as written; `zex build` validates them.
#[derive(Clone, Debug, Default)]
pub struct Ui {
    /// Directory holding the pages. It's inside the package, but isn't the package root.
    pub dir: (String, Span),
    /// Addresses that links may open in the browser: `https://host[:port][/path]`.
    pub open: Vec<(String, Span)>,
    /// Extra origins for `connect-src` and `img-src`: `https://host[:port]`.
    pub connect: Vec<(String, Span)>,
    pub img: Vec<(String, Span)>,
}

/// `MAJOR.MINOR.PATCH` (spec §38.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Version {
    /// Accepts only the canonical form, exactly as we'd print it: no `+1`, no `01`.
    pub fn parse(s: &str) -> Option<Version> {
        let mut n = s.split('.').map(str::parse::<u32>);
        let (Some(Ok(major)), Some(Ok(minor)), Some(Ok(patch)), None) =
            (n.next(), n.next(), n.next(), n.next())
        else {
            return None;
        };
        let v = Version {
            major,
            minor,
            patch,
        };
        (v.to_string() == s).then_some(v)
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// An entry in `[dependencies]` or `[dev-dependencies]` (spec §38.3). Malformed
/// entries have already been reported. Whether the address is acceptable is up
/// to whoever uses it.
#[derive(Clone, Debug)]
pub struct Dependency {
    pub name: String,
    pub name_span: Span,
    pub source: Source,
    pub features: Vec<String>,
    pub optional: bool,
    /// From `[dev-dependencies]`.
    pub dev: bool,
    /// Covers the whole value.
    pub span: Span,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Git { url: String, at: GitRef },
    Path(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GitRef {
    Tag(String),
    Rev(String),
}

/// What ends up enabled in a package, given `default` plus some requested features.
#[derive(Clone, Debug, Default)]
pub struct Turned {
    /// Every feature and whether it's enabled.
    pub features: Vec<(String, bool)>,
    /// The `optional` dependencies that are needed.
    pub optional: Vec<String>,
    /// Features to enable in dependencies, as (dependency, feature).
    pub of_deps: Vec<(String, String)>,
    /// Requested features that don't exist.
    pub unknown: Vec<String>,
}

impl Manifest {
    /// Enables the features listed in `default` and in `asked`, plus everything
    /// those enable in turn.
    pub fn turn_on(&self, asked: &[String]) -> Turned {
        let mut t = Turned::default();
        let table: HashMap<&str, &[String]> = self
            .feature_table
            .iter()
            .map(|(n, more)| (n.as_str(), &more[..]))
            .collect();
        let mut on = HashSet::from(["default"]);
        let mut todo = VecDeque::from(["default"]);
        todo.extend(asked.iter().map(String::as_str).filter(|x| on.insert(x)));
        while let Some(x) = todo.pop_front() {
            if let Some(more) = table.get(x) {
                todo.extend(more.iter().map(String::as_str).filter(|x| on.insert(x)));
            } else if let Some(d) = x.strip_prefix("dep:") {
                t.optional.push(d.to_string());
            } else if let Some((d, f)) = x.split_once('/') {
                t.optional.push(d.to_string());
                t.of_deps.push((d.to_string(), f.to_string()));
            } else if x != "default" {
                t.unknown.push(x.to_string());
            }
        }
        let all = self.feature_table.iter();
        t.features = all
            .map(|(n, _)| (n.clone(), on.contains(n.as_str())))
            .collect();
        t
    }
}

/// Parses the text of a `zex.toml`.
pub fn read(text: &str, file: FileId, diags: &mut Diags) -> Manifest {
    let before = diags.list().len();
    let m = match toml::parse(text, file) {
        Ok(ts) => {
            let mut m = Reader {
                m: Manifest::default(),
                diags,
            };
            m.tables(&ts, Span::new(file, 0, 0));
            m.m
        }
        Err((span, msg)) => {
            diags.push(Diagnostic::error("E1001", span, msg));
            Manifest::default()
        }
    };
    diags.change(before, |d| d.label = toml::without_addresses(&d.label));
    // This has to come afterwards: the message is fixed text with no name from the
    // file in it, and `without_addresses` would censor its `@`.
    for (f, span) in &m.c_sources {
        if at_name(f) {
            diags.push(Diagnostic::error("E1003", *span, AT_NAME));
        }
    }
    m
}

// ---- meaning

struct Reader<'a> {
    m: Manifest,
    diags: &'a mut Diags,
}

/// Every C file is compiled with all of these directories.
const MAX_INCLUDE: usize = 64;

/// Keys allowed in tables with a fixed set.
const PACKAGE: &[&str] = &[
    "name",
    "version",
    "zex",
    "description",
    "license",
    "tier",
    "unsafe",
    "panic",
    "const_steps",
];
const DEPENDENCY: &[&str] = &["git", "tag", "rev", "path", "features", "optional"];
const RUNTIME: &[&str] = &["workers", "blocking_threads", "stack", "exit_grace"];
/// Describes what [`lib_name`] accepts.
pub const LIB_NAME: &str = "letters, digits, `_`, `+`, `.`, `-`, and it does not start with `-`";

/// Whether `name` is acceptable as a C library name in `[link] libs` or `@link`. It must be
/// usable as part of a file name (`lib<name>.so`), never as a path or a flag (spec §39.2).
pub fn lib_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+.-".contains(&b))
}

const LINK: &[&str] = &["libs", "c_sources", "c_include"];
const TARGET: &[&str] = &["memory", "runner"];
const BUNDLE: &[&str] = &["id", "name", "icon", "version", "file_types", "url_schemes"];
const UI: &[&str] = &["dir", "open", "connect", "img"];
const DEPLOY: &[&str] = &["host", "user", "domain", "path", "service"];
const TABLES: &str = "`package`, `dependencies`, `dev-dependencies`, `features`, `runtime`, `link`, `target.<name>`, `bundle`, `ui`, `deploy.cpanel`, `deploy.ssh`, `workspace`";

/// Names a package can't use, because module paths already start with them.
pub const TAKEN: &[&str] = &["app", "std", "core", "build", "alloc"];

/// Maximum length of a package name, in characters. File names are made from it.
pub const NAME_MAX: usize = 64;

/// Whether `s` is a valid package name (spec §38.1), 1 to `NAME_MAX` characters long.
pub fn valid_name(s: &str) -> bool {
    s.len() <= NAME_MAX
        && s.starts_with(|c: char| c.is_ascii_lowercase())
        && s.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        && !TAKEN.contains(&s)
}

impl Reader<'_> {
    fn err(&mut self, code: &'static str, span: Span, msg: impl Into<String>) {
        self.diags.push(Diagnostic::error(code, span, msg));
    }

    fn help(&mut self, code: &'static str, span: Span, msg: String, help: impl Into<String>) {
        self.diags
            .push(Diagnostic::error(code, span, msg).with_help(help));
    }

    /// Reports every key in `es` that isn't in `keys`.
    fn known(&mut self, what: &str, es: &[(Key, Value)], keys: &[&str]) {
        for (k, _) in es {
            if !keys.contains(&k.text.as_str()) {
                let all: Vec<String> = keys.iter().map(|k| format!("`{k}`")).collect();
                let msg = format!("{what} has no key `{}`", k.text);
                self.help("E1002", k.span, msg, format!("it has {}", all.join(", ")));
            }
        }
    }

    fn text(&mut self, k: &Key, v: &Value) -> String {
        match &v.val {
            Val::Str(s) => s.clone(),
            _ => {
                let msg = format!("`{}` is a text in quotes", k.text);
                self.err("E1003", v.span, msg);
                String::new()
            }
        }
    }

    fn texts(&mut self, k: &Key, v: &Value) -> Vec<(String, Span)> {
        if let Val::Array(xs) = &v.val {
            return xs.iter().map(|x| (self.text(k, x), x.span)).collect();
        }
        let msg = format!("`{}` is a list of texts: [\"...\"]", k.text);
        self.err("E1003", v.span, msg);
        Vec::new()
    }

    fn number(&mut self, k: &Key, v: &Value, most: i64) -> Option<i64> {
        let Val::Int(n @ 1..) = v.val else {
            self.err("E1003", v.span, format!("`{}` is a number above 0", k.text));
            return None;
        };
        if n > most {
            self.err("E1003", v.span, format!("`{}` is at most {most}", k.text));
            return None;
        }
        Some(n)
    }

    /// A string with a number and a unit, within `range`. `what` names it in messages.
    fn measure(
        &mut self,
        k: &Key,
        v: &Value,
        units: &[(&str, u64)],
        range: std::ops::RangeInclusive<u64>,
        what: &str,
    ) -> Option<u64> {
        let n = match &v.val {
            Val::Str(s) => with_unit(s, units).filter(|n| range.contains(n)),
            _ => None,
        };
        if n.is_none() {
            self.err("E1003", v.span, format!("`{}` is {what}", k.text));
        }
        n
    }

    /// The string in `v`, which must be one of `all`.
    fn one_of(&mut self, k: &Key, v: &Value, all: &[&str]) -> String {
        match &v.val {
            Val::Str(s) if all.contains(&s.as_str()) => s.clone(),
            _ => {
                let all: Vec<String> = all.iter().map(|a| format!("\"{a}\"")).collect();
                self.err(
                    "E1003",
                    v.span,
                    format!("`{}` is {}", k.text, all.join(" or ")),
                );
                String::new()
            }
        }
    }

    fn tables(&mut self, ts: &[Table], start: Span) {
        for (k, _) in &ts[0].entries {
            let msg = format!("`{}` stands before every table", k.text);
            self.help("E1002", k.span, msg, "put it under `[package]`");
        }
        let find = |n: &str| ts.iter().find(|t| t.path.len() == 1 && t.path[0].text == n);
        if find("package").is_none() && find("workspace").is_none() {
            self.err("E1003", start, "there is no `[package]` table");
        }
        for t in &ts[1..] {
            let path: Vec<&str> = t.path.iter().map(|k| k.text.as_str()).collect();
            match path[..] {
                ["package"] => self.package(t),
                [kind @ ("dependencies" | "dev-dependencies")] => {
                    let dev = kind != "dependencies";
                    for (k, v) in &t.entries {
                        match &v.val {
                            Val::Table(es) => self.dependency(k, es, v.span, dev),
                            _ => self.help(
                                "E1003",
                                v.span,
                                format!("where `{}` comes from is a table", k.text),
                                "write `{ git = \"...\", tag = \"...\" }` or `{ path = \"...\" }`",
                            ),
                        }
                    }
                }
                [kind @ ("dependencies" | "dev-dependencies"), _] => {
                    let dev = kind != "dependencies";
                    self.dependency(&t.path[1], &t.entries, t.span, dev);
                }
                ["runtime"] => {
                    self.known("`[runtime]`", &t.entries, RUNTIME);
                    for (k, v) in &t.entries {
                        match k.text.as_str() {
                            "workers" => {
                                let n = self.number(k, v, 1024);
                                self.m.runtime.workers = n.map(|n| n as u32);
                            }
                            "blocking_threads" => {
                                if let Some(n) = self.number(k, v, 4096) {
                                    self.m.runtime.blocking_threads = n as u32;
                                }
                            }
                            "stack" => {
                                let units = [("kb", 1 << 10), ("mb", 1 << 20)];
                                let what = "a size from \"64kb\" to \"256mb\"";
                                let range = 64 << 10..=256 << 20;
                                if let Some(n) = self.measure(k, v, &units, range, what) {
                                    self.m.runtime.stack = n;
                                }
                            }
                            "exit_grace" => {
                                let units = [
                                    ("ms", 1_000_000),
                                    ("s", 1_000_000_000),
                                    ("m", 60_000_000_000),
                                ];
                                let what = "a time from \"0s\" to \"60m\", such as \"500ms\"";
                                let range = 0..=3_600_000_000_000;
                                if let Some(n) = self.measure(k, v, &units, range, what) {
                                    self.m.runtime.exit_grace = n;
                                }
                            }
                            _ => {}
                        }
                    }
                }
                ["link"] => {
                    self.known("`[link]`", &t.entries, LINK);
                    for (k, v) in &t.entries {
                        match k.text.as_str() {
                            "libs" => {
                                for (l, span) in self.texts(k, v) {
                                    let said =
                                        self.diags.list().last().is_some_and(|d| d.span == span);
                                    if !lib_name(&l) && !said {
                                        self.err(
                                            "E1003",
                                            span,
                                            format!(
                                                "`{l}` is not the name of a C library: {LIB_NAME}"
                                            ),
                                        );
                                    }
                                    self.m.libs.push(l);
                                }
                            }
                            "c_sources" => self.m.c_sources = self.texts(k, v),
                            "c_include" => {
                                let mut seen = HashSet::new();
                                let all = self.texts(k, v);
                                for (d, span) in &all {
                                    if !seen.insert(d) || seen.len() > MAX_INCLUDE {
                                        let msg = format!(
                                            "`c_include` has each directory once, and at most {MAX_INCLUDE}"
                                        );
                                        self.err("E1003", *span, msg);
                                        break;
                                    }
                                }
                                self.m.c_include = all;
                            }
                            _ => {}
                        }
                    }
                }
                ["target", _] => {
                    self.known("`[target.<name>]`", &t.entries, TARGET);
                    for (k, v) in &t.entries {
                        match (k.text.as_str(), &v.val) {
                            ("runner", _) => {
                                self.text(k, v);
                            }
                            ("memory", Val::Table(es)) => {
                                for (k, v) in es {
                                    self.text(k, v);
                                }
                            }
                            ("memory", _) => self.err(
                                "E1003",
                                v.span,
                                "`memory` is a table: { flash = \"...\", ram = \"...\" }",
                            ),
                            _ => {}
                        }
                    }
                }
                ["bundle"] => {
                    self.known("`[bundle]`", &t.entries, BUNDLE);
                    for (k, v) in &t.entries {
                        match k.text.as_str() {
                            "file_types" | "url_schemes" => {
                                let l = self.texts(k, v);
                                let l: Vec<_> = l.into_iter().map(|x| x.0).collect();
                                self.m.bundle.push((k.text.clone(), l.join(","), v.span));
                            }
                            s if BUNDLE.contains(&s) => {
                                let x = self.text(k, v);
                                self.m.bundle.push((s.to_string(), x, v.span));
                            }
                            _ => {}
                        }
                    }
                }
                ["ui"] => {
                    self.known("`[ui]`", &t.entries, UI);
                    let mut ui = Ui::default();
                    let mut dir = false;
                    for (k, v) in &t.entries {
                        match k.text.as_str() {
                            "dir" => {
                                ui.dir = (self.text(k, v), v.span);
                                dir = true;
                            }
                            "open" => ui.open = self.texts(k, v),
                            "connect" => ui.connect = self.texts(k, v),
                            "img" => ui.img = self.texts(k, v),
                            _ => {}
                        }
                    }
                    if !dir {
                        self.err(
                            "E1003",
                            t.span,
                            "`[ui]` needs a `dir`: the directory of the pages",
                        );
                    }
                    self.m.ui = Some(ui);
                }
                ["deploy", "cpanel" | "ssh"] => {
                    self.known("`[deploy.*]`", &t.entries, DEPLOY);
                    for (k, v) in &t.entries {
                        self.text(k, v);
                    }
                }
                ["workspace"] => {
                    self.known("`[workspace]`", &t.entries, &["members"]);
                    self.err("E1004", t.span, "several packages in one repository");
                }
                ["features"] => {}
                _ => self.help(
                    "E1002",
                    t.span,
                    format!("there is no table `[{}]`", path.join(".")),
                    format!("the tables are {TABLES}"),
                ),
            }
        }
        if let Some(t) = find("features") {
            self.features(t);
        }
    }

    fn package(&mut self, t: &Table) {
        self.known("`[package]`", &t.entries, PACKAGE);
        for (k, v) in &t.entries {
            match k.text.as_str() {
                "name" => {
                    let s = self.text(k, v);
                    // If the value isn't a string, `text` has already complained.
                    let is_text = matches!(v.val, Val::Str(_));
                    if is_text && (s.is_empty() || s.chars().count() > NAME_MAX) {
                        let msg = format!("the name of a package has 1 to {NAME_MAX} characters");
                        self.err("E1003", v.span, msg);
                    } else if is_text && !valid_name(&s) {
                        let msg = format!("`{s}` cannot be the name of a package");
                        let help = format!(
                            "use small letters, digits and `_`, starting with a letter, and none of {}",
                            TAKEN.join(", ")
                        );
                        self.help("E1003", v.span, msg, help);
                    }
                    self.m.name = s;
                    self.m.name_span = v.span;
                }
                "version" => {
                    let s = self.text(k, v);
                    self.m.version_span = v.span;
                    match Version::parse(&s) {
                        Some(n) => self.m.version = n,
                        None if s.is_empty() => {}
                        None => {
                            let msg = "a version is three numbers: \"1.0.0\"";
                            self.err("E1003", v.span, msg);
                        }
                    }
                }
                "zex" => {
                    let s = self.text(k, v);
                    let mut n = s.split('.').map(str::parse::<u32>);
                    match (n.next(), n.next(), n.next()) {
                        (Some(Ok(a)), Some(Ok(b)), None) => {
                            if (a, b) > LANGUAGE {
                                let msg = format!("this package needs Zex {s}");
                                let (a, b) = LANGUAGE;
                                let help = format!("this is Zex {a}.{b}: use a newer one");
                                self.help("E1003", v.span, msg, help);
                            }
                        }
                        _ if s.is_empty() => {}
                        _ => self.err("E1003", v.span, "a version of Zex is two numbers: \"0.2\""),
                    }
                }
                "description" | "license" => {
                    self.text(k, v);
                }
                "tier" => {
                    self.m.tier = match self.one_of(k, v, &["core", "alloc", "std"]).as_str() {
                        "core" => Tier::Core,
                        "alloc" => Tier::Alloc,
                        _ => Tier::Std,
                    };
                }
                "unsafe" => self.m.deny_unsafe = self.one_of(k, v, &["allow", "deny"]) == "deny",
                "panic" => self.m.abort = self.one_of(k, v, &["unwind", "abort"]) == "abort",
                "const_steps" => {
                    self.number(k, v, i64::MAX);
                }
                _ => {}
            }
        }
        if !t.entries.iter().any(|(k, _)| k.text == "name") {
            self.err("E1003", t.span, "`[package]` needs a `name`");
        }
        self.m.abort |= self.m.tier == Tier::Core;
    }

    fn dependency(&mut self, name: &Key, es: &[(Key, Value)], span: Span, dev: bool) {
        if name.text.chars().count() > NAME_MAX {
            let msg = format!("the name of a package has 1 to {NAME_MAX} characters");
            self.err("E1003", name.span, msg);
        } else if !valid_name(&name.text) {
            let msg = format!("`{}` cannot be the name of a package", name.text);
            self.err("E1003", name.span, msg);
        }
        let mut d = Dependency {
            name: name.text.clone(),
            name_span: name.span,
            source: Source::Path(String::new()),
            features: Vec::new(),
            optional: false,
            dev,
            span,
        };
        let (mut url, mut at) = (String::new(), None);
        for (k, v) in es {
            match k.text.as_str() {
                "branch" => self.help(
                    "E1003",
                    k.span,
                    "a branch is not the same at each build".into(),
                    "use `tag` or `rev`",
                ),
                "optional" => match v.val {
                    Val::Bool(yes) => d.optional = yes,
                    _ => self.err("E1003", v.span, "`optional` is `true` or `false`"),
                },
                "features" => d.features = self.texts(k, v).into_iter().map(|x| x.0).collect(),
                "git" => url = self.text(k, v),
                "tag" => at = Some(GitRef::Tag(self.text(k, v))),
                "rev" => at = Some(GitRef::Rev(self.text(k, v))),
                "path" => d.source = Source::Path(self.text(k, v)),
                _ => {}
            }
        }
        let rest = |(k, _): &&(Key, Value)| k.text != "branch";
        for e in es.iter().filter(rest) {
            self.known("a dependency", std::slice::from_ref(e), DEPENDENCY);
        }
        let has = |n: &str| es.iter().any(|(k, _)| k.text == n);
        if has("git") == has("path") {
            self.err("E1003", span, "a dependency has either `git` or `path`");
        } else if has("git") && !has("branch") && has("tag") == has("rev") {
            self.err(
                "E1003",
                span,
                "a dependency with `git` has either `tag` or `rev`",
            );
        }
        if let (true, Some(at)) = (has("git"), at) {
            d.source = Source::Git { url, at };
        }
        self.m.dependencies.push(d);
    }

    fn features(&mut self, t: &Table) {
        let mut all = Vec::new();
        for (k, v) in &t.entries {
            all.push((k.text.clone(), self.texts(k, v)));
        }
        let names: HashSet<&str> = all.iter().map(|f| f.0.as_str()).collect();
        let deps: HashSet<String> = self.m.dependencies.iter().map(|d| d.name.clone()).collect();
        for (_, more) in &all {
            for (x, span) in more {
                let ok = match x.strip_prefix("dep:") {
                    Some(d) => deps.contains(d),
                    None => {
                        let (a, rest) = x.split_once('/').unwrap_or((x, ""));
                        match rest {
                            "" => names.contains(a),
                            _ => deps.contains(a),
                        }
                    }
                };
                if !ok {
                    let msg = format!("there is no feature or dependency `{x}`");
                    self.err("E1003", *span, msg);
                }
            }
        }
        self.m.feature_table = all
            .into_iter()
            .map(|(n, more)| (n, more.into_iter().map(|x| x.0).collect()))
            .collect();
        self.m.features = self.m.turn_on(&[]).features;
    }
}

/// Whether the file name of a C source starts with `@`. clang passes the bare file
/// name to its own cc1 process (`-main-file-name @x.c`), which then reads `x.c` in
/// the current directory as a response file, no matter what path we gave it. We
/// reject such names when reading `zex.toml`, which covers the package being built
/// and all its dependencies.
pub fn at_name(f: &str) -> bool {
    std::path::Path::new(f)
        .file_name()
        .is_some_and(|n| n.as_encoded_bytes().starts_with(b"@"))
}

/// The error for a C source whose name starts with `@` ([`at_name`]). There must be
/// no `:` before the `@`: messages from packages go through the address scrubber,
/// which would take `a:b@` for a password.
pub const AT_NAME: &str =
    "the name of a C source cannot start with `@`, which clang reads as a file of arguments";

#[cfg(test)]
mod tests {
    use super::*;
    use crate::SourceMap;

    fn go(text: &str) -> (Manifest, Vec<String>) {
        let mut sm = SourceMap::new();
        let f = sm.add("zex.toml".into(), text.into());
        let mut d = Diags::default();
        let m = read(text, f, &mut d);
        let said = d.list().iter().map(|e| {
            let (l, c) = sm.file(f).line_col(e.span.lo);
            format!("{} {l}:{c} {}", e.code, e.label)
        });
        (m, said.collect())
    }

    /// The example of a `zex.toml` from the spec, §38.2, without its comments.
    const EXAMPLE: &str = r#"[package]
name = "shop"
version = "0.3.1"
zex = "1.0"
description = "API bán hàng"
license = "MIT"

tier = "std"
unsafe = "allow"
panic = "unwind"
const_steps = 10000000

[dependencies]
markdown = { git = "https://example.com/zex/markdown", tag = "v1.4.0" }
shared_models = { path = "../shared_models" }
imaging = { git = "https://example.com/zex/imaging", tag = "v0.9.2", features = ["webp"] }

[dev-dependencies]
fake_data = { git = "https://example.com/zex/fake_data", tag = "v0.2.0" }

[features]
default = ["tzdata"]
tzdata = []
metrics = ["dep:statsd"]

[runtime]
workers = 4
blocking_threads = 64
stack = "256kb"
exit_grace = "5s"

[link]
libs = ["sqlite3"]
c_sources = ["vendor/tiny.c"]
c_include = ["vendor/include"]

[target.thumbv7m-none-eabi]
memory = { flash = "0x08000000:64kb", ram = "0x20000000:20kb" }
runner = "probe-rs run --chip STM32F103C8"

[bundle]
id = "com.example.shop"
name = "Shop"
icon = "assets/icon.png"

[deploy.cpanel]
host = "example.com"
user = "tenuser"
domain = "api.example.com"
"#;

    /// `EXAMPLE` is a copy, because the spec isn't in every copy of the source tree.
    #[test]
    fn the_example_is_the_one_of_the_spec() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/LANGUAGE.md");
        let md = match std::fs::read_to_string(path) {
            Ok(md) => md,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                eprintln!("not compared: docs/LANGUAGE.md is not in this tree");
                return;
            }
            Err(e) => panic!("{path}: {e}"),
        };
        let from = md.find("```toml\n[package]").unwrap() + 8;
        let text = &md[from..from + md[from..].find("```").unwrap()];
        let bare = |l: &str| l.split('#').next().unwrap().trim_end().to_string();
        let lines: Vec<String> = text.lines().map(bare).collect();
        assert_eq!(lines, EXAMPLE.lines().collect::<Vec<_>>());
        read_the_example(text);
    }

    #[test]
    fn the_example_of_the_language() {
        read_the_example(EXAMPLE);
    }

    fn read_the_example(text: &str) {
        // With a language version we know, and the `statsd` package that one of the
        // features refers to.
        let text = text.replace(
            "[dependencies]\n",
            "[dependencies]\nstatsd = { path = \"../statsd\", optional = true }\n",
        );
        let (m, said) = go(&text.replace("zex = \"1.0\"", "zex = \"0.2\""));
        assert_eq!(said, [] as [String; 0]);
        assert_eq!(m.name, "shop");
        assert_eq!(m.libs, ["sqlite3"]);
        assert_eq!(m.c_sources[0].0, "vendor/tiny.c");
        assert_eq!(m.features[1], ("tzdata".into(), true));
        assert_eq!(m.features[2], ("metrics".into(), false));
        let (_, said) = go(&text);
        assert_eq!(said, ["E1003 4:7 this package needs Zex 1.0"]);
    }

    /// A C source whose name starts with `@` is an error at its own position in the
    /// list. A directory, or any other part of the path, may start with `@`.
    #[test]
    fn a_c_source_named_at_is_wrong() {
        let p = "[package]\nname = \"a\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n[link]\n";
        let (m, said) = go(&format!(
            "{p}c_sources = [\"ok.c\", \"@x.c\", \"@d/y.c\", \"d/@z.c\"]\n"
        ));
        assert_eq!(
            said,
            [
                "E1003 7:22 the name of a C source cannot start with `@`, which clang reads as a file of arguments",
                "E1003 7:40 the name of a C source cannot start with `@`, which clang reads as a file of arguments",
            ]
        );
        assert_eq!(m.c_sources.len(), 4);
    }

    #[test]
    fn names_have_1_to_64_characters() {
        let named = |n: usize| go(&format!("[package]\nname = '{}'", "a".repeat(n))).1;
        assert_eq!(named(1), [] as [String; 0]);
        assert_eq!(named(64), [] as [String; 0]);
        let long = ["E1003 2:8 the name of a package has 1 to 64 characters"];
        assert_eq!(named(65), long);
        assert_eq!(named(5000), long);
        let dep = |n: usize| {
            let text = format!(
                "[package]\nname = 'a'\n[dependencies]\n{} = {{ path = '../b' }}",
                "b".repeat(n)
            );
            go(&text).1
        };
        assert_eq!(dep(64), [] as [String; 0]);
        assert_eq!(
            dep(65),
            ["E1003 4:1 the name of a package has 1 to 64 characters"]
        );
        assert!(valid_name("a") && valid_name(&"a".repeat(64)));
        assert!(!valid_name("") && !valid_name(&"a".repeat(65)));
    }

    #[test]
    fn what_is_wrong() {
        let p = "[package]\nname = \"a\"\n";
        for (text, want) in [
            ("", "E1003 1:1 there is no `[package]` table"),
            (
                "name = 'a'\n[package]\nname = 'a'",
                "E1002 1:1 `name` stands before every table",
            ),
            ("[package]", "E1003 1:1 `[package]` needs a `name`"),
            (
                "[package]\nname = a",
                "E1001 2:8 `a` is not a value; a text needs quotes",
            ),
            (
                "[package]\nname = 'a' x",
                "E1001 2:12 expected the end of the line",
            ),
            (
                "[package]\nname = 'a\n",
                "E1001 2:8 this text has no closing quote",
            ),
            (
                "[package]\nname = 'My-app'",
                "E1003 2:8 `My-app` cannot be the name of a package",
            ),
            // Names that are empty or too long.
            (
                "[package]\nname = ''",
                "E1003 2:8 the name of a package has 1 to 64 characters",
            ),
            (
                "[package]\nname = \"\"",
                "E1003 2:8 the name of a package has 1 to 64 characters",
            ),
            (
                "[package]\nname = 1",
                "E1003 2:8 `name` is a text in quotes",
            ),
            (
                "[package]\nname = 'a'\nname = 'b'",
                "E1001 3:1 the key `name` is written twice",
            ),
            (
                "[package]\nname = 'a'\n[link]\nlibs = ['z', '-lz']",
                "E1003 4:14 `-lz` is not the name of a C library: letters, digits, `_`, `+`, `.`, `-`, and it does not start with `-`",
            ),
            (
                "[package]\nname = 'a'\ntier = 'os'",
                "E1003 3:8 `tier` is \"core\" or \"alloc\" or \"std\"",
            ),
            (
                "[package]\nname = 'a'\nversoin = '1'",
                "E1002 3:1 `[package]` has no key `versoin`",
            ),
            (
                "[package]\nname = 'a'\nversion = '1'",
                "E1003 3:11 a version is three numbers: \"1.0.0\"",
            ),
        ] {
            assert_eq!(go(text).1, [want], "{text}");
        }
        for (text, want) in [
            ("[packages]", "E1002 3:1 there is no table `[packages]`"),
            (
                "[package]",
                "E1001 3:1 the table `[package]` is written twice",
            ),
            (
                "[[bin]]",
                "E1001 3:2 lists of tables (`[[name]]`) are not used in `zex.toml`",
            ),
            (
                "[dependencies]\nx = '1.0'",
                "E1003 4:5 where `x` comes from is a table",
            ),
            (
                "[dependencies]\nx = { git = 'u', branch = 'b' }",
                "E1003 4:18 a branch is not the same at each build",
            ),
            (
                "[dependencies]\nx = { git = 'u' }",
                "E1003 4:5 a dependency with `git` has either `tag` or `rev`",
            ),
            (
                "[dependencies.x]\npath = '../x'\nfoo = 1",
                "E1002 5:1 a dependency has no key `foo`",
            ),
            (
                "[features]\ndefault = ['y']",
                "E1003 4:12 there is no feature or dependency `y`",
            ),
            (
                "[link]\nlibs = 'm'",
                "E1003 4:8 `libs` is a list of texts: [\"...\"]",
            ),
            (
                "[link]\nlibs = [\n  'm', # comment\n  3,\n]",
                "E1003 6:3 `libs` is a text in quotes",
            ),
            (
                "[link]\nlibs = ['a', ':b/c']",
                "E1003 4:14 `...` is not the name of a C library: letters, digits, `_`, `+`, `.`, `-`, and it does not start with `-`",
            ),
            (
                "[link]\nlibs = ['']",
                "E1003 4:9 `` is not the name of a C library: letters, digits, `_`, `+`, `.`, `-`, and it does not start with `-`",
            ),
            (
                "[runtime]\nworkers = 0",
                "E1003 4:11 `workers` is a number above 0",
            ),
            (
                "[runtime]\nworkers = 5000",
                "E1003 4:11 `workers` is at most 1024",
            ),
            (
                "[runtime]\nstack = '4kb'",
                "E1003 4:9 `stack` is a size from \"64kb\" to \"256mb\"",
            ),
            (
                "[runtime]\nstack = '99999999999999999999mb'",
                "E1003 4:9 `stack` is a size from \"64kb\" to \"256mb\"",
            ),
            (
                "[runtime]\nexit_grace = 5",
                "E1003 4:14 `exit_grace` is a time from \"0s\" to \"60m\", such as \"500ms\"",
            ),
            (
                "[workspace]\nmembers = ['a']",
                "E1004 3:1 several packages in one repository",
            ),
        ] {
            assert_eq!(go(&format!("{p}{text}")).1, [want], "{text}");
        }
    }

    #[test]
    fn dependencies() {
        let (m, said) = go(
            "[package]\nname = 'a'\nversion = '1.2.3'\n[dependencies]\nb = { git = 'u', tag = 'v1.0.0', features = ['x'] }\n[dev-dependencies.c]\npath = '../c'\noptional = true\n[features]\ndefault = ['f']\nf = ['g', 'b/y']\ng = ['f']\nh = ['dep:c']\n",
        );
        assert_eq!(said, [] as [String; 0]);
        assert_eq!(m.version.to_string(), "1.2.3");
        let [b, c] = &m.dependencies[..] else {
            panic!("two dependencies")
        };
        let at = GitRef::Tag("v1.0.0".into());
        let url = "u".to_string();
        assert_eq!(b.source, Source::Git { url, at });
        assert_eq!((&b.features[..], b.dev), (&["x".to_string()][..], false));
        assert_eq!(c.source, Source::Path("../c".into()));
        assert!(c.dev && c.optional);
        let on = |t: &Turned, n: &str| t.features.iter().any(|f| f.0 == n && f.1);
        let t = m.turn_on(&[]);
        assert!(on(&t, "f") && on(&t, "g") && !on(&t, "h"));
        assert_eq!(t.of_deps, [("b".to_string(), "y".to_string())]);
        let t = m.turn_on(&["h".into(), "z".into()]);
        assert!(on(&t, "h") && t.optional.contains(&"c".to_string()));
        assert_eq!(t.unknown, ["z"]);
    }

    #[test]
    fn the_pages_of_an_app() {
        let (m, said) = go(
            "[package]\nname = 'a'\n[ui]\ndir = 'ui'\nopen = ['https://example.com/docs/']\nconnect = ['https://api.example.com']\n[bundle]\nid = 'com.example.a'\n",
        );
        assert_eq!(said, [] as [String; 0]);
        let ui = m.ui.unwrap();
        assert_eq!(ui.dir.0, "ui");
        assert_eq!(ui.open[0].0, "https://example.com/docs/");
        assert_eq!(ui.connect[0].0, "https://api.example.com");
        assert!(ui.img.is_empty());
        assert_eq!(m.bundle[0].0, "id");
        assert_eq!(m.bundle[0].1, "com.example.a");
        let (m, said) = go("[package]\nname = 'a'\n[ui]\nopen = []\nwhere = 1\n");
        assert!(
            said.iter()
                .any(|s| s.contains("E1003") && s.contains("needs a `dir`")),
            "{said:?}"
        );
        assert!(said.iter().any(|s| s.contains("where")), "{said:?}");
        assert!(m.ui.is_some());
    }

    #[test]
    fn versions() {
        for s in ["1.2", "1.2.3.4", "01.0.0", "+1.0.0", "1.0.0-a", "", "1..0"] {
            assert_eq!(Version::parse(s), None, "{s}");
        }
        assert!(Version::parse("1.10.0") > Version::parse("1.9.9"));
    }

    #[test]
    fn never_panics() {
        let text = "[package]\nname = \"a\\u00e9\"\nx = [1, { a = 'b' }]\n";
        for i in 0..text.len() {
            go(&text[..i]);
            let mut s = text.to_string();
            if s.is_char_boundary(i) {
                s.insert(i, 'é');
                go(&s);
            }
        }
    }
}
