//! `zex.lock` (spec §38.3), the list of packages a build is made of. Written by the
//! commands that change it. The same packages always give the same file. When
//! reading it, we don't trust it.

use std::collections::BTreeMap;

use zex_syntax::manifest::{valid_name, GitRef, Version};
use zex_syntax::toml::{self, quote, Key, Table, Val, Value};
use zex_syntax::{FileId, Span};

use crate::store::is_hash;
use crate::{address, Can};

/// The only format so far.
const FORMAT: i64 = 1;

/// Longer files aren't read.
pub const MAX_BYTES: u64 = 1 << 20;

/// Identifies a package in a build: its name and major version.
pub type Id = (String, u32);

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lock {
    /// Take packages from `vendor/` instead of the cache.
    pub vendor: bool,
    pub packages: BTreeMap<Id, Locked>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Locked {
    pub version: Version,
    pub from: From,
    /// The packages it needs, each of which is in the file too.
    pub dependencies: Vec<Id>,
    /// The features that are on.
    pub features: Vec<String>,
    pub can: Can,
    /// Its table in the file.
    pub span: Here,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum From {
    Git {
        url: String,
        at: GitRef,
        commit: String,
        /// `sha256:...`
        hash: String,
    },
    /// Relative to the package being built.
    Path(String),
}

/// A position in the file. Ignored when
/// comparing two locks.
#[derive(Clone, Copy, Debug, Default)]
pub struct Here(pub Span);

impl PartialEq for Here {
    fn eq(&self, _: &Here) -> bool {
        true
    }
}

impl Eq for Here {}

pub fn name_of(id: &Id) -> String {
    format!("{} {}", id.0, id.1)
}

fn id_of(s: &str) -> Option<Id> {
    let (name, n) = s.split_once(' ')?;
    let major: u32 = n.parse().ok()?;
    (valid_name(name) && major.to_string() == n).then(|| (name.to_string(), major))
}

// ---- writing

impl Lock {
    pub fn write(&self) -> String {
        let mut s = String::from("# Written by zex. Do not edit.\n");
        s.push_str(&format!("lock = {FORMAT}\n"));
        if self.vendor {
            s.push_str("vendor = true\n");
        }
        for (id, p) in &self.packages {
            s.push_str(&format!("\n[{}]\n", quote(&name_of(id))));
            let mut put = |k: &str, v: String| s.push_str(&format!("{k} = {v}\n"));
            put("version", quote(&p.version.to_string()));
            match &p.from {
                From::Git {
                    url,
                    at,
                    commit,
                    hash,
                } => {
                    put("git", quote(url));
                    match at {
                        GitRef::Tag(t) => put("tag", quote(t)),
                        GitRef::Rev(r) => put("rev", quote(r)),
                    }
                    put("commit", quote(commit));
                    put("hash", quote(hash));
                }
                From::Path(p) => put("path", quote(p)),
            }
            put("dependencies", list(p.dependencies.iter().map(name_of)));
            put("features", list(p.features.iter().cloned()));
            // A package in a directory can be different in each build.
            if let From::Git { .. } = p.from {
                put("unsafe", p.can.unsafe_code.to_string());
                put("extern", p.can.extern_fns.to_string());
                put("c", p.can.c_code.to_string());
            }
        }
        s
    }
}

fn list(xs: impl Iterator<Item = String>) -> String {
    let mut xs: Vec<String> = xs.map(|x| quote(&x)).collect();
    xs.sort();
    xs.dedup();
    format!("[{}]", xs.join(", "))
}

// ---- reading

/// Parses the text of a `zex.lock`, or says what is wrong and where (E1114).
pub fn read(text: &str, file: FileId) -> Result<Lock, toml::Fail> {
    let tables = toml::parse(text, file)?;
    let Some((top, tables)) = tables.split_first() else {
        return fail(Span::new(file, 0, 0), "the file is empty");
    };
    let mut lock = Lock::default();
    match find(&top.entries, "lock").map(|v| (&v.val, v.span)) {
        Some((Val::Int(FORMAT), _)) => {}
        Some((Val::Int(n @ 2..), at)) => {
            let msg = format!("this is format {n}, and this Zex knows {FORMAT}: use a newer one");
            return fail(at, msg);
        }
        _ => {
            let msg = format!("the file starts with `lock = {FORMAT}`");
            return fail(Span::new(file, 0, 0), msg);
        }
    }
    known(&top.entries, &["lock", "vendor"])?;
    if let Some(v) = find(&top.entries, "vendor") {
        lock.vendor = boolean(v)?;
    }
    for t in tables {
        let id = match &t.path[..] {
            [k] => id_of(&k.text),
            _ => None,
        };
        let Some(id) = id else {
            return fail(
                t.span,
                "a table is named `[\"name 1\"]`, with a large number",
            );
        };
        let p = package(t, &id)?;
        lock.packages.insert(id, p);
    }
    for (id, p) in &lock.packages {
        for d in &p.dependencies {
            if d == id || !lock.packages.contains_key(d) {
                let msg = format!("it needs `{}`, which has no table here", name_of(d));
                return fail(p.span.0, msg);
            }
        }
    }
    Ok(lock)
}

fn fail<T>(at: Span, msg: impl Into<String>) -> Result<T, toml::Fail> {
    Err((at, msg.into()))
}

fn find<'a>(es: &'a [(Key, Value)], key: &str) -> Option<&'a Value> {
    es.iter().find(|e| e.0.text == key).map(|e| &e.1)
}

