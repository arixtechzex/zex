//! Goes from a `zex.toml` to the graph of packages it's built from.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Component, Path, PathBuf};

use zex_syntax::graph::{Edge, PackageGraph, PackageNode};
use zex_syntax::manifest::{self, Dependency, GitRef, Manifest, Source, Version};
use zex_syntax::{Diagnostic, Diags, FileId, SourceMap, Span};

use crate::lock::{self, name_of, From, Id, Lock, Locked};
use crate::store::{self, read_small, Store, MAX_TOML};
use crate::{address, git, tree, Can, Fail, Options, Problem, Resolved};

/// Limits graphs that never end, where each package of a repository asks
/// for yet another one.
const MAX_PACKAGES: usize = 1000;
/// Limit on the features and dependencies we look at. Packages that need each other
/// can turn on features one at a time.
const MAX_WORK: usize = 500_000;

pub fn resolve(dir: &Path, root: &Manifest, dev: bool, o: &Options) -> Result<Resolved, Problem> {
    let store = Store::new(o);
    let dir = real(dir)?;
    if o.locked {
        exactly(&store, &dir, root)?;
    }
    let mut w = Walk::new(&store, dir, root, None, How::Lock { vendor: true });
    if root.dependencies.iter().any(|d| dev || !d.dev) {
        w.go(dev);
        w.no_circles();
        w.same_features();
    }
    // Do this even if nothing in it was needed. An unreadable `zex.lock` should be
    // reported now, not when someone adds the first package.
    if let Err(e) = w.lock().map(drop) {
        w.diags.push(e);
    }
    w.ok()?;
    let mut r = Resolved {
        graph: PackageGraph::default(),
        can: Vec::new(),
        files: w.read,
        notes: Vec::new(),
    };
    for n in w.nodes {
        r.can.push(n.can);
        r.graph.packages.push(n.node);
    }
    r.notes = store.notes.take();
    Ok(r)
}

pub fn real(dir: &Path) -> Result<PathBuf, Problem> {
    dir.canonicalize()
        .map_err(|e| Fail::new("E1116", format!("cannot open {}: {e}", dir.display())).into())
}

/// `--locked`: resolving with the packages in `zex.lock` must produce
/// the same `zex.lock`.
fn exactly(store: &Store, dir: &Path, root: &Manifest) -> Result<(), Problem> {
    let mut w = Walk::all(
        store,
        dir.to_path_buf(),
        root,
        None,
        How::Lock { vendor: true },
    );
    let is = w.lock().map(|l| l.cloned());
    let is = is.map_err(|e| w.problem_with(e))?;
    w.ok()?;
    if is.is_none() && root.dependencies.is_empty() {
        return Ok(());
    }
    let top = Span::new(FileId(0), 0, 0);
    let Some(is) = is else {
        let e = Diagnostic::error("E1106", top, "there is no `zex.lock`");
        return Err(w.problem_with(e.with_help("run `zex update`")));
    };
    let should = w.to_lock(is.vendor);
    for (id, p) in &is.packages {
        let name = name_of(id);
        let e = match should.packages.get(id) {
            None => Diagnostic::error("E1107", p.span.0, format!("nothing needs `{name}`")),
            Some(q) if p != q => {
                let msg = format!("`{name}` has other dependencies, features or versions now");
                Diagnostic::error("E1106", p.span.0, msg)
            }
            Some(_) => continue,
        };
        w.diags.push(e.with_help("run `zex update`"));
    }
    for id in should.packages.keys() {
        if !is.packages.contains_key(id) {
            let msg = format!("`zex.lock` has no `{}`", name_of(id));
            let e = Diagnostic::error("E1106", top, msg);
            w.diags.push(e.with_help("run `zex update`"));
        }
    }
    w.ok()
}

/// A package that was found.
pub struct Node {
    pub node: PackageNode,
    pub from: Where,
    /// Features requested by others.
    asked: BTreeSet<String>,
    pub can: Can,
    /// For each of `node.deps`, the place that asks for it.
    spans: Vec<Span>,
    /// The first place that asks for it.
    by: Span,
}

pub enum Where {
    Dir,
    /// As recorded in `zex.lock`.
    Git(Box<Locked>),
}

/// How to choose the version of a package from a repository.
pub enum How<'a> {
    /// As in `zex.lock`. Uses `vendor/` if the lock says so and `vendor` is set.
    Lock { vendor: bool },
    /// As in `Pick`, which records what's requested.
    Pick(&'a mut Pick),
}

