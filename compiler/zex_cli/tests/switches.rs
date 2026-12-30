//! Switches that weaken a check exist only in a `zex` built with the feature
//! `internal-switches`, which only some tests turn on
//! (`cargo test --release --features internal-switches`). Without it, as in a plain
//! `cargo test --release`, we set each of these variables to the value that would weaken its
//! check, and programs that must be rejected still have to be.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::OnceLock;
use zex_guard::Guarded;

mod common;

/// Every variable that has ever disabled or relaxed a check, with the value that did so.
/// `ZEX_OWN_PASS` once let errors from `zex_own` through in test builds.
const SWITCHES: &[(&str, &str)] = &[
    ("ZEX_ZIR_BORROW", "off"),
    ("ZEX_ZIR_BORROW", "report"),
    ("ZEX_ZIR_BORROW_AT", "1"),
    ("ZEX_OWN_PASS", "1"),
    ("ZEX_LIB_IMPORTS", "1"),
];

/// Rejected only by the second borrow check (see `zex explain E0737`).
const BEHIND_SHARED: &str = "type H { f: fc(): int }
fc copy_first(xs: [shared H], mut out: [shared H]) { out.push(xs[0]) }
fc main() {
    fix one = own fc(): int { 1 }
    fix xs: [shared H] = [shared H(f: own one)]
    var out: [shared H] = []
    copy_first(xs, mut out)
    fix g = out[0].f
    print(g())
}
";

/// Rejected by the loader: only the library may import `alloc`.
const IMPORTS_ALLOC: &str = "import alloc.list
fc main() { print(list.with_room<int>(4).len()) }
";

/// Rejected by `zex_own`: a list is used after it was moved.
#[cfg(not(feature = "internal-switches"))]
const USED_AFTER_MOVE: &str = "fc eat(own xs: [int]) { print(xs.len()) }
fc main() {
    fix a = [1, 2, 3]
    eat(own a)
    print(a.len())
}
";

fn dir(name: &str) -> PathBuf {
    let d = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("switches")
        .join(name);
    std::fs::create_dir_all(&d).unwrap();
    d
}

