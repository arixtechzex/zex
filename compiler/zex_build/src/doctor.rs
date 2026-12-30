//! `zex doctor`: checks whether this machine can build programs, and for which targets.

use std::fs;
use std::path::Path;

use zex_pkg::trust;

use crate::stopped::{stopped, Why};
use crate::target::{self, Cc};

pub struct Report {
    pub lines: Vec<Line>,
    /// Whether we can build for this machine.
    pub ok: bool,
}

pub struct Line {
    pub what: String,
    pub ok: bool,
    pub detail: String,
    /// A failure here only makes builds slower, it doesn't prevent them.
    pub slower: bool,
    /// The C compiler was killed, so we can't tell whether this is ok.
    pub stopped: bool,
}

/// Exercises what generated programs need from the compiler: C11, cleanup code that
/// runs on unwinding, and the math library.
const PROBE: &str = r#"#include <math.h>
#include <stdio.h>
#include <unwind.h>
static void done(int *p) { (void)p; }
int main(int argc, char **argv) {
    __attribute__((cleanup(done))) int n = argc;
    _Static_assert(sizeof(struct _Unwind_Exception) > 0, "unwind.h");
    (void)argv;
    printf("%d\n", (int)floor(sqrt(n * 16.0)));
    return 0;
}
"#;

/// Compiles the test program with `cc` and, if `run` is set, runs it. Works in a
/// new directory in `ZEX_HOME/tmp` that only this user can access. In a shared
/// directory like `/tmp`, another user could plant a symlink where we write, or
/// swap the program before we run it. If `ZEX_HOME` is unusable, the private
/// directory goes in `TMPDIR`.
pub(crate) fn try_cc(cc: &Cc, run: bool) -> Result<(), Why> {
    in_new_dir(|dir| try_in(cc, run, dir))
}

fn in_new_dir(f: impl FnOnce(&Path) -> Result<(), Why>) -> Result<(), Why> {
    let home = zex_pkg::Options::from_env().home;
    let dir = match crate::shared::kept_dir(&home, "tmp") {
        Some(tmp) => trust::fresh_dir(&tmp)
            .map_err(|e| format!("cannot make a directory in {}: {e}", tmp.display()))?,
        None => trust::fresh_temp()?,
    };
    let r = f(&dir);
    let _ = fs::remove_dir_all(&dir);
    r
}

fn try_in(cc: &Cc, run: bool, dir: &Path) -> Result<(), Why> {
    let io = |e: std::io::Error| format!("cannot write to {}: {e}", dir.display());
    let (c, exe) = (dir.join("probe.c"), dir.join("probe"));
    trust::create_new(&c, 0o600)
        .and_then(|mut f| std::io::Write::write_all(&mut f, PROBE.as_bytes()))
        .map_err(io)?;
    // Have the C compiler put its temporary files there too.
    let out = cc
        .command()
        .env("TMPDIR", dir)
        .args(["-std=c11", "-fexceptions"])
        .arg(trust::path_arg(&c))
        .arg("-o")
        .arg(trust::path_arg(&exe))
        .args(&cc.link)
        .output()
        .map_err(|e| format!("cannot run `{}`: {e}", cc.shown()))?;
    if !out.status.success() {
        let doing = "while it built a small program";
        if let Some(s) = stopped(&cc.path, doing, out.status, &out.stderr) {
            return Err(Why::Stopped(s));
        }
        let err = String::from_utf8_lossy(&out.stderr).into_owned();
        let first = err
            .lines()
            .find(|l| l.contains("error"))
            .or(err.lines().next());
        return Err(format!(
            "`{}` cannot build a small program: {}",
            cc.shown(),
            first.unwrap_or("it does not say why")
        )
        .into());
    }
    if run {
        let out = std::process::Command::new(&exe)
            .output()
            .map_err(|e| format!("a program just built does not start: {e}"))?;
        if out.stdout != b"4\n" {
            return Err(Why::Says(
                "a program just built does not run correctly".into(),
            ));
        }
    }
    Ok(())
}

/// C source of a function with a frame of `size` bytes.
fn big_frame(size: usize) -> String {
    format!("long big(long i);\nlong big(long i) {{\n    volatile char a[{size}];\n    a[i] = 1;\n    return a[0];\n}}\n")
}

/// Frame sizes that must be probed: above the 64 KiB that gcc on
/// arm64 leaves unprobed, the Linux guard size (1 MiB), and bigger
/// than any guard (64 MiB).
const FRAMES: [usize; 3] = [128 << 10, 1 << 20, 64 << 20];

