//! The `zex` command.

mod cache;
mod cmd_bindgen;
mod cmd_bundle;
mod cmd_fmt;
mod cmd_lsp;
mod cmd_pkg;
mod deps;
mod migrate;
mod native;
mod said;
mod system;
mod words;

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use zex_build::time;
use zex_check::{Failed, Mode, Package, Program, Sources};
use zex_syntax::build::BuildCfg;

const VERSION: &str = "0.1.0";

/// Appended to `zex --version` when the test-only switches are compiled in.
/// Never ship such a binary.
const SWITCHES: &str = match zex_zir::INTERNAL_SWITCHES || zex_check::INTERNAL_SWITCHES {
    true => " (internal-switches)",
    false => "",
};

const USAGE: &str = "usage:
  zex run   [--bin <name>] [file.zex | package dir] [-- args]
                                                 build a program and run it
  zex check [--strict] [file.zex | package dir]  check without running
  zex check --format json ...                    what is wrong, for programs
  zex test  [filter | file.zex]                  run test blocks
  zex run|test --interp ...                      the same without a C compiler,
                                                 for programs without `unsafe`; some `drop`s
                                                 run later than in a native program
  zex build [--release] [--target <name>] [--bin <name>] [path]
                                                 build executables in target/
  zex build --release --pgo \"<command>\" [--bin <name>] [path]
                                                 build for what the command does with
                                                 the program
  zex build --emit zir [--tests] [--lib] [path]  print the program's ZIR
  zex bundle [--target macos-arm64] [--bin <name>] [--no-dmg] [path]
                                                 an app of macOS, signed ad hoc, and a .dmg
  zex fmt   [--check] [file | dir]...            format source files
  zex fmt   --stdin                              format what comes in
  zex add   <address> [--tag <t> | --rev <r>] [--dev] [--features <a,b>] [--hash <h>]
            [--allow <name>]                     use a package from a repository
  zex add   --path <dir>                         use another package
  zex remove <name> [--allow <name>]             no longer use it
  zex update [name] [--allow <name>]             go to the newest tags
  zex vendor [--verify]                          copy every package to vendor/
  zex bindgen [--link <lib>] <file.h>            declarations for a C library
  zex lsp                                        the language server
  zex run|check|test|build --locked              only what zex.lock has, all of it used
  zex run|check|test|build --offline             without the network
  zex run|check|test|build --max-size <500mb>    how large a package may be (200mb)
  zex clean [package dir]                        remove target/
  zex doctor                                     show what this machine can build for
  zex new   <name> [--lib]                       create a minimal package
  zex fmt --migrate [--check] [--edits <file>] [path...]
                                                 move .zex, .zexs and .md files to
                                                 the decided spelling
  zex explain <code>                             explain an error code
  zex explain --markdown                         print docs/ERRORS.md from the code table
  zex --version";

/// Stack size of the thread that compiles and runs programs. Deeply nested source and
/// deep recursion both eat into it; the interpreter panics cleanly before it runs out.
const STACK_SIZE: usize = zex_syntax::limits::STACK;

const ERRORS_MD: &str = include_str!("../../../docs/ERRORS.md");

/// Counts every allocation against the `ZEX_MEM_MB` limit. Going over it is E0439
/// in the compiler and a panic in the interpreter.
#[global_allocator]
static MEMORY: zex_guard::mem::Counting = zex_guard::mem::Counting;

fn main() -> ExitCode {
    zex_build::time::start();
    let args = match text_args() {
        Ok(a) => a,
        Err(code) => return ExitCode::from(code),
    };
    let again = args.clone();
    match zex_guard::mem::ceiling_from_env() {
        Ok(mb) => zex_guard::mem::set_ceiling(mb),
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(2);
        }
    }
    let worker = std::thread::Builder::new()
        .stack_size(STACK_SIZE)
        .spawn(move || run_cli(&args));
    let code = match worker {
        Ok(h) => h.join().unwrap_or(101),
        Err(_) => run_cli(&again),
    };
    ExitCode::from(code)
}

