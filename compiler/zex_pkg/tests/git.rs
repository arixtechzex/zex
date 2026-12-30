//! Fetching packages from git repositories. These tests need
//! `git` and fail without it.

mod common;

use std::cell::Cell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use common::*;
use zex_pkg::lock::{From, Id, Lock, Locked};
use zex_pkg::store::Store;
use zex_pkg::{git, tree, Can, Fail, Options};
use zex_syntax::manifest::{GitRef, Version};

/// Fetches the commit into the cache and returns the package's hash.
fn get(repo: &Path, commit: &str, o: &Options) -> Result<String, Fail> {
    Store::new(o)
        .get(&url(repo), commit, None, None)
        .map(|g| g.hash)
}

/// Where the cache keeps the package with that hash.
fn place(o: &Options, hash: &str) -> PathBuf {
    Store::new(o).place(hash).unwrap()
}

fn entry(repo: &Path, version: &str, commit: &str, hash: &str) -> Locked {
    Locked {
        version: Version::parse(version).unwrap(),
        from: From::Git {
            url: url(repo),
            at: GitRef::Tag(format!("v{version}")),
            commit: commit.into(),
            hash: hash.into(),
        },
        dependencies: vec![],
        features: vec![],
        can: Can::default(),
        span: Default::default(),
    }
}

fn lock(dir: &Path, all: Vec<(&str, Locked)>) {
    let id = |n: &str, p: &Locked| -> Id { (n.into(), p.version.major) };
    let lock = Lock {
        vendor: false,
        packages: all
            .into_iter()
            .map(|(n, p)| (id(n, &p), p))
            .collect::<BTreeMap<_, _>>(),
    };
    fs::write(dir.join("zex.lock"), lock.write()).unwrap();
}

fn files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            match p.is_dir() {
                true => dirs.push(p),
                false => out.push(p.strip_prefix(dir).unwrap().display().to_string()),
            }
        }
    }
    out.sort();
    out
}

#[test]
fn a_commit_is_unpacked_and_has_a_hash() {
    let d = dir();
    let (o, r) = (options(&d), d.0.join("markdown"));
    package(&r, "markdown", "1.4.0", "");
    // Attributes that make git alter files on checkout.
    write(
        &r.join(".gitattributes"),
        "*.txt text eol=crlf ident\n*.zex filter=evil\n",
    );
    write(&r.join("a.txt"), "$Id$\nline\n");
    write(&r.join("src/a-b.zex"), "");
    write(&r.join("src/a/b.zex"), "fix a = 1\n");
    fs::write(r.join("src/a/big"), vec![7; 300_000]).unwrap();
    fs::write(r.join("run.sh"), "#!/bin/sh\n").unwrap();
    git_in(&d.0, &["init", "-q", "markdown"], b"");
    git_in(&r, &["add", "-A"], b"");
    git_in(&r, &["update-index", "--chmod=+x", "run.sh"], b"");
    let c = commit(&r, Some("v1.4.0"));
    assert_eq!(git::commit_of_tag(&o, &url(&r), "v1.4.0").unwrap(), c);
    let e = git::commit_of_tag(&o, &url(&r), "v1.4").unwrap_err();
    assert_eq!(e.code, "E1117");
    let hash = get(&r, &c, &o).unwrap();
    let at = place(&o, &hash);
    assert_eq!(
        files(&at),
        [
            ".gitattributes",
            "a.txt",
            "run.sh",
            "src/a-b.zex",
            "src/a/b.zex",
            "src/a/big",
            "src/lib.zex",
            "zex.toml"
        ]
    );
    assert_eq!(
        fs::read_to_string(at.join("a.txt")).unwrap(),
        "$Id$\nline\n"
    );
    assert_eq!(fs::read(at.join("src/a/big")).unwrap(), vec![7; 300_000]);
    let mode = |p: &str| fs::metadata(at.join(p)).unwrap().permissions();
    assert!(mode("run.sh").readonly());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Only the owner may read it, whatever the umask.
        assert_eq!(mode("run.sh").mode() & 0o777, 0o400);
    }
    // The hash is the same for the unpacked files, for the originals before they went
    // into git, and when fetched again.
    assert_eq!(tree::hash_dir(&at, &o).unwrap(), hash);
    assert_eq!(get(&r, &c, &o).unwrap(), hash);
    git_in(&r, &["rev-parse", "HEAD"], b"");
    fs::rename(r.join(".git"), d.0.join("away")).unwrap();
    assert_eq!(tree::hash_dir(&r, &o).unwrap(), hash);
    // No temporary files remain.
    assert_eq!(fs::read_dir(d.0.join("home/pkg")).unwrap().count(), 1);
}

