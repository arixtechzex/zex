//! Every name zex gives to something in the output directory, in one table.
//! The code that writes there takes its names from here, and the code that
//! deletes (after a stamp mismatch, or in `zex clean`) deletes only things
//! with one of these names, in directories with one of these names. Everything
//! else isn't ours and stays.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use zex_pkg::trust;

use crate::{native, target, Error};

/// Kinds of directories in the output directory.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Dir {
    /// `target/` itself.
    Target,
    /// `target/<machine>/`.
    Machine,
    /// `debug/` or `release/`.
    Profile,
    /// `gen.c/`: a directory per program, and the programs' locks.
    GenC,
    /// `gen.c/<program>.<16 hex>/`: one program's C files.
    Gen,
    /// `gen.o/`: object files.
    Objects,
    /// `pgo/`: a directory per `--pgo` build, for as long as it runs.
    Pgo,
    /// `pgo/<program>.<24 hex>/`.
    Run,
    /// A run's `counts/`: clang's profile data.
    Counts,
    /// A run's `counting/` and `done/`: objects and gcc's profile data.
    Parts,
    /// Private directory for a single run of a tool, holding what the tool writes. It's
    /// next to where the file will end up and gets a [`trust::beside`] name of that
    /// file ([`tool_dir`]).
    Tool,
}

/// What zex made under some name.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Named {
    File,
    Dir(Dir),
}

/// Says that the contents of the output directory were made by this user's zex. It
/// holds 32 random bytes; `ZEX_HOME/targets` keeps a copy, along with the
/// directory's device, inode and creation time from when it was stamped, so a
/// `target/` that went away and came back as a copy doesn't count as the same one.
pub(crate) const STAMP: &str = ".zex-stamp";
/// Held shared by every zex building in the output directory.
pub(crate) const STAMP_LOCK: &str = ".zex-stamp.lock";
/// In a directory of `ZEX_HOME/cache`: records which
/// `target/` it belongs to.
pub(crate) const PROJECT: &str = ".zex-project";
/// Marks a temporary cache ([`TEMP_PREFIX`]) as deletable once no
/// zex holds its lock. `zex build` removes the mark from a directory
/// it wants to keep.
pub(crate) const TEMP_MARK: &str = ".zex-temp";
/// Prefix of temporary caches in `TMPDIR`, followed by 32 random hex digits
/// ([`trust::fresh_dir_named`]).
pub(crate) const TEMP_PREFIX: &str = "zex-build-";
/// Whether `name` is a temporary cache's.
pub(crate) fn is_temp(name: &str) -> bool {
    name.strip_prefix(TEMP_PREFIX)
        .is_some_and(|h| h.len() == 32 && h.bytes().all(|b| b.is_ascii_hexdigit()))
}
/// We write this one, but delete it only if it still has our text.
pub(crate) const TAG_FILE: &str = "CACHEDIR.TAG";
pub(crate) const PROFILES: [&str; 2] = ["debug", "release"];
pub(crate) const GEN_C: &str = "gen.c";
pub(crate) const GEN_O: &str = "gen.o";
pub(crate) const PGO: &str = "pgo";
/// The directories of a profile that zex reads back.
pub(crate) const MADE: [(&str, Dir); 3] =
    [(GEN_C, Dir::GenC), (GEN_O, Dir::Objects), (PGO, Dir::Pgo)];

/// Files with a fixed name in every program's directory.
pub(crate) const RT_H: &str = "zex_rt.h";
pub(crate) const CTX_H: &str = "zex_ctx.h";
pub(crate) const WAIT_H: &str = "zex_wait.h";
pub(crate) const SWITCH_H: &str = "zex_switch.h";
pub(crate) const RT_C: &str = "zex_rt.c";
pub(crate) const OS_C: &str = "zex_os.c";
pub(crate) const NET_C: &str = "zex_net.c";
pub(crate) const WAIT_C: &str = "zex_wait.c";
pub(crate) const THREAD_C: &str = "zex_thread.c";
pub(crate) const CHAN_C: &str = "zex_chan.c";
pub(crate) const TASK_C: &str = "zex_task.c";
pub(crate) const POLL_C: &str = "zex_poll.c";
/// `[runtime]` from `zex.toml`, for the scheduler. Per program, not part of the runtime.
pub(crate) const SET_C: &str = "zex_set.c";
/// The initial `zx_active`, also per program.
pub(crate) const ACTIVE_C: &str = "zex_active.c";
const OF_ONE: [&str; 2] = [SET_C, ACTIVE_C];
/// C files of the runtime, with the same text in every program.
pub(crate) const RUNTIME_C: [&str; 8] =
    [RT_C, OS_C, NET_C, WAIT_C, THREAD_C, CHAN_C, TASK_C, POLL_C];
