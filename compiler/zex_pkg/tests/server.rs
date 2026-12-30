//! Servers that never stop sending, or never send (`ssh` is a script here).
#![cfg(unix)]

mod common;

use std::fs;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use common::*;
use zex_pkg::{Add, Options};

const REV: &str = "1111111111111111111111111111111111111111";

/// Asserts that the server, a process started by git, has ended.
fn gone(d: &Path, name: &str) {
    let pid = fs::read_to_string(d.join(name)).unwrap();
    let end = Instant::now() + Duration::from_secs(5);
    let alive = || {
        let mut c = std::process::Command::new("/bin/sh");
        c.args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid.trim()]);
        c.status().unwrap().success()
    };
    while alive() {
        assert!(Instant::now() < end, "{name} goes on");
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Runs `zex add` for a package on that server.
fn add(name: &str, set: impl FnOnce(&mut Options)) -> (Dir, String, Duration) {
    static SET: OnceLock<Dir> = OnceLock::new();
    let s = SET.get_or_init(|| {
        let d = dir();
        let ssh = server(&d.0);
        std::env::set_var("GIT_SSH_COMMAND", ssh);
        std::env::set_var("GIT_SSH_VARIANT", "simple");
        d
    });
    let d = dir();
    package(&d.0.join("top"), "top", "1.0.0", "");
    let mut o = options(&d);
    set(&mut o);
    let a = Add {
        from: format!("ssh://example.com/{name}"),
        rev: Some(REV.into()),
        ..Add::default()
    };
    let t = Instant::now();
    let said = told(|out| zex_pkg::add(&d.0.join("top"), &a, &o, out)).unwrap_err();
    let t = t.elapsed();
    gone(&s.0, name);
    (d, said, t)
}

fn size(d: &Path) -> u64 {
    let all = fs::read_dir(d).unwrap().map(|e| e.unwrap());
    all.map(|e| match e.metadata().unwrap() {
        m if m.is_dir() => size(&e.path()),
        m => m.len(),
    })
    .sum()
}

#[test]
fn one_that_sends_for_ever() {
    let (d, said, t) = add("endless", |o| o.max_bytes = 5 << 20);
    assert!(said.starts_with("error[E1109]"), "{said}");
    assert!(t < Duration::from_secs(30), "{t:?}");
    // Nothing remains on disk, and no more data arrives.
    std::thread::sleep(Duration::from_millis(300));
    assert!(size(&d.0.join("home")) < 100_000);
}

#[test]
fn one_that_sends_nothing() {
    let (_d, said, t) = add("silent", |o| o.seconds = 1);
    assert!(
        said.contains("E1110") && said.contains("takes too long"),
        "{said}"
    );
    assert!(
        t >= Duration::from_secs(1) && t < Duration::from_secs(30),
        "{t:?}"
    );
}

#[test]
fn one_that_is_slow_but_sends() {
    let (d, said, t) = add("slow", |o| o.seconds = 2);
    assert!(
        said.contains("E1110") && said.contains("takes too long"),
        "{said}"
    );
    assert!(t < Duration::from_secs(30), "{t:?}");
    assert!(size(&d.0.join("home")) < 100_000);
}