/// Chooses versions: the highest of those requested, counting the one in `zex.lock`
/// as a request. If a package is requested more than once, we have to know all
/// requests first. So this works in rounds. Each round uses the packages as chosen
/// so far, and the requests it finds are for the next round. That makes the result
/// independent of the order of the requests.
#[derive(Default)]
pub struct Pick {
    /// The previous `zex.lock`.
    pub old: Lock,
    /// Minimum versions that apply even though nobody requests them.
    pub raised: BTreeMap<Id, Version>,
    /// Commits of the tags looked up so far, by address and version.
    pub commits: HashMap<(String, Version), String>,
    chosen: BTreeMap<Id, (String, Version)>,
    asked: BTreeMap<Id, (String, Version)>,
    /// Errors by version. There will be another round.
    failed: HashMap<(String, Version), Fail>,
}

impl Pick {
    /// The entry in `zex.lock`, if it's from that address and has a tag.
    fn pin(&self, id: &Id, url: &str) -> Option<&Locked> {
        let p = self.old.packages.get(id)?;
        let same = matches!(&p.from, From::Git { url: u, at: GitRef::Tag(_), .. } if u == url);
        same.then_some(p)
    }

    /// Takes over the requested versions. False if none of them was higher.
    pub fn next(&mut self) -> bool {
        let mut new = false;
        for (id, (url, v)) in std::mem::take(&mut self.asked) {
            let pin = self.pin(&id, &url).map(|p| p.version);
            let v = v.max(pin.unwrap_or_default());
            let v = v.max(self.raised.get(&id).copied().unwrap_or_default());
            if self.chosen.get(&id).is_none_or(|c| c.1 < v) {
                self.chosen.insert(id, (url, v));
                new = true;
            }
        }
        new
    }

    fn package(&mut self, store: &Store, url: &str, v: Version) -> Result<Locked, Fail> {
        let key = (url.to_string(), v);
        if let Some(f) = self.failed.get(&key) {
            return Err(f.clone());
        }
        let r = self.look(store, url, v);
        if let Err(f) = &r {
            self.failed.insert(key, f.clone());
        }
        r
    }

    fn look(&mut self, store: &Store, url: &str, v: Version) -> Result<Locked, Fail> {
        let tag = format!("v{v}");
        let commit = match self.commits.get(&(url.to_string(), v)) {
            Some(c) => c.clone(),
            None => {
                store.no_network("the commits of tags are not known")?;
                git::commit_of_tag(store.o, url, &tag)?
            }
        };
        self.commits.insert((url.into(), v), commit.clone());
        let got = store.get(url, &commit, None, None)?;
        let at = GitRef::Tag(tag);
        Ok(entry(url, at, v, commit, got))
    }
}

fn entry(url: &str, at: GitRef, version: Version, commit: String, got: store::Got) -> Locked {
    Locked {
        version,
        from: From::Git {
            url: url.into(),
            at,
            commit,
            hash: got.hash,
        },
        dependencies: Vec::new(),
        features: Vec::new(),
        can: got.can,
        span: Default::default(),
    }
}

pub struct Walk<'a> {
    store: &'a Store<'a>,
    pub how: How<'a>,
    pub nodes: Vec<Node>,
    by_id: HashMap<Id, usize>,
    by_dir: HashMap<PathBuf, usize>,
    /// `zex.lock`, if we needed it and could read it.
    found: Option<Lock>,
    looked: bool,
    pub diags: Diags,
    /// The files that messages refer to, by number, with name and content.
    /// The first is the root's `zex.toml`, which is only read again if
    /// there's a message about it.
    texts: Vec<(String, Option<String>)>,
    read: Vec<PathBuf>,
}