/// Command-line arguments as strings. A non-UTF-8 argument, such as a path with
/// stray bytes, gets a proper error rather than a panic. To build a project at such
/// a path, run zex from inside it.
fn text_args() -> Result<Vec<String>, u8> {
    let mut out = Vec::new();
    for (i, a) in std::env::args_os().skip(1).enumerate() {
        match a.into_string() {
            Ok(s) => out.push(s),
            Err(a) => {
                let shown = said::name(std::path::Path::new(&a));
                eprintln!(
                    "error: argument {} (`{shown}`) is not UTF-8, and zex takes only text \
                     arguments; for a path with such bytes, run zex in that directory",
                    i + 1
                );
                return Err(2);
            }
        }
    }
    Ok(out)
}

fn usage_error(msg: &str) -> u8 {
    eprintln!("error: {msg}");
    eprintln!("{USAGE}");
    2
}

fn run_cli(args: &[String]) -> u8 {
    let Some(cmd) = args.first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    let mut rest = args[1..].to_vec();
    let pkgs = match cmd.as_str() {
        "check" | "run" | "test" | "build" | "bundle" => match deps::take_flags(&mut rest) {
            Ok(o) => o,
            Err(e) => return usage_error(e),
        },
        _ => zex_pkg::Options::from_env(),
    };
    if cmd == "check" {
        if let Err(e) = said::take_format(&mut rest) {
            return usage_error(e);
        }
    }
    let rest = &rest[..];
    match cmd.as_str() {
        "--version" | "-V" | "version" => {
            println!("zex {VERSION}{SWITCHES}");
            0
        }
        "--help" | "-h" | "help" => {
            println!("{USAGE}");
            0
        }
        "check" => {
            let (opts, paths): (Vec<_>, Vec<_>) = rest.iter().partition(|a| a.starts_with('-'));
            if let Some(o) = opts.iter().find(|o| **o != "--strict") {
                return usage_error(&format!("unknown option `{o}` of `zex check`"));
            }
            if paths.len() > 1 {
                return usage_error("`zex check` takes at most one path");
            }
            let target = target_path(paths.first().copied());
            let cfg = BuildCfg {
                strict: !opts.is_empty(),
                ..BuildCfg::default()
            };
            let t = open(&target, Mode::Check, &pkgs);
            match t.and_then(|mut t| {
                compile(&t, &target, Mode::Check, cfg)?;
                if cfg.strict {
                    deps::list_unsafe(&mut t);
                }
                Ok(())
            }) {
                Ok(()) => 0,
                Err(code) => code,
            }
        }
        "run" => {
            let (mut paths, prog_args) = split_args(rest);
            let bin = match take_bin(&mut paths) {
                Ok(x) => x,
                Err(code) => return code,
            };
            let interp = match take_interp("run", &mut paths) {
                Ok(x) => x,
                Err(code) => return code,
            };
            if paths.len() > 1 {
                return usage_error("`zex run` takes at most one path");
            }
            let cfg = BuildCfg {
                interp,
                ..BuildCfg::default()
            };
            let t = open(&target_path(paths.first()), Mode::Run, &pkgs);
            let (t, main) = match t.and_then(|t| t.one(bin.as_deref()).map(|p| (t, p))) {
                Ok(x) => x,
                Err(code) => return code,
            };
            if !interp {
                return native::run(&t, &main, cfg, &prog_args);
            }
            match compile(&t, &main.1, Mode::Run, cfg) {
                Ok((p, f, _)) => zex_interp::run_main(&p, &f, prog_args),
                Err(code) => code,
            }
        }
        "test" => test(rest, &pkgs),
        "build" => build(rest, &pkgs),
        "clean" => {
            if rest.len() > 1 {
                return usage_error("`zex clean` takes at most one package directory");
            }
            let dir = target_dir(&target_path(rest.first()));
            let home = zex_pkg::Options::from_env().home;
            let done = match zex_build::clean_project(&dir, &home) {
                Ok(d) => d,
                Err(e) => {
                    report_build(&e);
                    return 2;
                }
            };
            let part = |d: &Path| {
                format!(
                    "removed what zex made in {0}; the rest of {0} stays: zex did not make it",
                    said::name(d)
                )
            };
            match &done.target {
                Ok(zex_build::Cleaned::Whole) => println!("removed {}", said::name(&dir)),
                Ok(zex_build::Cleaned::Part) => println!("{}", part(&dir)),
                Ok(zex_build::Cleaned::Nothing) if done.cache.is_none() => {
                    println!("nothing to remove")
                }
                Ok(zex_build::Cleaned::Nothing) => {}
                Err(why) => println!("zex removes nothing in {}: {why}", said::name(&dir)),
            }
            match &done.cache {
                Some((d, zex_build::Cleaned::Part)) => println!("{}", part(d)),
                Some((d, _)) => println!("removed {}", said::name(d)),
                None => {}
            }
            0
        }
        "doctor" => {
            if !rest.is_empty() {
                return usage_error("`zex doctor` takes no arguments");
            }
            doctor()
        }
        "fmt" if rest.iter().any(|a| a == "--migrate") => migrate::run(rest, usage_error),
        "fmt" => cmd_fmt::run(rest),
        "add" | "remove" | "update" | "vendor" => cmd_pkg::run(cmd, rest),
        "bindgen" => cmd_bindgen::run(rest),
        "bundle" => cmd_bundle::run(rest, &pkgs),
        "lsp" => cmd_lsp::run(rest),
        "new" => {
            let (opts, names): (Vec<_>, Vec<_>) = rest.iter().partition(|a| a.starts_with('-'));
            if let Some(o) = opts.iter().find(|o| **o != "--lib") {
                return usage_error(&format!("unknown option `{o}` of `zex new`"));
            }
            match names[..] {
                [name] => new_package(name, !opts.is_empty()),
                _ => usage_error("`zex new` takes one package name"),
            }
        }
        "explain" => {
            if rest.len() != 1 {
                return usage_error("`zex explain` takes one error code");
            }
            if rest[0] == "--markdown" {
                print!("{}", zex_syntax::codes::errors_markdown());
                return 0;
            }
            explain(&rest[0])
        }
        _ => usage_error(&format!("unknown command `{cmd}`")),
    }
}