/// Builds the hash by hand, following the documented format.
#[test]
fn the_hash_is_the_one_that_is_written_down() {
    let d = dir();
    write(&d.0.join("t/b"), "xyz");
    write(&d.0.join("t/a/c"), "");
    write(&d.0.join("t/a.c"), "1");
    let mut bytes = Vec::new();
    for (p, c) in [("a.c", "1"), ("a/c", ""), ("b", "xyz")] {
        for s in [p, c] {
            bytes.extend((s.len() as u64).to_be_bytes());
            bytes.extend(s.as_bytes());
        }
    }
    let want = format!("sha256:{}", zex_pkg::sha256::hex(&bytes));
    assert_eq!(tree::hash_dir(&d.0.join("t"), &options(&d)).unwrap(), want);
}

/// A tree entry: the mode, the name, and either a file's
/// content or an object id.
type Entry<'a> = (&'a str, &'a [u8], &'a str);

/// Makes a tree, even one that git itself wouldn't create.
fn raw(r: &Path, entries: &[Entry]) -> String {
    let mut tree = Vec::new();
    for (mode, name, what) in entries {
        let id = match *mode {
            "40000" | "160000" => what.to_string(),
            _ => git_in(r, &["hash-object", "-w", "--stdin"], what.as_bytes()),
        };
        tree.extend(mode.as_bytes());
        tree.push(b' ');
        tree.extend(*name);
        tree.push(0);
        let byte = |i| u8::from_str_radix(&id[i..i + 2], 16).unwrap();
        tree.extend((0..40).step_by(2).map(byte));
    }
    let args = ["hash-object", "-t", "tree", "--literally", "-w", "--stdin"];
    git_in(r, &args, &tree)
}

/// A file in a tree: mode, path, content.
type File<'a> = (&'a str, &'a [u8], &'a str);

/// The error code, a part of the message, and the files.
type Case = (String, String, Vec<(String, Vec<u8>, String)>);

/// The cases in `tests/pkg/bad/trees.txt`.
fn cases() -> Vec<Case> {
    let mut out: Vec<Case> = Vec::new();
    let all = include_str!("../../../tests/pkg/bad/trees.txt").lines();
    for l in all.filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let Some(l) = l.strip_prefix("  ") else {
            let (code, why) = l.split_once(' ').unwrap();
            out.push((code.into(), why.into(), Vec::new()));
            continue;
        };
        let mut parts = l.splitn(3, ' ');
        let mut next = || parts.next().unwrap().to_string();
        let (mode, path, what) = (next(), next().into_bytes(), next());
        out.last_mut().unwrap().2.push((mode, path, what));
    }
    assert!(out.len() > 30);
    out
}

/// `\x2f` is one byte, and `\\` is a backslash.
fn unescape(s: &[u8]) -> Vec<u8> {
    let (mut out, mut i) = (Vec::new(), 0);
    while i < s.len() {
        let n = match s[i..] {
            [b'\\', b'x', a, b, ..] => {
                let hex = [a, b].map(char::from).iter().collect::<String>();
                out.push(u8::from_str_radix(&hex, 16).unwrap());
                4
            }
            [b'\\', b'\\', ..] => {
                out.push(b'\\');
                2
            }
            _ => {
                out.push(s[i]);
                1
            }
        };
        i += n;
    }
    out
}

/// Makes a tree from the files, in the given order.
fn of_files(r: &Path, files: &[File]) -> String {
    let mut all: Vec<(&str, &[u8], String)> = Vec::new();
    let mut i = 0;
    while let Some((mode, path, what)) = files.get(i) {
        let Some(n) = path.iter().position(|b| *b == b'/') else {
            all.push((mode, path, what.to_string()));
            i += 1;
            continue;
        };
        // The files after it in the same directory.
        let same = files[i..]
            .iter()
            .take_while(|f| f.1.starts_with(&path[..=n]));
        let below: Vec<File> = same.map(|f| (f.0, &f.1[n + 1..], f.2)).collect();
        i += below.len();
        all.push(("40000", &path[..n], of_files(r, &below)));
    }
    let all: Vec<Entry> = all
        .iter()
        .map(|e| (e.0, unescape(e.1).leak() as &[u8], &e.2[..]))
        .collect();
    raw(r, &all)
}