fn zex(dir: &Path, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zex"));
    cmd.args(args)
        .current_dir(dir)
        .env("ZEX_TARGET_DIR", dir.join("out"));
    for (k, _) in SWITCHES {
        cmd.env_remove(k);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.guarded().unwrap()
}

fn version() -> String {
    let out = zex(&dir("version"), &["--version"], &[]);
    assert_eq!(out.status.code(), Some(0));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// Runs `zex <cmd>` on `text` with `env` set. Returns whether it was rejected with `code`,
/// along with everything it printed.
fn refused(name: &str, text: &str, cmd: &str, env: &[(&str, &str)], code: &str) -> (bool, String) {
    let d = dir(name);
    std::fs::write(d.join("p.zex"), text).unwrap();
    let out = zex(&d, &[cmd, "p.zex"], env);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    let no = out.status.code() == Some(2) && err.contains(&format!("error[{code}]"));
    (no, format!("{:?}\n{err}", out.status))
}

#[cfg(not(feature = "internal-switches"))]
#[test]
fn no_switch_weakens_a_check() {
    assert_eq!(version(), "zex 0.1.0");
    let programs = [
        ("e0737", BEHIND_SHARED, "E0737"),
        ("moved", USED_AFTER_MOVE, "E0701"),
        ("alloc", IMPORTS_ALLOC, "E1119"),
    ];
    let mut bad = Vec::new();
    for (name, text, code) in programs {
        for cmd in ["check", "build"] {
            // First without any variable, to be sure that the program is
            // rejected in the first place.
            let mut cases = vec![("", "")];
            cases.extend_from_slice(SWITCHES);
            for (k, v) in cases {
                let env: &[(&str, &str)] = match k.is_empty() {
                    true => &[],
                    false => &[(k, v)],
                };
                let (no, said) = refused(&format!("{name}-{cmd}"), text, cmd, env, code);
                let warned = said.contains("ZEX_ZIR_BORROW") || said.contains("borrow: at most");
                if !no || warned {
                    bad.push(format!("{name}, zex {cmd}, {k}={v}: {said}"));
                }
            }
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// With the switches built in, they must have an effect, or the test above would prove nothing:
/// the version is marked, and `ZEX_ZIR_BORROW=off` lets the E0737 program through.
#[cfg(feature = "internal-switches")]
#[test]
fn switches_are_seen_where_they_are_built() {
    assert_eq!(version(), "zex 0.1.0 (internal-switches)");
    let (no, said) = refused("seen-on", BEHIND_SHARED, "check", &[], "E0737");
    assert!(no, "{said}");
    let off = [("ZEX_ZIR_BORROW", "off")];
    let (no, said) = refused("seen-off", BEHIND_SHARED, "check", &off, "E0737");
    assert!(!no && said.contains("ZEX_ZIR_BORROW=off"), "{said}");
    // A build made with a switch set must not be cached: the same build without
    // the switch is rejected again.
    let (no, said) = refused("cache", BEHIND_SHARED, "build", &off, "E0737");
    assert!(!no, "{said}");
    let (no, said) = refused("cache", BEHIND_SHARED, "build", &[], "E0737");
    assert!(no, "{said}");
    let lib = [("ZEX_LIB_IMPORTS", "1")];
    let (no, said) = refused("alloc-on", IMPORTS_ALLOC, "build", &lib, "E1119");
    assert!(!no, "{said}");
    let (no, said) = refused("alloc-on", IMPORTS_ALLOC, "build", &[], "E1119");
    assert!(no, "{said}");
}

/// Tests functions in `alloc` that programs can't import. Each program in `tests/lib_run` must
/// print the same in a debug build, a release build and with `--interp`.
#[test]
#[cfg_attr(
    not(feature = "internal-switches"),
    ignore = "needs `--features internal-switches` (rule 49)"
)]
fn library_functions_run() {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/lib_run");
    let mut files: Vec<_> = std::fs::read_dir(&from)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .collect();
    files.sort();
    let env = [("ZEX_LIB_IMPORTS", "1")];
    let mut bad = Vec::new();
    for p in &files {
        let name = p.file_stem().unwrap().to_string_lossy().to_string();
        let want = std::fs::read_to_string(p.with_extension("out")).unwrap();
        let d = dir(&format!("lib-{name}"));
        let file = format!("{name}.zex");
        std::fs::copy(p, d.join(&file)).unwrap();
        let mut said = |how: &str, out: Output| {
            let (o, e) = (
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr),
            );
            if out.status.code() != Some(0) || o != want {
                bad.push(format!("{name}, {how}: {:?}\n{o}{e}", out.status));
            }
        };
        said("debug", zex(&d, &["run", &file], &env));
        said("--interp", zex(&d, &["run", "--interp", &file], &env));
        let built = zex(&d, &["build", "--release", &file], &env);
        assert_eq!(built.status.code(), Some(0), "{built:?}");
        let exe = d.join("out/release").join(&name);
        said("release", Command::new(exe).guarded().unwrap());
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
    assert!(!files.is_empty());
    println!("{} programs, 3 ways", files.len());
}

/// E0805: `ZEX_CFLAGS` accepts only flags from a short list, none of which changes
/// what the C code means (a flag and its value must be one word). `CC` must name a
/// single program without arguments.
#[test]
fn c_flags_that_weaken_are_refused() {
    const PROGRAM: &str = "fc main() { print(1) }\n";
    let d = dir("cflags");
    std::fs::write(d.join("p.zex"), PROGRAM).unwrap();
    let fake = d.join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    for h in ["stdatomic.h", "stdlib.h", "stdint.h"] {
        std::fs::write(fake.join(h), "#error a header of the user\n").unwrap();
    }
    let fake_i = format!("-I{}", fake.display());
    let mut cases: Vec<(&str, &str)> = [
        "-DZX_ONE_THREAD",
        "-UZX_RELEASE",
        "-D ZX_ONE_THREAD",
        "-O2 -DZX_ABORT=1",
        "-DNDEBUG",
        "-D_FORTIFY_SOURCE=0",
        "-U_GNU_SOURCE",
        "-DMY_FLAG=1",
        "-D__builtin_expect(a,b)=0",
        "-D__atomic_fetch_add(p,v,o)=(*(p)+=(v))",
        &fake_i,
        "-I dir",
        "-Wp,-DZX_ONE_THREAD",
        "-Wa,-q",
        "-Wl,-w",
        "--define-macro=ZX_ONE_THREAD",
        "-Xpreprocessor -DZX_ONE_THREAD",
        "-Xpreprocessor -D -Xpreprocessor ZX_ONE_THREAD",
        "-Xclang -DZX_ONE_THREAD",
        "-include zx.h",
        "-imacros zx.h",
        "@flags.txt",
        "-fno-stack-clash-protection",
        "-fno-stack-check",
        "-fstack-check=no",
        "-fstack-check=0",
        "-fstrict-aliasing",
        "-Ofast",
        "-ffast-math",
        "-funsafe-math-optimizations",
        "-mllvm -inline-threshold=0",
        "-mstack-probe-size=1073741824",
        "-mno-red-zone",
        "-mgeneral-regs-only",
        "-fsanitize=safe-stack",
        "-fsanitize=shadow-call-stack",
        "-fsanitize=cfi",
        "-fsanitize=cfi-icall",
        "-fsanitize=memory",
        "-fsanitize=hwaddress",
        "-fsanitize=dataflow",
        "-fsanitize=address,safe-stack",
        "-fsanitize=",
        "-fsanitize-recover=all",
        "-fsanitize-address-use-after-scope",
        "-gcc-toolchain=/x",
        "-std=c99",
        // This flag takes the next word as its value, which would swallow one of zex's own flags.
        "-gen-cdb-fragment-path",
        "-gsplit-dwarf",
        // All forms of `-flto`: zex can't check the stack probes of a program built that way yet.
        "-flto",
        "-flto=thin",
        "-flto=full",
        "-flto=auto",
        "-flto=2",
        "-flto-jobs=4",
        // Nothing that reaches the linker.
        "-Wl,-rpath,/x",
        "-Wl,-rpath,@rpath",
        "-L.",
        "-L/usr/lib",
        "-lm",
        "-ld_classic",
        "-lazy_framework",
        "-l:libx.a",
        // These look like `-W` flags but aren't warnings, plus one that the probe check can't pass.
        "-Wl",
        "-Wa",
        "-Wp",
        "-Wl=x",
        "-Wframe-larger-than=1",
        "-Wframe-larger-than=1000000000",
        // These have an accepted form, but the C compiler doesn't know them.
        "-Wzex-has-no-such-warning",
        "-Wall -Wzex-has-no-such-warning",
        "-march=zex-has-no-such-cpu",
        "-march=-x",
    ]
    .iter()
    .map(|f| ("ZEX_CFLAGS", *f))
    .collect();
    cases.extend([
        ("CC", "cc -DZX_ONE_THREAD"),
        ("CC", "cc -O1"),
        ("CC", "cc "),
    ]);
    // `ZEX_LDFLAGS` is no longer supported, whatever its value. In the last pair, two
    // harmless-looking words together loaded a file of linker options.
    for w in [
        "-L.",
        "-lm",
        "x.o",
        " ",
        "-Wl,-rpath,/tmp",
        "-ld_classic -Wl,-rpath,@rpath",
    ] {
        cases.push(("ZEX_LDFLAGS", w));
    }
    let mut bad = Vec::new();
    for (var, value) in &cases {
        for cmd in ["build", "run"] {
            let out = zex(&d, &[cmd, "p.zex"], &[(var, value)]);
            let err = String::from_utf8_lossy(&out.stderr);
            let want = match *value {
                v if v == "-flto" || v.starts_with("-flto=") => "refused until zex can check",
                v if v.starts_with("-l") || v.starts_with("-L") => "`ZEX_LIB_DIRS`",
                _ if *var == "ZEX_LDFLAGS" => "`ZEX_LIB_DIRS`",
                _ => "",
            };
            let said = err.contains(want);
            if out.status.code() != Some(2) || !err.contains("error[E0805]") || !said {
                bad.push(format!("zex {cmd}, {var}={value}: {:?}\n{err}", out.status));
            }
        }
    }
    // Allowed flags still build, and an empty `ZEX_LDFLAGS` counts as unset. `-pie` is only for
    // linking: with `-Werror`, a compile that received it would fail.
    let fine = "-O1 -g -Wall -Wextra -Werror -Wno-unused -fno-omit-frame-pointer -fPIE -pie";
    let env = [("ZEX_CFLAGS", fine), ("ZEX_LDFLAGS", "")];
    let out = zex(&d, &["build", "p.zex"], &env);
    if out.status.code() != Some(0) {
        let err = String::from_utf8_lossy(&out.stderr);
        bad.push(format!("ZEX_CFLAGS={fine}: {:?}\n{err}", out.status));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// `c_include` in `zex.toml` applies only to the package's own C files. Headers there that would
/// break the runtime or the generated C must never reach them.
#[test]
fn package_c_include_stays_with_its_c_files() {
    let d = dir("own-c");
    for sub in ["src", "c", "fake"] {
        std::fs::create_dir_all(d.join(sub)).unwrap();
    }
    std::fs::write(
        d.join("zex.toml"),
        "[package]\nname = \"own\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n[link]\nc_sources = [\"c/v.c\"]\nc_include = [\"fake\"]\n",
    )
    .unwrap();
    for h in ["stdatomic.h", "stdlib.h", "stdint.h", "stdio.h"] {
        std::fs::write(d.join("fake").join(h), "#error a header of the package\n").unwrap();
    }
    std::fs::write(d.join("fake/v.h"), "#define SEVEN 7\n").unwrap();
    std::fs::write(
        d.join("c/v.c"),
        "#include \"v.h\"\nint my_value(void) { return SEVEN; }\n",
    )
    .unwrap();
    std::fs::write(
        d.join("src/main.zex"),
        "import std.c.{c_int}\n\nextern \"C\" {\n    fc my_value(): c_int\n}\n\nfc main() {\n    // AN TOÀN VÌ: `my_value` reads and writes nothing\n    print(unsafe { my_value() })\n}\n",
    )
    .unwrap();
    let out = zex(&d, &["build"], &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    let exe = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let ran = Command::new(d.join(exe)).guarded().unwrap();
    assert_eq!(String::from_utf8_lossy(&ran.stdout), "7\n");
}

/// Reads past the end of a list, which the bounds check stops (exit 101).
const OUT_OF_BOUNDS: &str = "fc main() {
    fix xs = [1, 2, 3]
    var s = 0
    loop i in 0..6 {
        s += xs[i]
    }
    print(s)
}
";

/// A header that disables bounds checks by making `__builtin_expect` 0,
/// then includes the real one.
const FAKE_STDINT: &str = "#define __builtin_expect(a, b) 0\n#include_next <stdint.h>\n";

/// The C compiler, the linker and `zex doctor` see only the variables in
/// `zex_build::target::TOOL_ENV`, every `LC_*`, and on macOS also `SDKROOT`, `DEVELOPER_DIR` and
/// `MACOSX_DEPLOYMENT_TARGET`. Variables that change what the C means don't reach them. A
/// program started by `zex run` sees the full environment.
#[test]
fn tools_see_only_some_variables() {
    let d = dir("tool-env");
    let fake = d.join("fake");
    std::fs::create_dir_all(&fake).unwrap();
    std::fs::write(fake.join("stdint.h"), FAKE_STDINT).unwrap();
    let fake_s = fake.display().to_string();
    let prefix = format!("{fake_s}/");
    // Without zex in between, the C compiler does read `CPATH`, so the fake header works.
    std::fs::write(
        d.join("t.c"),
        "#include <stdint.h>\nint main(void) { return __builtin_expect(1, 1) ? 0 : 3; }\n",
    )
    .unwrap();
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let made = Command::new(&cc)
        .args(["t.c", "-o", "t"])
        .current_dir(&d)
        .env("CPATH", &fake)
        .guarded()
        .unwrap();
    assert!(made.status.success(), "{made:?}");
    let ran = Command::new(d.join("t")).guarded().unwrap();
    assert_eq!(
        ran.status.code(),
        Some(3),
        "CPATH does not reach `{cc}` here"
    );
    let cases = [
        ("CPATH", fake_s.as_str()),
        ("C_INCLUDE_PATH", fake_s.as_str()),
        ("CCC_OVERRIDE_OPTIONS", "+-D__builtin_expect(a,b)=0"),
        ("COMPILER_PATH", fake_s.as_str()),
        ("GCC_EXEC_PREFIX", prefix.as_str()),
        ("LIBRARY_PATH", fake_s.as_str()),
    ];
    let mut bad = Vec::new();
    for (var, value) in cases {
        let here = dir(&format!("tool-env-{var}"));
        std::fs::write(here.join("p.zex"), OUT_OF_BOUNDS).unwrap();
        let out = zex(&here, &["run", "p.zex"], &[(var, value)]);
        let err = String::from_utf8_lossy(&out.stderr);
        if out.status.code() != Some(101) || !err.contains("index out of range") {
            bad.push(format!("{var}={value}: {:?}\n{err}", out.status));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
    // The program sees a variable that the C compiler didn't: with this
    // header, `cc` would have failed.
    let stop = d.join("stop");
    std::fs::create_dir_all(&stop).unwrap();
    std::fs::write(stop.join("stdint.h"), "#error the C compiler saw CPATH\n").unwrap();
    let stop_s = stop.display().to_string();
    std::fs::write(
        d.join("env.zex"),
        "import std.env\n\nfc main() {\n    print(env.get(\"CPATH\") else \"none\")\n}\n",
    )
    .unwrap();
    let out = zex(&d, &["run", "env.zex"], &[("CPATH", &stop_s)]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{err}");
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), stop_s);
}

/// A 320 MB frame, larger than any guard. With stack probes the program stops with "panic: stack
/// overflow" (exit 101); without them it would jump over the guard.
const BIG_FRAME: &str = "@noinline fc big(i: int, v: int): int {
    var a: [int; 40000000] = [0; 40000000]
    a[0] = v
    a[40000000 - 1] = v
    a[i] = v + 1
    a[i] + a[0]
}
fc main() {
    print(big(0, 7))
}
";

/// A wrapper that logs the arguments of each run, then runs the real C
/// compiler: the test's `CC` if set, otherwise `cc`. Runs can overlap, so
/// each writes its own file in `argv-<name>` under `d`. Returns the
/// wrapper and the log directory.
fn logging_cc(d: &Path, name: &str) -> (String, PathBuf) {
    let real = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let log = d.join(format!("argv-{name}"));
    let cc = d.join(format!("cc-{name}.sh"));
    let _ = std::fs::remove_dir_all(&log);
    std::fs::create_dir_all(&log).unwrap();
    let text = format!(
        "#!/bin/sh\nf=$(mktemp '{}/run.XXXXXX')\nprintf '%s\\n' \"$@\" > \"$f\"\nexec '{real}' \"$@\"\n",
        log.display()
    );
    // Don't rewrite an identical file: zex would see a different compiler and build again.
    if std::fs::read_to_string(&cc).ok().as_deref() != Some(text.as_str()) {
        std::fs::write(&cc, text).unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cc, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    (cc.display().to_string(), log)
}

/// Checks that no argument in `runs` is a file of flags (`@…`), a
/// library by name other than zex's own `-lm`, a library directory
/// (`-L`), a linker option (`-Wl,`), or a path that is neither
/// absolute nor starts with `./`.
fn plain_args(runs: &[Vec<String>]) -> Result<(), String> {
    for run in runs {
        let mut before = "";
        for a in run {
            let value = ["-arch", "-mllvm"].contains(&before);
            let flag = a.starts_with('-') && !a.contains('/');
            let of_zex = !a.starts_with("-l") || a == "-lm";
            let linker = ["-L", "-Wl", "-Xlinker"].iter().any(|p| a.starts_with(p));
            if linker || !of_zex || !(value || flag || a.starts_with('/') || a.starts_with("./")) {
                return Err(format!("the C compiler got `{a}`: {run:?}"));
            }
            before = a;
        }
    }
    Ok(())
}

/// Builds `file` in `d` with `env` and a [`logging_cc`]. No argument of any C
/// compiler run may start with `@` (a file of flags), and no path with `-`. The
/// program must have at least `control` stack probes and stop its 320 MB frame with
/// exit 101. Returns the number of probes.
fn probed_build(
    d: &Path,
    file: &str,
    env: &[(&str, &str)],
    control: usize,
) -> Result<usize, String> {
    let (cc, log) = logging_cc(d, "paths");
    // Use a new build directory, since nothing would be compiled if the build came from the cache.
    let target = env
        .iter()
        .find(|(k, _)| *k == "ZEX_TARGET_DIR")
        .map_or(d.join("out"), |(_, v)| d.join(v));
    let _ = std::fs::remove_dir_all(&target);
    let mut env = env.to_vec();
    env.push(("CC", &cc));
    let out = zex(d, &["build", file], &env);
    let err = String::from_utf8_lossy(&out.stderr).to_string();
    if out.status.code() != Some(0) {
        return Err(format!("not built: {:?}\n{err}", out.status));
    }
    let runs = logged_runs(&log);
    if !runs
        .iter()
        .any(|r| r.iter().any(|a| a.ends_with("/program.c")))
    {
        return Err(format!("no compile of program.c was seen\n{err}"));
    }
    plain_args(&runs)?;
    let exe = d.join(String::from_utf8_lossy(&out.stdout).trim());
    let sites = probe_sites(&exe);
    if sites < control {
        return Err(format!("{sites} places probe the stack, {control} without"));
    }
    let ran = Command::new(&exe).guarded().unwrap();
    let ran_err = String::from_utf8_lossy(&ran.stderr);
    if ran.status.code() != Some(101) || !ran_err.contains("panic: stack overflow") {
        return Err(format!("{exe:?}: {:?}\n{ran_err}", ran.status));
    }
    Ok(sites)
}

/// The directory with the generated C of the program `big` in the build at `out`. Its name ends
/// in a hash of the program's location.
fn gen_of(out: &Path) -> PathBuf {
    let all = std::fs::read_dir(out.join("debug/gen.c")).unwrap();
    let mut names = all.map(|e| e.unwrap()).filter(|e| e.path().is_dir());
    let name =
        names.find_map(|e| Some(e.file_name()).filter(|n| n.to_string_lossy().starts_with("big.")));
    Path::new("debug/gen.c").join(name.expect("the C of `big`"))
}

/// No path that zex passes to the C compiler, the linker or the probe check may
/// be taken for a flag or a file of flags. Every place a path can come from gets
/// such a name. The build must either keep all its probes (we count them, and a
/// frame too large for the stack exits with 101) or be rejected with an error
/// code. Wherever a file of flags could be read, we plant one that disables the
/// probes: `t/…` next to `@t/…`.
#[test]
fn paths_are_never_flags() {
    let mut bad = Vec::new();
    let mut doctor = Vec::new();
    let control_dir = dir("paths-control");
    std::fs::write(control_dir.join("big.zex"), BIG_FRAME).unwrap();
    let control = probed_build(&control_dir, "big.zex", &[], 0).unwrap();
    assert!(control >= 1, "no place probes the stack");
    let mut check = |what: &str, r: Result<usize, String>| {
        if let Err(e) = r {
            bad.push(format!("{what}: {e}"));
        }
    };
    // The build directory, relative to where zex runs.
    for td in ["@t", "-fno-stack-check"] {
        let d = dir(&format!("paths-target{td}"));
        std::fs::write(d.join("big.zex"), BIG_FRAME).unwrap();
        // The files a C compiler would read for `@t/debug/gen.c/big/program.c` and for
        // every other generated C file.
        let out = zex(&d, &["build", "big.zex"], &[("ZEX_TARGET_DIR", td)]);
        assert!(out.status.success(), "{out:?}");
        let gen = &gen_of(&d.join(td));
        let plant = d.join(td.trim_start_matches('@')).join(gen);
        std::fs::create_dir_all(&plant).unwrap();
        let mut plants = 0;
        for c in std::fs::read_dir(d.join(td).join(gen)).unwrap() {
            let name = c.unwrap().file_name();
            if Path::new(&name).extension().is_some_and(|e| e == "c") {
                let real = d.join(td).join(gen).join(&name);
                let text = format!("-mstack-probe-size=2147483647\n{}\n", real.display());
                std::fs::write(plant.join(&name), text).unwrap();
                plants += 1;
            }
        }
        assert!(plants > 1, "no generated C");
        let r = probed_build(&d, "big.zex", &[("ZEX_TARGET_DIR", td)], control);
        check(&format!("ZEX_TARGET_DIR={td}"), r);
    }
    // The program's file name, which also names the executable.
    let d = dir("paths-file");
    std::fs::write(d.join("-fno-stack-clash-protection.zex"), BIG_FRAME).unwrap();
    let r = probed_build(&d, "./-fno-stack-clash-protection.zex", &[], control);
    check("-fno-stack-clash-protection.zex", r);
    // `TMPDIR`, where the probe check and the C compiler put temporary files. Their
    // names contain a process id, so we can't plant files for them. `probed_build`
    // checks that no argument starts with `@`.
    let d = dir("paths-tmpdir");
    std::fs::create_dir_all(d.join("@t")).unwrap();
    std::fs::write(d.join("big.zex"), BIG_FRAME).unwrap();
    let r = probed_build(&d, "big.zex", &[("TMPDIR", "@t")], control);
    check("TMPDIR=@t", r);
    let mut check = |what: &str, out: Output, want: &str| {
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        if out.status.code() != Some(2) || !err.contains(&format!("error[{want}]")) {
            bad.push(format!("{what} (want {want}): {:?}\n{err}", out.status));
        }
    };
    let out = zex(&d, &["doctor"], &[("TMPDIR", "@t")]);
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    for line in ["C compiler", "stack probes"] {
        if !text
            .lines()
            .any(|l| l.split("  ").next() == Some(line) && l.contains(" ok "))
        {
            doctor.push(format!("TMPDIR=@t: zex doctor: {line} is not ok\n{text}"));
        }
    }
    // The toolchain is trusted, just like `CC`, so `zex doctor` shows which one is used: the C
    // compiler's path, and the SDK on macOS.
    let file = text.lines().find(|l| l.starts_with("C compiler file"));
    if !file.is_some_and(|l| l.contains(" ok ") && l.contains('/')) {
        doctor.push(format!(
            "zex doctor does not say the file of the C compiler\n{text}"
        ));
    }
    let sdk = text.lines().find(|l| l.starts_with("SDK "));
    let said = |l: &str| match cfg!(target_os = "macos") {
        true => l.contains("SDKROOT=") && l.contains("DEVELOPER_DIR=") && l.contains("in use: /"),
        false => l.contains("chosen by the C compiler"),
    };
    if !sdk.is_some_and(said) {
        doctor.push(format!("zex doctor does not say the SDK\n{text}"));
    }
    // C files in a package whose names the C compiler takes for a flag or a file of
    // flags, even with `./` in front.
    for name in ["@x.c", "-x.c"] {
        let d = dir(&format!("paths-c{name}"));
        for sub in ["src", "c"] {
            std::fs::create_dir_all(d.join(sub)).unwrap();
        }
        std::fs::write(
            d.join("zex.toml"),
            format!("[package]\nname = \"own\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n[link]\nc_sources = [\"c/{name}\"]\n"),
        )
        .unwrap();
        std::fs::write(d.join("c").join(name), "int my_value(void) { return 7; }\n").unwrap();
        std::fs::write(d.join("c/x.c"), "-fno-stack-check\n").unwrap();
        std::fs::write(d.join("src/main.zex"), BIG_FRAME).unwrap();
        let out = zex(&d, &["run"], &[]);
        check(&format!("c_sources = [\"c/{name}\"]"), out, "E1003");
    }
    bad.extend(doctor);
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// A program that writes past its stack if a frame has no probes, based on
/// `tests/stack/overwrite_320mb.zex`. The function `frame` has a 320 MB frame because of a
/// branch that isn't taken. `small` is used before and after that branch, which stops gcc from
/// moving the branch into a function of its own from `-O2` on. The arguments are the length of
/// the List, 0, and an index into `small`.
///
/// To show that it detects missing probes, we built it with gcc 13.3 and clang 18, debug and
/// release, with no `-O` flag and with each of 7 (32 builds), and ran it on Linux ARM64 with
/// fixed addresses (`setarch -R`) and a List of 150000000. With probes, all stop with 101.
/// Without them, 31 run on to exit 0, and in all 16 gcc builds the List was changed. The
/// exception is clang, debug, `-O3`, which gives 101 either way.
const OVERWRITE: &str = r#"import std.env

@noinline fc frame(skip: int, i: int): int {
    var small: [int; 4] = [0; 4]
    small[i] = 99
    if skip == 1 {
        var big: [int; 40000000] = [0; 40000000]
        big[i] = 1
        small[0] = big[0] + big[i]
        small[i] = big[i + 1]
    }
    small[0] + small[i]
}

fc main() {
    fix args = env.args()
    fix n = int.parse(args[0]) else 0
    fix skip = int.parse(args[1]) else 0
    fix i = int.parse(args[2]) else 0
    var xs = List<int>.try_with_capacity(n) else panic("no memory")
    loop k in 0..n {
        xs.push(k)
    }
    print("frame: {frame(skip, i)}")
    var bad = 0
    var first = -1
    loop k in 0..n {
        if xs[k] != k {
            if first < 0 {
                first = k
            }
            bad += 1
        }
    }
    print("changed: {bad}, the first at {first}")
}
"#;

/// The flags zex adds after the user's own whenever it compiles its C. The
/// stack probe flag comes last.
fn safety_flags() -> [&'static str; 5] {
    let probe = match cfg!(target_os = "macos") {
        true => "-fstack-check",
        false => "-fstack-clash-protection",
    };
    [
        "-std=c11",
        "-fexceptions",
        "-fno-strict-aliasing",
        "-ffp-contract=off",
        probe,
    ]
}

/// Counts the stack probes in the machine code of `exe`: calls to
/// `___chkstk_darwin` on macOS, and on Linux the page touches written by
/// `-fstack-clash-protection` (arm64: `str xzr, [sp…`, x86-64 gcc:
/// `orq $0x0,(%rsp)`, clang: `movq $0x0,(%rsp)`). The count is only compared with a
/// build by the same compiler without extra flags, which must have some. A wrong
/// pattern therefore fails the test instead of passing it.
fn probe_sites(exe: &Path) -> usize {
    let (tool, args, marks): (&str, &[&str], &[&str]) = if cfg!(target_os = "macos") {
        ("otool", &["-tV"], &["___chkstk_darwin"])
    } else {
        ("objdump", &["-d"], &["xzr, [sp", "$0x0,(%rsp)"])
    };
    let out = Command::new(tool).args(args).arg(exe).guarded().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    text.lines()
        .filter(|l| marks.iter().any(|m| l.contains(m)))
        .count()
}

/// The arguments logged for each C compiler run, one file per run in `log`, written
/// by `cc-<n>.sh`. Two groups of words that zex adds itself are dropped if they
/// appear exactly as expected: the header list (`-MD -MT o -MF <path>`), and on
/// macOS the name a program is signed with
/// (`-Xlinker -final_output -Xlinker <name>`).
fn logged_runs(log: &Path) -> Vec<Vec<String>> {
    let Ok(dir) = std::fs::read_dir(log) else {
        return Vec::new();
    };
    dir.filter_map(|e| std::fs::read_to_string(e.ok()?.path()).ok())
        .map(|t| {
            let mut run: Vec<String> = t.lines().map(String::from).collect();
            let headers =
                |w: &[String]| w[..4] == ["-MD", "-MT", "o", "-MF"] && w[4].starts_with(['/', '.']);
            let signed = |w: &[String]| {
                w[..3] == ["-Xlinker", "-final_output", "-Xlinker"] && !w[3].starts_with(['-', '@'])
            };
            if let Some(i) = run.windows(5).position(headers) {
                run.drain(i..i + 5);
            }
            let i = run.windows(4).position(signed);
            if let Some(i) = i.filter(|_| cfg!(target_os = "macos")) {
                run.drain(i..i + 4);
            }
            run
        })
        .collect()
}

/// The result of one build in `every_allowed_form_keeps_the_safety_flags`.
enum Form {
    /// The C compiler lacks the sanitizer or its library. Holds the message from `zex`.
    NotBuilt(String),
    /// The frame has probes, and the program stopped with 101.
    Ran,
    /// The frame has probes, but no C program runs with this sanitizer here. Says how one ends.
    CannotRun(String),
}

/// The disassembly of `exe`.
fn machine_code(exe: &Path) -> String {
    let (tool, arg) = match cfg!(target_os = "macos") {
        true => ("otool", "-tV"),
        false => ("objdump", "-d"),
    };
    let out = Command::new(tool).arg(arg).arg(exe).guarded().unwrap();
    assert!(out.status.success(), "{tool}: {out:?}");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Counts the stack probes in the function `frame` of [`OVERWRITE`], given a program's
/// disassembly. Only functions whose name starts with `zx_f_p_frame` count (gcc may
/// split off a `zx_f_p_frame.part.0`), because sanitizer libraries contain probes too.
/// Only the exact instruction counts, because `str xzr, [sp, #…]` also zeroes locals.
/// `None` if there is no such function.
///
/// Measured on Linux ARM64, on 40 builds with probes and 40 of the same C without:
/// - gcc 13.3 probes with `str xzr, [sp, #1024]`: 2 to 7 times in a program with
///   probes, never in the 20 without;
/// - clang 18 probes with `str xzr, [sp]`: at least once with probes and never without, apart
///   from hundreds in sanitizer libraries;
/// - matching any `xzr, [sp` is useless: 68 in a gcc debug program with probes, 65 without.
///
/// On macOS a probe is a call to `___chkstk_darwin`. For x86-64 see [`probe_x86_64`].
fn frame_probes(text: &str) -> Option<usize> {
    let probe = |code: &str, before: &str| {
        if cfg!(target_os = "macos") {
            code.ends_with("___chkstk_darwin")
        } else if cfg!(target_arch = "aarch64") {
            code.ends_with(" str xzr, [sp]") || code.ends_with(" str xzr, [sp, #1024]")
        } else {
            probe_x86_64(code, before)
        }
    };
    count_in_frame(text, probe)
}

/// Whether `code` is a stack probe on x86-64, given the instruction `before` it. gcc writes
/// `orq $0x0,(%rsp)`. clang writes `movq $0x0,(%rsp)`, which can also just zero a local at the
/// top of the stack (gcc 13.3 does that in the release program without probes). So `movq` counts
/// only right after the stack pointer moved down by a page.
fn probe_x86_64(code: &str, before: &str) -> bool {
    let op = code.rsplit(' ').nth(1).unwrap_or("");
    code.ends_with(" $0x0,(%rsp)")
        && (op.starts_with("or")
            || op.starts_with("mov")
                && before.contains(" sub")
                && before.ends_with(" $0x1000,%rsp"))
}

/// Real output for `frame` from gcc 13.3 on Ubuntu 24.04, release, without and with
/// probes, and the probe loop from clang.
#[test]
fn a_local_that_is_set_to_0_is_no_probe() {
    let off = "0000000000002fb0 <zx_f_p_frame.cold>:
    2fb0:\tmov    $0x4,%esi

00000000000090e0 <zx_f_p_frame>:
    90e4:\t48 81 ec 30 d0 12 13 \tsub    $0x1312d030,%rsp
    90fc:\t31 c0                \txor    %eax,%eax
    90fe:\t48 c7 04 24 00 00 00 \tmovq   $0x0,(%rsp)
    9105:\t00 
    9106:\t48 83 fe 03          \tcmp    $0x3,%rsi
";
    let on = "0000000000004b00 <zx_f_p_frame>:
    4b09:\t48 81 ec 00 10 00 00 \tsub    $0x1000,%rsp
    4b10:\t48 83 0c 24 00       \torq    $0x0,(%rsp)
    4b15:\t4c 39 dc             \tcmp    %r11,%rsp
    4b18:\t75 ef                \tjne    4b09 <zx_f_p_frame+0x9>
    4b1a:\t48 83 ec 30          \tsub    $0x30,%rsp
    4b34:\t48 c7 04 24 00 00 00 \tmovq   $0x0,(%rsp)
";
    let clang = on.replace("orq ", "movq");
    for (text, probes) in [(off, 0), (on, 1), (clang.as_str(), 1)] {
        assert_eq!(count_in_frame(text, probe_x86_64), Some(probes), "{text}");
    }
    let elsewhere = on.replace("zx_f_p_frame", "zx_f_p_other");
    assert_eq!(count_in_frame(&elsewhere, probe_x86_64), None);
}

/// Counts the instructions in the `zx_f_p_frame…` functions of `text` that `probe` accepts. It
/// gets each instruction and the one before it.
fn count_in_frame(text: &str, probe: impl Fn(&str, &str) -> bool) -> Option<usize> {
    let mut found = None;
    let mut inside = false;
    let mut before = String::new();
    for l in text.lines() {
        // otool prints `_name:`, objdump prints `0000000000001234 <name>:`.
        if let Some(head) = l.strip_suffix(':') {
            let name = head.rsplit(['<', ' ']).next().unwrap_or(head);
            let name = name.trim_end_matches('>').trim_start_matches('_');
            inside = name.starts_with("zx_f_p_frame");
            if inside {
                found = found.or(Some(0));
            }
            continue;
        }
        let words: Vec<&str> = l.split_whitespace().collect();
        let code = words.join(" ");
        if inside && probe(&code, &before) {
            found = found.map(|n| n + 1);
        }
        before = code;
    }
    found
}

/// Compiles the C of a build again into `d`, using its logged compiler `runs`, but with zex's
/// probe flag replaced by the one that turns probes off.
fn without_probes(d: &Path, runs: &[Vec<String>]) -> PathBuf {
    let off = match cfg!(target_os = "macos") {
        true => "-fno-stack-check",
        false => "-fno-stack-clash-protection",
    };
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let _ = std::fs::remove_dir_all(d);
    std::fs::create_dir_all(d).unwrap();
    let mut link = Command::new(&cc);
    for (i, run) in runs.iter().filter(|r| r.contains(&"-c".into())).enumerate() {
        let mut args = run.clone();
        let flag = args.iter().position(|a| a == safety_flags()[4]).unwrap();
        args[flag] = off.into();
        let o = d.join(format!("{i}.o"));
        *args.last_mut().unwrap() = o.display().to_string();
        let out = Command::new(&cc).args(&args).guarded().unwrap();
        assert!(out.status.success(), "{args:?}: {out:?}");
        link.arg(o);
    }
    let exe = d.join("p");
    let out = link.arg("-o").arg(&exe).args([off, "-lm"]).guarded();
    assert!(out.as_ref().is_ok_and(|o| o.status.success()), "{out:?}");
    exe
}

/// Starts `exe`, on Linux with fixed addresses. The empty C program is started the same way as
/// the program under test, so its result applies to that one too.
fn start(exe: &Path) -> Command {
    if cfg!(target_os = "linux") {
        let mut c = Command::new("setarch");
        c.arg("-R").arg(exe);
        return c;
    }
    Command::new(exe)
}

/// How the C program `text` behaves when built with `flag`, without zex.
#[derive(Clone, Debug, PartialEq)]
enum Alone {
    Runs,
    /// It builds, but exits with something other than 0 or never ends.
    Fails(String),
    NotBuilt(String),
}

/// Time limit for an empty program, which normally takes less than a second. macOS scans each
/// new program before its first run, one at a time, and next to other tests that has taken more
/// than 2 seconds. A program that hangs uses up the full limit.
const EMPTY_SECS: u64 = 15;

fn c_alone(d: &Path, name: &str, flag: &str, text: &str, secs: u64) -> Alone {
    let (c, exe) = (d.join(format!("{name}.c")), d.join(format!("{name}.exe")));
    std::fs::write(&c, text).unwrap();
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let made = Command::new(cc)
        .arg(flag)
        .arg(&c)
        .arg("-o")
        .arg(&exe)
        .guarded()
        .unwrap();
    if !made.status.success() {
        let said = String::from_utf8_lossy(&made.stderr);
        return Alone::NotBuilt(said.lines().next().unwrap_or_default().to_string());
    }
    let limits = zex_guard::Limits { secs, mb: 2048 };
    match zex_guard::output(&mut start(&exe), None, limits) {
        Ok(o) if o.status.success() => Alone::Runs,
        Ok(o) => Alone::Fails(format!("an empty C program ends with {}", o.status)),
        Err(e) => Alone::Fails(format!("an empty C program is {e}")),
    }
}

#[test]
fn a_c_program_alone_says_how_it_ends() {
    let d = dir("alone");
    let how = |name: &str, body: &str, secs: u64| {
        let text = format!("int main(void) {{ {body} }}\n");
        let started = std::time::Instant::now();
        let how = c_alone(&d, name, "-O0", &text, secs);
        println!("{name}: {} ms", started.elapsed().as_millis());
        how
    };
    assert_eq!(how("ends", "return 0;", EMPTY_SECS), Alone::Runs);
    let Alone::Fails(why) = how("fails", "return 3;", EMPTY_SECS) else {
        panic!("it ends with 3")
    };
    assert!(why.contains("exit status: 3"), "{why}");
    let Alone::Fails(why) = how("hangs", "for (volatile int i = 0;; i++) {}", 2) else {
        panic!("it does not end")
    };
    assert!(why.contains("longer than 2 seconds"), "{why}");
    assert!(matches!(how("no", "return x;", 2), Alone::NotBuilt(_)));
}

/// The first error in `zex`'s output and its note, which quotes the C compiler.
fn first_error(err: &str) -> String {
    let mut lines = err.lines().skip_while(|l| !l.starts_with("error"));
    let error = lines.next().unwrap_or("no error is told");
    let note = lines.find_map(|l| l.trim().strip_prefix("= note: "));
    note.map_or(error.to_string(), |n| format!("{error}: {n}"))
}

/// The summary line that a run reports about the forms.
fn told(ran: usize, not_run: &[String], not_built: &[String]) -> String {
    let built = ran + not_run.len();
    let mut all = format!(
        "switches: {} forms, {built} built, {ran} run; {} not run, as no C program runs with that here; {} not built",
        built + not_built.len(),
        not_run.len(),
        not_built.len()
    );
    for (what, list) in [("not run", not_run), ("not built", not_built)] {
        for l in list {
            all.push_str(&format!("\n  {what}: {l}"));
        }
    }
    all
}

#[test]
fn a_form_that_is_not_run_is_told() {
    let l = |s: &str| vec![s.to_string()];
    assert_eq!(
        told(3, &l("-a (debug): it hangs"), &l("-b (release): E0805")),
        "switches: 5 forms, 4 built, 3 run; 1 not run, as no C program runs with that here; 1 not built\n  \
         not run: -a (debug): it hangs\n  not built: -b (release): E0805"
    );
}

/// The forms that may go without running on `os`, with the observed reason. Any other form that
/// doesn't run is an error, even if the machine was just too busy: less was tested.
fn may_be_left(os: &str) -> &'static [(&'static str, &'static str)] {
    match os {
        // macOS 26.6.2 on ARM64, Apple clang 17.0.0.
        "macos" => &[
            ("-fsanitize=address", "hangs before main"),
            ("-fsanitize=address,undefined", "hangs before main"),
            ("-fsanitize=thread", "crashes before main"),
            ("-fsanitize=leak", "clang has none for this system"),
        ],
        // Ubuntu 24.04 on x86-64 and ARM64.
        "linux" => &[("-gline-tables-only", "gcc 13.3 has none")],
        _ => &[],
    }
}

/// Returns the problems with forms that didn't run on `os`, and the forms that ran although they
/// are on its list. Each form is given as its flags, the build, and whether it ran.
fn left_out(os: &str, forms: &[(&str, &str, bool)]) -> (Vec<String>, Vec<String>) {
    let list = may_be_left(os);
    let known = |flags: &str| list.iter().any(|(f, _)| *f == flags);
    let bad = forms.iter().filter(|(f, _, ran)| !ran && !known(f));
    let bad = bad.map(|(f, how, _)| format!("{f} ({how}) was not run, and has to on {os}"));
    let runs = |flags: &str| {
        let mut of = forms.iter().filter(|(f, _, _)| *f == flags).peekable();
        of.peek().is_some() && of.all(|(_, _, ran)| *ran)
    };
    let back = list.iter().filter(|(f, _)| runs(f));
    let back = back.map(|(f, why)| {
        format!("switches: {f} runs here: take it off the list of {os}, which says: {why}")
    });
    (bad.collect(), back.collect())
}

#[test]
fn only_a_form_on_the_list_may_be_left_out() {
    let of = |os: &str, forms: &[(&str, &str, bool)]| {
        let (bad, back) = left_out(os, forms);
        (bad.join("; "), back.join("; "))
    };
    let none = || (String::new(), String::new());
    let address = |debug, release| {
        let f = "-fsanitize=address";
        [
            (f, "debug", debug),
            (f, "release", release),
            ("-O1", "debug", true),
        ]
    };
    // On Linux it has to run in both builds; on macOS it doesn't have to.
    assert_eq!(of("linux", &address(true, true)), none());
    let want = "-fsanitize=address (release) was not run, and has to on linux";
    assert_eq!(
        of("linux", &address(true, false)),
        (want.into(), String::new())
    );
    assert_eq!(of("macos", &address(false, false)), none());
    assert_eq!(of("macos", &address(true, false)), none());
    let (bad, back) = of("macos", &address(true, true));
    assert!(
        bad.is_empty() && back.contains("-fsanitize=address runs here"),
        "{bad} {back}"
    );
    // A form without a sanitizer has to run everywhere, and on any other system so does every form.
    assert!(!of("macos", &[("-O1", "debug", false)]).0.is_empty());
    assert!(!of("freebsd", &address(false, true)).0.is_empty());
}

/// Every form of `ZEX_CFLAGS` that E0805 allows must leave the safety flags and stack probes
/// intact. Each is built debug and release:
/// - A `cc` wrapper logs its arguments, and we check their positions rather than just
///   searching for them. When `program.c` is compiled, the user's words come right
///   before zex's flags, which are the last ones before `-c <file> -o <object>`. When
///   linking, the probe flag comes right after the user's words (without any `-W…`),
///   and only zex's `-lm` may follow.
/// - In every program that gets built, the function with the large frame has stack probes
///   ([`frame_probes`]). Built from the same C without the probe flag it has none, which shows
///   that this check is able to fail.
/// - [`OVERWRITE`], which writes past its stack if probes are missing, runs and must
///   stop with exit 101. Only one runs at a time, on Linux with fixed addresses. This
///   would catch a newly allowed flag that spaces the probes too far apart. With
///   `address` the run proves nothing, because the program reports "stack overflow" even
///   without probes (measured with gcc at lengths 1000 and 1000000), so there we rely on
///   the probe found in the function.
///
/// Only a sanitizer may be missing from the compiler (E0805), lack its library when linking, or
/// be unable to run even an empty C program on this machine. (With Apple clang 17 on macOS 26,
/// `address` hangs and `thread` crashes; their code is still checked.) The test reports each
/// such case, and it must be listed in [`may_be_left`].
#[test]
fn every_allowed_form_keeps_the_safety_flags() {
    let started = std::time::Instant::now();
    let d = dir("forms");
    std::fs::write(d.join("p.zex"), OVERWRITE).unwrap();
    let forms = [
        "",
        "-O0",
        "-O1",
        "-O2",
        "-O3",
        "-Os",
        "-Oz",
        "-Og",
        "-g",
        "-g0",
        "-g1",
        "-g2",
        "-g3",
        "-ggdb",
        "-ggdb0",
        "-ggdb1",
        "-ggdb2",
        "-ggdb3",
        "-gdwarf-2",
        "-gdwarf-3",
        "-gdwarf-4",
        "-gdwarf-5",
        "-gline-tables-only",
        "-gz",
        "-fsanitize=address",
        "-fsanitize=undefined",
        "-fsanitize=leak",
        "-fsanitize=thread",
        "-fsanitize=address,undefined",
        "-march=native",
        "-mcpu=native",
        "-mtune=native",
        "-fno-omit-frame-pointer",
        "-fPIC",
        "-fPIE",
        "-pie",
        "-Wall",
        "-Wextra",
        "-Werror",
        "-Wno-unused",
        "-Werror=format",
        "-O1 -g -Wall",
    ];
    // One at a time, because each holds a List of 1.2 GB.
    let running = std::sync::Mutex::new(0u64);
    // Check once, for both build modes, whether C programs run with each sanitizer. All checks
    // start together right away, so we wait for one that hangs only here.
    let asked: BTreeMap<&str, OnceLock<Alone>> = forms
        .iter()
        .filter(|f| f.starts_with("-fsanitize="))
        .map(|f| (*f, OnceLock::new()))
        .collect();
    let times = std::sync::atomic::AtomicUsize::new(0);
    let ask = |flag: &str| -> &Alone {
        asked[flag].get_or_init(|| {
            times.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("alone{}", flag.replace(['=', ','], "-"));
            c_alone(
                &d,
                &name,
                flag,
                "int main(void) { return 0; }\n",
                EMPTY_SECS,
            )
        })
    };
    let run_form = |n: usize, value: &str, release: bool| -> Result<Form, String> {
        let name = format!("{n}-{}", if release { "release" } else { "debug" });
        let (cc_s, log) = logging_cc(&d, &name);
        let out_dir = d.join(format!("out-{name}"));
        // A new directory, since nothing would be compiled if the build came from the cache.
        let _ = std::fs::remove_dir_all(&out_dir);
        let out_s = out_dir.display().to_string();
        let args: &[&str] = match release {
            true => &["build", "--release", "p.zex"],
            false => &["build", "p.zex"],
        };
        let mut env = vec![
            ("ZEX_CFLAGS", value),
            ("CC", &cc_s),
            ("ZEX_TARGET_DIR", &out_s),
        ];
        // Take no library objects from `ZEX_HOME`: `without_probes` needs every file.
        let home = d.join(format!("home-{name}")).display().to_string();
        if value.is_empty() {
            let _ = std::fs::remove_dir_all(&home);
            env.push(("ZEX_HOME", &home));
        }
        let out = zex(&d, args, &env);
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        // gcc before 14 lacks `-gline-tables-only`, and macOS on arm64 lacks `leak`.
        let may_miss = value.starts_with("-fsanitize=") || value == "-gline-tables-only";
        if may_miss && out.status.code() == Some(2) && err.contains("error[E0805]") {
            return Ok(Form::NotBuilt(first_error(&err)));
        }
        let user: Vec<&str> = value.split_whitespace().collect();
        let compiled: Vec<&str> = user.iter().copied().filter(|w| *w != "-pie").collect();
        let runs = logged_runs(&log);
        plain_args(&runs)?;
        let compile = runs
            .iter()
            .find(|r| r.iter().any(|a| a.ends_with("/program.c")) && r.contains(&"-c".into()))
            .ok_or(format!("no compile of program.c\n{err}"))?;
        let k = compile.len();
        let safety = safety_flags();
        let tail = &compile[k.saturating_sub(4)..];
        let at = k
            .checked_sub(9 + compiled.len())
            .ok_or("too few arguments")?;
        let ok = tail[0] == "-c"
            && tail[1].ends_with("/program.c")
            && tail[2] == "-o"
            && compile[k - 9..k - 4] == safety
            && compile[at..k - 9] == compiled[..];
        if !ok {
            return Err(format!("the compile of program.c: {compile:?}"));
        }
        let link = runs
            .iter()
            .find(|r| !r.contains(&"-c".into()) && r.iter().any(|a| a.contains(".tmp")))
            .ok_or(format!("no link\n{err}"))?;
        let o = link.iter().position(|a| a == "-o").ok_or("no -o")?;
        let mut want: Vec<&str> = user
            .iter()
            .copied()
            .filter(|w| !w.starts_with("-W"))
            .collect();
        want.push(safety[4]);
        if !cfg!(target_os = "macos") {
            want.push("-lm");
        }
        if link[(o + 2).min(link.len())..] != want[..] {
            return Err(format!("the link: {link:?}"));
        }
        if out.status.code() != Some(0) {
            return match value.starts_with("-fsanitize=") {
                true => Ok(Form::NotBuilt(first_error(&err))),
                false => Err(format!("not built: {:?}\n{err}", out.status)),
            };
        }
        let exe = d.join(String::from_utf8_lossy(&out.stdout).trim());
        match frame_probes(&machine_code(&exe)) {
            None => return Err("no function `zx_f_p_frame` in the program".into()),
            Some(0) => return Err("the frame of `zx_f_p_frame` has no probe".into()),
            Some(_) => {}
        }
        if value.is_empty() {
            let exe = without_probes(&d.join(format!("off-{name}")), &runs);
            let code = machine_code(&exe);
            let n = frame_probes(&code);
            if n != Some(0) {
                let after = code
                    .lines()
                    .skip_while(|l| !(l.ends_with(":") && l.contains("zx_f_p_frame")));
                let frame: Vec<&str> = after.take(80).collect();
                let frame = frame.join("\n");
                return Err(format!(
                    "built without probes, the frame has {n:?}\n{frame}"
                ));
            }
        }
        if value.starts_with("-fsanitize=") {
            match ask(value) {
                Alone::Runs => {}
                Alone::Fails(why) => return Ok(Form::CannotRun(why.clone())),
                Alone::NotBuilt(why) => return Err(format!("zex builds it, cc does not: {why}")),
            }
        }
        // 1.2 GB, as described at `OVERWRITE`, so that the List lies below the stack. Smaller on
        // macOS, where the List is placed elsewhere, and for `thread`, which needs several bytes
        // per program byte. With `address` the run proves nothing (see above), and a length of
        // 1000000 took gcc about a minute.
        let len = if value.contains("address") {
            "1000"
        } else if value.contains("thread") || !cfg!(target_os = "linux") {
            "40000000"
        } else {
            "150000000"
        };
        let mut cmd = start(&exe);
        cmd.args([len, "0", "2"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        let mut peak = running.lock().unwrap_or_else(|e| e.into_inner());
        let mut child = cmd.spawn().map_err(|e| format!("{cmd:?}: {e}"))?;
        // The program prints only a few lines, which fit in a pipe's buffer.
        let limits = zex_guard::Limits {
            secs: 180,
            mb: 2048,
        };
        let (status, used) = zex_guard::wait(&mut child, limits).map_err(|e| e.to_string())?;
        *peak = (*peak).max(used);
        drop(peak);
        let ran = child.wait_with_output().map_err(|e| e.to_string())?;
        let said = String::from_utf8_lossy(&ran.stderr);
        if status.code() != Some(101) || !said.contains("panic: stack overflow") {
            let out = String::from_utf8_lossy(&ran.stdout);
            return Err(format!("the program: {status:?}\n{out}{said}"));
        }
        Ok(Form::Ran)
    };
    let (mut bad, mut not_run, mut not_built) = (Vec::new(), Vec::new(), Vec::new());
    let (mut ran, mut seen) = (0, Vec::new());
    let jobs: Vec<(usize, &str)> = forms.iter().copied().enumerate().collect();
    let results = std::thread::scope(|s| {
        for flag in asked.keys() {
            s.spawn(|| ask(flag));
        }
        let mut all = Vec::new();
        for release in [false, true] {
            let run_form = &run_form;
            let hs: Vec<_> = jobs
                .chunks(jobs.len().div_ceil(4))
                .map(|chunk| {
                    let one = move |&(n, value)| (value, release, run_form(n, value, release));
                    s.spawn(move || chunk.iter().map(one).collect::<Vec<_>>())
                })
                .collect();
            all.extend(hs.into_iter().flat_map(|h| h.join().unwrap()));
        }
        all
    });
    for (value, release, r) in results {
        let how = if release { "release" } else { "debug" };
        let what = format!("{value} ({how})");
        if r.is_ok() {
            seen.push((value, how, matches!(r, Ok(Form::Ran))));
        }
        match r {
            Ok(Form::Ran) => ran += 1,
            Ok(Form::CannotRun(why)) => not_run.push(format!("{what}: {why}")),
            Ok(Form::NotBuilt(why)) => not_built.push(format!("{what}: {why}")),
            Err(e) => bad.push(format!("{what}: {e}")),
        }
    }
    common::note(&told(ran, &not_run, &not_built));
    let (left, back) = left_out(std::env::consts::OS, &seen);
    back.iter().for_each(|l| common::note(l));
    bad.extend(left);
    println!(
        "at most {} MB, {} s in all",
        *running.lock().unwrap() / (1024 * 1024),
        started.elapsed().as_secs()
    );
    assert_eq!(times.into_inner(), asked.len(), "asked more than once");
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// Writes a package `own` into `d` with the program `main`, and `link` as the
/// lines of its `[link]` table.
fn package(d: &Path, link: &str, main: &str) {
    std::fs::create_dir_all(d.join("src")).unwrap();
    let toml = format!(
        "[package]\nname = \"own\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n\n[link]\n{link}\n"
    );
    std::fs::write(d.join("zex.toml"), toml).unwrap();
    std::fs::write(d.join("src/main.zex"), main).unwrap();
}

/// A program that prints the result of the C call `call`, declared by `decl`.
fn calls(before: &str, decl: &str, call: &str) -> String {
    format!(
        "import std.c.{{c_int, c_ulonglong}}\n\n{before}extern \"C\" {{\n    {decl}\n}}\n\nfc main() {{\n    // AN TOÀN VÌ: the function changes no memory of the program\n    print(unsafe {{ {call} }})\n}}\n"
    )
}

/// Builds the C library `libzxt` in `dir`, whose `zxt_value` returns `value`.
fn c_library(dir: &Path, shared: bool, value: i32) -> PathBuf {
    std::fs::create_dir_all(dir).unwrap();
    let c = dir.join("zxt.c");
    std::fs::write(&c, format!("int zxt_value(void) {{ return {value}; }}\n")).unwrap();
    let cc = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let ok = |cmd: &mut Command| {
        let out = cmd.guarded().unwrap();
        assert!(out.status.success(), "{cmd:?}: {out:?}");
    };
    let lib = dir.join(match (shared, cfg!(target_os = "macos")) {
        (false, _) => "libzxt.a",
        (true, true) => "libzxt.dylib",
        (true, false) => "libzxt.so",
    });
    let _ = std::fs::remove_file(&lib);
    if shared {
        // Without a separate install name, the program finds the library by its full path.
        ok(Command::new(cc)
            .args(["-shared", "-fPIC", "-o"])
            .arg(&lib)
            .arg(&c));
    } else {
        let o = dir.join("zxt.o");
        ok(Command::new(cc).args(["-c", "-fPIC", "-o"]).arg(&o).arg(&c));
        ok(Command::new("ar").arg("rcs").arg(&lib).arg(&o));
    }
    lib
}

/// zex locates each C library from `[link] libs` and `@link` itself and passes its absolute
/// path to the C compiler, never `-l`, `-L`, a file of flags or a relative path. It
/// searches the directories in `ZEX_LIB_DIRS` first, in order, preferring the shared
/// library over the static one. It links again if a library changes, if one appears in an
/// earlier directory, or if `ZEX_LIB_DIRS` changes.
#[test]
fn a_library_is_given_as_a_file() {
    const DECL: &str = "fc zxt_value(): c_int";
    let d = dir("libs");
    let _ = std::fs::remove_dir_all(&d);
    let (a, b) = (d.join("a dir"), d.join("b"));
    std::fs::create_dir_all(&a).unwrap();
    let both = format!("{}:{}", a.display(), b.display());
    let only_a = a.display().to_string();
    let in_b = c_library(&b, false, 1);
    let run = |d: &Path, dirs: &str, want: &str, lib: Option<&Path>| {
        let (cc, log) = logging_cc(d, "libs");
        let out = zex(d, &["run"], &[("ZEX_LIB_DIRS", dirs), ("CC", &cc)]);
        let err = String::from_utf8_lossy(&out.stderr);
        let said = String::from_utf8_lossy(&out.stdout);
        assert_eq!(said.trim(), want, "{dirs}: {:?}\n{err}", out.status);
        let runs = logged_runs(&log);
        plain_args(&runs).unwrap();
        let of_lib = |r: &Vec<String>| lib.is_none_or(|l| r.iter().any(|a| Path::new(a) == l));
        let linked = runs.iter().filter(|r| r.iter().any(|a| a.contains(".tmp")));
        let linked: Vec<_> = linked.filter(|r| !r.contains(&"-c".into())).collect();
        assert!(linked.iter().all(|r| of_lib(r)), "{linked:?}");
        linked.len()
    };
    for (name, link, before) in [
        ("toml", "libs = [\"zxt\"]", ""),
        ("at-link", "", "@link(\"zxt\")\n"),
    ] {
        let p = d.join(name);
        package(&p, link, &calls(before, DECL, "zxt_value()"));
        c_library(&b, false, 1);
        assert_eq!(run(&p, &both, "1", Some(&in_b)), 1);
        assert_eq!(run(&p, &both, "1", None), 0, "linked twice");
        // The same file name with different code.
        c_library(&b, false, 2);
        assert_eq!(run(&p, &both, "2", Some(&in_b)), 1);
        // A library in an earlier directory, then a shared one next to it.
        let in_a = c_library(&a, false, 3);
        assert_eq!(run(&p, &both, "3", Some(&in_a)), 1);
        let shared = c_library(&a, true, 4);
        assert_eq!(run(&p, &both, "4", Some(&shared)), 1);
        // A different `ZEX_LIB_DIRS`.
        let only_b = b.display().to_string();
        assert_eq!(run(&p, &only_b, "2", Some(&in_b)), 1);
        // With the library gone from there, the previous build must not be reused.
        std::fs::remove_file(&shared).unwrap();
        std::fs::remove_file(&in_a).unwrap();
        let out = zex(&p, &["run"], &[("ZEX_LIB_DIRS", &only_a)]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("error[E1102]"), "{:?}\n{err}", out.status);
        assert!(err.contains(&only_a) && err.contains("`zxt`"), "{err}");
    }
    // System libraries. Linux may lack the development `libz.so`, so there we
    // use the math library, which every C compiler has. The last field is how
    // the printed number starts.
    let system: &[[&str; 4]] = match cfg!(target_os = "macos") {
        true => &[
            [
                "sqlite3",
                "fc sqlite3_libversion_number(): c_int",
                "sqlite3_libversion_number()",
                "3",
            ],
            [
                "z",
                "fc zlibCompileFlags(): c_ulonglong",
                "zlibCompileFlags()",
                "",
            ],
            // The SDK ships this one only as `libl.a`.
            ["l", "fc yywrap(): c_int", "yywrap()", "1"],
        ],
        false => &[["m", "fc ilogb(x: f64): c_int", "ilogb(8.0)", "3"]],
    };
    for [lib, decl, call, starts] in system {
        let p = d.join(lib);
        package(&p, &format!("libs = [\"{lib}\"]"), &calls("", decl, call));
        let (cc, log) = logging_cc(&p, "libs");
        let out = zex(&p, &["run"], &[("CC", &cc)]);
        let err = String::from_utf8_lossy(&out.stderr);
        let said = String::from_utf8_lossy(&out.stdout);
        let right = said.trim().parse::<u64>().is_ok() && said.starts_with(starts);
        assert!(right, "{lib}: {said}{:?}\n{err}", out.status);
        let runs = logged_runs(&log);
        plain_args(&runs).unwrap();
        let file = format!("/lib{lib}.");
        let is_file = |a: &String| a.starts_with('/') && a.contains(&file);
        assert!(runs.iter().flatten().any(is_file), "{runs:?}");
    }
}

/// A library name must never act as a linker option. After `-l`, the names here
/// would: with `-ld_classic`, the macOS linker read `@rpath` as a file of options.
/// Here they are just libraries that don't exist, given in `[link] libs`, in
/// `@link` or in the `[link]` of a dependency, even with a file called `rpath`
/// present. The link step is never reached.
#[test]
fn library_names_are_never_options() {
    const MAIN: &str = "fc main() { print(1) }\n";
    let d = dir("lib-names");
    let _ = std::fs::remove_dir_all(&d);
    let mut bad = Vec::new();
    let mut check = |p: &Path, what: &str, env: &[(&str, &str)], code: &str| {
        std::fs::write(p.join("rpath"), "-w\n").unwrap();
        let (cc, log) = logging_cc(p, "names");
        for cmd in ["build", "run"] {
            let mut env = env.to_vec();
            env.push(("CC", &cc));
            let out = zex(p, &[cmd], &env);
            let err = String::from_utf8_lossy(&out.stderr);
            let no = out.status.code() == Some(2) && err.contains(&format!("error[{code}]"));
            let linked = logged_runs(&log).iter().flatten().any(|a| a == "-o");
            if !no || linked {
                bad.push(format!(
                    "{what}, zex {cmd} (want {code}): {:?}\n{err}",
                    out.status
                ));
            }
        }
    };
    let mut n = 0;
    let mut next = || {
        n += 1;
        d.join(n.to_string())
    };
    for (name, toml, link) in [
        ("d_classic", "E1102", "E1102"),
        ("d_new", "E1102", "E1102"),
        ("azy_framework", "E1102", "E1102"),
        ("oad_hidden", "E1102", "E1102"),
        ("to_library", "E1102", "E1102"),
        ("ibrary-path", "E1102", "E1102"),
        ("-lm", "E1003", "E0744"),
        ("@rpath", "E1003", "E0744"),
        (":libm.a", "E1003", "E0744"),
        ("a,b", "E1003", "E0744"),
        ("../m", "E1003", "E0744"),
        ("", "E1003", "E0744"),
    ] {
        let p = next();
        package(&p, &format!("libs = [\"{name}\"]"), MAIN);
        check(&p, &format!("libs = [\"{name}\"]"), &[], toml);
        let p = next();
        package(
            &p,
            "",
            &format!("@link(\"{name}\")\nextern \"C\" {{}}\n{MAIN}"),
        );
        check(&p, &format!("@link(\"{name}\")"), &[], link);
        // In another module of the package.
        let p = next();
        package(&p, "", &format!("import app.sub\n{MAIN}"));
        std::fs::write(
            p.join("src/sub.zex"),
            format!("@link(\"{name}\")\nextern \"C\" {{}}\n"),
        )
        .unwrap();
        check(&p, &format!("sub.zex, @link(\"{name}\")"), &[], link);
    }
    for dirs in ["lib", "./lib", "@rpath", "-L/x", "/x:", ":/x", "/x:lib"] {
        let p = next();
        package(&p, "", MAIN);
        check(
            &p,
            &format!("ZEX_LIB_DIRS={dirs}"),
            &[("ZEX_LIB_DIRS", dirs)],
            "E1102",
        );
    }
    let (a, b) = (next(), next());
    package(
        &a,
        "",
        "import classic\n\nfc main() {\n    print(classic.seven())\n}\n",
    );
    package(&b, "libs = [\"d_classic\"]", MAIN);
    let name_b = |t: String| t.replace("\"own\"", "\"classic\"");
    let toml = std::fs::read_to_string(b.join("zex.toml")).map(name_b);
    std::fs::write(b.join("zex.toml"), toml.unwrap()).unwrap();
    std::fs::write(b.join("src/lib.zex"), "pub fc seven(): int { 7 }\n").unwrap();
    let toml = std::fs::read_to_string(a.join("zex.toml")).unwrap();
    let there = b.file_name().unwrap().to_string_lossy();
    let dep = format!("\n[dependencies]\nclassic = {{ path = \"../{there}\" }}\n");
    std::fs::write(a.join("zex.toml"), toml + &dep).unwrap();
    check(&a, "a dependency with libs = [\"d_classic\"]", &[], "E1102");
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// On Linux only, E1102 suggests the system package for a library that zex
/// knows, and makes no guess for any other. The fake C compiler here doesn't
/// find SQLite even if the machine has it.
#[cfg(unix)]
#[test]
fn a_library_that_is_a_package_says_which() {
    use std::os::unix::fs::PermissionsExt;
    if !cfg!(target_os = "linux") {
        return; // macOS has it in its SDK, where the C compiler is not asked
    }
    let main = "fc main() { print(1) }\n";
    let d = dir("package-of-library");
    let real = std::env::var("CC").unwrap_or_else(|_| "cc".into());
    let cc = d.join("cc-without.sh");
    let text = format!(
        "#!/bin/sh\nfor a; do case \"$a\" in -print-file-name=libsqlite3.*) echo none; exit 0;; esac; done\n\
         exec '{real}' \"$@\"\n"
    );
    std::fs::write(&cc, text).unwrap();
    std::fs::set_permissions(&cc, std::fs::Permissions::from_mode(0o755)).unwrap();
    let cc = cc.display().to_string();
    for (lib, named) in [("sqlite3", true), ("d_classic", false)] {
        let p = d.join(lib);
        package(&p, &format!("libs = [\"{lib}\"]"), main);
        let out = zex(&p, &["build"], &[("CC", &cc)]);
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{err}");
        assert!(err.contains("error[E1102]"), "{err}");
        let install = "help: install the development package of SQLite (apt: \
                       `libsqlite3-dev`, dnf: `sqlite-devel`, pacman: `sqlite`); `ZEX_LIB_DIRS`";
        assert_eq!(err.contains(install), named, "{err}");
        assert_eq!(err.contains("install"), named, "{err}");
    }
}
