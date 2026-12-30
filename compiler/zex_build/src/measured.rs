//! Profile-guided release builds (`zex build --release --pgo`): build an
//! instrumented program, run a command that uses it, then rebuild with the
//! collected profile.
//!
//! Everything happens in a separate directory under `target/` that's deleted
//! at the end. Its object files are never reused, since the profile is
//! different every time.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use zex_zir::ir::Module;

use crate::stopped::stopped;
use crate::target::{tool, Cc, MORE_INLINE};
use crate::{
    compile, each, for_compiling, generate, io_err, link, names, run, write, CCode, Error, Made,
    Options,
};

/// Variables that would redirect the profile somewhere else.
pub const OTHER_PLACE: &[&str] = &["LLVM_PROFILE_FILE", "GCOV_PREFIX", "GCOV_PREFIX_STRIP"];

/// Zex programs end with `_exit`, but the counts get written by handlers that
/// `exit` runs, so write them here. Skipped for 101, a panic, which may mean we're
/// out of stack, and for 127, which is also the status of a process that failed to
/// exec; its counts are those of its parent.
const EXIT: &str = "\
#include <unistd.h>
#ifdef __clang__
int __llvm_profile_write_file(void);
#define WRITE() (void)__llvm_profile_write_file()
#else
void __gcov_dump(void);
#define WRITE() __gcov_dump()
#endif
__attribute__((noreturn)) void zx_counted_exit(int code);
void zx_counted_exit(int code) {
    if (code != 101 && code != 127) {
        WRITE();
    }
    _exit(code);
}
";

/// How a C compiler collects a profile and uses it.
enum Way {
    /// clang, plus the tool that merges the output of several runs.
    Clang { merge: PathBuf },
    /// gcc, with extra flags for using the profile.
    Gcc { more: Vec<String> },
}

impl Way {
    fn of(cc: &Cc) -> Result<Way, Error> {
        let name = cc.shown();
        if cc.path != "zig" && cc.is_clang() {
            let found = ask(cc, "-print-prog-name=llvm-profdata")?.map(PathBuf::from);
            // If clang doesn't find it next to itself, it prints the bare name.
            let found = found.filter(|p| p.is_absolute() && p.is_file());
            let runs = |p: &PathBuf| {
                let out = tool(p).arg("--version").output();
                out.is_ok_and(|o| o.status.success())
            };
            let merge = found.or_else(|| Some("llvm-profdata".into()).filter(runs));
            return merge.map(|merge| Way::Clang { merge }).ok_or_else(|| {
                Error::Env(format!(
                    "`--pgo` with `{name}` needs `llvm-profdata` of the same version, which is \
                     not there; it is in the package `llvm`, or `CC=gcc` does without it"
                ))
            });
        }
        if !cc.about.contains("Free Software Foundation") {
            return Err(Error::Env(format!(
                "`--pgo` needs clang or gcc, and `{name}` is neither"
            )));
        }
        // Code that never ran during profiling should be as fast as without a profile; gcc
        // optimizes it for size otherwise. Before gcc 10 there's no choice.
        let more = ["-Wmissing-profile", "-fprofile-partial-training"];
        let mut known = Vec::new();
        for f in more {
            if ask(cc, &format!("{f} -E -x c /dev/null"))?.is_some() {
                known.push(f.to_string());
            }
        }
        Ok(Way::Gcc { more: known })
    }
}

/// The C compiler's one-line answer, or `None` if it doesn't know.
fn ask(cc: &Cc, args: &str) -> Result<Option<String>, Error> {
    let Ok(out) = cc.command().args(args.split(' ')).output() else {
        return Ok(None);
    };
    let doing = "while it was asked what it can do";
    if let Some(s) = stopped(&cc.path, doing, out.status, &out.stderr) {
        return Err(Error::Stopped(s));
    }
    let text = String::from_utf8(out.stdout).ok();
    let text = text.filter(|_| out.status.success());
    Ok(text.map(|t| t.trim().to_string()))
}

/// A C file and the object it turns into.
struct Part<'a> {
    c: PathBuf,
    /// File name without the extension.
    name: String,
    /// Its package, unless it's a generated file.
    own: Option<&'a CCode>,
}