pub(crate) const LOCK: &str = "lock";
pub(crate) const LINK: &str = "link.txt";
pub(crate) const FRONT: &str = "front.txt";
const GEN_FIXED: [&str; 7] = [RT_H, CTX_H, WAIT_H, SWITCH_H, LOCK, LINK, FRONT];

/// Files and directories of a `--pgo` run.
pub(crate) const BEFORE: &str = "before";
pub(crate) const RUN_EXE: &str = "exe";
pub(crate) const EXIT_C: &str = "exit.c";
pub(crate) const EXIT_O: &str = "exit.o";
pub(crate) const PROFDATA: &str = "all.profdata";
pub(crate) const COUNTS: &str = "counts";
pub(crate) const COUNTING: &str = "counting";
pub(crate) const DONE: &str = "done";
const RUN_FILES: [&str; 5] = [BEFORE, RUN_EXE, EXIT_C, EXIT_O, PROFDATA];

/// Directory of a program's C files, in `gen.c/`.
pub(crate) fn gen_dir(program: &str, which: u64) -> String {
    format!("{program}.{which:016x}")
}

/// A program's lock, in `gen.c/`.
pub(crate) fn lock(program: &str) -> String {
    format!("{program}.lock")
}

/// An object in `gen.o/`, named by two hashes of its inputs.
pub(crate) fn object(a: u64, b: u64) -> String {
    format!("{a:016x}{b:016x}.o")
}

/// Next to the objects: records that the C compiler probes the stack (`probes` in
/// `lib.rs`), named by two hashes of what was checked.
pub(crate) fn probes(a: u64, b: u64) -> String {
    format!("{a:016x}{b:016x}.probes.txt")
}

/// Next to an object: the headers it was made from.
pub(crate) fn heard(obj: &Path) -> PathBuf {
    obj.with_extension("h.txt")
}

/// In a [`Dir::Tool`] directory: the tool's output, and the list of files the C
/// compiler read (`-MF`). Tools may put temporary files of their own next to it,
/// named `out-…` or `out.…` (clang uses `out-%%%%%%%%`).
pub(crate) const TOOL_OUT: &str = "out";
pub(crate) const TOOL_DEPS: &str = "out.d";

/// Whether a tool may have written `name` in a [`Dir::Tool`] directory.
fn of_tool(name: &str) -> bool {
    name == TOOL_OUT || name.starts_with("out-") || name.starts_with("out.")
}

/// The [`Dir::Tool`] directory for a file bound for `dest`: a [`trust::beside`]
/// name of it, created by [`trust::tool_dir`].
#[cfg(test)]
fn tool_dir(dest: &Path) -> PathBuf {
    trust::beside(dest)
}

/// Where a test program logs its results. It's next to the program in the profile
/// directory, under a [`trust::beside`] name of `<program>.log`.
pub fn test_log(exe: &Path) -> PathBuf {
    let name = exe.file_name().unwrap_or_default().to_string_lossy();
    trust::beside(&exe.with_file_name(format!("{name}.{LOG}")))
}

const LOG: &str = "log";

/// Directory of a `--pgo` run, in `pgo/`.
pub(crate) fn run(program: &str, random: &str) -> String {
    format!("{program}.{random}")
}

/// Object or profile data of one C file in a `--pgo` run.
pub(crate) fn part(stem: &str, ending: &str) -> String {
    format!("{stem}.{ending}")
}

/// Stem of a package's C file in a `--pgo` run.
pub(crate) fn own_part(i: usize) -> String {
    format!("own{i}")
}

fn hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Splits `<program>.<n hex>`, returning the program.
fn with_hex(name: &str, n: usize) -> Option<&str> {
    let (p, h) = name.rsplit_once('.')?;
    (!p.is_empty() && hex(h, n)).then_some(p)
}

/// Whether a C file has a name the C generator (`zex_cgen`) uses, or is
/// part of the runtime.
pub(crate) fn generated(name: &str) -> bool {
    name.strip_suffix(".c").is_some_and(c_stem)
}

