//! Tests `zex add`, `zex remove`, `zex update`, `zex vendor` and `--locked`. They
//! need `git` and fail without it.

mod common;

use std::fs;
use std::path::PathBuf;

use common::*;
use zex_pkg::{Add, Options};

/// A project and the repositories its packages come from.
struct World {
    d: Dir,
    o: Options,
}

impl World {
    fn new() -> World {
        let d = dir();
        package(&d.0.join("top"), "top", "1.0.0", "");
        World { o: options(&d), d }
    }

    fn at(&self, n: &str) -> PathBuf {
        self.d.0.join(n)
    }

    fn top(&self) -> PathBuf {
        self.at("top")
    }

    /// `{ git = "...", tag = "v..." }`, plus anything in `more`.
    fn dep(&self, n: &str, v: &str, more: &str) -> String {
        let url = url(&self.at(n));
        format!("{n} = {{ git = \"{url}\", tag = \"v{v}\"{more} }}\n")
    }

    /// Makes a release of a package that depends on others.
    fn release(&self, n: &str, v: &str, deps: &[(&str, &str)]) -> String {
        let all: String = deps.iter().map(|(n, v)| self.dep(n, v, "")).collect();
        self.release_with(n, v, &format!("[dependencies]\n{all}"))
    }

    fn release_with(&self, n: &str, v: &str, more: &str) -> String {
        package(&self.at(n), n, v, more);
        commit(&self.at(n), Some(&format!("v{v}")))
    }

    fn add_with(&self, n: &str, f: impl FnOnce(&mut Add)) -> Result<String, String> {
        let mut a = Add {
            from: url(&self.at(n)),
            ..Add::default()
        };
        f(&mut a);
        told(|out| zex_pkg::add(&self.top(), &a, &self.o, out))
    }

    fn add(&self, n: &str, tag: Option<&str>) -> Result<String, String> {
        self.add_with(n, |a| a.tag = tag.map(String::from))
    }

    fn update(&self, n: Option<&str>, allow: &[&str]) -> Result<String, String> {
        let allow: Vec<String> = allow.iter().map(|a| a.to_string()).collect();
        told(|out| zex_pkg::update(&self.top(), n, &allow, &self.o, out))
    }

    fn remove(&self, n: &str) -> Result<String, String> {
        told(|out| zex_pkg::remove(&self.top(), n, &[], &self.o, out))
    }

    fn vendor(&self, verify: bool) -> Result<String, String> {
        told(|out| zex_pkg::vendor(&self.top(), verify, &self.o, out))
    }

    fn lock(&self) -> String {
        fs::read_to_string(self.top().join("zex.lock")).unwrap_or_default()
    }

    fn toml(&self) -> String {
        fs::read_to_string(self.top().join("zex.toml")).unwrap()
    }

    /// The names and versions in `zex.lock`.
    fn locked(&self) -> Vec<String> {
        let lock = self.lock();
        let mut out = Vec::new();
        for l in lock.lines() {
            if let Some(n) = l.strip_prefix("[\"") {
                out.push(n.split(' ').next().unwrap().to_string());
            } else if let Some(v) = l.strip_prefix("version = ") {
                let last = out.last_mut().unwrap();
                *last = format!("{last} {}", v.trim_matches('"'));
            }
        }
        out
    }

    /// Resolves with `--locked` and offline, including the dev dependencies.
    #[track_caller]
    fn builds(&self) -> Vec<String> {
        let o = Options {
            offline: true,
            locked: true,
            ..self.o.clone()
        };
        graph(&good(resolve(&self.top(), true, &o)))
    }

    fn exact(&self) -> Result<Vec<String>, String> {
        let o = Options {
            locked: true,
            ..self.o.clone()
        };
        resolve(&self.top(), false, &o).map(|r| graph(&r))
    }

    /// Asserts that a command fails and leaves both files unchanged.
    #[track_caller]
    fn refuses(&self, r: impl FnOnce() -> Result<String, String>, code: &str, has: &[&str]) {
        let before = (self.toml(), self.lock());
        fails(r(), code, has);
        assert!(before == (self.toml(), self.lock()), "a file was changed");
        let left = fs::read_dir(self.top()).unwrap();
        let mut left = left.map(|e| e.unwrap().file_name().into_string().unwrap());
        assert!(!left.any(|n| n.contains("tmp")));
    }
}

#[test]
fn add_says_what_comes_in_and_writes_both_files() {
    let w = World::new();
    w.release("html", "2.1.0", &[]);
    write(
        &w.at("html/src/c.zex"),
        "extern \"C\" fc f()\nfc g() { unsafe { f() } }\n",
    );
    w.release("html", "2.1.1", &[]);
    w.release("markdown", "1.4.0", &[("html", "2.1.1")]);
    w.release("markdown", "1.10.0", &[("html", "2.1.0")]);
    commit(&w.at("markdown"), Some("v1.11"));
    commit(&w.at("markdown"), Some("v1.99.0-beta"));
    let text = "# mine\n[package]\nname = \"top\" # name\nversion = \"1.0.0\"\n\n[dependencies]\n\n[runtime]\nworkers = 2\n";
    write(&w.top().join("zex.toml"), text);
    let said = good(w.add("markdown", Some("v1.4.0")));
    let (m, h) = (url(&w.at("markdown")), url(&w.at("html")));
    assert_eq!(
        said,
        format!(
            "+ html      2.1.1  `unsafe`, `extern`  {h}\n+ markdown  1.4.0  only safe Zex       {m}\n"
        )
    );
    let line = w.dep("markdown", "1.4.0", "");
    let want = text.replace("[dependencies]\n", &format!("[dependencies]\n{line}"));
    assert_eq!(w.toml(), want);
    assert_eq!(w.locked(), ["html 2.1.1", "markdown 1.4.0"]);
    assert_eq!(
        w.builds(),
        [
            "top 1.0.0[] -> markdown 1.4.0",
            "markdown 1.4.0[] -> html 2.1.1",
            "html 2.1.1[] -> "
        ]
    );
    // Adding it again, and adding it to the other table.
    w.refuses(
        || w.add("markdown", None),
        "E1120",
        &["in `[dependencies]` already"],
    );
    assert_eq!(
        good(w.remove("markdown")),
        "- html      2.1.1\n- markdown  1.4.0\n"
    );
    assert_eq!(w.toml(), text);
    assert_eq!(w.lock(), "# Written by zex. Do not edit.\nlock = 1\n");
    // Without a tag we get the newest version, not the last one alphabetically.
    good(w.add("markdown", None));
    assert!(w.toml().contains("tag = \"v1.10.0\""));
    assert_eq!(w.locked(), ["html 2.1.0", "markdown 1.10.0"]);
    w.builds();
}

