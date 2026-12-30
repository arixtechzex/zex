//! Native executables: `zex build`, plus the native side of `zex
//! run` and `zex test`.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use zex_check::{Mode, Program};
use zex_own::OwnFacts;
use zex_syntax::build::BuildCfg;
use zex_syntax::manifest::Manifest;
use zex_syntax::span::{FileId, Span};
use zex_zir::ir::Module;
use zex_zir::Failed;

use zex_build::time;

use crate::cache::{self, Built};
use crate::words::Words;
use crate::{compile, report_build, system, target_dir, Target};

/// Lowers a program to verified ZIR. On `Err` the diagnostics have already been
/// printed, along with the ZIR if the verifier rejected it and `show` is set.
pub fn lower(p: &Program, f: &OwnFacts, show: bool) -> Result<Module, u8> {
    let m = time::phase("lower to ZIR, with its borrow check", || {
        zex_zir::lower(p, f)
    });
    let m = m.map_err(|e| failed(p, "", e))?;
    time::phase("verify ZIR", || verify(p, &m, show))?;
    Ok(m)
}

fn verify(p: &Program, m: &Module, show: bool) -> Result<(), u8> {
    zex_zir::verify(p, m).map_err(|e| {
        if show {
            print!("{}", zex_zir::print(m, true));
        }
        failed(p, "ZIR verify: ", e)
    })
}

fn refused(p: &Program, ds: Vec<zex_syntax::Diagnostic>) {
    let mut all = zex_syntax::Diags::default();
    ds.into_iter().for_each(|d| all.push(d));
    crate::said::show(&p.sm, &all);
    crate::said::count(&all);
}

/// Reports why no code was generated.
fn failed(p: &Program, what: &str, e: Failed) -> u8 {
    match e {
        Failed::Bugs(errs) => {
            for e in &errs {
                crate::said::error(None, &format!("{what}{e}"), None);
            }
        }
        Failed::TooMuch(d) => refused(p, vec![*d]),
        Failed::Refused(ds) => refused(p, ds),
    }
    2
}

/// Builds one program of the target under the given name, or reuses an up-to-date
/// build. With a `pgo` command it always rebuilds, using the profile collected
/// while that command runs.
pub fn build(
    target: &Target,
    main: &(String, PathBuf),
    mode: Mode,
    cfg: BuildCfg,
    machine: Option<String>,
    pgo: Option<&Words>,
) -> Result<Built, u8> {
    build_with(target, main, mode, cfg, machine, pgo, &[])
}