fn c_stem(stem: &str) -> bool {
    let common = stem
        .strip_prefix("common_")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
    let module = stem
        .strip_prefix("m_")
        .and_then(|m| m.rsplit_once('_'))
        .is_some_and(|(base, h)| {
            hex(h, 8) && base.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        });
    let runtime = RUNTIME_C.iter().chain(&OF_ONE);
    let runtime = runtime
        .filter_map(|n| n.strip_suffix(".c"))
        .any(|n| n == stem);
    stem == "program" || runtime || common || module
}

/// Whether a file in a program's directory belongs to the library's native code
/// ([`native::NATIVE`]).
fn of_native(name: &str) -> bool {
    native::NATIVE
        .iter()
        .any(|n| [n.source.0, n.header.0, n.app].contains(&name))
}

/// What a sweep knows about the programs in a directory, so that it can
/// recognize their names.
#[derive(Default)]
pub(crate) struct Known {
    /// Programs with a directory in this `gen.c/` (for a profile, in its `gen.c/`), or
    /// the one program this directory belongs to.
    pub(crate) programs: Vec<String>,
    /// Profiles only: programs whose executable here is the very file (device and
    /// inode) in their `gen.c/` directory.
    pub(crate) exes: Vec<String>,
}

impl Known {
    /// For a directory of kind `d`. Call it before deleting anything there.
    fn of(dir: &Path, d: Dir) -> Known {
        match d {
            Dir::Profile => {
                let programs = programs(&dir.join(GEN_C));
                let exes = programs
                    .iter()
                    .filter(|p| same_exe(dir, p))
                    .cloned()
                    .collect();
                Known { programs, exes }
            }
            Dir::GenC => Known {
                programs: programs(dir),
                exes: Vec::new(),
            },
            _ => Known::default(),
        }
    }

    /// For the directory of a single program.
    fn one(program: &str) -> Known {
        Known {
            programs: vec![program.to_string()],
            exes: Vec::new(),
        }
    }
}

/// Whether the executable `program` in a profile directory is the file zex linked
/// in the program's `gen.c/` directory and installed from there ([`crate::Exe`]).
fn same_exe(profile: &Path, program: &str) -> bool {
    let id = |p: &Path| {
        let m = fs::symlink_metadata(p).ok().filter(|m| m.is_file())?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Some((m.dev(), m.ino()))
        }
        #[cfg(not(unix))]
        {
            let _ = m;
            None::<(u64, u64)>
        }
    };
    let Some(here) = id(&profile.join(program)) else {
        return false;
    };
    let gen = fs::read_dir(profile.join(GEN_C))
        .into_iter()
        .flatten()
        .flatten();
    gen.filter(|e| e.file_name().to_str().and_then(|n| with_hex(n, 16)) == Some(program))
        .any(|e| id(&e.path().join(program)) == Some(here))
}

/// What `name` is, if zex makes something by that name in a directory of kind `d`;
/// `None` for anything else. `k` says which programs are there. zex writes files
/// under a [`trust::beside`] name in the same directory first. If it gets killed,
/// such a leftover is ours as well, but only in a directory where zex writes a file
/// of that name ([`temp`]).
pub(crate) fn named(d: Dir, name: &str, k: &Known) -> Option<Named> {
    use Named::File;
    if let Some(of) = trust::beside_of(name) {
        return temp(d, of, k).then_some(File);
    }
    let profile = || PROFILES.contains(&name).then_some(Named::Dir(Dir::Profile));
    let has = |v: &[String]| v.iter().any(|p| p == name);
    match d {
        Dir::Target if [STAMP, STAMP_LOCK, PROJECT, TEMP_MARK].contains(&name) => Some(File),
        Dir::Target if target::NAMES.contains(&name) => Some(Named::Dir(Dir::Machine)),
        Dir::Target | Dir::Machine => profile(),
        Dir::Profile => match MADE.iter().find(|m| m.0 == name) {
            Some(m) => Some(Named::Dir(m.1)),
            None => has(&k.exes).then_some(File),
        },
        Dir::GenC => match name.strip_suffix(".lock") {
            Some(p) => k.programs.iter().any(|q| q == p).then_some(File),
            None => with_hex(name, 16).map(|_| Named::Dir(Dir::Gen)),
        },
        Dir::Gen => {
            (GEN_FIXED.contains(&name) || generated(name) || of_native(name) || has(&k.programs))
                .then_some(File)
        }
        Dir::Objects => {
            let h = name
                .strip_suffix(".o")
                .or_else(|| name.strip_suffix(".h.txt"))
                .or_else(|| name.strip_suffix(".probes.txt"));
            h.is_some_and(|h| hex(h, 32)).then_some(File)
        }
        Dir::Pgo => with_hex(name, 24).map(|_| Named::Dir(Dir::Run)),
        Dir::Run => match name {
            COUNTS => Some(Named::Dir(Dir::Counts)),
            COUNTING | DONE => Some(Named::Dir(Dir::Parts)),
            _ => RUN_FILES.contains(&name).then_some(File),
        },
        Dir::Tool => of_tool(name).then_some(File),
        // clang's name for `-fprofile-generate=<dir>` output: `default_%m`.
        Dir::Counts => name
            .strip_prefix("default_")
            .and_then(|n| n.strip_suffix(".profraw"))
            .is_some_and(|m| !m.is_empty())
            .then_some(File),
        Dir::Parts => {
            let (stem, ending) = name.rsplit_once('.')?;
            let own = stem
                .strip_prefix("own")
                .is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()));
            (["o", "gcda", "gcno"].contains(&ending) && (own || c_stem(stem))).then_some(File)
        }
    }
}