#[test]
fn trees_that_are_refused() {
    let d = dir();
    let (o, r) = (options(&d), d.0.join("bad"));
    fs::create_dir(&r).unwrap();
    git_in(&r, &["init", "-q"], b"");
    git_in(
        &r,
        &["config", "uploadpack.allowAnySHA1InWant", "true"],
        b"",
    );
    for (code, why, files) in cases() {
        let files: Vec<File> = files
            .iter()
            .map(|(m, p, w)| (&m[..], &p[..], &w[..]))
            .collect();
        let tree = of_files(&r, &files);
        let c = git_in(&r, &["commit-tree", "-m", "x", &tree], b"");
        let e = get(&r, &c, &o).expect_err(&why);
        assert_eq!(e.code, code, "{why}: {e:?}");
        assert!(e.message.contains(&why), "{why}: {e:?}");
        assert!(!e.message.contains(['\n', '\u{1b}']), "{e:?}");
    }
    assert_eq!(fs::read_dir(d.0.join("home/pkg")).unwrap().count(), 0);
}

/// `é` can be one character or two, and some systems treat both as the same name. There, a
/// package that contains both names is rejected.
#[test]
fn names_that_are_one_on_this_system() {
    let d = dir();
    let (o, r) = (options(&d), d.0.join("bad"));
    fs::create_dir(&r).unwrap();
    git_in(&r, &["init", "-q"], b"");
    let (one, two) = ("\u{e9}", "e\u{301}");
    fs::write(d.0.join(one), "").unwrap();
    let same = d.0.join(two).exists();
    for files in [
        [format!("{one}/a"), format!("{two}/b")],
        [one.into(), two.into()],
        [one.into(), format!("{two}/b")],
    ] {
        let files: Vec<File> = files
            .iter()
            .rev()
            .map(|f| ("100644", f.as_bytes(), "1"))
            .collect();
        let tree = of_files(&r, &files);
        let c = git_in(&r, &["commit-tree", "-m", "x", &tree], b"");
        git_in(&r, &["update-ref", "refs/heads/main", &c], b"");
        match get(&r, &c, &o) {
            Err(e) => assert!(same && e.code == "E1108", "{e:?}"),
            Ok(_) => assert!(!same),
        }
    }
}

/// Trees that are small in the repository but huge when unpacked.
#[test]
fn trees_that_are_too_large() {
    let d = dir();
    let r = d.0.join("bad");
    let mut o = options(&d);
    fs::create_dir(&r).unwrap();
    git_in(&r, &["init", "-q"], b"");
    let check = |o: &Options, tree: &str, code: &str| {
        let c = git_in(&r, &["commit-tree", "-m", "x", tree], b"");
        let t = std::time::Instant::now();
        let e = get(&r, &c, o).unwrap_err();
        assert_eq!(e.code, code, "{e:?}");
        assert!(t.elapsed().as_secs() < 10, "{:?}", t.elapsed());
    };
    // 10 to the power of 20 files, then as many directories without any file.
    for first in [vec![("100644", &b"f"[..], "")], vec![]] {
        let mut tree = raw(&r, &first);
        for _ in 0..20 {
            let names: Vec<Vec<u8>> = (0..10).map(|i| format!("d{i}").into_bytes()).collect();
            let es: Vec<_> = names.iter().map(|n| ("40000", &n[..], &tree[..])).collect();
            tree = raw(&r, &es);
        }
        check(&o, &tree, "E1109");
    }
    let mut tree = raw(&r, &[("100644", b"f", "")]);
    for _ in 0..200 {
        tree = raw(&r, &[("40000", b"d", &tree)]);
    }
    check(&o, &tree, "E1108");
    let big = " ".repeat(10 << 20);
    let tree = raw(&r, &[("100644", b"f", &big)]);
    o.max_bytes = (10 << 20) - 1;
    check(&o, &tree, "E1109");
    o.max_bytes += 1;
    let c = git_in(&r, &["commit-tree", "-m", "x", &tree], b"");
    assert!(get(&r, &c, &o).is_ok());
}