/// Same, with extra C compiler flags for both compiling and linking.
pub fn build_with(
    target: &Target,
    (name, main): &(String, PathBuf),
    mode: Mode,
    cfg: BuildCfg,
    machine: Option<String>,
    pgo: Option<&Words>,
    more: &[&str],
) -> Result<Built, u8> {
    if let Some(said) = weakening_c_flags() {
        crate::said::error(Some("E0805"), &said, None);
        return Err(2);
    }
    let lib_dirs = zex_build::libs::dirs().map_err(|e| no_lib(&e, None))?;
    let mut opts = zex_build::Options {
        release: cfg.release,
        target: machine,
        target_dir: target_dir(&target.path),
        cache_dir: PathBuf::new(),
        moved: None,
        home: zex_pkg::Options::from_env().home,
        name: name.clone(),
        which: which(main, &target_dir(&target.path)),
        cflags: env_words("ZEX_CFLAGS"),
        libs: Vec::new(),
        c_code: Vec::new(),
        ui: None,
        runtime: Default::default(),
    };
    opts.cflags.extend(more.iter().map(|f| f.to_string()));
    let mut read = Vec::new();
    let mut what = format!("{mode:?} {cfg:?} {lib_dirs:?} {}", main.display());
    if let Some(p) = &target.package {
        read.push(p.dir.join("zex.toml"));
        if mode == Mode::Test {
            // Any file can contain tests, so adding one must invalidate the cache.
            for f in p.test_files() {
                what.push_str(&format!("\n{}", f.display()));
            }
        } else if p.manifest.abort {
            // Not in test mode, where a panic only fails the current test.
            opts.cflags.push("-DZX_ABORT".into());
        }
        opts.runtime = p.manifest.runtime.clone();
        // Pages get embedded in programs that use `std.ui.webview`. Read them for every
        // program in the package so that the cache notices any change.
        if let Some(ui) = &p.manifest.ui {
            let texts = |v: &[(String, Span)]| v.iter().map(|x| x.0.clone()).collect::<Vec<_>>();
            let app = zex_build::ui::read(
                &p.dir,
                &ui.dir.0,
                &texts(&ui.open),
                &texts(&ui.connect),
                &texts(&ui.img),
            );
            what.push('\n');
            match &app {
                Ok(a) => what.push_str(&zex_build::ui::key(a)),
                Err(e) => what.push_str(&format!("ui: {e:?}")),
            }
            opts.ui = Some(app);
        }
        for (dir, m) in packages(target) {
            let full = |v: &[(String, Span)]| v.iter().map(|x| dir.join(&x.0)).collect::<Vec<_>>();
            opts.c_code.push(zex_build::CCode {
                sources: full(&m.c_sources),
                include: full(&m.c_include),
            });
        }
    }
    if let Some(n) = &target.needs {
        read.extend(n.files.iter().cloned());
    }
    // Pick the build directory before reading anything from it: `target/` if nobody
    // else can modify it, otherwise `ZEX_HOME/cache`. If it doesn't exist yet, it's
    // created only once there is something to build.
    zex_build::place(&mut opts).map_err(|e| {
        report_build(&e);
        2
    })?;
    // If the build doesn't produce a program, delete the temporary cache.
    let temp = opts.moved.as_ref().filter(|m| m.temp);
    let mut gone = Gone(temp.map(|_| opts.cache_dir.clone()));
    // The `--pgo` command might run something in `target/` that zex didn't put there,
    // so refuse before building anything.
    if let Some(e) = pgo.and_then(|_| zex_build::pgo_refused(&opts)) {
        report_build(&e);
        return Err(2);
    }
    let mut reuse = true;
    if std::fs::symlink_metadata(&opts.cache_dir).is_ok() {
        reuse = zex_build::own_target(&opts).map_err(|e| {
            report_build(&e);
            2
        })?;
    }
    no_links(&opts)?;
    let built = build_in(target, main, mode, cfg, pgo, opts, (read, what, reuse))?;
    gone.0 = None;
    Ok(built)
}

/// Deletes a directory on drop, unless it's been taken out.
struct Gone(Option<PathBuf>);

impl Drop for Gone {
    fn drop(&mut self) {
        if let Some(d) = &self.0 {
            let _ = std::fs::remove_dir_all(d);
        }
    }
}