/// Strips `--interp`, the only option accepted here, from the arguments.
fn take_interp(cmd: &str, args: &mut Vec<String>) -> Result<bool, u8> {
    let n = args.len();
    args.retain(|a| a != "--interp");
    match args.iter().find(|a| a.starts_with('-')) {
        Some(o) => Err(usage_error(&format!("unknown option `{o}` of `zex {cmd}`"))),
        None => Ok(args.len() < n),
    }
}

/// Strips `--bin <name>` from the arguments.
fn take_bin(args: &mut Vec<String>) -> Result<Option<String>, u8> {
    let Some(i) = args.iter().position(|a| a == "--bin") else {
        return Ok(None);
    };
    args.remove(i);
    if i == args.len() {
        return Err(usage_error("`--bin` takes the name of a program"));
    }
    Ok(Some(args.remove(i)))
}

/// `zex test [filter | file | package]`
fn test(rest: &[String], pkgs: &zex_pkg::Options) -> u8 {
    let mut args = rest.to_vec();
    let interp = match take_interp("test", &mut args) {
        Ok(x) => x,
        Err(code) => return code,
    };
    if args.len() > 1 {
        return usage_error("`zex test` takes at most one filter or file");
    }
    let arg = args.first();
    let path = arg.map(PathBuf::from).filter(|p| p.exists());
    let filter = arg.filter(|_| path.is_none());
    let target = path.unwrap_or_else(|| PathBuf::from("."));
    let cfg = BuildCfg {
        interp,
        ..BuildCfg::default()
    };
    // For a single file, run its own tests but not those of its imports.
    let file = target.canonicalize().ok().filter(|t| t.is_file());
    let wanted = |path: &Path, name: &str| {
        file.as_ref()
            .is_none_or(|f| path.canonicalize().is_ok_and(|x| x == *f))
            && filter.is_none_or(|f| name.contains(f.as_str()))
    };
    let t = match open(&target, Mode::Test, pkgs) {
        Ok(t) => t,
        Err(code) => return code,
    };
    if !interp {
        return native::test(&t, cfg, wanted);
    }
    let (p, f, _) = match compile(&t, &target, Mode::Test, cfg) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let which: Vec<usize> = (0..p.tests.len())
        .filter(|&i| wanted(&p.modules[p.tests[i].module].path, &p.tests[i].name))
        .collect();
    zex_interp::run_tests(&p, &f, &which)
}