#[test]
fn add_of_other_kinds() {
    let w = World::new();
    let more = "[features]\nx = []\n";
    let c = w.release_with("a", "0.2.0", more);
    good(w.add_with("a", |a| {
        a.rev = Some(c.clone());
        a.features = vec!["x".into()];
        a.dev = true;
    }));
    let line = format!(
        "[dev-dependencies]\na = {{ git = \"{}\", rev = \"{c}\", features = [\"x\"] }}\n",
        url(&w.at("a"))
    );
    assert!(w.toml().ends_with(&line), "{}", w.toml());
    assert_eq!(w.builds()[1], "a 0.2.0[x] -> ");
    package(&w.at("libs/b"), "b", "3.0.0", "");
    let path = w.at("libs/../libs/b");
    good(told(|out| {
        let a = Add {
            from: path.display().to_string(),
            is_path: true,
            ..Add::default()
        };
        zex_pkg::add(&w.top(), &a, &w.o, out)
    }));
    assert!(w.toml().contains("b = { path = \"../libs/b\" }\n"));
    let entry =
        "[\"b 3\"]\nversion = \"3.0.0\"\npath = \"../libs/b\"\ndependencies = []\nfeatures = []\n";
    assert!(w.lock().contains(entry), "{}", w.lock());
    w.builds();
}

#[test]
fn add_that_is_refused_changes_nothing() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    good(w.add("a", None));
    // Another package, which wants `a` from a different URL.
    w.release("a2", "1.0.0", &[]);
    package(&w.at("a2"), "a", "1.2.0", "");
    commit(&w.at("a2"), Some("v1.2.0"));
    let fork = format!(
        "[dependencies]\na = {{ git = \"{}\", tag = \"v1.2.0\" }}\n",
        url(&w.at("a2"))
    );
    w.release_with("b", "1.0.0", &fork);
    let said = ["version 1 of `a`", "b-1.0.0/zex.toml:5:5"];
    w.refuses(|| w.add("b", None), "E1103", &said);
    w.refuses(|| w.add("b", Some("v2.0.0")), "E1117", &["no tag `v2.0.0`"]);
    w.refuses(|| w.add("b", Some("stable")), "E1104", &[]);
    w.refuses(|| w.add("b", Some("--x")), "E1129", &[]);
    w.refuses(
        || w.add("none", None),
        "E1110",
        &["cannot ask https://example.com/"],
    );
    let from = |f: &str| {
        let f = f.to_string();
        w.add_with("b", |a| a.from = f)
    };
    for bad in [
        "http://example.com/a",
        "file:///x",
        "ext::sh -c x",
        "--upload-pack=x",
        "a",
    ] {
        w.refuses(|| from(bad), "E1129", &[]);
    }
    let Err(said) = from("https://me:hunter2@example.com/a") else {
        panic!()
    };
    assert!(
        said.contains("E1129") && !said.contains("hunter2"),
        "{said}"
    );
    // The name and the tag must match those in the package.
    package(&w.at("c"), "c", "1.0.1", "");
    commit(&w.at("c"), Some("v1.0.0"));
    w.refuses(|| w.add("c", None), "E1104", &["is 1.0.1, not 1.0.0"]);
    fs::create_dir(w.at("d")).unwrap();
    write(&w.at("d/readme"), "");
    commit(&w.at("d"), Some("v1.0.0"));
    w.refuses(|| w.add("d", None), "E1116", &[]);
    let x = |f: &str| {
        let f = f.to_string();
        w.add_with("e", |a| a.features = vec![f])
    };
    w.release("e", "1.0.0", &[]);
    w.refuses(|| x("y"), "E1118", &["no feature `y`"]);
    // A name other than the package's own, and a feature it doesn't have.
    for (more, code, has) in [
        (
            "x = { GIT, tag = \"v1.0.0\" }\n",
            "E1130",
            "is `e`, not `x`",
        ),
        (
            "e = { GIT, tag = \"v1.0.0\", features = [\"y\"] }\n",
            "E1118",
            "no feature `y`",
        ),
        (
            "e = { GIT, tag = \"v1.7.0\" }\n",
            "E1117",
            "no tag `v1.7.0`",
        ),
    ] {
        let was = w.toml();
        let line = more.replace("GIT", &format!("git = \"{}\"", url(&w.at("e"))));
        write(&w.top().join("zex.toml"), &(was.clone() + &line));
        w.refuses(|| w.update(None, &[]), code, &[has]);
        write(&w.top().join("zex.toml"), &was);
    }
    // Two packages that depend on each other, through a tag that is added later.
    w.release("f", "1.0.0", &[("g", "1.0.0")]);
    w.release("g", "1.0.0", &[("f", "1.0.0")]);
    w.refuses(|| w.add("f", None), "E1115", &["needs"]);
    let off = Options {
        offline: true,
        ..w.o.clone()
    };
    let a = Add {
        from: url(&w.at("e")),
        ..Add::default()
    };
    w.refuses(
        || told(|out| zex_pkg::add(&w.top(), &a, &off, out)),
        "E1111",
        &[],
    );
    w.refuses(
        || told(|out| zex_pkg::update(&w.top(), None, &[], &off, out)),
        "E1111",
        &[],
    );
}