/// Builds the program; `uses` runs the command that exercises the instrumented one.
/// During that time the instrumented program sits at the final path. If anything
/// goes wrong, whatever was there before is put back.
pub fn build(
    m: &Module,
    o: &Options,
    uses: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    let mut made = generate(m, o)?;
    if let Some(n) = made.native.first() {
        return Err(Error::Unsupported(vec![format!(
            "`--pgo` cannot build a program that uses `{}` yet",
            n.module
        )]));
    }
    // Release the lock: the command may build this program too.
    made.held = None;
    // This flag makes clang apply one inlining threshold to all calls, even where it
    // has profile data. `spectral_norm` in `bench/` took twice the cycles.
    if let Some(i) = made.mode.windows(2).position(|w| *w == MORE_INLINE) {
        made.mode.drain(i..i + 2);
    }
    if let Some(i) = made.flags.windows(2).position(|w| *w == MORE_INLINE) {
        made.flags.drain(i..i + 2);
    }
    let way = Way::of(&made.cc)?;
    let dir = o
        .pgo_dir()
        .join(names::run(&o.name, &zex_pkg::trust::random_hex(12)));
    let dir = std::path::absolute(&dir).map_err(|e| io_err("find", &dir, &e))?;
    if matches!(way, Way::Clang { .. }) && dir.to_string_lossy().contains('%') {
        return Err(Error::Env(format!(
            "`--pgo` cannot write to `{}`: `%` in the name means something else to clang",
            dir.display()
        )));
    }
    // Unguessable and newly created, so never something that was already there.
    let pgo = o.pgo_dir();
    zex_pkg::trust::make_dirs(&pgo, 0o700).map_err(|e| io_err("create", &pgo, &e))?;
    // Freshly created and checked. The C compiler, the linker and
    // the program all write in here, and nobody else can open
    // what they produce.
    let only_mine = |d: &Path| zex_pkg::trust::new_own_dir(d).map_err(|e| io_err("create", d, &e));
    only_mine(&dir)?;
    for d in [names::COUNTS, names::COUNTING, names::DONE] {
        only_mine(&dir.join(d))?;
    }
    let exe = o.exe();
    let before = dir.join(names::BEFORE);
    let had = fs::rename(&exe, &before).is_ok();
    let r = in_dir(o, &made, &way, &dir, uses);
    if r.is_err() {
        let _ = fs::remove_file(&exe);
        if had {
            let _ = fs::rename(&before, &exe);
        }
    }
    let _ = fs::remove_dir_all(&dir);
    // Another build may still have its own directory in there.
    let _ = fs::remove_dir(o.pgo_dir());
    r
}

