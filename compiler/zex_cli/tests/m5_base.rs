//! Compares the C generated for every program with that of an older `zex`.
//!
//! `ZEX_BASE=<path to an older zex> cargo test --test m5_base` builds every program in
//! `tests/run`, `tests/native` and `bench/zex` with both compilers and compares the C byte for
//! byte. Use it for changes that must not affect the generated code. A fake C compiler that only
//! creates empty files keeps this down to seconds. Without `ZEX_BASE` there is nothing to
//! compare, and the test does nothing.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

fn root() -> PathBuf {
    let r = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    r.canonicalize().unwrap()
}

/// The C that `zex` generates for the program, by file, and its messages.
fn c_of(zex: &Path, program: &Path, cc: &Path, dir: &Path) -> BTreeMap<String, Vec<u8>> {
    let _ = std::fs::remove_dir_all(dir);
    let mut out = BTreeMap::new();
    for flags in [&[][..], &["--release"]] {
        let dir = dir.join(format!("{}", flags.len()));
        let r = Command::new(zex)
            .arg("build")
            .args(flags)
            .arg(program)
            .env("ZEX_TARGET_DIR", &dir)
            .env("CC", cc)
            .output()
            .unwrap();
        out.insert(format!("{flags:?} stderr"), r.stderr);
        let mut dirs = vec![dir];
        while let Some(d) = dirs.pop() {
            for p in std::fs::read_dir(&d).into_iter().flatten().flatten() {
                let p = p.path();
                let name = p.file_name().unwrap().to_string_lossy().into_owned();
                if p.is_dir() {
                    dirs.push(p);
                } else if name.ends_with(".c") || name.ends_with(".h") {
                    // A package can have several programs. The number after the dot tells
                    // those with the same name apart.
                    let of = d.file_name().unwrap().to_string_lossy().into_owned();
                    let of = of.split('.').next().unwrap_or_default();
                    let k = format!("{flags:?} {of} {name}");
                    assert!(out.insert(k, std::fs::read(&p).unwrap()).is_none());
                }
            }
        }
    }
    out
}

#[cfg(unix)]
#[test]
fn the_c_is_the_same() {
    use std::os::unix::fs::PermissionsExt;
    let Some(base) = std::env::var_os("ZEX_BASE").map(PathBuf::from) else {
        return;
    };
    let tmp = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("m5_base");
    std::fs::create_dir_all(&tmp).unwrap();
    let cc = tmp.join("cc");
    let script = "#!/bin/sh\ncase \"$*\" in *--version*) echo 'clang version 1'; exit;; esac\nwhile [ $# -gt 0 ]; do [ \"$1\" = -o ] && : > \"$2\"; shift; done\n";
    std::fs::write(&cc, script).unwrap();
    std::fs::set_permissions(&cc, std::fs::Permissions::from_mode(0o755)).unwrap();
    let mut programs = Vec::new();
    for d in ["tests/run", "tests/native", "bench/zex"] {
        for e in std::fs::read_dir(root().join(d)).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() || p.extension().is_some_and(|x| x == "zex") {
                programs.push(p);
            }
        }
    }
    let left = Mutex::new(programs);
    let (bad, made) = (Mutex::new(Vec::new()), Mutex::new(0));
    std::thread::scope(|s| {
        for i in 0..8 {
            let (left, bad, made, tmp, cc, base) = (&left, &bad, &made, &tmp, &cc, &base);
            s.spawn(move || loop {
                let Some(p) = left.lock().unwrap().pop() else {
                    return;
                };
                let dir = tmp.join(format!("out{i}"));
                let old = c_of(base, &p, cc, &dir);
                let new = c_of(Path::new(env!("CARGO_BIN_EXE_zex")), &p, cc, &dir);
                *made.lock().unwrap() += usize::from(new.keys().any(|k| k.ends_with("program.c")));
                let differ = old.keys().chain(new.keys());
                if let Some(k) = differ.into_iter().find(|k| old.get(*k) != new.get(*k)) {
                    bad.lock().unwrap().push(format!("{}: {k}", p.display()));
                }
            });
        }
    });
    let (bad, made) = (bad.into_inner().unwrap(), made.into_inner().unwrap());
    assert!(made > 200, "only {made} programs were built");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    println!("{made} programs, the same C");
}