#[test]
fn what_is_locked_is_fetched_once() {
    let d = dir();
    let mut o = options(&d);
    let (top, a, b) = (d.0.join("top"), d.0.join("a"), d.0.join("b"));
    package(&b, "b", "0.2.1", "[features]\nx = []\n");
    let b1 = commit(&b, Some("v0.2.1"));
    let dep = |r: &Path, n: &str, v: &str, more: &str| {
        format!("{n} = {{ git = \"{}\", tag = \"v{v}\"{more} }}\n", url(r))
    };
    let needs_b = format!(
        "[dependencies]\n{}",
        dep(&b, "b", "0.2.0", ", features = [\"x\"]")
    );
    package(&a, "a", "1.0.0", &needs_b);
    write(&a.join("src/x.zex"), "fc g() { unsafe { h() } }\n");
    let a1 = commit(&a, Some("v1.0.0"));
    package(
        &top,
        "top",
        "1.0.0",
        &format!("[dependencies]\n{}", dep(&a, "a", "1.0.0", "")),
    );

    let said = fails(
        resolve(&top, false, &o),
        "E1106",
        &["no `zex.lock`", "zex update"],
    );
    assert!(said.contains("zex.toml:5:5"), "{said}");
    // The same hash, computed with another cache.
    let other = Options {
        home: d.0.join("other"),
        ..o.clone()
    };
    let (ha, hb) = (get(&a, &a1, &other).unwrap(), get(&b, &b1, &other).unwrap());
    let mut ea = entry(&a, "1.0.0", &a1, &ha);
    let eb = entry(&b, "0.2.1", &b1, &hb);
    // The capabilities listed in `zex.lock` are checked against the files.
    lock(&top, vec![("a", ea.clone()), ("b", eb.clone())]);
    let says = ["says only safe Zex", "say `unsafe`"];
    fails(resolve(&top, false, &o), "E1105", &says);
    fs::remove_dir_all(d.0.join("home")).unwrap();
    ea.can.unsafe_code = true;
    lock(&top, vec![("a", ea.clone())]);
    fails(
        resolve(&top, false, &o),
        "E1106",
        &["no `b` from here with tag `v0.2.0`", "a-1.0.0/zex.toml:5:5"],
    );
    lock(&top, vec![("a", ea.clone()), ("b", eb.clone())]);
    fails(
        resolve(&top, false, &o),
        "E1106",
        &["`b` without the feature `x`"],
    );
    let mut eb = eb;
    eb.features = vec!["x".into()];
    lock(&top, vec![("a", ea.clone()), ("b", eb.clone())]);
    let before = fs::read(top.join("zex.lock")).unwrap();
    o.offline = true;
    fs::remove_dir_all(d.0.join("home")).unwrap();
    fails(
        resolve(&top, false, &o),
        "E1111",
        &["not in the cache", "--offline"],
    );
    o.offline = false;
    let r = resolve(&top, false, &o).unwrap_or_else(|e| panic!("{e}"));
    let want = [
        "top 1.0.0[] -> a 1.0.0",
        "a 1.0.0[] -> b 0.2.1",
        "b 0.2.1[x] -> ",
    ];
    assert_eq!(graph(&r), want);
    assert_eq!(r.can, [Can::default(), ea.can, Can::default()]);
    assert_eq!(r.files, [top.join("zex.toml"), top.join("zex.lock")]);
    assert!(r.graph.packages[1].fetched && !r.graph.packages[0].fetched);
    assert!(r.graph.packages[1].dir.starts_with(d.0.join("home/pkg")));
    assert_eq!(fs::read(top.join("zex.lock")).unwrap(), before);
    // From here on, without the repositories.
    o.offline = true;
    fs::rename(&a, d.0.join("gone")).unwrap();
    let r = resolve(&top, false, &o).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(graph(&r), want);

    // Lock entries that don't match.
    for (e, code, has) in [
        (entry(&b, "1.0.0", &a1, &ha), "E1106", "no `a` from here"),
        (entry(&a, "1.0.1", &a1, &ha), "E1104", "is 1.0.0, not 1.0.1"),
        // That hash is in the cache, but it came from a different repository.
        (
            entry(&a, "1.0.0", &b1, &hb),
            "E1111",
            "it is not in the cache",
        ),
    ] {
        let mut e = e;
        e.can.unsafe_code = true;
        lock(&top, vec![("a", e), ("b", eb.clone())]);
        fails(resolve(&top, false, &o), code, &[has]);
    }
    lock(&top, vec![("a", ea), ("b", eb)]);
    let asks = dep(&a, "a", "1.2.0", "");
    package(&top, "top", "1.0.0", &format!("[dependencies]\n{asks}"));
    fails(
        resolve(&top, false, &o),
        "E1106",
        &["`zex.lock` has `a` 1.0.0"],
    );
    write(&top.join("zex.lock"), "lock = 1\n[\"a 1\"]\nversion = 7\n");
    fails(
        resolve(&top, false, &o),
        "E1114",
        &["zex.lock:3:11", "this is a text"],
    );
}