/// The rest of [`build_with`], once the cache location is known.
#[allow(clippy::too_many_arguments)]
fn build_in(
    target: &Target,
    main: &Path,
    mode: Mode,
    cfg: BuildCfg,
    pgo: Option<&Words>,
    mut opts: zex_build::Options,
    (read, what, reuse): (Vec<PathBuf>, String, bool),
) -> Result<Built, u8> {
    let at = std::time::Instant::now();
    let key = match pgo {
        None => cache::key(&opts, &what, &read),
        Some(_) => None,
    };
    // With an internal test switch on, neither read from the cache nor write to it.
    #[cfg(feature = "internal-switches")]
    let key = key.filter(|_| !zex_zir::switch_set());
    let found = key
        .as_deref()
        .filter(|_| reuse)
        .and_then(|k| cache::load(&opts, k));
    time::say("build cache: key and look", at);
    if let Some(b) = found {
        time::say("total, from the cache", time::start());
        eprint!("{}", b.said);
        return Ok(b);
    }
    let (p, f, said) = compile(target, main, mode, cfg)?;
    if mode == Mode::Test && p.tests.is_empty() {
        return Ok(Built {
            exe: opts.in_place(),
            id: String::new(),
            said,
            tests: Vec::new(),
        });
    }
    let mut m = lower(&p, &f, false)?;
    if opts.release {
        let r = time::phase("release passes of ZIR", || zex_zir::release(&p, &mut m));
        r.map_err(|e| failed(&p, "", e))?;
        verify(&p, &m, false)?;
    }
    let libs = packages(target).into_iter().flat_map(|p| &p.1.libs);
    let names: Vec<String> = m.links.iter().chain(libs).cloned().collect();
    if !names.is_empty() {
        let machine = opts.target.as_deref();
        // If there's no C compiler, let the build report it.
        if let Ok(cc) = zex_build::target::cc_for(machine, opts.release) {
            opts.libs =
                zex_build::libs::find(&names, &cc, machine).map_err(|e| no_lib(&e, machine))?;
        }
    }
    let done = match pgo {
        Some(w) => zex_build::measured::build(&m, &opts, || w.run())
            .map(|()| (opts.in_place(), String::new(), Vec::new(), None)),
        None => zex_build::build(&m, &opts).map(|l| (opts.built(), l.id, l.read, l.heard)),
    };
    let (exe, id, c_files, heard) = done.map_err(|e| {
        if let zex_build::Error::TooMuch(t) = &e {
            return failed(&p, "", Failed::TooMuch(Box::new(t.diagnostic())));
        }
        report_build(&e);
        2
    })?;
    let tests = p.tests.iter().zip(&m.tests);
    let built = Built {
        exe,
        id,
        said,
        tests: tests
            .map(|(i, t)| cache::Test {
                file: p.modules[i.module].path.clone(),
                module: t.module.clone(),
                name: t.name.clone(),
                loc: t.loc.clone(),
            })
            .collect(),
    };
    // We can't trust an object later without knowing which headers went into it.
    if let (Some(k), Some(heard)) = (key, heard) {
        // Module index == file index.
        let own = p.modules.iter().enumerate().filter(|(_, m)| !m.is_lib);
        let mut files: Vec<(&Path, &[u8])> = own
            .map(|(i, m)| {
                let text = &p.sm.file(FileId(i as u32)).text;
                (m.path.as_path(), text.as_bytes())
            })
            .collect();
        files.extend(c_files.iter().map(|f| (f.0.as_path(), &f.1[..])));
        time::phase("build cache: save", || {
            cache::save(&opts, &k, &files, &heard, &built)
        });
    }
    time::say("total", time::start());
    Ok(built)
}

/// Reports a missing library or a bad `ZEX_LIB_DIRS`.
fn no_lib(e: &str, target: Option<&str>) -> u8 {
    let help = "`ZEX_LIB_DIRS` lists more directories to look in, absolute and split as `PATH` \
                is (zex explain E1102)";
    let install = system::for_library(e).filter(|_| system::here(target));
    let help = system::with(install, Some(help));
    crate::said::error(Some("E1102"), e, help.as_deref());
    2
}

/// Keeps user-supplied C flags from disabling something the runtime or the
/// generated code relies on, such as a `ZX_*` macro (`ZX_ONE_THREAD`) or stack
/// probes (E0805). `ZEX_CFLAGS` is limited to a short allowlist, and `CC` must be a
/// single program with no arguments. This runs before the cache lookup so that no
/// build slips past it. There's no variable for linker flags: `ZEX_LDFLAGS`, which
/// older versions had, is an error rather than silently ignored. Which compiler
/// `CC` points to is the user's call; we trust it like any toolchain.
fn weakening_c_flags() -> Option<String> {
    let cc = std::env::var("CC").unwrap_or_default();
    if cc.chars().any(char::is_whitespace) {
        return Some(format!(
            "`CC` is `{cc}`: it names one program, with no arguments (zex explain E0805)"
        ));
    }
    if std::env::var_os("ZEX_LDFLAGS").is_some_and(|v| !v.is_empty()) {
        return Some(
            "`ZEX_LDFLAGS` is not read any more: name the library in `[link] libs` of \
             `zex.toml`, and its directory in `ZEX_LIB_DIRS` (zex explain E0805)"
                .into(),
        );
    }
    let bad = env_words("ZEX_CFLAGS").into_iter().find(|w| !allowed(w))?;
    let why = if bad == "-flto" || bad.starts_with("-flto=") {
        "link-time optimisation is refused until zex can check that a program built with it \
         still probes its stack"
    } else if bad.starts_with("-l") || bad.starts_with("-L") {
        "name the library in `[link] libs` of `zex.toml`, and its directory in `ZEX_LIB_DIRS`"
    } else {
        "this flag is not allowed yet; tell the project if you need it"
    };
    Some(format!(
        "`ZEX_CFLAGS` has `{bad}`: {why} (zex explain E0805)"
    ))
}