/// `zex build [--release] [path]` builds an executable. `--emit zir
/// [--tests]` prints the program's verified ZIR instead: `--tests` as built
/// for `zex test`, `--lib` with the bodies of the library functions it uses.
/// `--emit c` prints the generated C; a test uses it to check that the
/// output hasn't changed.
fn build(rest: &[String], pkgs: &zex_pkg::Options) -> u8 {
    let mut emit = None;
    let mut release = false;
    let mut lib = false;
    let mut pgo = None;
    let mut machine = None;
    let mut mode = Mode::Run;
    let mut paths = Vec::new();
    let mut rest = rest.to_vec();
    let bin = match take_bin(&mut rest) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--emit" => {
                i += 1;
                emit = rest.get(i).cloned();
                if emit.is_none() {
                    return usage_error("`--emit` takes a kind: zir, c");
                }
            }
            "--release" => release = true,
            "--target" => {
                i += 1;
                machine = rest.get(i).cloned();
                if machine.is_none() {
                    return usage_error("`--target` takes a name; see `zex doctor`");
                }
            }
            "--pgo" => {
                i += 1;
                let Some(text) = rest.get(i) else {
                    return usage_error("`--pgo` takes a command that uses the program");
                };
                pgo = match words::Words::of(text) {
                    Ok(w) => Some(w),
                    Err(e) => {
                        said::error(None, &e, Some(words::HELP));
                        return 2;
                    }
                };
            }
            "--tests" => mode = Mode::Test,
            "--lib" => lib = true,
            a if a.starts_with('-') => {
                return usage_error(&format!("unknown option `{a}` of `zex build`"))
            }
            a => paths.push(a.to_string()),
        }
        i += 1;
    }
    if paths.len() > 1 {
        return usage_error("`zex build` takes at most one path");
    }
    if let Some(k) = emit.as_deref().filter(|k| !matches!(*k, "zir" | "c")) {
        return usage_error(&format!("unknown `--emit` kind `{k}`"));
    }
    if mode == Mode::Test && emit.is_none() {
        return usage_error("`--tests` goes with `--emit zir`");
    }
    if lib && emit.is_none() {
        return usage_error("`--lib` goes with `--emit zir`");
    }
    if pgo.is_some() && (!release || emit.is_some()) {
        return usage_error("`--pgo` goes with `--release`, which builds a program");
    }
    if pgo.is_some()
        && machine
            .as_ref()
            .is_some_and(|m| *m != zex_build::target::host())
    {
        return usage_error("`--pgo` runs the program, so it has to be one for this machine");
    }
    let t = match open(&target_path(paths.first()), mode, pkgs) {
        Ok(t) => t,
        Err(code) => return code,
    };
    let (os, arch) = match machine.as_deref().and_then(zex_build::target::os_arch) {
        Some((o, a)) => (Some(o), Some(a)),
        None => (None, None),
    };
    let cfg = BuildCfg {
        release,
        os,
        arch,
        ..BuildCfg::default()
    };
    if emit.is_none() {
        return match build_all(&t, bin.as_deref(), cfg, machine.as_deref(), pgo.as_ref()) {
            Ok(()) => 0,
            Err(code) => code,
        };
    }
    let main = match mode {
        Mode::Test => Ok(t.path.clone()),
        _ => t.one(bin.as_deref()).map(|m| m.1),
    };
    let m = main
        .and_then(|main| compile(&t, &main, mode, cfg))
        .and_then(|(p, f, _)| native::lower(&p, &f, true));
    match m {
        Ok(m) => {
            if emit.as_deref() == Some("c") {
                return emit_c(&m, release);
            }
            print!("{}", zex_zir::print(&m, lib));
            0
        }
        Err(code) => code,
    }
}