/// A tag that was moved after the lock was written, and content that changed.
#[test]
fn the_commit_and_the_hash_are_what_counts() {
    let d = dir();
    let o = options(&d);
    let (top, a) = (d.0.join("top"), d.0.join("a"));
    package(&a, "a", "1.0.0", "");
    let first = commit(&a, Some("v1.0.0"));
    let other = Options {
        home: d.0.join("other"),
        ..o.clone()
    };
    let hash = get(&a, &first, &other).unwrap();
    write(&a.join("src/lib.zex"), "pub fc f(): int { 666 }\n");
    git_in(&a, &["tag", "-d", "v1.0.0"], b"");
    let second = commit(&a, Some("v1.0.0"));
    assert_ne!(first, second);
    let asks = format!(
        "[dependencies]\na = {{ git = \"{}\", tag = \"v1.0.0\" }}\n",
        url(&a)
    );
    package(&top, "top", "1.0.0", &asks);
    lock(&top, vec![("a", entry(&a, "1.0.0", &second, &hash))]);
    let said = fails(
        resolve(&top, false, &o),
        "E1105",
        &[&hash, &second, "zex.toml:5:5"],
    );
    assert_eq!(said.matches("sha256:").count(), 2, "{said}");
    assert_eq!(fs::read_dir(d.0.join("home/pkg")).unwrap().count(), 0);
    lock(&top, vec![("a", entry(&a, "1.0.0", &first, &hash))]);
    let r = resolve(&top, false, &o).unwrap_or_else(|e| panic!("{e}"));
    // The tag now points to the other commit, and the user should know.
    assert!(
        r.notes.len() == 1 && r.notes[0].contains(&second),
        "{:?}",
        r.notes
    );
    let lib = r.graph.packages[1].dir.join("src/lib.zex");
    assert!(fs::read_to_string(lib).unwrap().contains("{ 1 }"));
    // A commit that doesn't exist.
    let none = "0123456789abcdef0123456789abcdef01234567";
    lock(
        &top,
        vec![(
            "a",
            entry(&a, "1.0.0", none, &format!("sha256:{}", "0".repeat(64))),
        )],
    );
    fails(resolve(&top, false, &o), "E1117", &[none]);
}

/// URLs that are rejected before git runs, and the parts that are never shown.
#[test]
fn addresses_in_zex_toml() {
    let d = dir();
    let (o, top) = (options(&d), d.0.join("top"));
    let all = include_str!("../../../tests/pkg/bad/addresses.txt").lines();
    let all = all.filter(|l| !l.is_empty() && !l.starts_with('#'));
    for l in all {
        let (code, what) = l.split_once(' ').unwrap();
        package(
            &top,
            "top",
            "1.0.0",
            &format!("[dependencies]\na = {{ {what} }}\n"),
        );
        let said = fails(resolve(&top, false, &o), code, &["zex.toml:5:5"]);
        assert!(!said.contains("hunter2") && !said.contains("me:"), "{said}");
    }
    assert!(!d.0.join("home").exists());
    // A package from a repository can't refer to directories on this machine.
    let a = d.0.join("a");
    package(
        &a,
        "a",
        "1.0.0",
        "[dependencies]\nb = { path = \"../../../b\" }\n",
    );
    let c = commit(&a, Some("v1.0.0"));
    let hash = get(&a, &c, &o).unwrap();
    let asks = format!(
        "[dependencies]\na = {{ git = \"{}\", tag = \"v1.0.0\" }}\n",
        url(&a)
    );
    package(&top, "top", "1.0.0", &asks);
    lock(&top, vec![("a", entry(&a, "1.0.0", &c, &hash))]);
    fails(resolve(&top, false, &o), "E1129", &["a-1.0.0/zex.toml:5:5"]);
    // A cache in the current directory could have come with a project.
    let here = Options {
        home: ".zex".into(),
        ..o
    };
    fails(resolve(&top, false, &here), "E1111", &["ZEX_HOME"]);
}