/// Whether `w` is allowed in `ZEX_CFLAGS` (spec §39.2). Options are matched in full,
/// never by prefix: an option we don't know might take the next word as its value, and
/// that word would be one of zex's own flags (`-gen-cdb-fragment-path` does this). Only
/// flags that leave the meaning of the C alone are allowed. That rules out `-D`, `-U`,
/// `-I`, `-Ofast`, `-ffast-math`, `-mllvm`, `-mstack-probe-size=`, and any sanitizer
/// except `address`, `undefined`, `leak` and `thread`. Linker flags (`-L`, `-l`,
/// `-Wl,`) are out too, and so is `-flto`: we check stack probes in the output of `-S`,
/// which under LTO is bitcode rather than the code that ends up in the program.
fn allowed(w: &str) -> bool {
    const EXACT: &[&str] = &[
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
        "-fno-omit-frame-pointer",
        "-fPIC",
        "-fPIE",
        "-pie",
    ];
    // The others take away the stack or its probes (`safe-stack`,
    // `shadow-call-stack`), or change the calling sequence (`cfi`).
    const SANITIZERS: &[&str] = &["address", "undefined", "leak", "thread"];
    let sanitize = w
        .strip_prefix("-fsanitize=")
        .is_some_and(|v| v.split(',').all(|s| SANITIZERS.contains(&s)));
    let cpu = ["-march=", "-mcpu=", "-mtune="]
        .iter()
        .any(|p| w.strip_prefix(p).is_some_and(is_name));
    // Warnings: lowercase letters, digits, `=`, `+`, `-`. No commas, which excludes
    // `-Wl,`, `-Wa,` and `-Wp,`; their comma-less forms aren't warnings and are excluded
    // too. `-Wframe-larger-than=` is out because the stack probe check uses large
    // frames. That check also catches names the C compiler doesn't know (`Error::Flag`).
    let warning = w.strip_prefix("-W").is_some_and(|v| {
        let name = v.split('=').find(|p| *p != "error").unwrap_or_default();
        !v.is_empty()
            && !["l", "a", "p", "frame-larger-than"].contains(&name)
            && v.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"=+-".contains(&b))
    });
    EXACT.contains(&w) || sanitize || cpu || warning
}

/// `[A-Za-z0-9_+.-]+`: the value of `-march=`, `-mcpu=` or `-mtune=`.
fn is_name(v: &str) -> bool {
    !v.is_empty()
        && v.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+.-".contains(&b))
}

/// Identifies a program among everything that can be built in `target`. Stays the
/// same if the project is copied elsewhere.
fn which(main: &Path, target: &Path) -> String {
    let full = |p: &Path| p.canonicalize().or_else(|_| std::path::absolute(p));
    let main = full(main).unwrap_or_else(|_| main.into());
    let top = std::path::absolute(target).ok();
    let top = top.and_then(|t| full(t.parent()?).ok());
    let inside = top.and_then(|t| main.strip_prefix(t).ok().map(Path::to_path_buf));
    inside.unwrap_or(main).to_string_lossy().into_owned()
}