fn emit_c(m: &zex_zir::Module, release: bool) -> u8 {
    let profile = if release {
        zex_cgen::Profile::Release
    } else {
        zex_cgen::Profile::Debug
    };
    match zex_cgen::generate(m, profile) {
        Ok(files) => {
            for (name, text) in files {
                print!("// file {name}\n{text}");
            }
            0
        }
        Err(zex_cgen::Failed::Unsupported(v)) => {
            report_build(&zex_build::Error::Unsupported(v));
            1
        }
        Err(zex_cgen::Failed::TooMuch(t)) => {
            report_build(&zex_build::Error::TooMuch(t));
            1
        }
    }
}

/// Builds every program in the target, or just `bin`. A library has no program,
/// so it's only checked.
fn build_all(
    t: &Target,
    bin: Option<&str>,
    cfg: BuildCfg,
    to: Option<&str>,
    pgo: Option<&words::Words>,
) -> Result<(), u8> {
    // `--pgo` runs one command, so it builds one program.
    let all = match bin {
        None if pgo.is_none() => t.programs(),
        _ => vec![t.one(bin)?],
    };
    if all.is_empty() {
        compile(t, &t.path, Mode::Check, cfg)?;
        eprintln!("checked the library; it has no program to build");
    }
    for main in &all {
        let b = native::build(t, main, Mode::Run, cfg, to.map(String::from), pgo)?;
        let put = b.exe.with(|_| Ok(()));
        // Delete a temporary cache, unless it holds the only copy of the program. In that
        // case keep it and say so.
        if b.exe.shown() != b.exe.path {
            b.exe.done();
        } else if let Some(dir) = b.exe.temp_dir().filter(|_| put.is_ok()) {
            b.exe.keep();
            eprintln!(
                "note: the program is only in the temporary directory `{}`, and zex does not \
                 remove that directory: remove it yourself once the program is not needed",
                said::name(dir)
            );
        }
        put.map_err(|e| {
            let note = format!("cannot write `{}`: {e}", said::name(&b.exe.path));
            said::error(None, &note, None);
            2
        })?;
        println!("{}", said::name(b.exe.shown()));
    }
    Ok(())
}

/// `zex doctor`. Exits with 1 if this machine can't build native programs.
fn doctor() -> u8 {
    let r = zex_build::doctor::report(&target_dir(Path::new(".")));
    let git = zex_pkg::git_version();
    for l in &r.lines {
        let mark = match (l.ok, l.slower) {
            (true, _) => "ok",
            _ if l.stopped => "stopped",
            (false, true) => "not used",
            (false, false) => "missing",
        };
        println!("{:<17} {mark:<8} {}", l.what, l.detail);
    }
    let mark = if git.is_some() { "ok" } else { "missing" };
    let detail = git.unwrap_or_else(|| "packages from git cannot be fetched".into());
    println!("{:<17} {mark:<8} {detail}", "git");
    if r.ok {
        return 0;
    }
    println!("\n`zex build`, `zex run` and `zex test` cannot work here until the first three lines are ok.");
    1
}