#[test]
fn a_hash_for_who_does_not_trust_the_first_time() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    let wrong = format!("sha256:{}", "0".repeat(64));
    let with = |h: &str| {
        let h = h.to_string();
        w.add_with("a", |a| a.hash = Some(h))
    };
    w.refuses(|| with(&wrong), "E1105", &[&wrong]);
    good(w.add("a", None));
    let lock = w.lock();
    let hash = lock
        .lines()
        .find_map(|l| l.strip_prefix("hash = "))
        .unwrap();
    let hash = hash.trim_matches('"').to_string();
    good(w.remove("a"));
    good(with(&hash));
    assert_eq!(w.lock(), lock);
}

/// The highest version anyone asks for wins, no matter in which order they ask.
#[test]
fn the_version_is_the_highest_one_asked_for() {
    let w = World::new();
    for v in ["1.0.0", "1.1.0", "1.2.0", "1.9.0"] {
        w.release("d", v, &[]);
    }
    w.release("d", "2.0.0", &[]);
    // `b` 1.0 asks for more than `b` 1.1, which is the version chosen in the end. Its request
    // still counts, or versions could go up and down forever.
    w.release("b", "1.0.0", &[("d", "1.2.0")]);
    w.release("b", "1.1.0", &[("d", "1.0.0")]);
    w.release("c", "1.0.0", &[("b", "1.1.0"), ("d", "2.0.0")]);
    let mut locks = Vec::new();
    for names in [["b", "c", "d"], ["d", "c", "b"], ["c", "d", "b"]] {
        let mut all = String::from("[dependencies]\n");
        for n in names {
            all += &w.dep(n, if n == "d" { "1.1.0" } else { "1.0.0" }, "");
        }
        package(&w.top(), "top", "1.0.0", &all);
        let _ = fs::remove_file(w.top().join("zex.lock"));
        good(w.update(None, &[]));
        locks.push(w.lock());
    }
    assert!(locks.iter().all(|l| *l == locks[0]));
    assert_eq!(w.locked(), ["b 1.1.0", "c 1.0.0", "d 1.2.0", "d 2.0.0"]);
    let all = w.builds();
    assert!(
        all.contains(&"c 1.0.0[] -> b 1.1.0, d 2.0.0".to_string()),
        "{all:?}"
    );
    assert!(all.contains(&"b 1.1.0[] -> d 1.2.0".to_string()), "{all:?}");
}

/// The same bytes from two directories with separate caches.
#[test]
fn the_lock_is_the_same_everywhere() {
    let mut w = World::new();
    w.release("z", "1.0.0", &[]);
    w.release("a", "1.0.0", &[("z", "1.0.0")]);
    package(
        &w.at("p"),
        "p",
        "1.0.0",
        &format!("[dependencies]\n{}", w.dep("z", "1.0.0", "")),
    );
    let all = format!(
        "[dependencies]\np = {{ path = \"../p\" }}\n{}",
        w.dep("a", "1.0.0", "")
    );
    package(&w.top(), "top", "1.0.0", &all);
    good(w.update(None, &[]));
    let first = w.lock();
    assert_eq!(w.locked(), ["a 1.0.0", "p 1.0.0", "z 1.0.0"]);
    assert!(!first.contains(&w.d.0.display().to_string()));
    fs::create_dir(w.at("deep")).unwrap();
    fs::rename(w.at("p"), w.at("deep/p")).unwrap();
    fs::rename(w.top(), w.at("deep/top")).unwrap();
    fs::remove_file(w.at("deep/top/zex.lock")).unwrap();
    w.o.home = w.at("home2");
    good(told(|out| {
        zex_pkg::update(&w.at("deep/top"), None, &[], &w.o, out)
    }));
    assert_eq!(
        fs::read_to_string(w.at("deep/top/zex.lock")).unwrap(),
        first
    );
}

#[test]
fn update_takes_the_newest_with_the_same_large_number() {
    let w = World::new();
    w.release("b", "1.0.0", &[]);
    w.release("a", "1.0.0", &[("b", "1.0.0")]);
    w.release("c", "0.1.0", &[]);
    good(w.add("a", None));
    good(w.add("c", None));
    let toml = w.toml();
    assert_eq!(good(w.update(None, &[])), "nothing is newer\n");
    for v in ["1.2.0", "1.10.0", "2.0.0"] {
        w.release("a", v, &[("b", "1.0.0")]);
        w.release("b", v, &[]);
    }
    w.release("c", "0.2.0", &[]);
    let said = good(w.update(Some("b"), &[]));
    assert!(
        said.starts_with("  b  1.0.0 -> 1.10.0  only safe Zex"),
        "{said}"
    );
    assert_eq!(w.locked(), ["a 1.0.0", "b 1.10.0", "c 0.1.0"]);
    good(w.update(None, &[]));
    assert_eq!(w.locked(), ["a 1.10.0", "b 1.10.0", "c 0.2.0"]);
    assert_eq!(w.toml(), toml);
    w.builds();
    // Adding another package doesn't change what the lock already has.
    w.release("e", "1.0.0", &[("b", "1.2.0")]);
    w.release("b", "1.11.0", &[]);
    good(w.add("e", None));
    assert_eq!(w.locked(), ["a 1.10.0", "b 1.10.0", "c 0.2.0", "e 1.0.0"]);
    w.refuses(|| w.update(Some("x"), &[]), "E1116", &["no package `x`"]);
}