impl<'a> Walk<'a> {
    /// `text` is the content of the root's `zex.toml` if it differs
    /// from the one on disk.
    pub fn new(
        store: &'a Store<'a>,
        dir: PathBuf,
        root: &Manifest,
        text: Option<&str>,
        how: How<'a>,
    ) -> Walk<'a> {
        let on = root.features.iter().filter(|f| f.1);
        let toml = dir.join("zex.toml");
        Walk {
            store,
            how,
            by_id: HashMap::from([((root.name.clone(), root.version.major), 0)]),
            by_dir: HashMap::from([(dir.clone(), 0)]),
            nodes: vec![Node {
                asked: on.map(|f| f.0.clone()).collect(),
                can: from_toml(root),
                node: PackageNode {
                    dir,
                    manifest: root.clone(),
                    is_root: true,
                    fetched: false,
                    deps: Vec::new(),
                },
                from: Where::Dir,
                spans: Vec::new(),
                by: root.name_span,
            }],
            found: None,
            looked: false,
            diags: Diags::default(),
            texts: vec![(shown(&toml), text.map(String::from))],
            read: vec![toml],
        }
    }

    /// Finds the packages for `zex.lock`: with all features of the root on, and
    /// including what its tests need. That way one `zex.lock` works for all builds.
    pub fn all(
        store: &'a Store<'a>,
        dir: PathBuf,
        root: &Manifest,
        text: Option<&str>,
        how: How<'a>,
    ) -> Walk<'a> {
        let mut root = root.clone();
        root.features.iter_mut().for_each(|f| f.1 = true);
        let mut w = Walk::new(store, dir, &root, text, how);
        w.go(true);
        w.no_circles();
        w
    }

    pub fn ok(&mut self) -> Result<(), Problem> {
        match self.diags.has_errors() {
            true => Err(self.problem()),
            false => Ok(()),
        }
    }

    pub fn problem_with(&mut self, e: Diagnostic) -> Problem {
        self.diags.push(e);
        self.problem()
    }

    fn problem(&mut self) -> Problem {
        let mut sm = SourceMap::new();
        for (name, text) in &self.texts {
            let root = || std::fs::read_to_string(&self.read[0]).unwrap_or_default();
            let text = text.clone().unwrap_or_else(root);
            sm.add(name.clone(), zex_syntax::toml::stars(&text));
        }
        Problem::at(sm, std::mem::take(&mut self.diags))
    }

    /// The `zex.lock` for what was found.
    pub fn to_lock(&self, vendor: bool) -> Lock {
        let id = |i: usize| {
            let m = &self.nodes[i].node.manifest;
            (m.name.clone(), m.version.major)
        };
        let mut lock = Lock {
            vendor,
            ..Lock::default()
        };
        for (i, n) in self.nodes.iter().enumerate().skip(1) {
            let m = &n.node.manifest;
            let mut p = match &n.from {
                Where::Git(p) => (**p).clone(),
                Where::Dir => Locked {
                    version: m.version,
                    from: From::Path(way(&self.nodes[0].node.dir, &n.node.dir)),
                    dependencies: Vec::new(),
                    features: Vec::new(),
                    can: Can::default(),
                    span: Default::default(),
                },
            };
            p.dependencies = n.node.deps.iter().map(|e| id(e.to)).collect();
            p.dependencies.sort();
            p.dependencies.dedup();
            let on = m.features.iter().filter(|f| f.1);
            p.features = on.map(|f| f.0.clone()).collect();
            p.features.sort();
            lock.packages.insert(id(i), p);
        }
        lock
    }

    /// Finds all packages. A request for features of a package can turn up after we've
    /// processed it, and features can bring in more packages, so the same package may
    /// be processed several times.
    fn go(&mut self, dev: bool) {
        let mut found: HashMap<(usize, usize), Option<usize>> = HashMap::new();
        let mut seen = HashSet::from([0]);
        let mut todo = VecDeque::from([0]);
        let mut work = 0;
        while let Some(i) = todo.pop_front() {
            let n = &self.nodes[i];
            let asked: Vec<String> = n.asked.iter().cloned().collect();
            let turned = n.node.manifest.turn_on(&asked);
            let deps = n.node.manifest.dependencies.clone();
            work += 10 + deps.len() + turned.features.len();
            self.nodes[i].node.manifest.features = turned.features;
            let optional: HashSet<String> = turned.optional.into_iter().collect();
            let mut more: HashMap<String, Vec<String>> = HashMap::new();
            for (d, f) in turned.of_deps {
                more.entry(d).or_default().push(f);
            }
            for (k, d) in deps.iter().enumerate() {
                if d.dev && !(i == 0 && dev) || d.optional && !optional.contains(&d.name) {
                    continue;
                }
                if work > MAX_WORK || self.nodes.len() > MAX_PACKAGES {
                    let msg = format!("more than {MAX_PACKAGES} packages, or too many features");
                    self.diags.error("E1109", d.span, msg);
                    return;
                }
                let to = match found.get(&(i, k)) {
                    Some(to) => *to,
                    None => {
                        let to = self.find(i, d).unwrap_or_else(|e| {
                            self.diags.push(e);
                            None
                        });
                        // All the others would give the same error.
                        if self.store.full() {
                            return;
                        }
                        let to = to.filter(|to| self.edge(i, d, *to));
                        found.insert((i, k), to);
                        to
                    }
                };
                let Some(to) = to else { continue };
                let mut new = seen.insert(to);
                let more = more.get(&d.name).into_iter().flatten();
                for f in d.features.iter().chain(more) {
                    work += 1;
                    new |= self.ask(d, to, f);
                }
                if new && !todo.contains(&to) {
                    todo.push_back(to);
                }
            }
        }
    }

    /// Requests a feature of package `to`. Returns whether it's a new one.
    fn ask(&mut self, d: &Dependency, to: usize, f: &str) -> bool {
        let n = &mut self.nodes[to];
        if n.asked.contains(f) {
            return false;
        }
        let m = &n.node.manifest;
        if m.features.iter().any(|x| x.0 == f) {
            return n.asked.insert(f.to_string());
        }
        // It may be processed again and repeat the request.
        let said = &mut self.diags;
        if !said
            .list()
            .iter()
            .any(|e| e.code == "E1118" && e.span == d.span)
        {
            said.push(no_feature(d, f, m));
        }
        false
    }

    /// Makes package `to` visible to package `i`, unless that already has a different
    /// one with the same name.
    fn edge(&mut self, i: usize, d: &Dependency, to: usize) -> bool {
        let tier = |n: usize| self.nodes[n].node.manifest.tier;
        // Tests can use all of `std`, no matter what they test.
        if tier(to) > tier(i) && !d.dev {
            let (a, b) = (tier(to).name(), tier(i).name());
            let msg = format!("`{}` is of tier `{a}`, and this package of `{b}`", d.name);
            self.diags.error("E1112", d.span, msg);
            return false;
        }
        let n = &mut self.nodes[i];
        match n.node.deps.iter_mut().find(|e| e.name == d.name) {
            Some(e) if e.to == to => e.dev &= d.dev,
            Some(_) => {
                let msg = format!("`{}` is another package in the other table", d.name);
                self.diags.error("E1103", d.span, msg);
                return false;
            }
            None => {
                n.node.deps.push(Edge {
                    name: d.name.clone(),
                    to,
                    dev: d.dev,
                });
                n.spans.push(d.span);
            }
        }
        true
    }

    /// The package that package `i` requests with `d`. `None` if an error has
    /// been reported already.
    fn find(&mut self, i: usize, d: &Dependency) -> Result<Option<usize>, Diagnostic> {
        match &d.source {
            Source::Path(p) => self.in_dir(i, d, p),
            Source::Git { url, at } => self.in_git(d, url, at),
        }
    }

    fn in_dir(&mut self, i: usize, d: &Dependency, p: &str) -> Result<Option<usize>, Diagnostic> {
        let no = |code, msg: String| Diagnostic::error(code, d.span, msg);
        if self.nodes[i].node.fetched {
            let msg = "a package from a repository has no packages with `path`";
            return Err(no("E1129", msg.into()).with_help("it can ask for them with `git`"));
        }
        address::check_path(p).map_err(|why| no("E1129", why))?;
        let Ok(dir) = self.nodes[i].node.dir.join(p).canonicalize() else {
            return Err(no("E1116", format!("there is no directory `{p}`")));
        };
        if let Some(&to) = self.by_dir.get(&dir) {
            let m = &self.nodes[to].node.manifest;
            return match m.name == d.name {
                true => Ok(Some(to)),
                false => Err(other_name(d, m)),
            };
        }
        let toml = dir.join("zex.toml");
        let Some(m) = self.open(&dir, shown(&toml), d)? else {
            return Ok(None);
        };
        self.read.push(toml);
        let id = (m.name.clone(), m.version.major);
        if let Some(&other) = self.by_id.get(&id) {
            return Err(self.two(d, &id, other));
        }
        self.by_dir.insert(dir.clone(), self.nodes.len());
        Ok(Some(self.add(d, dir, m, Where::Dir)))
    }

    fn in_git(
        &mut self,
        d: &Dependency,
        url: &str,
        at: &GitRef,
    ) -> Result<Option<usize>, Diagnostic> {
        let no = |code, msg: String| Diagnostic::error(code, d.span, msg);
        address::check_url(url).map_err(|why| no("E1129", why))?;
        match at {
            GitRef::Tag(t) => {
                address::check_tag(t).map_err(|why| no("E1129", why))?;
                let v = t.strip_prefix('v').and_then(Version::parse);
                let msg = "a tag is `v` and the version, as `v1.4.0`";
                let v = v.ok_or_else(|| no("E1104", msg.into()))?;
                self.version(d, url, v)
            }
            GitRef::Rev(r) => {
                address::check_rev(r).map_err(|why| no("E1129", why))?;
                self.commit(d, url, r)
            }
        }
    }

    /// A package with a tag.
    fn version(
        &mut self,
        d: &Dependency,
        url: &str,
        v: Version,
    ) -> Result<Option<usize>, Diagnostic> {
        let id = (d.name.clone(), v.major);
        let there = self.by_id.get(&id).copied();
        if let Some(to) = there {
            let same = match &self.nodes[to].from {
                Where::Git(p) => {
                    matches!(&p.from, From::Git { url: u, at: GitRef::Tag(_), .. } if u == url)
                }
                Where::Dir => false,
            };
            if !same {
                return Err(self.two(d, &id, to));
            }
        }
        if let How::Pick(pick) = &mut self.how {
            let other = pick.asked.get(&id).or(pick.chosen.get(&id));
            if let Some((u, _)) = other.filter(|o| o.0 != url) {
                return Err(two_urls(d, &id, u));
            }
            let a = pick.asked.entry(id.clone()).or_insert((url.into(), v));
            a.1 = a.1.max(v);
            if there.is_some() {
                return Ok(there);
            }
            // Not chosen yet, so there will be another round.
            let Some((_, v)) = pick.chosen.get(&id).cloned() else {
                return Ok(None);
            };
            let pin = pick.pin(&id, url).filter(|p| p.version == v).cloned();
            let old = pick.old.vendor;
            let (p, dir) = match pin {
                Some(p) => {
                    // Packages in `vendor/` don't need the network.
                    let dir = match old.then(|| self.vendored(&p, d)) {
                        Some(Ok(dir)) => Ok(dir),
                        _ => self.cached(&p),
                    };
                    (p, dir.map_err(|f| said(f, d))?)
                }
                None => {
                    let p = pick.package(self.store, url, v);
                    let p = p.map_err(|f| said(f, d))?;
                    let dir = self.cached(&p).map_err(|f| said(f, d))?;
                    (p, dir)
                }
            };
            return self.take(d, dir, p);
        }
        if let Some(to) = there {
            let has = self.nodes[to].node.manifest.version;
            return match v <= has {
                true => Ok(Some(to)),
                false => Err(old(d, format!("`zex.lock` has `{}` {has}", d.name))),
            };
        }
        let what = format!("with tag `v{v}`");
        let fits = |p: &Locked| {
            p.version.major == v.major
                && matches!(&p.from, From::Git { url: u, at: GitRef::Tag(_), .. } if u == url)
        };
        let Some(p) = self.entry(d, &what, fits)? else {
            return Ok(None);
        };
        if v > p.version {
            return Err(old(d, format!("`zex.lock` has `{}` {}", d.name, p.version)));
        }
        let dir = self.dir_of(&p, d)?;
        self.take(d, dir, p)
    }

    /// A package at a given commit. Its version is in its `zex.toml`.
    fn commit(&mut self, d: &Dependency, url: &str, r: &str) -> Result<Option<usize>, Diagnostic> {
        let is = |p: &Locked| matches!(&p.from, From::Git { url: u, at: GitRef::Rev(a), .. } if u == url && a == r);
        for (i, n) in self.nodes.iter().enumerate() {
            if matches!(&n.from, Where::Git(p) if is(p)) && n.node.manifest.name == d.name {
                return Ok(Some(i));
            }
        }
        if let How::Pick(pick) = &self.how {
            let mut all = pick.old.packages.iter();
            let pin = all.find(|(id, p)| id.0 == d.name && is(p));
            let pin = pin.map(|(_, p)| p.clone());
            let vendor = pick.old.vendor;
            if let Some(p) = pin {
                let dir = match vendor.then(|| self.vendored(&p, d)) {
                    Some(Ok(dir)) => Ok(dir),
                    _ => self.cached(&p),
                };
                return self.take(d, dir.map_err(|f| said(f, d))?, p);
            }
            let got = self.store.get(url, r, None, None).map_err(|f| said(f, d))?;
            let dir = got.dir.clone();
            let at = GitRef::Rev(r.into());
            // The version comes from the package.
            let v = store::manifest_in(&dir).version;
            return self.take(d, dir, entry(url, at, v, r.into(), got));
        }
        let Some(p) = self.entry(d, &format!("at commit {r}"), is)? else {
            return Ok(None);
        };
        let dir = self.dir_of(&p, d)?;
        self.take(d, dir, p)
    }

    /// The entry in `zex.lock` that matches `d`. `None` if the file can't be read,
    /// which has been reported.
    fn entry(
        &mut self,
        d: &Dependency,
        what: &str,
        fits: impl Fn(&Locked) -> bool,
    ) -> Result<Option<Locked>, Diagnostic> {
        let bad = |w: &Walk| w.diags.list().iter().any(|e| e.code == "E1114");
        let read = self.looked;
        self.lock()?;
        let Some(lock) = &self.found else {
            if read && bad(self) {
                return Ok(None);
            }
            return Err(old(d, "there is no `zex.lock`".into()));
        };
        let mut all = lock.packages.iter().filter(|(id, _)| id.0 == d.name);
        match all.find(|(_, p)| fits(p)) {
            Some((_, p)) => Ok(Some(p.clone())),
            None => {
                let msg = format!("`zex.lock` has no `{}` from here {what}", d.name);
                Err(old(d, msg))
            }
        }
    }

    /// Reads `zex.lock` once, and also reports an error only once.
    pub fn lock(&mut self) -> Result<Option<&Lock>, Diagnostic> {
        if !self.looked {
            self.looked = true;
            let file = self.nodes[0].node.dir.join("zex.lock");
            let help = "take it from the version control, or remove it and run `zex update`";
            let text = read_small(&file, lock::MAX_BYTES).map_err(|why| {
                let top = Span::new(FileId(0), 0, 0);
                let msg = format!("`zex.lock` {why}");
                Diagnostic::error("E1114", top, msg).with_help(help)
            })?;
            if let Some(text) = text {
                let id = self.file(shown(&file), &text);
                self.read.push(file);
                let l = lock::read(&text, id)
                    .map_err(|(span, why)| Diagnostic::error("E1114", span, why).with_help(help))?;
                self.found = Some(l);
            }
        }
        Ok(self.found.as_ref())
    }

    fn dir_of(&self, p: &Locked, d: &Dependency) -> Result<PathBuf, Diagnostic> {
        let vendor = matches!(self.how, How::Lock { vendor: true });
        let dir = match self.found.as_ref().is_some_and(|l| l.vendor) && vendor {
            true => self.vendored(p, d),
            false => self.cached(p),
        };
        dir.map_err(|f| said(f, d))
    }

    fn vendored(&self, p: &Locked, d: &Dependency) -> Result<PathBuf, Fail> {
        let From::Git { hash, .. } = &p.from else {
            return Err(Fail::new(
                "E1111",
                "a package with `path` is not in `vendor/`",
            ));
        };
        let name = format!("{}-{}", d.name, p.version);
        let dir = self.nodes[0].node.dir.join("vendor").join(&name);
        // `vendor/` came with the project, so it mustn't lead
        // outside of it.
        if !matches!(dir.canonicalize(), Ok(real) if real == dir) || !dir.is_dir() {
            let mut f = Fail::new("E1111", format!("there is no directory `vendor/{name}`"));
            f.help = Some("run `zex vendor`".into());
            return Err(f);
        }
        tree::same(&dir, hash, &p.can, self.store.o).map_err(|mut f| {
            f.notes
                .push(format!("the files are those in `vendor/{name}`"));
            f.help = Some("look at what was changed there; `zex vendor` puts them right".into());
            f
        })?;
        Ok(dir)
    }

    /// The directory of the package in the cache. Fetches the package
    /// if it isn't there.
    fn cached(&self, p: &Locked) -> Result<PathBuf, Fail> {
        let From::Git {
            url,
            commit,
            hash,
            at,
        } = &p.from
        else {
            return Err(Fail::new("E1111", "a package with `path` is not fetched"));
        };
        let tag = match at {
            GitRef::Tag(t) => Some(t.as_str()),
            GitRef::Rev(_) => None,
        };
        let got = self.store.get(url, commit, Some(hash), tag)?;
        match got.can == p.can {
            true => Ok(got.dir),
            false => Err(p.can.but(&got.can)),
        }
    }

    /// Adds the package `p`, whose files are in `dir`.
    fn take(
        &mut self,
        d: &Dependency,
        dir: PathBuf,
        p: Locked,
    ) -> Result<Option<usize>, Diagnostic> {
        let name = format!("{}-{}/zex.toml", d.name, p.version);
        let Some(m) = self.open(&dir, name, d)? else {
            return Ok(None);
        };
        if m.version != p.version {
            let msg = format!("the version there is {}, not {}", m.version, p.version);
            return Err(Diagnostic::error("E1104", d.span, msg));
        }
        let id = (m.name.clone(), m.version.major);
        if let Some(&other) = self.by_id.get(&id) {
            return Err(self.two(d, &id, other));
        }
        Ok(Some(self.add(d, dir, m, Where::Git(Box::new(p)))))
    }

    /// Reads the `zex.toml` of a package requested by `d`. Messages
    /// call the file `name`.
    fn open(
        &mut self,
        dir: &Path,
        name: String,
        d: &Dependency,
    ) -> Result<Option<Manifest>, Diagnostic> {
        let no = |code, msg: String| Err(Diagnostic::error(code, d.span, msg));
        let text = match read_small(&dir.join("zex.toml"), MAX_TOML) {
            Ok(Some(t)) => t,
            Ok(None) => return no("E1116", "there is no `zex.toml` in it".into()),
            Err(why) => return no("E1116", format!("its `zex.toml` {why}")),
        };
        let file = self.file(name, &text);
        let before = self.diags.list().len();
        let m = manifest::read(&text, file, &mut self.diags);
        if self.diags.list().len() == before && m.name != d.name {
            return Err(other_name(d, &m));
        }
        if !dir.join("src").join("lib.zex").is_file() {
            let msg = format!("`{}` has no `src/lib.zex`, so it is no library", d.name);
            return no("E1116", msg);
        }
        self.links(dir, &m);
        Ok((self.diags.list().len() == before).then_some(m))
    }

    /// Everything under `[link]` must be inside the package. The package being built
    /// has to follow the same rule, but this one could have been written by anyone.
    fn links(&mut self, dir: &Path, m: &Manifest) {
        let inside = |f: &str| {
            let p = dir.join(f).canonicalize().ok();
            p.filter(|p| p.starts_with(dir))
        };
        for (f, span) in &m.c_sources {
            let msg = if !f.ends_with(".c") {
                "a C source ends in `.c`"
            } else if !inside(f).is_some_and(|p| p.is_file()) {
                "there is no such file in the package"
            } else {
                continue;
            };
            self.diags.error("E1003", *span, msg);
        }
        for (f, span) in &m.c_include {
            if !inside(f).is_some_and(|p| p.is_dir()) {
                let msg = "there is no such directory in the package";
                self.diags.error("E1003", *span, msg);
            }
        }
    }

    fn add(&mut self, d: &Dependency, dir: PathBuf, m: Manifest, from: Where) -> usize {
        let i = self.nodes.len();
        self.by_id.insert((m.name.clone(), m.version.major), i);
        self.nodes.push(Node {
            can: match &from {
                Where::Git(p) => p.can,
                Where::Dir => from_toml(&m),
            },
            node: PackageNode {
                dir,
                manifest: m,
                is_root: false,
                fetched: matches!(from, Where::Git(_)),
                deps: Vec::new(),
            },
            from,
            asked: BTreeSet::new(),
            spans: Vec::new(),
            by: d.span,
        });
        i
    }

    fn file(&mut self, name: String, text: &str) -> FileId {
        self.texts.push((name, Some(text.to_string())));
        FileId(self.texts.len() as u32 - 1)
    }

    /// `d` requests a package that we already have from a different place.
    fn two(&self, d: &Dependency, id: &Id, other: usize) -> Diagnostic {
        let n = &self.nodes[other];
        let from = match &n.from {
            _ if other == 0 => "it is the package that is built".to_string(),
            Where::Dir => format!("it comes from the directory {}", n.node.dir.display()),
            Where::Git(p) => match &p.from {
                From::Git { url, at, .. } => {
                    let url = address::shown(url);
                    match at {
                        GitRef::Tag(t) => format!("it comes from {url} with tag `{t}`"),
                        GitRef::Rev(r) => format!("it comes from {url} at commit {r}"),
                    }
                }
                From::Path(p) => format!("it comes from {p}"),
            },
        };
        two_places(d, id, from)
    }

    /// Reports packages that have features on which aren't in `zex.lock`, since a
    /// feature can bring in things nobody has looked at.
    fn same_features(&mut self) {
        for n in &self.nodes {
            let Where::Git(p) = &n.from else { continue };
            let mut on = n.node.manifest.features.iter().filter(|f| f.1);
            if let Some((f, _)) = on.find(|f| !p.features.contains(&f.0)) {
                let name = &n.node.manifest.name;
                let msg = format!("`zex.lock` has `{name}` without the feature `{f}`");
                let e = Diagnostic::error("E1106", n.by, msg).with_help("run `zex update`");
                self.diags.push(e);
            }
        }
    }

    /// Reports packages that need each other.
    fn no_circles(&mut self) {
        // Remove those that need none of the rest, until no more can be removed.
        let mut needs: Vec<usize> = self.nodes.iter().map(|n| n.node.deps.len()).collect();
        let mut users = vec![Vec::new(); needs.len()];
        for (i, n) in self.nodes.iter().enumerate() {
            for e in &n.node.deps {
                users[e.to].push(i);
            }
        }
        let mut free: Vec<usize> = (0..needs.len()).filter(|i| needs[*i] == 0).collect();
        while let Some(i) = free.pop() {
            for u in &users[i] {
                needs[*u] -= 1;
                if needs[*u] == 0 {
                    free.push(*u);
                }
            }
        }
        // Every one that's left needs another one that's left.
        let Some(mut at) = (0..needs.len()).find(|i| needs[*i] > 0) else {
            return;
        };
        let mut way: Vec<(usize, Span)> = Vec::new();
        while !way.iter().any(|w| w.0 == at) {
            let n = &self.nodes[at];
            let next = n
                .node
                .deps
                .iter()
                .zip(&n.spans)
                .find(|(e, _)| needs[e.to] > 0);
            let Some((e, span)) = next else { return };
            way.push((at, *span));
            at = e.to;
        }
        let from = way.iter().position(|w| w.0 == at).unwrap_or(0);
        let name = |i: usize| format!("`{}`", self.nodes[i].node.manifest.name);
        let mut names: Vec<String> = way[from..].iter().map(|w| name(w.0)).collect();
        names.push(name(at));
        let msg = match &names[..] {
            [a, _] => format!("{a} needs itself"),
            _ => names.join(" needs "),
        };
        if let Some((_, span)) = way.last() {
            self.diags.error("E1115", *span, msg);
        }
    }
}