fn report_build(e: &zex_build::Error) {
    match e {
        zex_build::Error::Unsupported(v) => {
            for e in v {
                eprintln!("error: {e}");
            }
            eprintln!("error: the native backend cannot build this program yet");
        }
        // `native::build` reports this one at its source location.
        zex_build::Error::TooMuch(t) => eprintln!("error[E0439]: {}", t.what),
        zex_build::Error::Env(e) => {
            eprintln!("error: {e}");
            if e.starts_with(zex_build::target::NO_CC) {
                let how = if cfg!(target_os = "macos") {
                    "run `xcode-select --install`"
                } else {
                    "install the package `clang` or `gcc`"
                };
                eprintln!("  = help: {how}; `zex run --interp` needs no C compiler");
            }
        }
        zex_build::Error::NoProbes(e) => {
            eprintln!("error[E1101]: the C compiler cannot guard the stack: {e}");
            eprintln!(
                "  = help: use a gcc or clang that takes the flag, or set CC to one; \
                 `zex doctor` shows what was found"
            );
        }
        zex_build::Error::Flag { flag, why } => {
            let note = format!("`ZEX_CFLAGS` has `{flag}`: {why}");
            said::error(Some("E0805"), &note, None);
        }
        zex_build::Error::Ui { code, message } => eprintln!("error[{code}]: {message}"),
        zex_build::Error::Refused {
            code,
            message,
            help,
        } => said::error(Some(code), message, Some(help)),
        zex_build::Error::Stopped(s) => {
            eprint!("{}", zex_syntax::diag::plain(&s.output));
            said::error(Some("E1131"), &s.note(), Some(&s.help()));
        }
        zex_build::Error::UserC { file, output } => {
            eprint!("{}", zex_syntax::diag::plain(output));
            eprintln!(
                "error: the C compiler refused {}, which `zex.toml` names",
                said::name(file)
            );
        }
        zex_build::Error::Link { output } => {
            eprint!("{}", zex_syntax::diag::plain(output));
            eprintln!("error: the program cannot be linked: see above what is missing");
            eprintln!(
                "  = help: a function of an `extern` block comes from a C file that `zex.toml` \
                 names, or from a library named in `[link] libs` or with `@link(\"...\")`"
            );
        }
        zex_build::Error::Internal { file, output } => {
            eprint!("{}", zex_syntax::diag::plain(output));
            eprintln!(
                "internal error: the C compiler refused {}; this is a bug in zex",
                said::name(file)
            );
        }
    }
}

/// The file or package a command works on.
pub struct Target {
    pub path: PathBuf,
    pub package: Option<Package>,
    /// Resolved dependencies, if it has any.
    pub needs: Option<zex_pkg::Resolved>,
}

/// Opens a target. On `Err` the diagnostics have already been printed.
fn open(path: &Path, mode: Mode, pkgs: &zex_pkg::Options) -> Result<Target, u8> {
    match zex_check::open_package(path) {
        Ok(package) => Ok(Target {
            path: path.to_path_buf(),
            needs: match &package {
                Some(p) => deps::needs(path, p, mode, pkgs)?,
                None => None,
            },
            package,
        }),
        Err(Failed::Msg(m)) => {
            said::error(None, &m, None);
            Err(2)
        }
        Err(Failed::Said(sm, mut diags)) => {
            sort_diags(&mut diags);
            said::show(&sm, &diags);
            said::count(&diags);
            Err(2)
        }
    }
}

impl Target {
    /// Display name: the package name, or the file stem for a single file.
    pub fn name(&self) -> String {
        match &self.package {
            Some(p) if self.path.is_dir() => p.manifest.name.clone(),
            _ => {
                let stem = self.path.file_stem().unwrap_or_default();
                stem.to_string_lossy().into_owned()
            }
        }
    }

    /// Every program, as (name, entry file).
    fn programs(&self) -> Vec<(String, PathBuf)> {
        let all = self.package.as_ref().map(Package::programs);
        let all = all.unwrap_or_default();
        if self.path.is_dir() {
            return all;
        }
        // If the file is one of the package's programs, use the name it has there.
        let full = self.path.canonicalize().unwrap_or_default();
        let known = all.into_iter().find(|p| p.1 == full);
        let name = known.map_or_else(|| self.name(), |p| p.0);
        vec![(name, self.path.clone())]
    }