/// Checks that `cc` accepts `probes[0]` of [`target::probe_flags`] after `flags`,
/// the build's other flags, and that for each size in [`FRAMES`] this changes the
/// generated code compared to `probes[1]`. With a compiler that rejects the flag,
/// only warns about it, or ignores it, we'd build programs whose frames can jump
/// over the stack guard.
///
/// This doesn't prove how far apart the probes are: code with a single store at the
/// bottom of the frame differs from code with none, and passes. (clang 18 on Linux
/// generates that with `-mstack-probe-size=1073741824`.) We trust the C compiler to
/// do what the flag says, and E0805 keeps out any flag that changes the distance. A
/// test runs a program that writes past its stack with every flag E0805 allows
/// (`every_allowed_form_keeps_the_safety_flags`).
pub fn try_probes(cc: &Cc, flags: &[String], probes: [&str; 2]) -> Result<(), Why> {
    // Separate directory for each check, even when two run at once.
    in_new_dir(|dir| {
        FRAMES
            .iter()
            .try_for_each(|size| probes_of(cc, flags, probes, dir, *size))
    })
}

fn probes_of(
    cc: &Cc,
    flags: &[String],
    probes: [&str; 2],
    dir: &Path,
    size: usize,
) -> Result<(), Why> {
    let io = |e: std::io::Error| format!("cannot write to {}: {e}", dir.display());
    let c = dir.join(format!("frame{size}.c"));
    trust::create_new(&c, 0o600)
        .and_then(|mut f| std::io::Write::write_all(&mut f, big_frame(size).as_bytes()))
        .map_err(io)?;
    let mut code = Vec::new();
    for (i, flag) in probes.iter().enumerate() {
        let s = dir.join(format!("frame{size}-{i}.s"));
        let out = cc
            .command()
            .env("TMPDIR", dir)
            .args(flags)
            // No debug info: gcc records the flags in it, which alone would
            // make the code differ.
            .args(["-g0", "-Werror", "-S", flag])
            .arg(trust::path_arg(&c))
            .arg("-o")
            .arg(trust::path_arg(&s))
            .output()
            .map_err(|e| format!("cannot run `{}`: {e}", cc.shown()))?;
        if !out.status.success() {
            let doing = "while it checked that the stack can be guarded";
            if let Some(s) = stopped(&cc.path, doing, out.status, &out.stderr) {
                return Err(Why::Stopped(s));
            }
            let err = String::from_utf8_lossy(&out.stderr).into_owned();
            let first = err
                .lines()
                .find(|l| l.contains("error"))
                .or(err.lines().next());
            return Err(format!(
                "`{}` does not take `{flag}` with the flags of this build: {}",
                cc.shown(),
                first.unwrap_or("it does not say why")
            )
            .into());
        }
        code.push(fs::read(&s).map_err(io)?);
    }
    if code[0] == code[1] {
        return Err(format!(
            "`{}` takes `{}` but makes the same code without it (a frame of {size} bytes)",
            cc.shown(),
            probes[0]
        )
        .into());
    }
    Ok(())
}