/// Whether zex writes `.<of>.<24 hex>.tmp`, as a file or as a [`Dir::Tool`]
/// directory, in a directory of kind `d`. In `target/` that's for the stamp and
/// `CACHEDIR.TAG`; in a profile, for a program with a directory in `gen.c/` and
/// for its test log ([`test_log`]); in a program's directory, for its files; in
/// `gen.o/`, for an object, its headers, and the list of files the C compiler
/// read (`<object>.d`, from older versions of zex); in a `--pgo` run, for
/// `exit.c`. Nowhere else.
fn temp(d: Dir, of: &str, k: &Known) -> bool {
    match d {
        Dir::Target => [STAMP, TAG_FILE, PROJECT, TEMP_MARK].contains(&of),
        Dir::Profile => k.programs.iter().any(|p| {
            of == p
                || of
                    .strip_prefix(p.as_str())
                    .and_then(|r| r.strip_prefix('.'))
                    == Some(LOG)
        }),
        Dir::Gen => !trust::is_beside(of) && named(d, of, k) == Some(Named::File),
        Dir::Objects => {
            let dep = of.strip_suffix(".d").is_some_and(|h| hex(h, 32));
            dep || (!trust::is_beside(of) && named(d, of, k) == Some(Named::File))
        }
        Dir::Run => of == EXIT_C,
        _ => false,
    }
}

/// The programs that have a directory in `gen_c`, going by the
/// directory names.
fn programs(gen_c: &Path) -> Vec<String> {
    let gen = fs::read_dir(gen_c).into_iter().flatten().flatten();
    let mut all: Vec<String> = gen
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter_map(|e| Some(with_hex(e.file_name().to_str()?, 16)?.to_string()))
        .collect();
    all.sort();
    all.dedup();
    all
}

/// E1127: something with a zex name that we can't delete.
fn not_removed(p: &Path, what: &str) -> Error {
    Error::Refused {
        code: "E1127",
        message: format!(
            "`{}` has a name that zex gives to what it makes, but {what}",
            p.display()
        ),
        help: format!(
            "move `{}` away if it is yours; zex removes only files and links it can name",
            p.display()
        ),
    }
}

/// Deletes what zex made at `p`, a directory of kind `d` or something with such a
/// name. A symlink is itself deleted; a directory is swept ([`sweep`]), then
/// deleted if that left it empty; anything else is an error (E1127).
pub(crate) fn clear(p: &Path, d: Dir) -> Result<(), Error> {
    clear_in(p, d, None)
}

/// [`clear`]; for a [`Dir::Gen`] directory, `own` is its program.
fn clear_in(p: &Path, d: Dir, own: Option<&str>) -> Result<(), Error> {
    match fs::symlink_metadata(p) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(crate::io_err("find", p, &e)),
        Ok(m) if m.is_symlink() => {
            let _ = fs::remove_file(p);
            if fs::symlink_metadata(p).is_ok() {
                return Err(not_removed(p, "is still there after zex removed it"));
            }
            Ok(())
        }
        Ok(m) if m.is_dir() => {
            sweep(p, d, own)?;
            // Fails unless it's empty, so things zex didn't make stay.
            let _ = fs::remove_dir(p);
            Ok(())
        }
        Ok(_) => Err(not_removed(p, "is not a directory where zex makes one")),
    }
}