/// Eight threads fetch from one repository into an empty cache.
#[test]
fn several_at_once() {
    let d = dir();
    let (o, r) = (options(&d), d.0.join("a"));
    package(&r, "a", "1.0.0", "");
    for i in 0..200 {
        write(&r.join(format!("src/m{i}.zex")), "fix a = 1\n");
    }
    let c1 = commit(&r, Some("v1.0.0"));
    write(&r.join("src/new.zex"), "");
    let c2 = commit(&r, Some("v1.1.0"));
    let got: Vec<String> = std::thread::scope(|s| {
        let go = |i: usize| get(&r, [&c1, &c2][i % 2], &o).unwrap();
        let all: Vec<_> = (0..8).map(|i| s.spawn(move || go(i))).collect();
        all.into_iter().map(|t| t.join().unwrap()).collect()
    });
    for (i, h) in got.iter().enumerate() {
        assert_eq!(*h, got[i % 2]);
        assert_eq!(tree::hash_dir(&place(&o, h), &o).unwrap(), *h);
    }
    assert_eq!(fs::read_dir(d.0.join("home/pkg")).unwrap().count(), 2);
}

/// How long resolving takes when all packages are cached. The limit is far above the measured
/// time, because the machine may be busy.
#[test]
fn ten_packages_at_hand() {
    let d = dir();
    let (o, top) = (options(&d), d.0.join("top"));
    let (mut asks, mut all) = (String::from("[dependencies]\n"), Vec::new());
    let names: Vec<String> = (0..10).map(|i| format!("p{i}")).collect();
    for n in &names {
        let r = d.0.join(n);
        package(&r, n, "1.0.0", "");
        for i in 0..49 {
            let line = format!("// {i}\n");
            write(
                &r.join(format!("src/m{i}.zex")),
                &line.repeat(6000 / line.len()),
            );
        }
        let c = commit(&r, Some("v1.0.0"));
        let hash = get(&r, &c, &o).unwrap();
        asks.push_str(&format!(
            "{n} = {{ git = \"{}\", tag = \"v1.0.0\" }}\n",
            url(&r)
        ));
        all.push((&n[..], entry(&r, "1.0.0", &c, &hash)));
    }
    package(&top, "top", "1.0.0", &asks);
    lock(&top, all);
    let time = |what: &str| {
        let one = |_| {
            let t = std::time::Instant::now();
            assert!(resolve(&top, false, &o).is_ok());
            t.elapsed()
        };
        let first = one(0);
        let mut times: Vec<_> = (0..51).map(one).collect();
        times.sort();
        let (least, median, most) = (times[0], times[25], times[50]);
        println!("{what}: first {first:?}, then {least:?}, median {median:?}, most {most:?}");
        assert!(median.as_millis() < 20);
    };
    time("cache");
    zex_pkg::vendor(&top, false, &o, &mut Vec::new())
        .map_err(said)
        .unwrap();
    time("vendor");
}

/// Some servers only provide commits that a branch or tag points to.
#[test]
fn a_server_that_gives_no_commits() {
    let d = dir();
    let (o, r) = (options(&d), d.0.join("a"));
    package(&r, "a", "1.0.0", "");
    let first = commit(&r, None);
    write(&r.join("src/more.zex"), "");
    let last = commit(&r, None);
    get(&r, &last, &o).unwrap();
    let repo = git::open(&o, &url(&r), &first).unwrap();
    assert!(!repo.has(&first).unwrap());
    // Version 0 of the protocol can't request any other commit.
    let mine = fs::read_dir(d.0.join("home/git")).unwrap();
    let mut mine = mine.map(|e| e.unwrap().path());
    let config = mine.find(|p| p.is_dir()).unwrap().join("config");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(&config, text + "[protocol]\n\tversion = 0\n").unwrap();
    repo.fetch(&first, &o, &Cell::new(0)).unwrap();
    assert!(tree::unpack(&repo, &first, &d.0, &o).is_ok());
    let none = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(
        repo.fetch(none, &o, &Cell::new(0)).unwrap_err().code,
        "E1117"
    );
}

