//! `zex add`, `zex remove`, `zex update` and `zex vendor`, the only commands that
//! change `zex.toml` and `zex.lock`.

use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};

use zex_syntax::manifest::{self, GitRef, Manifest, Version};
use zex_syntax::toml::quote;
use zex_syntax::{Diagnostic, Diags, SourceMap};

use crate::lock::{self, name_of, From, Id, Lock, Locked};
use crate::resolve::{real, shown, way, How, Pick, Walk, Where};
use crate::store::{self, read_small, Store, MAX_TOML};
use crate::tree::{self, Prepared};
use crate::{address, edit, git, Add, Can, Fail, Options, Problem};

/// Packages request others, which request others. No real graph is this deep.
const MAX_ROUNDS: usize = 100;

/// The package a command is run in.
struct Project<'a> {
    store: Store<'a>,
    dir: PathBuf,
    /// Its `zex.toml`.
    text: String,
    root: Manifest,
    /// Its `zex.lock`, if it has one.
    lock: Option<Lock>,
}

impl<'a> Project<'a> {
    fn open(dir: &Path, o: &'a Options) -> Result<Project<'a>, Problem> {
        let dir = real(dir)?;
        let file = dir.join("zex.toml");
        let text = match read_small(&file, 16 * MAX_TOML) {
            Ok(Some(t)) => t,
            Ok(None) => return Err(Fail::new("E1116", "there is no `zex.toml` here").into()),
            Err(why) => return Err(Fail::new("E1116", format!("`zex.toml` {why}")).into()),
        };
        let root = read(&file, &text)?;
        let store = Store::new(o);
        let mut w = Walk::new(
            &store,
            dir.clone(),
            &root,
            None,
            How::Lock { vendor: false },
        );
        let lock = w.lock().map(|l| l.cloned());
        let lock = lock.map_err(|e| w.problem_with(e))?;
        drop(w);
        Ok(Project {
            store,
            dir,
            text,
            root,
            lock,
        })
    }

    /// The packages for this `zex.toml`: the ones in the old `zex.lock` where it has
    /// them, otherwise as requested.
    fn choose(&self, text: &str, root: &Manifest, pick: &mut Pick) -> Result<Lock, Problem> {
        pick.old = self.lock.clone().unwrap_or_default();
        for _ in 0..MAX_ROUNDS {
            let how = How::Pick(&mut *pick);
            let mut w = Walk::all(&self.store, self.dir.clone(), root, Some(text), how);
            if self.store.full() {
                w.ok()?;
            }
            let How::Pick(p) = &mut w.how else { break };
            // This can be an error about a version that isn't used in the end.
            if p.next() {
                continue;
            }
            w.ok()?;
            let lock = w.to_lock(false);
            if lock::read(&lock.write(), Default::default()).as_ref() == Ok(&lock) {
                return Ok(lock);
            }
            // Only the name of a directory can contain something we can't read back.
            let what = "a directory of a package has a name that cannot be in `zex.lock`";
            return Err(Fail::new("E1129", what).into());
        }
        let what = "packages ask for others more than 100 deep";
        Err(Fail::new("E1109", what).into())
    }

    /// Where `zex.lock` and `zex.toml` are written. E1121 if one of them is a link out
    /// of the package. Call this before announcing a change, so that we don't announce
    /// something and then not do it.
    fn files(&self) -> Result<(PathBuf, PathBuf), Fail> {
        let files =
            ["zex.lock", "zex.toml"].map(|n| tree::in_package(&self.dir, &self.dir.join(n)));
        let [lock_file, toml_file] = files;
        Ok((lock_file?, toml_file?))
    }

    /// Writes both files or neither. If `vendor/` is in use, it's fixed up first.
    fn write(&self, text: &str, mut lock: Lock, out: &mut dyn Write) -> Result<(), Problem> {
        lock.vendor = self.lock.as_ref().is_some_and(|l| l.vendor);
        // Write nothing if one of them is a link out of the package.
        let (lock_file, toml_file) = self.files()?;
        if lock.vendor {
            self.fill_vendor(&lock)?;
        }
        let bad =
            |f: &str, e: std::io::Error| Fail::new("E1120", format!("cannot write `{f}`: {e}"));
        let mut ready = Vec::new();
        let empty = self.lock.is_none() && lock.packages.is_empty();
        for (name, file, old, new) in [
            (
                "zex.lock",
                lock_file,
                self.lock.as_ref().map(Lock::write),
                lock.write(),
            ),
            (
                "zex.toml",
                toml_file,
                Some(self.text.clone()),
                text.to_string(),
            ),
        ] {
            if old.as_ref() != Some(&new) && !(empty && name == "zex.lock") {
                let p = Prepared::new(&file, &new).map_err(|e| bad(name, e))?;
                ready.push((name, p));
            }
        }
        // `zex.lock` goes first. If it has more in it than requested the project still
        // builds, but not the other way round.
        for (name, p) in ready {
            p.done().map_err(|e| bad(name, e))?;
        }
        if lock.vendor {
            self.empty_vendor(&lock);
        }
        self.notes(out);
        Ok(())
    }

    fn notes(&self, out: &mut dyn Write) {
        for n in self.store.notes.take() {
            let _ = writeln!(out, "note: {n}");
        }
    }

    /// Copies the packages in `lock` that are missing from `vendor/` or differ there.
    fn fill_vendor(&self, lock: &Lock) -> Result<usize, Problem> {
        let o = self.store.o;
        let vendor = self.dir.join("vendor");
        // `vendor/` came with the project, so it mustn't lead outside of it.
        if vendor.symlink_metadata().is_ok_and(|m| !m.is_dir()) {
            return Err(Fail::new("E1108", "`vendor` is not a directory").into());
        }
        let mut n = 0;
        for (id, p) in &lock.packages {
            let From::Git {
                url, commit, hash, ..
            } = &p.from
            else {
                continue;
            };
            n += 1;
            let to = vendor.join(in_vendor(id, p));
            let there = to.symlink_metadata();
            if there.as_ref().is_ok_and(|m| m.is_dir())
                && tree::hash_dir(&to, o).as_ref() == Ok(hash)
            {
                continue;
            }
            let got = self.store.get(url, commit, Some(hash), None)?;
            if let Ok(m) = there {
                let gone = match m.is_dir() {
                    true => std::fs::remove_dir_all(&to),
                    false => std::fs::remove_file(&to),
                };
                gone.map_err(|e| {
                    Fail::new("E1120", format!("cannot remove {}: {e}", to.display()))
                })?;
            }
            tree::copy(&got.dir, &to, hash, o)?;
        }
        self.ignored(lock);
        Ok(n)
    }

    /// Leaves a note about files in `vendor/` that won't get into the project's
    /// repository, because a package can have its own `.gitignore`. Anyone who clones
    /// the project would get incomplete packages.
    fn ignored(&self, lock: &Lock) {
        let mut up = self.dir.ancestors();
        let Some(top) = up.find(|d| d.join(".git").symlink_metadata().is_ok()) else {
            return;
        };
        let o = self.store.o;
        let mut files = Vec::new();
        for (id, p) in &lock.packages {
            let dir = self.dir.join("vendor").join(in_vendor(id, p));
            let Some(at) = dir.strip_prefix(top).ok().and_then(Path::to_str) else {
                continue;
            };
            let all = tree::paths(&dir, o).unwrap_or_default();
            files.extend(all.iter().map(|f| format!("{at}/{f}")));
        }
        if files.is_empty() {
            return;
        }
        // This is only a hint, so ignore errors.
        let out = git::ignored(o, top, &files).unwrap_or_default();
        if let Some(first) = out.first() {
            let n = out.len();
            self.store.notes.borrow_mut().push(format!(
                "git leaves out {n} of the files in `vendor/`, such as `{first}`; \
                 `git add --force vendor` takes them"
            ));
        }
    }

    /// Removes packages from `vendor/` that used to be in `zex.lock` but aren't any
    /// more. Everything else in there isn't ours.
    fn empty_vendor(&self, lock: &Lock) {
        let now: BTreeSet<String> = lock.packages.iter().map(|(i, p)| in_vendor(i, p)).collect();
        for (id, p) in self.lock.iter().flat_map(|l| &l.packages) {
            let name = in_vendor(id, p);
            let dir = self.dir.join("vendor").join(&name);
            let ours = matches!(p.from, From::Git { .. }) && !now.contains(&name);
            if ours && matches!(dir.canonicalize(), Ok(d) if d == dir) {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

fn in_vendor(id: &Id, p: &Locked) -> String {
    format!("{}-{}", id.0, p.version)
}

/// Parses the text of a `zex.toml`.
fn read(file: &Path, text: &str) -> Result<Manifest, Problem> {
    let mut sm = SourceMap::new();
    let mut d = Diags::default();
    let id = sm.add(shown(file), zex_syntax::toml::stars(text));
    let m = manifest::read(text, id, &mut d);
    match d.has_errors() {
        true => Err(Problem::at(sm, d)),
        false => Ok(m),
    }
}

// ---- add

pub fn add(dir: &Path, a: &Add, o: &Options, out: &mut dyn Write) -> Result<(), Problem> {
    let p = Project::open(dir, o)?;
    let mut pick = Pick::default();
    let (name, mut value) = match a.is_path {
        true => in_dir(&p, a)?,
        false => in_git(&p, a, &mut pick)?,
    };
    if !a.features.is_empty() {
        let fs: Vec<String> = a.features.iter().map(|f| quote(f)).collect();
        value.push_str(&format!(", features = [{}]", fs.join(", ")));
    }
    let text = edit::insert(&p.text, a.dev, &name, &format!("{{ {value} }}"))?;
    let root = read(&p.dir.join("zex.toml"), &text)?;
    let lock = p.choose(&text, &root, &mut pick)?;
    p.files()?;
    changes(p.lock.as_ref(), &lock, out);
    if let Some(old) = &p.lock {
        can_more(old, &lock, &a.allow, false)?;
    }
    p.write(&text, lock, out)
}

fn in_dir(p: &Project, a: &Add) -> Result<(String, String), Problem> {
    let bad = |why: &str| Fail::new("E1116", format!("`{}` {why}", address::scrub(&a.from)));
    let dir = Path::new(&a.from).canonicalize();
    let dir = dir.map_err(|_| bad("is no directory"))?;
    if !dir.join("zex.toml").is_file() {
        return Err(bad("has no `zex.toml`").into());
    }
    let path = way(&p.dir, &dir);
    address::check_path(&path).map_err(|why| Fail::new("E1129", why))?;
    let name = store::manifest_in(&dir).name;
    if !manifest::valid_name(&name) {
        return Err(bad("has a `zex.toml` without a name of a package").into());
    }
    Ok((name, format!("path = {}", quote(&path))))
}

fn in_git(p: &Project, a: &Add, pick: &mut Pick) -> Result<(String, String), Problem> {
    let (url, o) = (a.from.as_str(), p.store.o);
    address::check_url(url).map_err(|why| {
        let mut f = Fail::new("E1129", why);
        if Path::new(url).is_dir() {
            f.help = Some("a package in a directory is added with `--path`".into());
        }
        f
    })?;
    if a.tag.is_some() && a.rev.is_some() {
        return Err(Fail::new("E1129", "there is either `--tag` or `--rev`").into());
    }
    if let Some(r) = &a.rev {
        address::check_rev(r).map_err(|why| Fail::new("E1129", why))?;
        let got = p.store.get(url, r, a.hash.as_deref(), None)?;
        let name = named(&got.dir)?;
        return Ok((name, format!("git = {}, rev = {}", quote(url), quote(r))));
    }
    let version = match &a.tag {
        Some(t) => {
            address::check_tag(t).map_err(|why| Fail::new("E1129", why))?;
            let v = t.strip_prefix('v').and_then(Version::parse);
            v.ok_or_else(|| Fail::new("E1104", "a tag is `v` and the version, as `v1.4.0`"))?
        }
        None => {
            p.store.no_network("the tags are not known")?;
            let all = store::releases(o, url)?;
            all.last().map(|r| r.0).ok_or_else(|| {
                let what = format!("{} has no tag as `v1.4.0`", address::shown(url));
                let mut f = Fail::new("E1117", what);
                f.help = Some("`--rev <commit>` takes one without a tag".into());
                f
            })?
        }
    };
    let tag = format!("v{version}");
    p.store.no_network("the commits of tags are not known")?;
    let commit = git::commit_of_tag(o, url, &tag)?;
    let got = p.store.get(url, &commit, a.hash.as_deref(), None)?;
    let name = named(&got.dir)?;
    // Use exactly what we've looked at.
    pick.commits.insert((url.into(), version), commit);
    Ok((name, format!("git = {}, tag = {}", quote(url), quote(&tag))))
}

fn named(dir: &Path) -> Result<String, Fail> {
    let m = store::manifest_in(dir);
    match manifest::valid_name(&m.name) {
        true => Ok(m.name),
        false => Err(Fail::new(
            "E1116",
            "it has no `zex.toml` with the name of a package",
        )),
    }
}

/// Prints what's different in `new`.
fn changes(old: Option<&Lock>, new: &Lock, out: &mut dyn Write) {
    let none = Lock::default();
    let old = old.unwrap_or(&none);
    let mut lines = Vec::new();
    for (id, p) in &new.packages {
        let from = match &p.from {
            From::Git { url, .. } => address::shown(url),
            From::Path(p) => p.clone(),
        };
        let can = match &p.from {
            From::Git { .. } => p.can.to_string(),
            From::Path(_) => "in a directory".into(),
        };
        match old.packages.get(id) {
            None => lines.push([format!("+ {}", id.0), p.version.to_string(), can, from]),
            Some(q) if q.version != p.version || q.from != p.from => {
                let v = format!("{} -> {}", q.version, p.version);
                lines.push([format!("  {}", id.0), v, can, from]);
            }
            Some(_) => {}
        }
    }
    for (id, p) in &old.packages {
        if !new.packages.contains_key(id) {
            let gone = [format!("- {}", id.0), p.version.to_string()];
            let [a, b] = gone;
            lines.push([a, b, String::new(), String::new()]);
        }
    }
    let wide = |i: usize| {
        lines
            .iter()
            .map(|l| l[i].chars().count())
            .max()
            .unwrap_or(0)
    };
    let (a, b, c) = (wide(0), wide(1), wide(2));
    for [x, y, z, from] in &lines {
        let l = format!("{x:a$}  {y:b$}  {z:c$}  {from}");
        let _ = writeln!(out, "{}", l.trim_end());
    }
}

// ---- remove

pub fn remove(
    dir: &Path,
    name: &str,
    allow: &[String],
    o: &Options,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    let p = Project::open(dir, o)?;
    let text = edit::remove(&p.text, name)?;
    let root = read(&p.dir.join("zex.toml"), &text)?;
    let lock = p.choose(&text, &root, &mut Pick::default())?;
    p.files()?;
    changes(p.lock.as_ref(), &lock, out);
    if let Some(old) = &p.lock {
        can_more(old, &lock, allow, false)?;
    }
    p.write(&text, lock, out)
}

// ---- update

pub fn update(
    dir: &Path,
    name: Option<&str>,
    allow: &[String],
    o: &Options,
    out: &mut dyn Write,
) -> Result<(), Problem> {
    let p = Project::open(dir, o)?;
    let mut pick = Pick::default();
    // First whatever `zex.toml` asks for, then newer versions of the ones that match.
    let fits = p.choose(&p.text, &p.root, &mut pick)?;
    if let Some(n) = name {
        if !fits.packages.keys().any(|id| id.0 == n) {
            return Err(Fail::new("E1116", format!("this build has no package `{n}`")).into());
        }
    }
    let commits = std::mem::take(&mut pick.commits);
    let mut pick = Pick::default();
    pick.commits = commits;
    for (id, new) in &fits.packages {
        let old = p.lock.as_ref().and_then(|l| l.packages.get(id));
        let Some(old) = old.filter(|old| old.from == new.from) else {
            continue;
        };
        if name.is_some_and(|n| n != id.0) {
            continue;
        }
        if let From::Git {
            url,
            at: GitRef::Tag(tag),
            commit,
            ..
        } = &old.from
        {
            p.store.no_network("the tags are not known")?;
            let all = store::releases(o, url)?;
            if let Some((_, now)) = all.iter().find(|r| r.0 == old.version && r.1 != *commit) {
                return Err(moved(&id.0, tag, commit, now).into());
            }
            let mut same = all
                .iter()
                .filter(|r| r.0.major == id.1 && r.0 > old.version);
            if let Some((v, c)) = same.next_back() {
                pick.raised.insert(id.clone(), *v);
                pick.commits.insert((url.clone(), *v), c.clone());
            }
        }
    }
    let lock = match pick.raised.is_empty() {
        true => fits,
        false => p.choose(&p.text, &p.root, &mut pick)?,
    };
    p.files()?;
    changes(p.lock.as_ref(), &lock, out);
    if let Some(old) = &p.lock {
        can_more(old, &lock, allow, true)?;
    }
    if p.lock.as_ref().is_some_and(|l| l.packages == lock.packages) {
        let _ = writeln!(out, "nothing is newer");
    }
    let text = p.text.clone();
    p.write(&text, lock, out)
}

/// Releases never change. If you know why this one did, remove the
/// package and add it again.
fn moved(name: &str, tag: &str, was: &str, now: &str) -> Fail {
    let mut f = Fail::new("E1105", format!("the tag `{tag}` of `{name}` was moved"));
    f.notes.push(format!("`zex.lock` has commit {was}"));
    f.notes.push(format!("the tag is now for commit {now}"));
    f.help = Some(format!(
        "when that is meant to be, `zex remove {name}` and `zex add` take it as new"
    ));
    f
}

/// Asserts that no package gains abilities unless that's allowed. With `update`, a
/// package that wasn't there before counts as having none. With the other commands
/// the user asks for new packages, and gets to see what they can do.
fn can_more(old: &Lock, new: &Lock, allow: &[String], update: bool) -> Result<(), Fail> {
    let mut more = Vec::new();
    let mut names = Vec::new();
    for (id, p) in &new.packages {
        let had = old.packages.get(id);
        if had.is_none() && !update {
            continue;
        }
        let could = had.map_or(Can::default(), |q| q.can);
        let now = Can {
            unsafe_code: p.can.unsafe_code && !could.unsafe_code,
            extern_fns: p.can.extern_fns && !could.extern_fns,
            c_code: p.can.c_code && !could.c_code,
        };
        if now == Can::default() || allow.contains(&id.0) {
            continue;
        }
        more.push(match had {
            Some(q) => format!(
                "{} {} has {now}, and {} has not",
                id.0, p.version, q.version
            ),
            None => format!("{} {} is new and has {now}", id.0, p.version),
        });
        names.push(format!("--allow {}", id.0));
    }
    if more.is_empty() {
        return Ok(());
    }
    let mut f = Fail::new("E1113", "nothing was changed");
    f.notes = more;
    let names = names.join(" ");
    f.help = Some(match update {
        true => format!("look at what it is for, then `zex update {names}`"),
        false => format!("look at what it is for, then the same again with `{names}`"),
    });
    Err(f)
}

// ---- vendor

pub fn vendor(dir: &Path, verify: bool, o: &Options, out: &mut dyn Write) -> Result<(), Problem> {
    let p = Project::open(dir, o)?;
    if verify {
        return same(&p, out);
    }
    // From the cache or fetched, because `vendor/` may be the very
    // thing we're fixing.
    let how = How::Lock { vendor: false };
    let mut w = Walk::all(&p.store, p.dir.clone(), &p.root, None, how);
    w.ok()?;
    let fetched = w.nodes.iter().filter(|n| matches!(n.from, Where::Git(_)));
    let used = fetched.count();
    let Some(lock) = &p.lock else {
        let _ = writeln!(out, "there are no packages to copy");
        return Ok(());
    };
    let mut lock = lock.clone();
    lock.vendor = true;
    let file = tree::in_package(&p.dir, &p.dir.join("zex.lock"))?;
    let n = p.fill_vendor(&lock)?;
    // Like `zex add`: writes a new file with the modes of the
    // one it replaces.
    Prepared::new(&file, &lock.write())
        .and_then(Prepared::done)
        .map_err(|e| Fail::new("E1120", format!("cannot write `zex.lock`: {e}")))?;
    let _ = writeln!(
        out,
        "{n} packages are in `vendor/`, and builds take them from there"
    );
    if n > used {
        let _ = writeln!(
            out,
            "note: `zex.lock` has more than is needed; `zex update` takes it out"
        );
    }
    p.notes(out);
    Ok(())
}

/// Compares `zex.lock` with the files in `vendor/`, in the cache and at the
/// source. Builds don't ask the source. This is for reviewing a change to
/// `zex.lock` sent by someone else.
fn same(p: &Project, out: &mut dyn Write) -> Result<(), Problem> {
    let how = How::Lock { vendor: false };
    let mut w = Walk::new(&p.store, p.dir.clone(), &p.root, None, how);
    let lock = w
        .lock()
        .map(|l| l.cloned())
        .map_err(|e| w.problem_with(e))?;
    let lock = lock.unwrap_or_default();
    let (mut good, mut away) = (0, 0);
    for (id, l) in &lock.packages {
        let From::Git { hash, .. } = &l.from else {
            continue;
        };
        let say = |w: &mut Walk, mut f: Fail, at: String, help: &str| {
            let msg = format!("`{}`: {}", name_of(id), f.message);
            let mut e = Diagnostic::error(f.code, l.span.0, msg);
            f.notes.push(at);
            e.notes = f.notes;
            w.diags.push(e.with_help(f.help.unwrap_or(help.into())));
        };
        let before = w.diags.list().len();
        if !p.store.o.offline {
            if let Err(f) = at_source(p, id, l) {
                let help = "take `zex.lock` from the version control, or look at who changed it";
                say(&mut w, f, "at the source".into(), help);
            }
        }
        let mut places = Vec::new();
        if lock.vendor {
            places.push((p.dir.join("vendor").join(in_vendor(id, l)), "zex vendor"));
        }
        let cache = p.store.place(hash)?;
        if cache.is_dir() {
            places.push((cache, "remove the directory: it is fetched again"));
        } else if !lock.vendor {
            away += usize::from(w.diags.list().len() == before);
            continue;
        }
        for (dir, help) in places {
            let is = match dir.symlink_metadata() {
                Ok(m) if m.is_dir() => tree::hash_dir(&dir, p.store.o),
                _ => Err(Fail::new("E1111", "there is no such directory")),
            };
            let f = match is {
                Ok(h) if h == *hash => {
                    let can = crate::scan::scan(&dir, &store::manifest_in(&dir));
                    if can == l.can {
                        continue;
                    }
                    l.can.but(&can)
                }
                Ok(h) => tree::changed(hash, &h),
                Err(f) => f,
            };
            say(&mut w, f, format!("in {}", shown(&dir)), help);
        }
        good += usize::from(w.diags.list().len() == before);
    }
    w.ok()?;
    let _ = writeln!(out, "{good} packages are as `zex.lock` has them");
    if away > 0 {
        let _ = writeln!(out, "{away} are not at hand");
    }
    if p.store.o.offline {
        let _ = writeln!(out, "with `--offline` the sources were not asked");
    }
    Ok(())
}

/// Asserts that a package matches what its address has at that commit, and that the
/// tag points to it. Without a tag the commit might not be a release at all: some
/// servers also deliver commits that were sent in by others.
fn at_source(p: &Project, id: &Id, l: &Locked) -> Result<(), Fail> {
    let From::Git {
        url,
        at,
        commit,
        hash,
    } = &l.from
    else {
        return Ok(());
    };
    if let GitRef::Tag(tag) = at {
        let now = git::commit_of_tag(p.store.o, url, tag)?;
        if now != *commit {
            return Err(moved(&id.0, tag, commit, &now));
        }
    }
    let got = p.store.get(url, commit, Some(hash), None)?;
    match got.can == l.can {
        true => Ok(()),
        false => Err(l.can.but(&got.can)),
    }
}