/// Deletes everything in `dir`, a directory of kind `d`, that has a zex name
/// ([`named`]), and nothing else. Files and symlinks go (the link itself,
/// never its target), directories are swept recursively, and anything else
/// with such a name (a directory where zex makes a file, a device, a fifo)
/// is an error (E1127). What we know about the programs there ([`Known`]) is
/// collected before anything is deleted. Afterwards we list the directory
/// again: a zex name that's still there is an error too, and nothing in the
/// directory gets used. Each directory is checked first. If another user
/// owns it or others can write to it, its contents could change while we
/// delete, so that's E1125.
fn sweep(dir: &Path, d: Dir, own: Option<&str>) -> Result<(), Error> {
    let m = fs::symlink_metadata(dir).map_err(|e| crate::io_err("find", dir, &e))?;
    if let Err(why) = trust::judge(&m, true, trust::is_me) {
        if why.is_security() {
            return Err(crate::open_to_others(dir, &why));
        }
        return Err(not_removed(dir, &why.to_string()));
    }
    let k = match own {
        Some(p) => Known::one(p),
        None => Known::of(dir, d),
    };
    let list = || -> Result<Vec<(PathBuf, Named)>, Error> {
        let mut all = Vec::new();
        for e in fs::read_dir(dir).map_err(|e| crate::io_err("read", dir, &e))? {
            let e = e.map_err(|e| crate::io_err("read", dir, &e))?;
            let name = e.file_name();
            // zex never uses a name that isn't UTF-8.
            let Some(name) = name.to_str() else { continue };
            if let Some(n) = named(d, name, &k) {
                all.push((e.path(), n));
            }
        }
        Ok(all)
    };
    // In `target/`, the stamp and then its lock go last: `zex clean` holds the lock
    // while it deletes the rest.
    let last = |p: &Path| match p.file_name().and_then(|n| n.to_str()) {
        Some(STAMP) if d == Dir::Target => 1,
        Some(STAMP_LOCK) if d == Dir::Target => 2,
        _ => 0,
    };
    let mut all = list()?;
    all.sort_by_key(|(p, _)| last(p));
    for (p, n) in all {
        match n {
            Named::File => remove_named(&p, last(&p) > 0)?,
            Named::Dir(kind) => {
                // The executable in a program's directory is named after the program.
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                let program = with_hex(name, 16).filter(|_| kind == Dir::Gen);
                clear_in(&p, kind, program)?;
            }
        }
    }
    for (p, n) in list()? {
        if last(&p) == 0 && left_over(d, &p, n) {
            return Err(not_removed(&p, "is still there after zex removed it"));
        }
    }
    Ok(())
}

/// Deletes a file with a zex name during a sweep (or a symlink, or a
/// [`Dir::Tool`] directory). `last` marks the stamp and its lock, which another
/// zex may recreate right away. If the file disappeared since it was listed, that
/// counts as deleted. We accept this for every zex name, although only
/// `CACHEDIR.TAG` and its temporary file are written without the lock, by a zex
/// that's creating `target/`.
fn remove_named(p: &Path, last: bool) -> Result<(), Error> {
    let m = match fs::symlink_metadata(p) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(crate::io_err("find", p, &e)),
    };
    if m.is_file() || m.is_symlink() {
        let gone = fs::remove_file(p);
        // Another zex may recreate these as soon as it starts, so they aren't checked
        // in the second listing.
        if last && gone.is_err_and(|e| e.kind() != io::ErrorKind::NotFound) {
            return Err(not_removed(p, "cannot be removed"));
        }
        Ok(())
    } else if m.is_dir() && is_tool_dir(p) {
        clear_in(p, Dir::Tool, None)
    } else {
        Err(not_removed(p, "is not a file or a link"))
    }
}

/// Whether `p`, a zex name still present in the second listing of a directory of
/// kind `d`, is an error (E1127). It isn't if it's a directory kept because it
/// holds things zex didn't make, nor if it's a temporary file in `target/`,
/// which a zex creating `target/` is writing right now (its `CACHEDIR.TAG`;
/// `target/` then stays).
fn left_over(d: Dir, p: &Path, n: Named) -> bool {
    let is_dir = fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let left_dir = is_dir && (n != Named::File || is_tool_dir(p));
    let writing = d == Dir::Target && !is_dir && is_tool_dir(p);
    !left_dir && !writing
}