pub fn from_toml(m: &Manifest) -> Can {
    Can {
        c_code: !(m.libs.is_empty() && m.c_sources.is_empty() && m.c_include.is_empty()),
        ..Can::default()
    }
}

fn said(f: Fail, d: &Dependency) -> Diagnostic {
    let mut e = Diagnostic::error(f.code, d.span, f.message);
    (e.notes, e.help) = (f.notes, f.help);
    e
}

fn old(d: &Dependency, msg: String) -> Diagnostic {
    Diagnostic::error("E1106", d.span, msg).with_help("run `zex update`")
}

fn other_name(d: &Dependency, m: &Manifest) -> Diagnostic {
    let msg = format!("the package there is `{}`, not `{}`", m.name, d.name);
    Diagnostic::error("E1130", d.name_span, msg).with_help(format!("write `{} = ...`", m.name))
}

fn no_feature(d: &Dependency, f: &str, m: &Manifest) -> Diagnostic {
    let msg = format!("`{}` has no feature `{f}`", d.name);
    let names: Vec<String> = m
        .feature_table
        .iter()
        .map(|x| format!("`{}`", x.0))
        .collect();
    let help = match &names[..] {
        [] => "it has none".to_string(),
        n => format!("it has {}", n[..n.len().min(20)].join(", ")),
    };
    Diagnostic::error("E1118", d.span, msg).with_help(help)
}