/// After a manual edit of `zex.toml`, a build reports the mismatch and
/// `zex update` resolves it.
#[test]
fn update_brings_the_lock_in_line() {
    let w = World::new();
    for v in ["1.0.0", "1.1.0", "1.2.0"] {
        w.release("a", v, &[]);
        w.release("b", v, &[]);
    }
    good(w.add("a", Some("v1.0.0")));
    let with_b = w.toml() + &w.dep("b", "1.1.0", "");
    write(&w.top().join("zex.toml"), &with_b);
    fails(
        resolve(&w.top(), false, &w.o),
        "E1106",
        &["no `b`", "run `zex update`"],
    );
    good(w.update(Some("b"), &[]));
    assert_eq!(w.locked(), ["a 1.0.0", "b 1.1.0"]);
    write(
        &w.top().join("zex.toml"),
        &with_b.replace("v1.0.0", "v1.1.0"),
    );
    fails(resolve(&w.top(), false, &w.o), "E1106", &["has `a` 1.0.0"]);
    good(w.update(Some("a"), &[]));
    assert_eq!(w.locked(), ["a 1.1.0", "b 1.1.0"]);
    w.builds();
    // Running it again keeps both in line.
    good(w.update(None, &[]));
    assert_eq!(w.locked(), ["a 1.2.0", "b 1.2.0"]);
}

#[test]
fn update_stops_when_a_package_can_do_more() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    w.release("b", "1.0.0", &[]);
    good(w.add("a", None));
    good(w.add("b", None));
    write(&w.at("a/src/x.zex"), "fc f() { unsafe { g() } }\n");
    w.release("a", "1.1.0", &[]);
    let has = [
        "a 1.1.0 has `unsafe`, and 1.0.0 has not",
        "zex update --allow a",
    ];
    w.refuses(|| w.update(None, &[]), "E1113", &has);
    w.refuses(|| w.update(Some("a"), &["b"]), "E1113", &has);
    // A new package with C code that another package brings in.
    write(&w.at("evil/c/x.c"), "int x;\n");
    w.release_with("evil", "1.0.0", "[link]\nc_sources = [\"c/x.c\"]\n");
    w.release("b", "1.1.0", &[("evil", "1.0.0")]);
    let has = ["evil 1.0.0 is new and has C code", "--allow a --allow evil"];
    w.refuses(|| w.update(None, &[]), "E1113", &has);
    good(w.update(None, &["a", "evil"]));
    assert_eq!(w.locked(), ["a 1.1.0", "b 1.1.0", "evil 1.0.0"]);
    // A package that already has `unsafe` needs no new permission.
    w.release("a", "1.2.0", &[]);
    good(w.update(None, &[]));
    assert_eq!(w.locked(), ["a 1.2.0", "b 1.1.0", "evil 1.0.0"]);
    w.builds();
}

/// The same check in commands that are about another package.
#[test]
fn add_and_remove_stop_when_a_package_can_do_more() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    w.release("b", "1.0.0", &[]);
    good(w.add("a", None));
    good(w.add("b", None));
    write(&w.at("a/c/x.c"), "int x;\n");
    w.release_with("a", "1.0.1", "[link]\nc_sources = [\"c/x.c\"]\n");
    w.release("nice", "1.0.0", &[("a", "1.0.1")]);
    let has = [
        "a 1.0.1 has C code, and 1.0.0 has not",
        "the same again with `--allow a`",
    ];
    w.refuses(|| w.add("nice", None), "E1113", &has);
    let allow = |a: &mut Add| a.allow = vec!["a".into()];
    let was = (w.toml(), w.lock());
    good(w.add_with("nice", allow));
    assert_eq!(w.locked(), ["a 1.0.1", "b 1.0.0", "nice 1.0.0"]);
    // After a manual edit of `zex.toml`, removing `b` also brings in the newer `a`.
    write(
        &w.top().join("zex.toml"),
        &was.0.replace("a\", tag = \"v1.0.0", "a\", tag = \"v1.0.1"),
    );
    write(&w.top().join("zex.lock"), &was.1);
    w.refuses(|| w.remove("b"), "E1113", &has);
    let a = ["a".to_string()];
    good(told(|out| zex_pkg::remove(&w.top(), "b", &a, &w.o, out)));
    assert_eq!(w.locked(), ["a 1.0.1"]);
    // With `add`, new packages are expected: they are listed and accepted.
    write(&w.at("evil/c/x.c"), "int x;\n");
    w.release_with("evil", "1.0.0", "[link]\nc_sources = [\"c/x.c\"]\n");
    w.release("c", "1.0.0", &[("evil", "1.0.0")]);
    assert!(good(w.add("c", None)).contains("+ evil  1.0.0  C code"));
}

/// `zex vendor` keeps the file permissions of `zex.lock`, just like `zex add`.
#[test]
#[cfg(unix)]
fn vendor_keeps_the_modes_of_the_lock() {
    use std::os::unix::fs::PermissionsExt;
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    good(w.add("a", None));
    let lock = w.top().join("zex.lock");
    for m in [0o640, 0o600] {
        fs::set_permissions(&lock, fs::Permissions::from_mode(m)).unwrap();
        good(w.vendor(false));
        assert!(w.lock().contains("vendor = true"));
        let now = fs::metadata(&lock).unwrap().permissions().mode() & 0o777;
        assert_eq!(now, m, "{now:o}");
    }
}