    /// Picks the program to use: the one named `bin`, else `src/main.zex`, else
    /// the only one there is.
    fn one(&self, bin: Option<&str>) -> Result<(String, PathBuf), u8> {
        let all = self.programs();
        let main = |p: &&(String, PathBuf)| match bin {
            Some(b) => p.0 == b,
            None => all.len() == 1 || p.1.ends_with("src/main.zex"),
        };
        if let Some(p) = all.iter().find(main) {
            return Ok(p.clone());
        }
        let names: Vec<String> = all
            .iter()
            .map(|p| format!("`{}`", said::name(Path::new(&p.0))))
            .collect();
        let names = names.join(", ");
        match bin {
            _ if all.is_empty() => {
                eprintln!("error: the package has no program: no src/main.zex and no src/bin/");
            }
            Some(b) => eprintln!("error: there is no program `{b}`; there are {names}"),
            None => eprintln!("error: choose a program with `--bin <name>`: {names}"),
        }
        Err(2)
    }
}

/// Build directory: a package's own `target/`, or `./target/` for a
/// single file. `ZEX_TARGET_DIR` overrides both (see
/// [`not_an_option`]).
fn target_dir(target: &Path) -> PathBuf {
    let t = match std::env::var_os("ZEX_TARGET_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ if target.is_dir() && target != Path::new(".") => target.join("target"),
        _ => PathBuf::from("target"),
    };
    not_an_option(t)
}

/// Prefixes `./` to a relative path that starts with `-` or `@`, e.g.
/// `ZEX_TARGET_DIR=-t`. Paths derived from it are passed to the C compiler,
/// the linker and other tools, which would otherwise read them as options
/// or response files.
fn not_an_option(p: PathBuf) -> PathBuf {
    if p.is_relative() && matches!(p.as_os_str().as_encoded_bytes(), [b'-' | b'@', ..]) {
        Path::new(".").join(p)
    } else {
        p
    }
}

/// Splits `[path] [-- args]`.
fn split_args(rest: &[String]) -> (Vec<String>, Vec<String>) {
    match rest.iter().position(|a| a == "--") {
        Some(i) => (rest[..i].to_vec(), rest[i + 1..].to_vec()),
        None => (rest.to_vec(), Vec::new()),
    }
}

/// `zex new <name>`: creates a minimal package.
fn new_package(name: &str, lib: bool) -> u8 {
    if !zex_syntax::manifest::valid_name(name) {
        eprintln!(
            "error: `{name}` is not a valid package name (use 1 to {} small letters, digits and `_`, starting with a letter; {} are taken)",
            zex_syntax::manifest::NAME_MAX,
            zex_syntax::manifest::TAKEN.join(", ")
        );
        return 2;
    }
    let dir = Path::new(name);
    if dir.exists() {
        eprintln!("error: `{name}` already exists");
        return 2;
    }
    let toml = format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nzex = \"0.2\"\n");
    let (file, text) = if lib {
        let text = "pub fc add(a: int, b: int): int { a + b }\n\ntest \"add\" {\n    assert_eq(add(2, 3), 5)\n}\n";
        ("lib.zex", text)
    } else {
        let text = "fc main() {\n    print(\"Hello, Zex!\")\n}\n";
        ("main.zex", text)
    };
    let r = new_dir(dir)
        .and_then(|_| new_dir(&dir.join("src")))
        .and_then(|_| std::fs::write(dir.join("zex.toml"), toml))
        .and_then(|_| std::fs::write(dir.join("src").join(file), text))
        .and_then(|_| std::fs::write(dir.join(".gitignore"), "/target\n"));
    match r {
        Ok(()) => {
            println!("created package `{name}`");
            0
        }
        Err(e) => {
            eprintln!("error: cannot create `{name}`: {e}");
            2
        }
    }
}

/// Creates a directory for a new package that group and others can't write to, even
/// with `umask 002`: zex won't build in one they can (spec §39.2). A stricter umask
/// still applies. Fails if the directory already exists.
fn new_dir(d: &Path) -> std::io::Result<()> {
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o755);
    b.create(d)
}