/// Someone else's project can ship a `target/` full of symlinks to the user's own
/// files, and we'd write through them. A link at `target` itself is fine, people do
/// that to keep it on another disk; [`zex_build::own_target`] accepts it if the
/// stamp inside belongs to the user.
fn no_links(o: &zex_build::Options) -> Result<(), u8> {
    if std::env::var_os("ZEX_TARGET_DIR").is_some_and(|d| !d.is_empty()) {
        return Ok(());
    }
    let t = &o.cache_dir;
    let gen = o.gen_dir();
    let up = gen.ancestors().take_while(|d| d != t);
    let files = std::fs::read_dir(&gen).into_iter().flatten().flatten();
    let objects = gen.parent().map(|g| g.with_file_name("gen.o"));
    let all = up.map(Path::to_path_buf).chain(objects);
    let all = all.chain([o.pgo_dir(), o.lock()]);
    let bad = all.chain(files.map(|f| f.path()).chain([t.join("CACHEDIR.TAG")]));
    let Some(p) = bad.into_iter().find(|p| p.is_symlink()) else {
        return Ok(());
    };
    let note = format!(
        "`{}` is a link that zex did not make",
        crate::said::name(&p)
    );
    let help = "remove it; `ZEX_TARGET_DIR` gives another place for what is built";
    crate::said::error(None, &note, Some(help));
    Err(2)
}

/// Directory and manifest of every package in the build.
pub fn packages(t: &Target) -> Vec<(&Path, &Manifest)> {
    let own = t.package.iter().map(|p| (&*p.dir, &p.manifest));
    let more = t.needs.iter().flat_map(|n| n.graph.packages.iter().skip(1));
    own.chain(more.map(|n| (&*n.dir, &n.manifest))).collect()
}

/// Splits an environment variable holding C compiler flags into words.
fn env_words(name: &str) -> Vec<String> {
    let v = std::env::var(name).unwrap_or_default();
    v.split_whitespace().map(String::from).collect()
}

/// `zex run`: builds the program, then execs it.
pub fn run(target: &Target, main: &(String, PathBuf), cfg: BuildCfg, args: &[String]) -> u8 {
    let exe = match build(target, main, Mode::Run, cfg, None, None) {
        Ok(b) => b.exe,
        Err(code) => return code,
    };
    // Run from the cache, never from a `target/` that others can
    // modify. With a temporary cache, run it as a child process so we
    // can clean up afterwards.
    let start = |p: &Path| {
        let mut cmd = Command::new(p);
        cmd.args(args);
        cmd
    };
    #[cfg(unix)]
    let failed: std::io::Result<std::process::ExitStatus> = if exe.is_temp() {
        exe.with(|p| start(p).spawn()).and_then(|mut c| c.wait())
    } else {
        exe.with(|p| {
            use std::os::unix::process::CommandExt;
            Err(start(p).exec())
        })
    };
    #[cfg(not(unix))]
    let failed = exe.with(|p| start(p).spawn()).and_then(|mut c| c.wait());
    // If a signal killed the program and may have left a core dump, the dump is
    // useless without the executable. Keep the temporary directory and tell the user.
    match (exe.temp_dir(), failed.as_ref().ok().and_then(core_signal)) {
        (Some(dir), Some(n)) => {
            exe.keep();
            eprintln!(
                "note: the program ended by signal {n}, which can leave a core; the program \
                 it is of is `{}`, and zex does not remove the temporary directory `{}`: \
                 remove it yourself once it is not needed",
                crate::said::name(&exe.path),
                crate::said::name(dir)
            );
        }
        _ => exe.done(),
    }
    match failed {
        Ok(s) => match s.code() {
            Some(c) => u8::try_from(c).unwrap_or(1),
            None => ended_by_signal(&s),
        },
        Err(e) => {
            eprintln!("error: cannot run `{}`: {e}", crate::said::name(&exe.path));
            2
        }
    }
}

/// Returns the signal that killed the program if its default action dumps
/// core: `SIGQUIT`, `SIGILL`, `SIGTRAP`, `SIGABRT`, `SIGBUS`, `SIGFPE`,
/// `SIGSEGV` or `SIGSYS`.
fn core_signal(s: &std::process::ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        const CORE: [i32; 8] = [
            libc_sig::QUIT,
            libc_sig::ILL,
            libc_sig::TRAP,
            libc_sig::ABRT,
            libc_sig::BUS,
            libc_sig::FPE,
            libc_sig::SEGV,
            libc_sig::SYS,
        ];
        s.signal().filter(|n| CORE.contains(n))
    }
    #[cfg(not(unix))]
    {
        let _ = s;
        None
    }
}

