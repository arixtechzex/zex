//! Creates packages and repositories in a temporary directory. No test uses
//! the network, because a git configuration redirects
//! `https://example.com/` to that directory.
#![allow(dead_code)]

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::OnceLock;

use zex_pkg::{Options, Problem, Resolved};
use zex_syntax::{manifest, Diags, SourceMap};

/// A test's own directory.
pub struct Dir(pub PathBuf);

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn base() -> &'static Path {
    static BASE: OnceLock<PathBuf> = OnceLock::new();
    BASE.get_or_init(|| {
        let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("pkg-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d.canonicalize().unwrap()
    })
}

pub fn dir() -> Dir {
    static N: AtomicU32 = AtomicU32::new(0);
    let d = base().join(N.fetch_add(1, Ordering::Relaxed).to_string());
    fs::create_dir(&d).unwrap();
    Dir(d)
}

/// The URL of the repository in `d`.
pub fn url(d: &Path) -> String {
    static SET: OnceLock<()> = OnceLock::new();
    SET.get_or_init(|| {
        let f = base().join("gitconfig");
        let b = base().display();
        let text = format!("[url \"file://{b}/\"]\n\tinsteadOf = https://example.com/\n");
        fs::write(&f, text).unwrap();
        std::env::set_var("GIT_CONFIG_GLOBAL", &f);
    });
    let rest = d.strip_prefix(base()).unwrap();
    format!("https://example.com/{}", rest.display())
}

pub fn options(d: &Dir) -> Options {
    Options {
        home: d.0.join("home"),
        ..Options::from_env()
    }
}

pub fn write(file: &Path, text: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

/// A library with this name and version, and `more` in its `zex.toml`.
pub fn package(dir: &Path, name: &str, version: &str, more: &str) {
    let toml = format!("[package]\nname = \"{name}\"\nversion = \"{version}\"\n{more}");
    write(&dir.join("zex.toml"), &toml);
    write(&dir.join("src/lib.zex"), "pub fc f(): int { 1 }\n");
}

/// Creates a command in `d` that git uses as `ssh`. It writes its process id to the
/// file `endless`, `slow` or `silent`, depending on the URL, and then sends a pack
/// with one endless file, or nothing.
pub fn server(d: &Path) -> String {
    let id = "1".repeat(40);
    let pkt = |s: &str| format!("{:04x}{s}", s.len() + 4);
    let can = "shallow allow-tip-sha1-in-want allow-reachable-sha1-in-want ofs-delta";
    let mut start = pkt(&format!("{id} refs/tags/v1.0.0\0 {can}\n")) + "0000";
    start += &(pkt(&format!("shallow {id}\n")) + "0000" + &pkt("NAK\n"));
    let mut start = start.into_bytes();
    start.extend(b"PACK\0\0\0\x02\0\0\0\x01");
    // A file of 2^40 bytes; the size has four bits first, then seven per byte.
    start.extend([0xb0, 0x80, 0x80, 0x80, 0x80, 0x80, 0x02, 0x78, 0x01]);
    let mut part = vec![0, 0xff, 0xff, 0, 0];
    part.extend([7; 0xffff]);
    fs::write(d.join("start"), start).unwrap();
    fs::write(d.join("part"), &part).unwrap();
    fs::write(d.join("parts"), part.repeat(16)).unwrap();
    let text = format!(
        "cd '{}'\ncase \"$*\" in\n\
         *silent*) echo $$ >silent; exec sleep 600;;\n\
         *slow*) echo $$ >slow; cat start; while cat part; do sleep 0.1; done;;\n\
         *endless*) echo $$ >endless; cat start; while cat parts; do sleep 0.01; done;;\nesac\n",
        d.display()
    );
    let f = d.join("ssh.sh");
    fs::write(&f, text).unwrap();
    format!("sh '{}'", f.display())
}

pub fn git_in(dir: &Path, args: &[&str], input: &[u8]) -> String {
    let mut c = Command::new("git")
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(["-c", "init.defaultBranch=main", "-c", "core.autocrlf=false"])
        .args(args)
        .current_dir(dir)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("these tests need `git`");
    c.stdin.take().unwrap().write_all(input).unwrap();
    let out = c.wait_with_output().unwrap();
    assert!(out.status.success(), "git {args:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_string()
}

/// Commits everything in `dir`, creating the repository if needed.
pub fn commit(dir: &Path, tag: Option<&str>) -> String {
    if !dir.join(".git").exists() {
        git_in(dir, &["init", "-q"], b"");
    }
    git_in(dir, &["add", "-A"], b"");
    git_in(dir, &["commit", "-q", "--allow-empty", "-m", "x"], b"");
    if let Some(t) = tag {
        git_in(dir, &["tag", "-a", "-m", t, t], b"");
    }
    git_in(dir, &["rev-parse", "HEAD"], b"")
}

/// Resolves the dependencies in the `zex.toml` in `dir`.
pub fn resolve(dir: &Path, dev: bool, o: &Options) -> Result<Resolved, String> {
    let text = fs::read_to_string(dir.join("zex.toml")).unwrap();
    let mut sm = SourceMap::new();
    let mut d = Diags::default();
    let m = manifest::read(&text, sm.add("zex.toml".into(), text.clone()), &mut d);
    assert!(!d.has_errors(), "{}", d.list()[0].render(&sm));
    zex_pkg::resolve(dir, &m, dev, o).map_err(said)
}

pub fn said(p: Problem) -> String {
    match p {
        Problem::At(sm, d) => d.list().iter().map(|e| e.render(&sm)).collect(),
        Problem::Plain {
            code,
            message,
            help,
        } => {
            let help = help.map_or(String::new(), |h| format!("  = help: {h}\n"));
            format!("error[{code}]: {message}\n{help}")
        }
    }
}

/// Runs a command and returns what it printed.
pub fn told(
    f: impl FnOnce(&mut dyn std::io::Write) -> Result<(), Problem>,
) -> Result<String, String> {
    let mut out = Vec::new();
    f(&mut out).map_err(said)?;
    Ok(String::from_utf8(out).unwrap())
}

#[track_caller]
pub fn good<T>(r: Result<T, String>) -> T {
    r.unwrap_or_else(|e| panic!("{e}"))
}

/// Asserts this error code, and that the message contains all of `has`.
#[track_caller]
pub fn fails<T>(r: Result<T, String>, code: &str, has: &[&str]) -> String {
    let Err(said) = r else {
        panic!("no error, but {code} is expected")
    };
    assert!(said.starts_with(&format!("error[{code}]")), "{said}");
    for h in has {
        assert!(said.contains(h), "no `{h}` in\n{said}");
    }
    said
}

/// The graph in short form: `name version[features] -> name, name`.
pub fn graph(r: &Resolved) -> Vec<String> {
    let all = &r.graph.packages;
    assert_eq!(all.len(), r.can.len());
    let one = |p: &zex_syntax::graph::PackageNode| {
        let m = &p.manifest;
        let on: Vec<&str> = m
            .features
            .iter()
            .filter(|f| f.1)
            .map(|f| &f.0[..])
            .collect();
        let deps = p.deps.iter().map(|e| {
            let to = &all[e.to].manifest;
            assert_eq!(to.name, e.name);
            let dev = if e.dev { " (dev)" } else { "" };
            format!("{} {}{dev}", to.name, to.version)
        });
        let deps: Vec<String> = deps.collect();
        format!(
            "{} {}[{}] -> {}",
            m.name,
            m.version,
            on.join(","),
            deps.join(", ")
        )
    };
    all.iter().map(one).collect()
}