/// `zex explain <code>`: prints the entry for an error code from `docs/ERRORS.md`.
fn explain(code: &str) -> u8 {
    let code = code.trim().to_ascii_uppercase();
    let head = format!("## {code}");
    let mut lines = ERRORS_MD.lines();
    let mut out = Vec::new();
    for l in lines.by_ref() {
        if l == head || l.starts_with(&format!("{head} ")) || l.starts_with(&format!("{head}:")) {
            out.push(l);
            break;
        }
    }
    if out.is_empty() {
        eprintln!("error: unknown error code `{code}`");
        return 2;
    }
    for l in lines {
        if l.starts_with("## ") || l.starts_with("# ") {
            break;
        }
        out.push(l);
    }
    while out.last().is_some_and(|l| l.trim().is_empty()) {
        out.pop();
    }
    println!("{}", out.join("\n"));
    0
}

/// The file or package given on the command line; defaults to the current directory.
fn target_path(arg: Option<&String>) -> PathBuf {
    match arg {
        Some(a) => PathBuf::from(a),
        None => PathBuf::from("."),
    }
}

/// Loads and checks the program rooted at `main`, or the whole package,
/// printing diagnostics to stderr. Also returns the text it printed. A compile
/// error yields exit code 2.
fn compile(
    target: &Target,
    main: &Path,
    mode: Mode,
    cfg: BuildCfg,
) -> Result<(Program, zex_own::OwnFacts, String), u8> {
    let from = Sources {
        graph: target.needs.as_ref().map(|n| &n.graph),
        ..Sources::default()
    };
    let (loaded, mut diags) = match time::phase("load and parse, with lib/", || {
        zex_check::load_program(main, target.package.as_ref(), from, mode, cfg)
    }) {
        Ok(x) => x,
        Err(msg) => {
            said::error(None, &msg, None);
            return Err(2);
        }
    };
    if diags.has_errors() {
        sort_diags(&mut diags);
        said::show(&loaded.sm, &diags);
        said::count(&diags);
        return Err(2);
    }
    let theirs = loaded.theirs.clone();
    zex_check::only_ours(&mut diags, &theirs);
    let (res, cdiags) = time::phase("check: collect and bodies", || {
        zex_check::check(loaded, mode)
    });
    diags.extend(cdiags);
    sort_diags(&mut diags);
    let sm = match &res {
        Ok(p) => &p.sm,
        Err(sm) => sm,
    };
    let mut said = said::show(sm, &diags);
    let p = match res {
        Ok(p) => p,
        Err(_) => {
            said::count(&diags);
            return Err(2);
        }
    };
    // Ownership and borrow checking. Errors here are fatal.
    let (facts, mut odiags) = time::phase("zex_own", || zex_own::check(&p));
    zex_check::only_ours(&mut odiags, &theirs);
    sort_diags(&mut odiags);
    said.push_str(&said::show(&p.sm, &odiags));
    if odiags.has_errors() {
        said::count(&odiags);
        return Err(2);
    }
    // `zex check` and the interpreter must reject whatever `zex build` rejects.
    // The second borrow check, the checks on concrete types (E0737, E0726,
    // E0727) and the verifier all work on ZIR, so lower the program here too. A
    // build does this anyway.
    if mode == Mode::Check || cfg.interp {
        native::lower(&p, &facts, false)?;
    }
    Ok((p, facts, said))
}

fn sort_diags(diags: &mut zex_syntax::Diags) {
    diags.sort_by_key(|d| (d.span.file, d.span.lo));
}

fn summary(diags: &zex_syntax::Diags) -> String {
    let n = diags.list().iter().filter(|d| d.is_error()).count() + diags.more;
    let s = if n == 1 { "" } else { "s" };
    let more = match diags.more {
        0 => String::new(),
        m => format!("error: {m} more errors are not shown\n"),
    };
    format!("{more}error: could not compile: {n} error{s}\n")
}