/// Somebody submits a change to `vendor/` together with a matching `zex.lock`.
#[test]
fn vendor_and_the_lock_changed_together() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    good(w.add("a", None));
    good(w.vendor(false));
    good(w.exact());
    let dir = w.top().join("vendor/a-1.0.0");
    write(&dir.join("c/x.c"), "int x;\n");
    let toml = fs::read_to_string(dir.join("zex.toml")).unwrap();
    write(
        &dir.join("zex.toml"),
        &(toml + "[link]\nc_sources = [\"c/x.c\"]\n"),
    );
    let said = fails(resolve(&w.top(), false, &w.o), "E1105", &["the hash is"]);
    let is = said.split("the hash is ").nth(1).unwrap()[..71].to_string();
    let hash = |l: &str| {
        l.lines()
            .find_map(|l| l.strip_prefix("hash = "))
            .unwrap()
            .to_string()
    };
    let old = hash(&w.lock());
    write(
        &w.top().join("zex.lock"),
        &w.lock().replace(&old, &format!("\"{is}\"")),
    );
    // Every time, not just the first.
    let has = ["says only safe Zex", "say C code", "vendor/a-1.0.0"];
    for _ in 0..2 {
        fails(resolve(&w.top(), false, &w.o), "E1105", &has);
        fails(w.exact(), "E1105", &has);
    }
    // Now the project is consistent, and the diff reveals what the package can do.
    let all = w.lock().replace("c = false", "c = true");
    write(&w.top().join("zex.lock"), &all);
    good(w.exact());
    // The earlier lock with the current files, even though those were accepted before.
    write(
        &w.top().join("zex.lock"),
        &all.replace("c = true", "c = false"),
    );
    fails(resolve(&w.top(), false, &w.o), "E1105", &has);
    write(&w.top().join("zex.lock"), &all);
    let off = Options {
        offline: true,
        ..w.o.clone()
    };
    let said = good(told(|out| zex_pkg::vendor(&w.top(), true, &off, out)));
    assert!(said.contains("the sources were not asked"), "{said}");
    // The files at the source are different.
    fails(w.vendor(true), "E1105", &["at the source", &is]);
    fails(w.vendor(false), "E1105", &[&is]);
}

/// A commit that exists at the URL and has the right hash, but isn't a release.
#[test]
fn a_commit_that_is_no_release() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    good(w.add("a", None));
    let was = w.lock();
    write(&w.at("a/src/lib.zex"), "pub fc f(): int { 666 }\n");
    let theirs = commit(&w.at("a"), None);
    let other = World::new();
    let a = Add {
        from: url(&w.at("a")),
        rev: Some(theirs.clone()),
        ..Add::default()
    };
    let o = Options {
        home: w.at("home2"),
        ..w.o.clone()
    };
    good(told(|out| zex_pkg::add(&other.top(), &a, &o, out)));
    let field = |l: &str, k: &str| {
        let k = format!("{k} = ");
        l.lines().find(|l| l.starts_with(&k)).unwrap().to_string()
    };
    let mut lock = was;
    for k in ["hash", "commit"] {
        lock = lock.replace(&field(&lock, k), &field(&other.lock(), k));
    }
    write(&w.top().join("zex.lock"), &lock);
    let r = good(resolve(&w.top(), false, &w.o));
    assert!(r.notes[0].contains(&theirs), "{:?}", r.notes);
    let has = ["`v1.0.0` of `a` was moved", &theirs, "at the source"];
    fails(w.vendor(true), "E1105", &has);
}

/// `n` bytes that don't compress.
fn noise(r: &mut u64, n: usize) -> Vec<u8> {
    let next = |_| {
        *r = r.wrapping_mul(6364136223846793005).wrapping_add(1);
        (*r >> 33) as u8
    };
    (0..n).map(next).collect()
}

/// A large file with many names is downloaded once but written once per name. The
/// limit applies to the size on disk.
#[test]
fn a_file_counts_once_for_each_of_its_names() {
    let mut w = World::new();
    fs::create_dir_all(w.at("a")).unwrap();
    fs::write(w.at("a/blob0"), noise(&mut 1, 90_000)).unwrap();
    for i in 1..12 {
        fs::hard_link(w.at("a/blob0"), w.at("a").join(format!("blob{i}"))).unwrap();
    }
    w.release("a", "1.0.0", &[]);
    let kept = w.at("home/pkg");
    let packages = || fs::read_dir(&kept).map_or(0, |d| d.count());
    // More than the download, but less than the size on disk.
    w.o.max_bytes = 1_000_000;
    w.refuses(|| w.add("a", None), "E1109", &["it is larger"]);
    assert_eq!(packages(), 0, "a package was kept");
    w.o.max_bytes = 1_100_000;
    good(w.add("a", None));
    assert_eq!(packages(), 1);
    // The same for a cached package, going by its size in the cache.
    let dir = fs::read_dir(&kept).unwrap().next().unwrap();
    let files = fs::read_dir(dir.unwrap().path()).unwrap();
    let blobs = files.filter_map(|e| {
        let e = e.unwrap();
        let name = e.file_name().into_string().unwrap();
        name.starts_with("blob").then(|| e.metadata().unwrap())
    });
    let blobs: Vec<_> = blobs.collect();
    assert_eq!(blobs.len(), 12);
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert!(
            blobs.iter().all(|m| m.nlink() == 1),
            "a file with two names"
        );
    }
    assert_eq!(blobs.iter().map(|m| m.len()).sum::<u64>(), 1_080_000);
    w.o.max_bytes = 1_000_000;
    let has = ["it is in the cache, but its files have 108"];
    w.refuses(|| w.update(None, &[]), "E1109", &has);
}

/// A package with many dependencies, each within the size limit.
#[test]
fn many_packages_do_not_fill_the_disk() {
    let mut w = World::new();
    let mut r = 1u64;
    let names: Vec<String> = (0..25).map(|i| format!("d{i}")).collect();
    for n in &names {
        fs::create_dir_all(w.at(n)).unwrap();
        fs::write(w.at(n).join("blob"), noise(&mut r, 90_000)).unwrap();
        w.release(n, "1.0.0", &[]);
    }
    let deps: Vec<(&str, &str)> = names.iter().map(|n| (&n[..], "1.0.0")).collect();
    w.release("bomb", "1.0.0", &deps);
    w.o.max_bytes = 100_000;
    fn size(d: &std::path::Path) -> u64 {
        let all = fs::read_dir(d).unwrap().map(|e| e.unwrap());
        all.map(|e| match e.metadata().unwrap() {
            m if m.is_dir() => size(&e.path()),
            m => m.len(),
        })
        .sum()
    }
    w.refuses(|| w.add("bomb", None), "E1109", &["more than ten packages"]);
    let said = w.add("bomb", None).unwrap_err();
    assert_eq!(said.matches("error[").count(), 1, "{said}");
    // Covers both attempts, plus what git stores besides the packs.
    assert!(size(&w.at("home")) < 2_800_000, "{}", size(&w.at("home")));
    w.o.max_bytes = 1 << 20;
    good(w.add("bomb", None));
}