/// Whether `p` has a [`trust::beside`] name, as [`Dir::Tool`]
/// directories do.
fn is_tool_dir(p: &Path) -> bool {
    p.file_name()
        .and_then(|n| n.to_str())
        .is_some_and(trust::is_beside)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn knows(programs: &[&str], exes: &[&str]) -> Known {
        let own = |v: &[&str]| v.iter().map(|p| p.to_string()).collect();
        Known {
            programs: own(programs),
            exes: own(exes),
        }
    }

    fn tmp(n: &str) -> String {
        let b = trust::beside(Path::new(n));
        b.file_name().unwrap().to_str().unwrap().to_string()
    }

    /// How a sweep copes with another zex running, tested without the actual
    /// race. A file with a zex name that's gone when the sweep gets to it
    /// counts as deleted. A temporary file with a zex name that shows up again
    /// after the sweep is being written right now if it's in `target/`;
    /// anywhere else it's left over.
    #[test]
    fn what_another_zex_writes_meanwhile_is_not_an_error() {
        let d = std::env::temp_dir().join(format!("zex_names_{}", trust::random_hex(8)));
        trust::make_dirs(&d, trust::DIR_MODE).unwrap();
        assert!(remove_named(&d.join(TAG_FILE), false).is_ok());
        assert!(remove_named(&d.join(STAMP), true).is_ok());
        let tmp = trust::beside(&d.join(TAG_FILE));
        fs::write(&tmp, "x").unwrap();
        assert!(!left_over(Dir::Target, &tmp, Named::File));
        for k in [Dir::Machine, Dir::Profile, Dir::Gen, Dir::Objects] {
            assert!(left_over(k, &tmp, Named::File), "{k:?}");
        }
        let stamp = d.join(STAMP);
        fs::write(&stamp, "x").unwrap();
        assert!(left_over(Dir::Target, &stamp, Named::File));
        fs::remove_dir_all(&d).unwrap();
    }

    /// The table recognizes every name the writers use.
    #[test]
    fn what_zex_names_it_knows_again() {
        let file = Some(Named::File);
        let none = Known::default();
        for n in [STAMP, STAMP_LOCK, &tmp(STAMP), &tmp(TAG_FILE)] {
            assert_eq!(named(Dir::Target, n, &none), file, "{n}");
        }
        assert_eq!(
            named(Dir::Target, "macos-arm64", &none),
            Some(Named::Dir(Dir::Machine))
        );
        for d in [Dir::Target, Dir::Machine] {
            assert_eq!(named(d, "debug", &none), Some(Named::Dir(Dir::Profile)));
        }
        for (m, k) in MADE {
            assert_eq!(named(Dir::Profile, m, &none), Some(Named::Dir(k)));
        }
        let profile = knows(&["a", "a.test"], &["a", "a.test"]);
        let log = test_log(Path::new("d/a.test"));
        let log = log.file_name().unwrap().to_str().unwrap();
        for n in ["a", "a.test", &tmp("a"), &tmp("a.test"), log] {
            assert_eq!(named(Dir::Profile, n, &profile), file, "{n}");
        }
        let gen = gen_dir("a.test", u64::MAX);
        let gen_c = knows(&["a.test"], &[]);
        assert_eq!(named(Dir::GenC, &gen, &gen_c), Some(Named::Dir(Dir::Gen)));
        assert_eq!(named(Dir::GenC, &lock("a.test"), &gen_c), file);
        let mut in_gen: Vec<String> = GEN_FIXED.iter().map(|n| n.to_string()).collect();
        in_gen.extend(RUNTIME_C.iter().chain(&OF_ONE).map(|n| n.to_string()));
        in_gen.extend(["program.c", "common_07.c", "m_main_zex_0badf00d.c"].map(String::from));
        for n in native::NATIVE {
            in_gen.extend([n.source.0, n.header.0, n.app].map(String::from));
        }
        in_gen.extend([tmp("a"), "a".into(), tmp(LINK), tmp("program.c")]);
        for n in &in_gen {
            assert_eq!(named(Dir::Gen, n, &Known::one("a")), file, "{n}");
        }
        let obj = object(1, u64::MAX);
        let note = heard(Path::new(&obj));
        let d = tmp(&format!("{}.d", &obj[..32]));
        for n in [
            obj.as_str(),
            note.to_str().unwrap(),
            &tmp(&obj),
            &tmp(note.to_str().unwrap()),
            &d,
        ] {
            assert_eq!(named(Dir::Objects, n, &none), file, "{n}");
        }
        // A tool's directory is named like a file being written there. Inside it is
        // what the tool writes.
        let tool = tool_dir(Path::new(&obj));
        let tool = tool.file_name().unwrap().to_str().unwrap();
        assert_eq!(named(Dir::Objects, tool, &none), file);
        for n in [TOOL_OUT, TOOL_DEPS, "out-1a2b3c4d", "out.tmp"] {
            assert_eq!(named(Dir::Tool, n, &none), file, "{n}");
        }
        for n in ["notes", "outside", &tmp("out")] {
            assert_eq!(named(Dir::Tool, n, &none), None, "{n}");
        }
        let run = run("a", &trust::random_hex(12));
        assert_eq!(named(Dir::Pgo, &run, &none), Some(Named::Dir(Dir::Run)));
        for n in RUN_FILES.iter().copied().chain([tmp(EXIT_C).as_str()]) {
            assert_eq!(named(Dir::Run, n, &none), file, "{n}");
        }
        assert_eq!(
            named(Dir::Run, COUNTS, &none),
            Some(Named::Dir(Dir::Counts))
        );
        for n in [COUNTING, DONE] {
            assert_eq!(named(Dir::Run, n, &none), Some(Named::Dir(Dir::Parts)));
        }
        assert_eq!(named(Dir::Counts, "default_123_0.profraw", &none), file);
        for stem in [own_part(3), "zex_rt".into(), "m_x_0123abcd".into()] {
            for e in ["o", "gcda", "gcno"] {
                assert_eq!(named(Dir::Parts, &part(&stem, e), &none), file);
            }
        }
    }

    /// Names zex doesn't use aren't ours, and neither are zex-like names in a directory
    /// where zex doesn't write them.
    #[test]
    fn what_zex_does_not_name_is_not_its_own() {
        let none = Known::default();
        let a = knows(&["a"], &["a"]);
        // Has a directory in `gen.c/`, but isn't the same file.
        let not_same = knows(&["README"], &[]);
        let obj = object(1, 2);
        for (d, n, k) in [
            (Dir::Target, "notes.txt".to_string(), &none),
            (Dir::Target, "CACHEDIR.TAG".into(), &none),
            (Dir::Target, tmp("backup"), &none),
            (Dir::Target, tmp(&obj), &none),
            (Dir::Machine, tmp("x"), &none),
            (Dir::Machine, tmp(STAMP), &none),
            (Dir::Profile, "a".into(), &none),
            (Dir::Profile, "README".into(), &not_same),
            (Dir::Profile, "bundle".into(), &a),
            (Dir::Profile, tmp("notes"), &a),
            (Dir::Profile, tmp("a.txt"), &a),
            (Dir::GenC, "notes.txt".into(), &a),
            (Dir::GenC, "notes.lock".into(), &a),
            (Dir::GenC, ".lock".into(), &a),
            (Dir::GenC, "a.0123".into(), &a),
            (Dir::GenC, tmp("a.lock"), &a),
            (Dir::Gen, "notes.txt".into(), &Known::one("a")),
            (Dir::Gen, "b".into(), &Known::one("a")),
            (Dir::Gen, tmp("notes.txt"), &Known::one("a")),
            (Dir::Gen, "m_x_0123ABCD.c".into(), &none),
            (Dir::Gen, "common_.c".into(), &none),
            (Dir::Objects, "x.o".into(), &none),
            (Dir::Objects, "0123.o".into(), &none),
            (Dir::Objects, tmp("x.o"), &none),
            (Dir::Objects, tmp(&tmp(&obj)), &none),
            (Dir::Pgo, "a.0123456789abcdef".into(), &none),
            (Dir::Pgo, tmp("a"), &none),
            (Dir::Run, "notes.txt".into(), &none),
            (Dir::Run, tmp("notes.txt"), &none),
            (Dir::Counts, "notes.txt".into(), &none),
            (Dir::Counts, "mine.profraw".into(), &none),
            (Dir::Parts, "notes.o".into(), &none),
            (Dir::Parts, "own.o".into(), &none),
        ] {
            assert_eq!(named(d, &n, k), None, "{d:?} {n}");
        }
    }
}
