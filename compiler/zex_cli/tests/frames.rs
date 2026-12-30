//! `var b = [x; n]` fills the variable in place: the function's frame holds the array once,
//! not a temporary plus a copy. Task stacks depend on this, since an extra copy of a buffer
//! costs more memory pages in every waiting task. We measure with the C compiler's
//! `-fstack-usage` (`CC`, so gcc and clang can both be tested) at `-O0`. There every C
//! local has its own slot, so no optimizer hides a copy. The C is the single file of a
//! `--release` build, compiled here at `-O0`.

use std::path::PathBuf;
use std::process::Command;
use zex_guard::Guarded;

mod common;

const N: usize = 4096;

/// Each function has one array of `N` bytes, made by a literal `[x; n]`.
const PROGRAM: &str = "fc var_fill(n: u8): int {
    var b: [u8; 4096] = [0; 4096]
    b[n.to_int()] = n
    b[7].to_int()
}

fc fix_fill(n: u8): int {
    fix c = [n; 4096]
    c[n.to_int()].to_int()
}

fc main() {
    print(var_fill(7) + fix_fill(3))
}
";

#[test]
fn a_repeated_literal_is_in_the_frame_once() {
    common::gate_env();
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("frames");
    std::fs::create_dir_all(&d).unwrap();
    std::fs::write(d.join("t.zex"), PROGRAM).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["build", "--release", "--emit", "c", "t.zex"])
        .current_dir(&d)
        .env("ZEX_TARGET_DIR", d.join("out"))
        .guarded()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    std::fs::write(d.join("t.c"), &out.stdout).unwrap();

    let runtime = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../runtime");
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let mut words = cc.split_whitespace();
    let made = Command::new(words.next().unwrap())
        .args(words)
        .args([
            "-O0",
            "-std=c11",
            "-fexceptions",
            "-fstack-usage",
            "-c",
            "t.c",
        ])
        .arg("-I")
        .arg(&runtime)
        .args(["-o", "t.o"])
        .current_dir(&d)
        .guarded()
        .unwrap();
    assert!(made.status.success(), "`{cc}` with -fstack-usage: {made:?}");
    let usage = std::fs::read_to_string(d.join("t.su")).unwrap();

    for f in ["var_fill", "fix_fill"] {
        let name = format!("zx_f_t_{f}");
        let bytes: usize = usage
            .lines()
            .find_map(|l| {
                let mut cols = l.split('\t');
                let at = cols.next()?;
                (at.rsplit(':').next() == Some(name.as_str()))
                    .then(|| cols.next()?.parse().ok())
                    .flatten()
            })
            .unwrap_or_else(|| panic!("no `{name}` in t.su:\n{usage}"));
        // One array plus the rest of the frame. Two arrays would exceed 2N.
        assert!(
            (N..N + N / 2).contains(&bytes),
            "the frame of `{f}` is {bytes} bytes with `{cc}`: the array is there more than once"
        );
    }
}