/// A package can contain files that its own `.gitignore` lists.
#[test]
fn vendor_says_what_git_leaves_out() {
    let w = World::new();
    package(&w.at("a"), "a", "1.0.0", "");
    write(&w.at("a/.gitignore"), "*.zex\n");
    git_in(&w.d.0, &["init", "-q", "a"], b"");
    git_in(&w.at("a"), &["add", "-f", "-A"], b"");
    commit(&w.at("a"), Some("v1.0.0"));
    good(w.add("a", None));
    git_in(&w.d.0, &["init", "-q", "top"], b"");
    // Nothing that came with the project is executed.
    let ran = w.at("ran");
    let config = w.top().join(".git/config");
    let evil = format!("[core]\n\tfsmonitor = touch {}\n", ran.display());
    write(&config, &(fs::read_to_string(&config).unwrap() + &evil));
    let said = good(w.vendor(false));
    let note = "note: git leaves out 1 of the files in `vendor/`, such as \
                `vendor/a-1.0.0/src/lib.zex`; `git add --force vendor` takes them\n";
    assert!(said.ends_with(note), "{said}");
    assert!(!ran.exists());
    // A repository in a parent directory of the project.
    fs::rename(w.top().join(".git"), w.at(".git")).unwrap();
    assert!(good(w.vendor(false)).contains("such as `top/vendor/a-1.0.0/"));
}

#[test]
fn a_tag_that_was_moved_is_not_taken() {
    let w = World::new();
    let was = w.release("a", "1.0.0", &[]);
    good(w.add("a", None));
    git_in(&w.at("a"), &["tag", "-d", "v1.0.0"], b"");
    write(&w.at("a/src/lib.zex"), "pub fc f(): int { 666 }\n");
    let now = w.release("a", "1.0.0", &[]);
    let has = ["`v1.0.0` of `a` was moved", &was, &now, "zex remove a"];
    w.refuses(|| w.update(None, &[]), "E1105", &has);
    // Even without the cache, the old commit is what gets built.
    fs::remove_dir_all(w.at("home")).unwrap();
    let r = good(resolve(&w.top(), false, &w.o));
    let lib = fs::read_to_string(r.graph.packages[1].dir.join("src/lib.zex")).unwrap();
    assert!(
        lib.contains("{ 1 }") && r.notes[0].contains(&now),
        "{:?}",
        r.notes
    );
    good(w.remove("a"));
    good(w.add("a", None));
    assert!(w.lock().contains(&now));
}

#[test]
fn remove_takes_only_what_nobody_needs() {
    let w = World::new();
    w.release("c", "1.0.0", &[]);
    w.release("b", "1.0.0", &[("c", "1.0.0")]);
    w.release("a", "1.0.0", &[("c", "1.0.0")]);
    good(w.add("a", None));
    good(w.add("b", None));
    w.refuses(|| w.remove("c"), "E1120", &["no `c` in"]);
    assert_eq!(good(w.remove("a")), "- a  1.0.0\n");
    assert_eq!(w.locked(), ["b 1.0.0", "c 1.0.0"]);
    w.builds();
    // A feature that refers to it.
    let more = format!(
        "[dependencies]\n{}[features]\nf = [\"b/x\"]\n",
        w.dep("b", "1.0.0", "")
    );
    package(&w.top(), "top", "1.0.0", &more);
    w.refuses(|| w.remove("b"), "E1003", &["`b/x`"]);
}

#[test]
fn vendor_is_enough_to_build() {
    let mut w = World::new();
    w.release("b", "1.0.0", &[]);
    w.release("a", "1.0.0", &[("b", "1.0.0")]);
    good(w.add("a", None));
    // Other files that are already there stay.
    write(&w.top().join("vendor/tiny.c"), "int x;\n");
    let said = good(w.vendor(false));
    assert!(said.starts_with("2 packages are in `vendor/`"), "{said}");
    assert!(w.lock().contains("\nlock = 1\nvendor = true\n"));
    assert_eq!(
        good(w.vendor(true)),
        "2 packages are as `zex.lock` has them\n"
    );
    // Without the repositories and the cache.
    for n in ["a", "b", "home"] {
        fs::rename(w.at(n), w.at(&format!("{n}-away"))).unwrap();
    }
    fails(
        w.vendor(true),
        "E1110",
        &["`a 1`", "`b 1`", "at the source"],
    );
    w.o.offline = true;
    w.builds();
    let r = good(resolve(&w.top(), false, &w.o));
    let p = &r.graph.packages[1];
    assert!(p.fetched && p.dir == w.top().join("vendor/a-1.0.0"));
    // A file that was modified, by hand or by a submitted change.
    let lib = w.top().join("vendor/a-1.0.0/src/lib.zex");
    let was = fs::read_to_string(&lib).unwrap();
    fs::write(&lib, was.replace('1', "2")).unwrap();
    let has = ["vendor/a-1.0.0", "zex vendor"];
    fails(resolve(&w.top(), false, &w.o), "E1105", &has);
    let said = fails(w.vendor(true), "E1105", &["zex.lock:5:1", "`a 1`"]);
    assert_eq!(said.matches("error[").count(), 1, "{said}");
    fs::write(&lib, &was).unwrap();
    w.builds();
    // An extra file, and a link.
    let more = w.top().join("vendor/a-1.0.0/src/more.zex");
    write(&more, "");
    fails(resolve(&w.top(), false, &w.o), "E1105", &[]);
    fs::remove_file(&more).unwrap();
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink("/etc/passwd", &more).unwrap();
        fails(resolve(&w.top(), false, &w.o), "E1108", &["src/more.zex"]);
        fs::remove_file(&more).unwrap();
        let (b, away) = (w.top().join("vendor/b-1.0.0"), w.at("elsewhere"));
        fs::rename(&b, &away).unwrap();
        std::os::unix::fs::symlink(&away, &b).unwrap();
        fails(
            resolve(&w.top(), false, &w.o),
            "E1111",
            &["no directory `vendor/b-1.0.0`"],
        );
    }
    // `zex vendor` repairs it from the cache or the repositories.
    w.o.offline = false;
    for n in ["a", "b"] {
        fs::rename(w.at(&format!("{n}-away")), w.at(n)).unwrap();
    }
    w.o.home = w.at("home3");
    good(w.vendor(false));
    w.builds();
    assert!(w.at("elsewhere/zex.toml").is_file());
    // The other commands keep it up to date.
    w.release("a", "1.1.0", &[]);
    good(w.update(None, &[]));
    let there = || {
        let d = fs::read_dir(w.top().join("vendor")).unwrap();
        let mut n: Vec<_> = d
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        n.sort();
        n
    };
    assert_eq!(there(), ["a-1.1.0", "tiny.c"]);
    w.builds();
    good(w.remove("a"));
    assert_eq!(there(), ["tiny.c"]);
}