fn two_places(d: &Dependency, id: &Id, from: String) -> Diagnostic {
    let msg = format!("version {} of `{}` is in the build already", id.1, id.0);
    Diagnostic::error("E1103", d.span, msg)
        .with_note(from)
        .with_help("all who need a package have to ask for it at one place")
}

fn two_urls(d: &Dependency, id: &Id, url: &str) -> Diagnostic {
    two_places(d, id, format!("it comes from {}", address::shown(url)))
}

/// How to get from one directory to another, given both absolute paths.
pub fn way(from: &Path, to: &Path) -> String {
    let (a, b): (Vec<_>, Vec<_>) = (from.components().collect(), to.components().collect());
    let same = a.iter().zip(&b).take_while(|(a, b)| a == b).count();
    let mut out = vec!["..".to_string(); a.len() - same];
    let rest = b[same..].iter().map(|c| match c {
        Component::Normal(n) => n.to_string_lossy().into_owned(),
        c => c.as_os_str().to_string_lossy().into_owned(),
    });
    out.extend(rest);
    match out.is_empty() {
        true => ".".into(),
        false => out.join("/"),
    }
}

/// How messages refer to a file: relative to the current
/// directory if it's inside.
pub fn shown(p: &Path) -> String {
    let cwd = std::env::current_dir().and_then(|c| c.canonicalize());
    let rel = cwd
        .ok()
        .and_then(|c| p.strip_prefix(c).ok().map(Path::to_path_buf));
    rel.as_deref().unwrap_or(p).display().to_string()
}