/// Core-dumping signal numbers for this OS; we don't depend on `libc`.
#[cfg(unix)]
mod libc_sig {
    pub const QUIT: i32 = 3;
    pub const ILL: i32 = 4;
    pub const TRAP: i32 = 5;
    pub const ABRT: i32 = 6;
    pub const FPE: i32 = 8;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    pub const BUS: i32 = 10;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    pub const BUS: i32 = 7;
    pub const SEGV: i32 = 11;
    #[cfg(any(target_os = "macos", target_os = "freebsd"))]
    pub const SYS: i32 = 12;
    #[cfg(not(any(target_os = "macos", target_os = "freebsd")))]
    pub const SYS: i32 = 31;
}

/// Exit status of `zex run` when it had to wait for the program (temporary
/// cache) and a signal killed it. We die by the same signal, so the parent
/// sees what it would have seen after an exec, and never 101, which means a
/// panic. std has no safe `raise`, so [`end_by_signal`] has the system's
/// `kill` signal this process.
fn ended_by_signal(s: &std::process::ExitStatus) -> u8 {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        match s.signal() {
            Some(n) => end_by_signal(n, &KILLS, std::process::id()),
            None => 1,
        }
    }
    #[cfg(not(unix))]
    {
        let _ = s;
        1
    }
}

/// Where `kill` may be. Only these absolute paths are tried; `PATH` is
/// never searched for it.
#[cfg(unix)]
const KILLS: [&str; 2] = ["/bin/kill", "/usr/bin/kill"];