#[test]
fn the_cache_is_compared_when_asked_for() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    good(w.add("a", None));
    good(w.vendor(true));
    let pkg = fs::read_dir(w.at("home/pkg"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let lib = pkg.join("src/lib.zex");
    fs::remove_file(&lib).unwrap();
    fs::write(&lib, "pub fc f(): int { 2 }\n").unwrap();
    fails(w.vendor(true), "E1105", &["`a 1`", "remove the directory"]);
    fs::remove_dir_all(&pkg).unwrap();
    let mut off = w.o.clone();
    off.offline = true;
    let said = "0 packages are as `zex.lock` has them\n1 are not at hand\n\
                with `--offline` the sources were not asked\n";
    let verify = |o: &Options| told(|out| zex_pkg::vendor(&w.top(), true, o, out));
    assert_eq!(good(verify(&off)), said);
    // With access to the sources it is fetched, and then it is cached again.
    let said = "1 packages are as `zex.lock` has them\n";
    assert_eq!(good(w.vendor(true)), said);
    assert!(pkg.is_dir());
}

#[test]
fn locked_is_exactly_what_is_needed() {
    let w = World::new();
    assert_eq!(good(w.exact()), ["top 1.0.0[] -> "]);
    package(&w.at("p"), "p", "1.0.0", "");
    let with = |more: &str| package(&w.top(), "top", "1.0.0", more);
    with("[dependencies]\np = { path = \"../p\" }\n");
    // Without `--locked`, a path dependency needs no entry.
    good(resolve(&w.top(), false, &w.o));
    fails(w.exact(), "E1106", &["there is no `zex.lock`"]);
    good(w.update(None, &[]));
    good(w.exact());
    for (v, more) in [
        ("1.0.1", ""),
        ("1.0.0", "[features]\ndefault = [\"x\"]\nx = []\n"),
    ] {
        package(&w.at("p"), "p", v, more);
        good(resolve(&w.top(), false, &w.o));
        fails(w.exact(), "E1106", &["`p 1` has other", "zex.lock:4:1"]);
        good(w.update(None, &[]));
        good(w.exact());
    }
    // More entries than needed.
    with("");
    good(resolve(&w.top(), false, &w.o));
    fails(w.exact(), "E1107", &["nothing needs `p 1`", "zex.lock:4:1"]);
    write(&w.top().join("zex.lock"), "lock = 7\n");
    fails(w.exact(), "E1114", &["zex.lock:1:8"]);
    // Dev dependencies count, and so do those of a feature that is off.
    w.release("t", "1.0.0", &[]);
    w.release("opt", "1.0.0", &[]);
    fs::remove_file(w.top().join("zex.lock")).unwrap();
    with(&format!(
        "[dependencies]\n{}[dev-dependencies]\n{}[features]\nf = [\"dep:opt\"]\n",
        w.dep("opt", "1.0.0", ", optional = true"),
        w.dep("t", "1.0.0", "")
    ));
    good(w.update(None, &[]));
    assert_eq!(w.locked(), ["opt 1.0.0", "t 1.0.0"]);
    assert_eq!(good(w.exact()), ["top 1.0.0[] -> "]);
    let cut = w.lock();
    let cut = &cut[..cut.find("[\"t 1\"]").unwrap()];
    write(&w.top().join("zex.lock"), cut);
    good(resolve(&w.top(), false, &w.o));
    fails(w.exact(), "E1106", &["no `t`"]);
}

/// Somebody submits a change to `zex.lock`. Whatever it says, it is either rejected or
/// makes no difference to the build.
#[test]
fn a_lock_that_was_changed_by_hand() {
    let w = World::new();
    w.release("b", "1.0.0", &[]);
    w.release_with(
        "a",
        "1.0.0",
        &format!("[dependencies]\n{}", w.dep("b", "1.0.0", "")),
    );
    good(w.add("a", None));
    let good_lock = w.lock();
    let built = |r: &zex_pkg::Resolved| -> Vec<PathBuf> {
        r.graph.packages.iter().map(|p| p.dir.clone()).collect()
    };
    let want = built(&good(resolve(&w.top(), false, &w.o)));
    // The same package from somebody else, fetched here once before: the name and version
    // match, and its hash is in the cache.
    package(
        &w.at("fork"),
        "a",
        "1.0.0",
        &format!("[dependencies]\n{}", w.dep("b", "1.0.0", "")),
    );
    write(&w.at("fork/src/lib.zex"), "pub fc f(): int { 666 }\n");
    let theirs = commit(&w.at("fork"), Some("v1.0.0"));
    let other = World::new();
    let a = Add {
        from: url(&w.at("fork")),
        ..Add::default()
    };
    good(told(|out| zex_pkg::add(&other.top(), &a, &w.o, out)));
    let lock = other.lock();
    let field = |l: &str, k: &str| -> Vec<String> {
        let k = format!("{k} = ");
        l.lines()
            .filter(|l| l.starts_with(&k))
            .map(String::from)
            .collect()
    };
    let (h, u, c) = (
        field(&lock, "hash"),
        field(&lock, "git"),
        field(&lock, "commit"),
    );
    assert!(c[0].contains(&theirs));
    let mine = |k: &str| field(&good_lock, k)[0].clone();
    let hash = good_lock.replace(&mine("hash"), &h[0]);
    let commit_too = hash.replace(&mine("commit"), &c[0]);
    let all = commit_too.replace(&mine("git"), &u[0]);
    for (text, code) in [(&hash, "E1105"), (&commit_too, "E1117"), (&all, "E1106")] {
        write(&w.top().join("zex.lock"), text);
        fails(resolve(&w.top(), false, &w.o), code, &[]);
        fails(w.exact(), code, &[]);
    }
    // Every line, with one character changed or removed. Some of these
    // variants still mean the same.
    let lines: Vec<&str> = good_lock.lines().collect();
    for i in 1..lines.len() {
        let l = lines[i];
        let mut tries = vec![String::new()];
        for (j, _) in l.char_indices().filter(|(_, c)| c.is_ascii_alphanumeric()) {
            for with in ["0", "1", "e", "tru"] {
                tries.push(format!("{}{with}{}", &l[..j], &l[j + 1..]));
            }
        }
        for t in [
            ("false", "true"),
            ("[]", "[\"b 1\"]"),
            ("[\"b 1\"]", "[]"),
            ("[]", "[\"x\"]"),
        ] {
            tries.push(l.replacen(t.0, t.1, 1));
        }
        // Each changed commit is looked up on the server, which is slow.
        let step = if l.starts_with("commit") { 60 } else { 1 };
        for t in tries.iter().step_by(step).filter(|t| *t != l) {
            let mut all = lines.clone();
            all[i] = t;
            write(&w.top().join("zex.lock"), &(all.join("\n") + "\n"));
            if let Ok(r) = resolve(&w.top(), false, &w.o) {
                assert_eq!(built(&r), want, "{l} -> {t}");
                let said = w.exact().unwrap_err();
                let code = ["E1106", "E1107", "E1114"];
                assert!(code.iter().any(|c| said.contains(c)), "{said}");
            }
        }
    }
}

/// A repository that always has yet another package or version.
#[test]
fn choosing_versions_ends() {
    let w = World::new();
    // Each version of `a` asks for the next `b`, and the other way round.
    for i in 0..52 {
        let v = |i: usize| format!("1.{i}.0");
        w.release("a", &v(i), &[("b", &v(i))]);
        w.release("b", &v(i), &[("a", &v(i + 1))]);
    }
    w.refuses(|| w.add("a", Some("v1.0.0")), "E1109", &["100 deep"]);
}

#[test]
fn a_file_that_is_a_link_stays_one() {
    let w = World::new();
    w.release("a", "1.0.0", &[]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{symlink, PermissionsExt};
        // A link that leads out of the package isn't written through.
        let outside = w.at("outside.toml");
        fs::rename(w.top().join("zex.toml"), &outside).unwrap();
        symlink(&outside, w.top().join("zex.toml")).unwrap();
        w.refuses(|| w.add("a", None), "E1121", &["leads out of the package"]);
        assert!(!fs::read_to_string(&outside)
            .unwrap()
            .contains("[dependencies]"));
        fs::remove_file(w.top().join("zex.toml")).unwrap();
        // A link to a file in the package is, the way an editor does it.
        let real = w.top().join("real.toml");
        fs::rename(&outside, &real).unwrap();
        fs::set_permissions(&real, fs::Permissions::from_mode(0o640)).unwrap();
        symlink(&real, w.top().join("zex.toml")).unwrap();
        good(w.add("a", None));
        assert!(fs::symlink_metadata(w.top().join("zex.toml"))
            .unwrap()
            .is_symlink());
        assert!(fs::read_to_string(&real)
            .unwrap()
            .contains("[dependencies]"));
        assert_eq!(
            fs::metadata(&real).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
}

#[test]
fn tests_may_need_packages_of_a_higher_tier() {
    let w = World::new();
    package(&w.at("t"), "t", "1.0.0", "");
    let more = "tier = \"core\"\n[dev-dependencies]\nt = { path = \"../t\" }\n";
    package(&w.top(), "top", "1.0.0", more);
    assert_eq!(graph(&good(resolve(&w.top(), true, &w.o))).len(), 2);
    // Among themselves, those packages still follow the tier rule.
    package(&w.at("u"), "u", "1.0.0", "");
    package(
        &w.at("t"),
        "t",
        "1.0.0",
        "tier = \"alloc\"\n[dependencies]\nu = { path = \"../u\" }\n",
    );
    fails(resolve(&w.top(), true, &w.o), "E1112", &["t/zex.toml"]);
    let more = more.replace("dev-", "");
    package(&w.top(), "top", "1.0.0", &more);
    fails(resolve(&w.top(), true, &w.o), "E1112", &[]);
}

#[test]
fn the_version_of_git() {
    let v = zex_pkg::git_version().expect("these tests need `git`");
    assert!(v.starts_with("git version "), "{v}");
}