/// Checks the C compiler, the output directory and every target.
pub fn report(target_dir: &Path) -> Report {
    let mut lines = Vec::new();
    let mut add = |what: &str, r: Result<String, Why>| {
        let ok = r.is_ok();
        let stopped = matches!(r, Err(Why::Stopped(_)));
        let detail = r.unwrap_or_else(|e| e.to_string());
        lines.push(Line {
            what: what.to_string(),
            ok,
            detail,
            slower: what == "ZEX_HOME",
            stopped,
        });
        ok
    };
    let host = |release| {
        let cc = target::cc_for(None, release)?;
        try_cc(&cc, true)?;
        Ok(format!("{}: {}", cc.shown(), cc.version))
    };
    // `zex build` won't build without probes, so say why here.
    let probes = |target: Option<&str>, release| {
        let cc = target::cc_for(target, release)?;
        let flags = target::probe_flags(target);
        try_probes(&cc, &crate::c_flags(&cc, release, &[]), flags)
            .map(|()| {
                format!(
                    "`{}`: a large stack frame cannot jump over the guard",
                    flags[0]
                )
            })
            .map_err(|e| match e {
                Why::Says(e) => {
                    format!("{e}; `zex build` refuses to build without it (E1101)").into()
                }
                e => e,
            })
    };
    // Same rule as in `zex build`.
    let cc = std::env::var("CC").unwrap_or_default();
    let cc_ok = !cc.chars().any(char::is_whitespace) || {
        let why = format!("`{cc}` is refused (E0805): `CC` names one program, with no arguments");
        add("CC", Err(why.into()))
    };
    let mut ok = cc_ok;
    ok &= add("C compiler", host(false));
    ok &= add("stack probes", probes(None, false));
    ok &= add("output directory", output(target_dir).map_err(Why::Says));
    add("ZEX_HOME", kept().map_err(Why::Says));
    // We trust the toolchain the way we trust `CC` (spec §39.2), so say which one it is.
    if let Ok(cc) = target::cc_for(None, false) {
        let file = cc
            .resolved()
            .map_or("not found on PATH".into(), |p| p.display().to_string());
        add("C compiler file", Ok(format!("{file}: {}", cc.version)));
    }
    let sdk = if cfg!(target_os = "macos") {
        let var = |k: &str| std::env::var(k).unwrap_or_else(|_| "(not set)".into());
        // The SDK in use, looked up the way the C compiler does.
        let used = target::sdk().map_or("chosen by the C compiler".into(), |p| {
            p.display().to_string()
        });
        format!(
            "SDKROOT={}, DEVELOPER_DIR={}, in use: {used}",
            var("SDKROOT"),
            var("DEVELOPER_DIR")
        )
    } else {
        "headers and libraries chosen by the C compiler".to_string()
    };
    add("SDK", Ok(sdk));
    add(
        "with --release",
        host(true).and_then(|s| probes(None, true).map(|_| s)),
    );
    for t in target::NAMES {
        let r = target::cc_for(Some(t), true).map_err(Why::Says);
        let r = r.and_then(|cc| {
            let here = *t == target::host();
            try_cc(&cc, here)?;
            probes(Some(t), true)?;
            let fixed = !t.starts_with("linux") || cc.link.iter().any(|l| l == "-static");
            let note = match (here, fixed) {
                (true, true) => " (this machine)",
                (true, false) => " (this machine; not static, there is no static C library)",
                _ => "",
            };
            Ok(format!("{}{note}", cc.shown()))
        });
        add(t, r);
    }
    Report { lines, ok }
}

/// Whether zex can use what it keeps between builds (spec §39.2).
fn kept() -> Result<String, String> {
    let home = zex_pkg::Options::from_env().home;
    if !home.is_absolute() {
        let why = match std::env::var_os("ZEX_HOME").filter(|h| !h.is_empty()) {
            Some(h) => format!(
                "`ZEX_HOME` ({}) is not a full path",
                Path::new(&h).display()
            ),
            None => "`HOME` is not set, nor `ZEX_HOME`".to_string(),
        };
        return Err(format!(
            "{why}: nothing is kept between builds, so every build compiles everything"
        ));
    }
    match trust::kept_dir(&home, "build") {
        Ok(_) => Ok(format!("{} is yours alone", home.display())),
        Err((at, why)) => Err(format!(
            "{} is not used: {why}; {}; until then every build compiles everything",
            trust::where_kept(&at, &home),
            why.fix(&at, &home)
        )),
    }
}

/// Whether zex can write where it would build: `target/` if the path to
/// it is safe ([`trust::chain`]), otherwise the cache in `ZEX_HOME`, and
/// then we probe there. Never writes to an unsafe `target/` or creates
/// anything on the way to it.
fn output(target_dir: &Path) -> Result<String, String> {
    let Some(bad) = trust::chain(target_dir).into_iter().next() else {
        return writable(target_dir);
    };
    let elsewhere = format!(
        "zex does not build in {} ({}), but in its cache",
        target_dir.display(),
        bad.why.of(&bad.at)
    );
    let home = zex_pkg::Options::from_env().home;
    match trust::kept_dir(&home, "cache") {
        Ok(cache) => writable(&cache).map(|ok| format!("{elsewhere}; {ok}")),
        Err((at, why)) => Ok(format!(
            "{elsewhere}, a new temporary directory, as {}",
            why.of(&at)
        )),
    }
}

fn writable(dir: &Path) -> Result<String, String> {
    let made = !dir.exists();
    let file = trust::beside(&dir.join("doctor"));
    let r = trust::make_dirs(dir, trust::DIR_MODE)
        .and_then(|()| trust::create_new(&file, trust::FILE_MODE).map(drop));
    let _ = fs::remove_file(&file);
    if made {
        let _ = fs::remove_dir(dir);
    }
    match r {
        Ok(()) => Ok(format!("{} can be written", dir.display())),
        Err(e) => Err(format!("cannot write to {}: {e}", dir.display())),
    }
}