/// Sends signal `n` to `pid` (this process) using the first of `kills`
/// that exists. The signal must have its default action here; std
/// installs handlers for `SIGSEGV` and `SIGBUS` but they restore the
/// default after the first hit, hence up to three tries. If there is no
/// `kill`, or we survive it (std ignores `SIGPIPE`), returns 128 + `n`
/// like a shell would.
#[cfg(unix)]
fn end_by_signal(n: i32, kills: &[&str], pid: u32) -> u8 {
    let there =
        |k: &&str| Path::new(k).is_absolute() && std::fs::metadata(k).is_ok_and(|m| m.is_file());
    if let Some(kill) = kills.iter().copied().find(there) {
        for _ in 0..3 {
            let _ = kill_command(kill, n, pid).status();
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    }
    u8::try_from(128 + n).unwrap_or(1)
}

/// The `kill` command (absolute path) that sends signal `n` to `pid`. Its
/// environment is only a fixed `PATH` and `LC_ALL=C`, and all three standard
/// streams are `/dev/null`.
#[cfg(unix)]
fn kill_command(kill: &str, n: i32, pid: u32) -> Command {
    use std::process::Stdio;
    let mut c = Command::new(kill);
    c.env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("LC_ALL", "C")
        .arg(format!("-{n}"))
        .arg(pid.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

/// Deletes a program's temporary cache on drop.
struct Done<'a>(&'a zex_build::Exe);

impl Drop for Done<'_> {
    fn drop(&mut self) {
        self.0.done();
    }
}

/// `zex test`: builds one executable with every test in it and runs those that `wanted`
/// selects. If a test takes the whole process down (stack overflow, or a panic that
/// would unwind through C) it counts as failed, and a new process runs the rest.
pub fn test(target: &Target, cfg: BuildCfg, wanted: impl Fn(&Path, &str) -> bool) -> u8 {
    let (mut passed, mut failed, mut skipped) = (0, 0, 0);
    // Set if the process died while no test was running.
    let mut broke = false;
    let main = (format!("{}.test", target.name()), target.path.clone());
    let built = match build(target, &main, Mode::Test, cfg, None, None) {
        Ok(b) => b,
        Err(code) => return code,
    };
    let (exe, tests) = (&built.exe, &built.tests);
    let _gone = Done(exe);
    let which: Vec<usize> = (0..tests.len())
        .filter(|&i| wanted(&tests[i].file, &tests[i].name))
        .collect();
    if !which.is_empty() {
        // Unguessable name, new for every run, so it can't be an existing
        // file or symlink.
        let log = zex_build::test_log(&exe.path);
        let mut left = &which[..];
        while !left.is_empty() {
            let _ = std::fs::remove_file(&log);
            let made = zex_pkg::trust::create_new(&log, 0o600).map(drop);
            let ended = made.and_then(|()| {
                exe.with(|p| {
                    let mut cmd = Command::new(p);
                    cmd.arg(&log).args(left.iter().map(usize::to_string));
                    cmd.spawn()
                })
                // zex's own test suite puts resource limits on everything it runs. This process is
                // our child, so we enforce them.
                .and_then(|mut c| match zex_guard::Limits::from_env() {
                    Some(l) => zex_guard::wait(&mut c, l).map(|x| x.0),
                    None => c.wait(),
                })
            });
            let ended = match ended {
                Ok(s) => s,
                Err(e) => {
                    eprintln!("error: cannot run `{}`: {e}", crate::said::name(&exe.path));
                    return 2;
                }
            };
            let said = std::fs::read(&log).unwrap_or_default();
            let said = String::from_utf8_lossy(&said);
            let _ = std::fs::remove_file(&log);
            let mut lines = said.split_inclusive('\n');
            let mut done = 0;
            let mut stopped = None;
            while let Some(l) = lines.next() {
                match l.trim_end() {
                    "test" => stopped = Some((String::new(), String::new())),
                    "ok" => passed += 1,
                    "fail" => failed += 1,
                    "skip" => skipped += 1,
                    l => {
                        let at = l.strip_prefix("stop ").unwrap_or_default();
                        stopped = Some((at.to_string(), lines.by_ref().collect()));
                        break;
                    }
                }
                if l != "test\n" {
                    done += 1;
                    stopped = None;
                }
            }
            if let (Some((mut at, mut why)), Some(&i)) = (stopped, left.get(done)) {
                let t = &tests[i];
                if at.is_empty() {
                    at.clone_from(&t.loc);
                    why = format!("the test ended the program ({ended})");
                }
                println!(
                    "FAIL  {} :: {}\n      {why}\n      at {at}",
                    t.module, t.name
                );
                failed += 1;
                done += 1;
            } else if done == 0 {
                // A `static` initializer panicked, and has already printed why.
                eprintln!("error: the tests did not start");
                return 1;
            } else if done < left.len() || !ended.success() {
                // Usually a thread that some test left running. It has printed the error, but we
                // can't tell which test started it.
                let t = &tests[left[done - 1]];
                let _ = std::io::stdout().flush();
                eprintln!(
                    "error: the program ended after `{} :: {}`, while no test ran ({ended})",
                    t.module, t.name
                );
                broke = true;
            }
            let _ = std::io::stdout().flush();
            left = &left[done..];
        }
    }
    println!("{passed} passed, {failed} failed, {skipped} skipped");
    u8::from(failed > 0 || broke)
}

#[cfg(test)]
mod flags {
    use super::allowed;

    /// Options match in full; a word that merely starts like an allowed one
    /// is rejected (E0805).
    #[test]
    fn allowed_flags() {
        for w in [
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
            "-ggdb3",
            "-gdwarf-2",
            "-gdwarf-5",
            "-gline-tables-only",
            "-gz",
            "-fsanitize=address",
            "-fsanitize=undefined",
            "-fsanitize=leak",
            "-fsanitize=thread",
            "-fsanitize=address,undefined",
            "-march=native",
            "-march=armv8.2-a+crypto",
            "-mcpu=apple-m1",
            "-mtune=generic",
            "-fno-omit-frame-pointer",
            "-fPIC",
            "-fPIE",
            "-pie",
            "-Wall",
            "-Wextra",
            "-Werror",
            "-Wno-unused",
            "-Werror=format",
            "-Wc++-compat",
        ] {
            assert!(allowed(w), "{w}");
        }
        for w in [
            "-fsanitize=safe-stack",
            "-fsanitize=undefined,shadow-call-stack",
            "-fsanitize=",
            "-fsanitize-recover=all",
            "-mstack-probe-size=1073741824",
            "-mno-red-zone",
            "-march",
            "-march=",
            "-march=a,b",
            "-mcpu=x/y",
            "-mtune=@t",
            "-Ofast",
            "-O",
            "-O4",
            "-DX",
            "-Ix",
            "-UX",
            "-mllvm",
            "-gen-cdb-fragment-path",
            "-gen-reproducer=always",
            "-gcc-toolchain=/x",
            "-gsplit-dwarf",
            "-gdwarf",
            "-gdwarf-6",
            "-g4",
            "-gz=zlib",
            "-gmodules",
            // Every `-flto` form (spec §39.2).
            "-flto",
            "-flto=thin",
            "-flto=full",
            "-flto=auto",
            "-flto=8",
            "-flto=",
            "-flto=thinish",
            "-flto-jobs=4",
            "-flto=4x",
            "-W",
            "-Wl,-rpath,/x",
            "-Wa,-q",
            "-Wp,-DX",
            "-WError",
            "-Wa b",
            // Not warnings: the pass-through options for other tools, minus the comma.
            "-Wl",
            "-Wa",
            "-Wp",
            "-Wl=x",
            "-Wframe-larger-than=1",
            "-Wframe-larger-than=1000000000",
            "-Werror=frame-larger-than=1",
            // Nothing for the linker.
            "-Lx",
            "-L/opt/x/lib",
            "-lm",
            "-ld_classic",
            "-lazy_framework",
            "-Wl,-rpath,@rpath",
        ] {
            assert!(!allowed(w), "{w}");
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// With no `kill` at any of the given paths, nothing is run and we get
    /// 128 + the signal.
    #[test]
    fn without_kill_a_signal_gives_128_and_its_number() {
        let none = ["/nonexistent/zex/kill", "relative/kill", "kill"];
        let at = std::time::Instant::now();
        assert_eq!(end_by_signal(6, &none, std::process::id()), 134);
        assert_eq!(end_by_signal(15, &[], std::process::id()), 143);
        assert!(at.elapsed() < std::time::Duration::from_millis(250));
    }

    /// `kill` receives the signal, the pid, a fixed `PATH` and `LC_ALL=C`, and
    /// nothing else from zex's environment. The `kill` used here records what it was
    /// given and sends nothing.
    #[test]
    fn kill_runs_with_a_filtered_environment() {
        let d = std::env::temp_dir().join(format!("zex-kill-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let (kill, out) = (d.join("kill"), d.join("out"));
        std::fs::write(
            &kill,
            format!(
                "#!/bin/sh\necho \"$*\" > '{0}'\nexec /usr/bin/env >> '{0}'\n",
                out.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&kill, std::fs::Permissions::from_mode(0o755)).unwrap();
        let c = kill_command(kill.to_str().unwrap(), 6, 4321);
        let set: Vec<_> = c
            .get_envs()
            .map(|(k, v)| (k.to_owned(), v.map(|v| v.to_owned())))
            .collect();
        assert_eq!(set.len(), 2, "{set:?}");
        let fake = kill.to_str().unwrap();
        assert_eq!(end_by_signal(6, &["/nonexistent/kill", fake], 4321), 134);
        let got = std::fs::read_to_string(&out).unwrap();
        let mut lines = got.lines();
        assert_eq!(lines.next(), Some("-6 4321"));
        // `sh` may add these itself; none come from zex.
        let of_sh = ["PATH", "LC_ALL", "PWD", "OLDPWD", "SHLVL", "_"];
        for l in lines {
            let name = l.split('=').next().unwrap_or_default();
            assert!(of_sh.contains(&name), "{l} in\n{got}");
        }
        assert!(
            got.contains("PATH=/usr/bin:/bin\n") && got.contains("LC_ALL=C\n"),
            "{got}"
        );
        assert!(
            std::env::var_os("HOME").is_none() || !got.contains("HOME="),
            "{got}"
        );
        let _ = std::fs::remove_dir_all(&d);
    }
}