/// Leftovers of an interrupted fetch don't block the next one. This repository uses SHA-256, so
/// longer object names are covered too.
#[test]
fn after_a_fetch_that_was_stopped_and_long_names() {
    let d = dir();
    let (o, r) = (options(&d), d.0.join("a"));
    fs::create_dir(&r).unwrap();
    git_in(&r, &["init", "-q", "--object-format=sha256"], b"");
    package(&r, "a", "1.0.0", "");
    let c = commit(&r, Some("v1.0.0"));
    assert_eq!(c.len(), 64);
    let repo = git::open(&o, &url(&r), &c).unwrap();
    let mine = fs::read_dir(d.0.join("home/git")).unwrap();
    let mut mine = mine.map(|e| e.unwrap().path());
    let mine = mine.find(|p| p.is_dir()).unwrap();
    fs::write(mine.join("shallow.lock"), "").unwrap();
    fs::write(mine.join("objects/pack/tmp_pack_x"), "").unwrap();
    repo.fetch(&c, &o, &Cell::new(0)).unwrap();
    assert!(!mine.join("objects/pack/tmp_pack_x").exists());
    let got = tree::unpack(&repo, &c, &d.0, &o).unwrap();
    assert_eq!(files(got.dir()), ["src/lib.zex", "zex.toml"]);
}

/// Nothing gets executed from the current project, the
/// environment or the repository.
#[test]
#[cfg(unix)]
fn nothing_is_run() {
    use std::os::unix::fs::PermissionsExt;
    let d = dir();
    let (o, r) = (options(&d), d.0.join("a"));
    package(&r, "a", "1.0.0", "");
    write(&r.join(".gitattributes"), "* filter=evil\n");
    let c = commit(&r, Some("v1.0.0"));
    let ran = d.0.join("ran");
    let evil = d.0.join("evil.sh");
    write(&evil, &format!("#!/bin/sh\necho $0 >> {}\n", ran.display()));
    fs::set_permissions(&evil, fs::Permissions::from_mode(0o755)).unwrap();
    let repo = git::open(&o, &url(&r), &c).unwrap();
    let mine = fs::read_dir(d.0.join("home/git")).unwrap();
    let mut mine = mine.map(|e| e.unwrap().path());
    let mine = mine.find(|p| p.is_dir()).unwrap();
    assert!(!mine.join("hooks").exists());
    for h in [
        "post-checkout",
        "reference-transaction",
        "post-index-change",
    ] {
        fs::create_dir_all(mine.join("hooks")).unwrap();
        fs::copy(&evil, mine.join("hooks").join(h)).unwrap();
    }
    let x = evil.display();
    let text = format!("[filter \"evil\"]\n\tsmudge = {x}\n\tprocess = {x}\n");
    let config = mine.join("config");
    fs::write(&config, fs::read_to_string(&config).unwrap() + &text).unwrap();
    repo.fetch(&c, &o, &Cell::new(0)).unwrap();
    tree::unpack(&repo, &c, &d.0, &o).unwrap();
    assert!(!ran.exists(), "{}", fs::read_to_string(&ran).unwrap());
}

#[test]
fn what_git_says_is_shown_without_who() {
    let d = dir();
    let o = options(&d);
    url(&d.0);
    let none = "https://example.com/none/at/all";
    let e = git::commit_of_tag(&o, none, "v1.0.0").unwrap_err();
    assert_eq!(e.code, "E1110");
    assert!(!e.notes.is_empty(), "{e:?}");
    // `open` expects URLs that were already checked, so this one must fail in git.
    let secret = "ssh://me:hunter2@localhost:1/a";
    let e = git::commit_of_tag(&o, secret, "v1.0.0").unwrap_err();
    assert!(
        !format!("{e:?}").contains("hunter2") && !format!("{e:?}").contains("me:"),
        "{e:?}"
    );
    let e = git::commit_of_tag(&o, "ext::sh -c true", "v1.0.0").unwrap_err();
    assert!(e.notes.iter().any(|n| n.contains("not allowed")), "{e:?}");
    let e = git::commit_of_tag(&o, "git://localhost:1/a", "v1.0.0").unwrap_err();
    assert!(e.notes.iter().any(|n| n.contains("not allowed")), "{e:?}");
}