fn known(es: &[(Key, Value)], keys: &[&str]) -> Result<(), toml::Fail> {
    match es.iter().find(|e| !keys.contains(&e.0.text.as_str())) {
        Some((k, _)) => fail(k.span, format!("there is no key `{}` here", k.text)),
        None => Ok(()),
    }
}

fn boolean(v: &Value) -> Result<bool, toml::Fail> {
    match v.val {
        Val::Bool(b) => Ok(b),
        _ => fail(v.span, "this is `true` or `false`"),
    }
}

fn text(v: &Value) -> Result<&str, toml::Fail> {
    match &v.val {
        Val::Str(s) => Ok(s),
        _ => fail(v.span, "this is a text"),
    }
}

/// A string that passes `check`.
fn checked(v: &Value, check: fn(&str) -> Result<(), String>) -> Result<String, toml::Fail> {
    let s = text(v)?;
    check(s).map_err(|why| (v.span, why))?;
    Ok(s.to_string())
}

fn texts(v: &Value) -> Result<Vec<(&str, Span)>, toml::Fail> {
    match &v.val {
        Val::Array(xs) => xs.iter().map(|x| Ok((text(x)?, x.span))).collect(),
        _ => fail(v.span, "this is a list of texts"),
    }
}

fn package(t: &Table, id: &Id) -> Result<Locked, toml::Fail> {
    let es = &t.entries;
    let need = |key: &str| match find(es, key) {
        Some(v) => Ok(v),
        None => fail(t.span, format!("this package has no `{key}`")),
    };
    let v = need("version")?;
    let Some(version) = Version::parse(text(v)?).filter(|n| n.major == id.1) else {
        return fail(v.span, format!("this is no version {} of it", id.1));
    };
    let rest = [
        "version",
        "dependencies",
        "features",
        "unsafe",
        "extern",
        "c",
        "git",
        "commit",
        "hash",
    ];
    let path = find(es, "path");
    let from = if let Some(p) = path {
        known(es, &["version", "dependencies", "features", "path"])?;
        From::Path(checked(p, address::check_path)?)
    } else {
        let url = checked(need("git")?, address::check_url)?;
        let commit = checked(need("commit")?, address::check_rev)?;
        let h = need("hash")?;
        let hash = text(h)?.to_string();
        if !is_hash(&hash) {
            return fail(h.span, "a hash is `sha256:` and 64 digits from `0` to `f`");
        }
        let at = match find(es, "rev") {
            Some(r) => {
                known(es, &[&rest[..], &["rev"]].concat())?;
                if text(r)? != commit {
                    return fail(r.span, "this is not the `commit`");
                }
                GitRef::Rev(commit.clone())
            }
            None => {
                known(es, &[&rest[..], &["tag"]].concat())?;
                let t = need("tag")?;
                if text(t)? != format!("v{version}") {
                    return fail(t.span, "the tag is `v` and the version");
                }
                GitRef::Tag(format!("v{version}"))
            }
        };
        From::Git {
            url,
            at,
            commit,
            hash,
        }
    };
    let mut dependencies = Vec::new();
    for (s, span) in texts(need("dependencies")?)? {
        match id_of(s) {
            Some(d) => dependencies.push(d),
            None => {
                return fail(
                    span,
                    "a package is written as `name 1`, with a large number",
                )
            }
        }
    }
    dependencies.sort();
    dependencies.dedup();
    let features = texts(need("features")?)?;
    let mut features: Vec<String> = features.iter().map(|x| x.0.to_string()).collect();
    features.sort();
    features.dedup();
    Ok(Locked {
        version,
        from,
        dependencies,
        features,
        can: match path {
            Some(_) => Can::default(),
            None => Can {
                unsafe_code: boolean(need("unsafe")?)?,
                extern_fns: boolean(need("extern")?)?,
                c_code: boolean(need("c")?)?,
            },
        },
        span: Here(t.span),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Lock {
        let id = |n: &str, m| (n.to_string(), m);
        let v = |s| Version::parse(s).unwrap();
        let commit = "0123456789abcdef0123456789abcdef01234567".to_string();
        let git = |at| From::Git {
            url: "https://example.com/zex/markdown".into(),
            at,
            commit: commit.clone(),
            hash: format!("sha256:{}", "ab".repeat(32)),
        };
        let p = |version, from| Locked {
            version,
            from,
            dependencies: vec![],
            features: vec![],
            can: Can::default(),
            span: Here::default(),
        };
        let mut lock = Lock::default();
        let mut a = p(v("1.4.0"), git(GitRef::Tag("v1.4.0".into())));
        a.dependencies = vec![id("shared", 0), id("markdown", 10)];
        a.dependencies.sort();
        a.features = vec!["tables".into(), "với \"dấu\"".into()];
        a.can.c_code = true;
        lock.packages.insert(id("markdown", 1), a);
        let b = p(v("10.0.0"), git(GitRef::Rev(commit.clone())));
        lock.packages.insert(id("markdown", 10), b);
        let c = p(v("0.1.2"), From::Path("../shared".into()));
        lock.packages.insert(id("shared", 0), c);
        lock
    }

    #[test]
    fn comes_back_the_same() {
        let mut lock = example();
        for vendor in [false, true] {
            lock.vendor = vendor;
            let text = lock.write();
            let back = read(&text, FileId(0)).unwrap();
            assert_eq!(back, lock);
            assert_eq!(back.write(), text);
        }
    }

    #[test]
    fn how_it_looks() {
        let text = example().write();
        assert!(text.starts_with(
            "# Written by zex. Do not edit.
lock = 1

[\"markdown 1\"]
version = \"1.4.0\"
git = \"https://example.com/zex/markdown\"
tag = \"v1.4.0\"
commit = \"0123456789abcdef0123456789abcdef01234567\"
hash = \"sha256:abababababababababababababababababababababababababababababababab\"
dependencies = [\"markdown 10\", \"shared 0\"]
features = [\"tables\", \"với \\\"dấu\\\"\"]
unsafe = false
extern = false
c = true

[\"markdown 10\"]
"
        ));
    }

    #[test]
    fn nothing_that_is_not_written_is_read() {
        let good = example().write();
        for (from, to, why) in [
            ("lock = 1", "", "starts with `lock = 1`"),
            ("lock = 1", "lock = 2", "use a newer one"),
            ("lock = 1", "lock = 0", "starts with `lock = 1`"),
            ("lock = 1", "lock = 1\nx = 1", "no key `x`"),
            ("lock = 1", "lock = 1\nvendor = 1", "`true` or `false`"),
            (
                "\"markdown 10\"]\n",
                "\"markdown 010\"]\n",
                "a table is named",
            ),
            ("\"shared 0\"]\nv", "\"shared\"]\nv", "a table is named"),
            ("\"shared 0\"]\nv", "\"../x 0\"]\nv", "a table is named"),
            ("\"shared 0\"]\nv", "\"shared 0\".x]\nv", "a table is named"),
            ("\"1.4.0\"", "\"2.4.0\"", "no version 1"),
            ("\"1.4.0\"", "\"1.4\"", "no version 1"),
            ("\"v1.4.0\"", "\"v1.4.1\"", "`v` and the version"),
            ("\"v1.4.0\"", "\"-x\"", "`v` and the version"),
            ("https:", "http:", "only `https://`"),
            ("https:", "ext:", "only `https://`"),
            ("commit = \"0123", "commit = \"0x23", "in full"),
            ("commit = \"0123", "commit = \"--23", "in full"),
            ("rev = \"01", "rev = \"11", "not the `commit`"),
            ("sha256:ab", "sha256:../ab", "a hash is"),
            ("sha256:ab", "sha512:ab", "a hash is"),
            ("sha256:ab", "sha256:AB", "a hash is"),
            ("\"../shared\"", "\"/etc\"", "starts at this"),
            (
                "\"../shared\"",
                "\"../shared\"\ngit = \"x\"",
                "no key `git`",
            ),
            ("unsafe = false\n", "", "has no `unsafe`"),
            ("unsafe = false", "unsafe = \"no\"", "`true` or `false`"),
            ("c = true", "c = true\nd = 1", "no key `d`"),
            ("\"shared 0\"]\nf", "\"shared 1\"]\nf", "has no table"),
            ("[\"markdown 10\", ", "[\"markdown 1\", ", "has no table"),
            ("[\"markdown 10\", ", "[7, ", "this is a text"),
        ] {
            assert!(good.contains(from), "{from}");
            let bad = good.replacen(from, to, 1);
            let (_, said) = read(&bad, FileId(0)).expect_err(&bad);
            assert!(said.contains(why), "{from} -> {to}: {said}");
        }
    }

    #[test]
    fn never_panics() {
        let good = example().write();
        for i in 0..good.len() {
            if !good.is_char_boundary(i) {
                continue;
            }
            let _ = read(&good[..i], FileId(0));
            for c in ["\"", "]", "é", "\n", "="] {
                let _ = read(&format!("{}{c}{}", &good[..i], &good[i..]), FileId(0));
            }
        }
    }
}