fn in_dir(
    o: &Options,
    made: &Made,
    way: &Way,
    dir: &Path,
    uses: impl FnOnce() -> Result<(), Error>,
) -> Result<(), Error> {
    let cdir = o.gen_dir();
    let mut parts = Vec::new();
    for (name, text) in &made.files {
        let c = cdir.join(name);
        write(&c, text)?;
        parts.push(Part {
            c,
            name: name.trim_end_matches(".c").to_string(),
            own: None,
        });
    }
    let all = o.c_code.iter();
    let all = all.flat_map(|p| p.sources.iter().map(move |c| (p, c)));
    for (i, (p, c)) in all.enumerate() {
        parts.push(Part {
            c: c.clone(),
            name: names::own_part(i),
            own: Some(p),
        });
    }
    let objects = |to: &str, more: &(dyn Fn(&Part) -> Vec<OsString> + Sync)| {
        let obj = |p: &Part| dir.join(to).join(names::part(&p.name, "o"));
        each(&parts, |p| {
            let mut args: Vec<OsString> = Vec::new();
            if let Some(own) = p.own {
                args.extend(made.mode.iter().map(|f| (*f).into()));
                args.extend(for_compiling(&o.cflags).map(OsString::from));
                args.extend(own.args().map(OsString::from));
                args.push(made.probes.into());
            } else {
                args.extend(made.flags.iter().map(|f| f.into()));
            }
            args.extend(more(p));
            let r = compile(&made.cc, &args, &p.c, &obj(p));
            let warned = r.map_err(|e| match e {
                Error::Internal { file, output } if p.own.is_some() => {
                    Error::UserC { file, output }
                }
                e => e,
            })?;
            crate::kept_mode(&obj(p))?;
            // If gcc finds no profile it builds without one and just warns, naming the
            // file it looked for.
            if warned.contains(&format!("/{}.gcda", p.name)) {
                return Err(Error::Env(format!(
                    "`{}` did not find what the program counted: {}",
                    made.cc.shown(),
                    warned
                        .lines()
                        .find(|l| l.contains(".gcda"))
                        .unwrap_or_default()
                )));
            }
            Ok(())
        })?;
        Ok(parts.iter().map(obj).collect::<Vec<_>>())
    };

    // Several threads may bump the same counter.
    let mut count: Vec<OsString> = vec!["-fprofile-update=prefer-atomic".into()];
    let counts = dir.join(names::COUNTS);
    match way {
        Way::Clang { .. } => {
            let mut f = OsString::from("-fprofile-generate=");
            f.push(&counts);
            count.push(f);
        }
        // gcc writes next to the object.
        Way::Gcc { .. } => count.push("-fprofile-generate".into()),
    }
    let counting = |p: &Part| {
        let mut f = count.clone();
        if matches!(&*p.name, "zex_rt" | "zex_os") && p.own.is_none() {
            f.push("-D_exit=zx_counted_exit".into());
        }
        f
    };
    let mut objs = objects(names::COUNTING, &counting)?;
    let exit = dir.join(names::EXIT_C);
    write(&exit, EXIT)?;
    let obj = dir.join(names::EXIT_O);
    compile(&made.cc, &[made.probes], &exit, &obj)?;
    crate::kept_mode(&obj)?;
    objs.push(obj);
    let exe = o.exe();
    // Link where nobody else can open the file, then move it to where
    // the command runs it.
    let place = crate::ToolDir::new(&exe)?;
    link(o, &made.cc, &objs, &count, &place.out()).map_err(|e| match e {
        Error::Link { output } if output.contains("profile") || output.contains("gcov") => {
            let name = made.cc.shown();
            let first = output.lines().next().unwrap_or_default();
            Error::Env(format!(
                "`{name}` cannot build a program that counts what it does: {first}"
            ))
        }
        e => e,
    })?;
    place.finish_program(&exe)?;
    drop(place);
    uses()?;

    let nothing = || {
        Error::Env(format!(
            "the command of `--pgo` did not run `{}` to its end, so there is nothing to build by",
            exe.display()
        ))
    };
    let files = |d: &Path, ending: &str| {
        let all = fs::read_dir(d).into_iter().flatten().flatten();
        let mut all: Vec<_> = all.map(|f| f.path()).collect();
        all.retain(|p| p.extension().is_some_and(|e| e == ending));
        all.sort();
        all
    };
    let objs = match way {
        Way::Clang { merge } => {
            let raw = files(&counts, "profraw");
            if raw.is_empty() {
                return Err(nothing());
            }
            let all = dir.join(names::PROFDATA);
            let mut cmd = tool(merge);
            cmd.arg("merge")
                .arg("-o")
                .arg(zex_pkg::trust::path_arg(&all));
            cmd.args(raw.iter().map(|r| zex_pkg::trust::path_arg(r)));
            run(&mut cmd, &all).map_err(|e| match e {
                Error::Internal { output, .. } => Error::Env(format!(
                    "`{}` cannot read what the program counted: {}",
                    merge.display(),
                    output.lines().next().unwrap_or_default()
                )),
                // This isn't the C compiler.
                Error::Stopped(mut s) => {
                    s.doing = "while it read what the program counted".into();
                    Error::Env(s.note())
                }
                e => e,
            })?;
            crate::kept_mode(&all)?;
            let mut f = OsString::from("-fprofile-use=");
            f.push(&all);
            objects(names::DONE, &|_| vec![f.clone()])?
        }
        Way::Gcc { more } => {
            let from = dir.join(names::COUNTING);
            if files(&from, "gcda").is_empty() {
                return Err(nothing());
            }
            // gcc looks for the profile next to the object it's producing.
            let mut has = Vec::new();
            for p in &parts {
                let name = names::part(&p.name, "gcda");
                let (data, to) = (from.join(&name), dir.join(names::DONE).join(&name));
                if data.is_file() {
                    fs::copy(&data, &to).map_err(|e| io_err("write", &to, &e))?;
                    crate::kept_mode(&to)?;
                    has.push(&p.name);
                }
            }
            objects(names::DONE, &|p| {
                if !has.contains(&&p.name) {
                    return Vec::new();
                }
                let f = ["-fprofile-use", "-fprofile-correction"].map(OsString::from);
                f.into_iter()
                    .chain(more.iter().map(OsString::from))
                    .collect()
            })?
        }
    };
    let tmp = dir.join(names::RUN_EXE);
    link(o, &made.cc, &objs, &[], &tmp)?;
    crate::private(&tmp)?;
    fs::rename(&tmp, &exe).map_err(|e| io_err("write", &exe, &e))?;
    // Put the same file in the program's own directory, as [`crate::Exe`] does;
    // that's how `zex clean` recognizes the program as made by zex. The next build
    // without `--pgo` relinks.
    let made = o.made();
    let t = zex_pkg::trust::beside(&made);
    if fs::hard_link(&exe, &t).is_ok() && fs::rename(&t, &made).is_err() {
        let _ = fs::remove_file(&t);
    }
    Ok(())
}
