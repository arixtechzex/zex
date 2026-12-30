//! Drives the machine's C compiler: turns lowered ZIR into an
//! executable (spec §39.2).
//!
//! Generated C goes to `target/<profile>/gen.c/<name>.<which program>/`, which is
//! also where the executable gets linked. Object files are named by a hash of
//! everything that went into them, so we only recompile what changed, and
//! concurrent builds can share objects.

pub mod doctor;
pub mod libs;
pub mod measured;
mod names;
mod native;
mod shared;
pub mod stopped;
pub mod target;
pub mod time;
pub mod ui;

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

pub use shared::env;
pub use zex_cgen::fnv;
use zex_cgen::Profile;
use zex_pkg::trust::{self, Chmod};
use zex_syntax::manifest::Runtime;
use zex_zir::ir::Module;

pub use names::test_log;
use names::{Dir, STAMP, STAMP_LOCK};
use shared::{Place, Shared};
use stopped::{Stopped, Why};
pub use target::Cc;

pub struct Options {
    pub release: bool,
    /// Target machine; `None` means the host.
    pub target: Option<String>,
    /// Where the user expects `debug/`, `release/` and the other targets' directories:
    /// the project's `target/`, or `ZEX_TARGET_DIR`.
    pub target_dir: PathBuf,
    /// Where we actually build, cache and run things. Same as `target_dir` if the path
    /// to it is safe, otherwise a directory in `ZEX_HOME/cache` or a fresh temporary
    /// one (see [`place`]).
    pub cache_dir: PathBuf,
    /// Set by [`place`] when `cache_dir` is not `target_dir`.
    pub moved: Option<Moved>,
    /// Holds whatever all projects share; objects built from the library
    /// go in its `build/`.
    pub home: PathBuf,
    /// Name of the executable.
    pub name: String,
    /// Tells apart programs that have the same name and the
    /// same `target_dir`.
    pub which: String,
    /// Extra C compiler flags, used for both compiling and linking.
    pub cflags: Vec<String>,
    /// Libraries to link, as file paths ([`libs::find`]).
    pub libs: Vec<libs::Lib>,
    /// C sources of each package.
    pub c_code: Vec<CCode>,
    /// The pages from `[ui]` in `zex.toml`, already loaded; a program that uses
    /// `std.ui.webview` serves them. Problems with them only matter to such a program.
    /// Any other is built as if `[ui]` weren't there.
    pub ui: Option<Result<ui::App, Error>>,
    /// `[runtime]`, used by programs with tasks.
    pub runtime: Runtime,
}

/// `runtime` in the form the scheduler reads (`zx_settings` in zex_ctx.h). Debug
/// builds have bigger frames, so they get stacks four times the size.
fn settings_c(r: &Runtime, release: bool) -> String {
    let page = 64 << 10;
    let stack = r.stack.next_multiple_of(page) * if release { 1 } else { 4 };
    format!(
        "#define ZX_RUNTIME\n#include \"zex_ctx.h\"\n\nconst zx_settings zx_set = {{{}, {}, {stack}, INT64_C({})}};\n",
        r.workers.unwrap_or(0),
        r.blocking_threads,
        r.exit_grace
    )
}

/// Initial value of `zx_active` (zex_ctx.h), the number of things that run on their
/// own: the first thread, plus C for the program's whole life if it can call into us.
fn active_c(m: &Module) -> String {
    format!(
        "#define ZX_RUNTIME\n#include \"zex_ctx.h\"\n\nint32_t zx_active = {};\n",
        1 + i32::from(m.c_enters())
    )
}

/// One package's C files and include directories. No file can see another
/// package's directories.
#[derive(Default)]
pub struct CCode {
    pub sources: Vec<PathBuf>,
    pub include: Vec<PathBuf>,
}

impl CCode {
    /// C compiler arguments specific to this package.
    fn args(&self) -> impl Iterator<Item = std::borrow::Cow<'_, OsStr>> {
        let all = self.include.iter();
        all.flat_map(|i| [OsStr::new("-I").into(), trust::path_arg(i)])
    }
}

/// Why the cache isn't in `target/`, and what follows from that ([`place`]).
#[derive(Clone, Debug)]
pub struct Moved {
    /// First level that makes the path to `target/` unsafe.
    pub at: PathBuf,
    /// The reason, as a sentence naming that level ([`trust::Distrust::of`]).
    pub why: String,
    /// All the unsafe levels.
    pub levels: Vec<PathBuf>,
    /// Whether to copy the executable into `target/`. Only if every
    /// unsafe level belongs to the user and is open to nobody but
    /// their group (`umask 002`), never if others can write to one or
    /// another user owns one.
    pub copy: bool,
    /// `ZEX_HOME` was unusable too, so this is a fresh temporary directory: nothing is
    /// reused, and it's deleted once we're done with the program.
    pub temp: bool,
}

/// A finished executable.
pub struct Exe {
    /// Where it's installed and run from, under the profile in
    /// [`Options::cache_dir`] (that's `target/` if it is safe). Another program with
    /// the same name may be sitting there.
    pub path: PathBuf,
    /// Where it was linked, in a directory only this program uses.
    made: Option<PathBuf>,
    lock: PathBuf,
    /// The user's copy in `target/`, plus `target/` itself, when the cache
    /// is elsewhere and copying is allowed ([`Moved::copy`]). zex never
    /// reads or runs this copy.
    out: Option<(PathBuf, PathBuf)>,
    /// The temporary cache directory to delete ([`Moved::temp`]).
    temp: Option<PathBuf>,
    /// Set once [`Exe::with`] has made the copy in `target/` ([`Exe::out`]).
    copied: AtomicBool,
    /// The cache ([`Options::cache_dir`]); [`place`] has vetted the path to it.
    pub cache: PathBuf,
    /// Where the copy in `target/` would go, if the cache is elsewhere and copying
    /// isn't allowed ([`Moved::copy`]). Anything found there is stale.
    stale: Option<PathBuf>,
}

impl Exe {
    /// Installs the program at its final path and calls `f`, which can start it from
    /// there. No other `zex` replaces it until `f` returns; a program that `f` starts
    /// or execs doesn't keep the lock. If there's to be a copy in `target/`
    /// ([`Exe::out`]) it's made first, but `f` still gets the cached one.
    pub fn with<T>(&self, f: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
        let _held = self.made.as_ref().map(|_| held(&self.lock));
        if let Some(made) = &self.made {
            let id = file_id(made).ok_or(io::ErrorKind::NotFound)?;
            if file_id(&self.path) != Some(id) {
                let tmp = trust::beside(&self.path);
                fs::hard_link(made, &tmp).or_else(|_| copy_new(made, &tmp))?;
                let moved = fs::rename(&tmp, &self.path);
                // If both were already the same file, rename leaves `tmp` in place.
                let _ = fs::remove_file(&tmp);
                moved?;
            }
        }
        // An older zex may have copied a program here back when that was allowed. We don't
        // update it, and anyone could have swapped it. Just warn: we delete nothing in a
        // `target/` like this.
        if let Some(old) = self
            .stale
            .as_ref()
            .filter(|s| fs::symlink_metadata(s).is_ok())
        {
            eprintln!(
                "note: `{}` is not updated, as others can write `target/`: it is not what zex \
                 built, so do not run it; the program is `{}`",
                old.display(),
                self.path.display()
            );
        }
        if let Some((out, top)) = &self.out {
            let put = put_out(&self.path, out, top);
            self.copied.store(put.is_ok(), Ordering::Relaxed);
            if let Err(e) = put {
                eprintln!(
                    "note: the program is not copied to `{}` ({e}); it is `{}`",
                    out.display(),
                    self.path.display()
                );
            }
        }
        f(&self.path)
    }

    /// Path to show the user: the copy in `target/` if [`Exe::with`]
    /// made it, else the one in the cache. That includes the case
    /// where copying failed, since whatever is in `target/` then
    /// isn't what we built.
    pub fn shown(&self) -> &Path {
        match &self.out {
            Some((out, _)) if self.copied.load(Ordering::Relaxed) => out,
            _ => &self.path,
        }
    }

    /// Whether the cache is a temporary directory that [`Exe::done`] deletes.
    pub fn is_temp(&self) -> bool {
        self.temp.is_some()
    }

    /// The temporary cache directory, if there is one.
    pub fn temp_dir(&self) -> Option<&Path> {
        self.temp.as_deref()
    }

    /// Keeps the temporary cache directory: without its mark no later zex will sweep it
    /// ([`names::TEMP_MARK`]).
    pub fn keep(&self) {
        if let Some(t) = &self.temp {
            let _ = fs::remove_file(t.join(names::TEMP_MARK));
        }
    }

    /// Deletes the temporary cache directory, if there is one.
    pub fn done(&self) {
        if let Some(t) = &self.temp {
            let _ = fs::remove_dir_all(t);
        }
    }
}

/// Copies the program `from` the cache `to` a `target/` that isn't safe but is
/// open only to the user's group. Creates any missing level from `target/`
/// (`top`) down to the parent of `to`, and checks each with `lstat`: it has to be
/// a directory owned by the user, not a symlink. The copy is written under an
/// unguessable new name, then renamed to `to`. No `CACHEDIR.TAG` here. Anyone who
/// can write to those levels can still swap the copy later, which is why zex
/// never reads or runs it.
fn put_out(from: &Path, to: &Path, top: &Path) -> io::Result<()> {
    let dir = to.parent().ok_or(io::ErrorKind::NotFound)?;
    trust::make_dirs(dir, OWN_DIR)?;
    let levels = dir.ancestors().take_while(|d| d.starts_with(top));
    for d in levels {
        let m = fs::symlink_metadata(d)?;
        if m.is_symlink() || !m.is_dir() || !own_level(&m) {
            return Err(io::Error::other(format!(
                "`{}` is not a directory of yours",
                d.display()
            )));
        }
    }
    let tmp = trust::beside(to);
    fs::hard_link(from, &tmp).or_else(|_| copy_new(from, &tmp))?;
    let r = fs::rename(&tmp, to);
    let _ = fs::remove_file(&tmp);
    r
}

/// Whether the user owns this level.
fn own_level(m: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        trust::is_me(m.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        true
    }
}

/// Copies to a name that must not exist yet, never through a symlink.
fn copy_new(from: &Path, to: &Path) -> io::Result<()> {
    let mut a = File::open(from)?;
    let mode = a.metadata()?.permissions();
    let mut b = trust::create_new(to, 0o700)?;
    io::copy(&mut a, &mut b)?;
    b.set_permissions(mode)
}

/// Blocks until no other `zex` holds the lock. Dropping the file releases it, and
/// so does exiting or exec'ing another program. Returns `None` where the
/// filesystem has no locks.
fn held(p: &Path) -> Option<File> {
    let f = lock_file(p).ok()?;
    f.lock().ok()?;
    Some(f)
}

/// Opens a lock file ([`trust::lock_file`]).
fn lock_file(p: &Path) -> io::Result<File> {
    trust::lock_file(p)
}

/// Opens [`STAMP_LOCK`] of the output directory `real`. If it's a symlink or not a
/// regular file we stop with E1126 instead of building without a lock: a planted
/// link would let one zex delete what another is building. `NoLocks` where files
/// can't be opened for locking.
fn stamp_lock(real: &Path) -> Result<LockFile, Error> {
    let p = real.join(STAMP_LOCK);
    let odd = || {
        fs::symlink_metadata(&p)
            .ok()
            .filter(|m| !m.is_file())
            .map(|m| m.is_symlink())
    };
    let refuse = |link: bool| Error::Refused {
        code: "E1126",
        message: format!(
            "`{}` is {}, and zex does not build there without its lock",
            p.display(),
            if link { "a link" } else { "not a file" }
        ),
        help: format!("remove `{}`; zex makes the file again", p.display()),
    };
    if let Some(link) = odd() {
        return Err(refuse(link));
    }
    match lock_file(&p) {
        Ok(f) => Ok(LockFile::Open(f)),
        Err(e) => match odd() {
            Some(link) => Err(refuse(link)),
            // Opening creates the file, so this means the directory itself was missing at that
            // moment, whatever is there by now.
            None if e.kind() == io::ErrorKind::NotFound => Ok(LockFile::Gone),
            None if fs::symlink_metadata(real).is_err() => Ok(LockFile::Gone),
            None => Ok(LockFile::NoLocks),
        },
    }
}

/// Result of [`stamp_lock`].
enum LockFile {
    Open(File),
    /// The directory is gone, or was when we tried to open the file.
    Gone,
    /// Files can't be opened for locking here.
    NoLocks,
}

/// Tries to take a shared lock without blocking. Test builds (feature
/// `internal-switches`) fail it when `ZEX_DEBUG_NO_SHARED` is set, to act like a
/// filesystem that only has exclusive locks.
fn share(f: &File) -> Result<(), fs::TryLockError> {
    #[cfg(feature = "internal-switches")]
    if std::env::var_os("ZEX_DEBUG_NO_SHARED").is_some() {
        return Err(fs::TryLockError::Error(io::ErrorKind::Unsupported.into()));
    }
    f.try_lock_shared()
}

/// How long to wait for other builds in an output directory before we can delete
/// what zex made there.
const WAIT_FOR_BUILDS: Duration = Duration::from_secs(60);

/// [`WAIT_FOR_BUILDS`]. Test builds (feature `internal-switches`) can override it
/// with `ZEX_DEBUG_LOCK_WAIT`, in milliseconds, so that a build of a few seconds
/// already outlasts the wait.
fn wait_for_builds() -> Duration {
    #[cfg(feature = "internal-switches")]
    if let Some(ms) = std::env::var("ZEX_DEBUG_LOCK_WAIT")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    WAIT_FOR_BUILDS
}

/// Test builds only (feature `internal-switches`): appends a line to the file
/// `cleans` in the directory `ZEX_DEBUG_CLEAN` each time zex starts deleting the
/// contents of an output directory.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
fn debug_clean() {
    if let Some(d) = std::env::var_os("ZEX_DEBUG_CLEAN").map(PathBuf::from) {
        let f = File::options()
            .create(true)
            .append(true)
            .open(d.join("cleans"));
        let _ = f.and_then(|mut f| io::Write::write_all(&mut f, b"clean\n"));
    }
}

/// Test builds only, like [`debug_clean`]: creates `<at>.here` and blocks for as
/// long as the file `<at>` exists in `ZEX_DEBUG_CLEAN`, two minutes at most.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
fn debug_stop(at: &str) {
    let Some(d) = std::env::var_os("ZEX_DEBUG_CLEAN").map(PathBuf::from) else {
        return;
    };
    let end = std::time::Instant::now() + Duration::from_secs(120);
    while d.join(at).exists() && std::time::Instant::now() < end {
        let _ = fs::write(d.join(format!("{at}.here")), "");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Result of locking an output directory.
enum Lock {
    /// We hold it. The flag says whether we had to wait.
    Held(File, bool),
    /// No file locks here.
    NoLocks,
    /// The file we locked isn't the directory's [`STAMP_LOCK`] any more, or the
    /// directory is gone (a `zex clean` got in between). Anything checked before this
    /// has to be checked again.
    Again,
}

/// Locks the output directory `real`, shared or exclusive ([`alone`]), then checks
/// by device and inode that the locked file is still the [`STAMP_LOCK`] of `real`.
/// `zex clean` deletes that file, and a zex that was waiting on the old one would
/// end up with a lock nobody else can see.
fn take(real: &Path, shared: bool) -> Result<Lock, Error> {
    let f = match stamp_lock(real)? {
        LockFile::Open(f) => f,
        LockFile::Gone => return Ok(Lock::Again),
        LockFile::NoLocks => return Ok(Lock::NoLocks),
    };
    let Some(waited) = wait_for(&f, real, shared)? else {
        return Ok(Lock::NoLocks);
    };
    Ok(if is_lock_of(&f, real) {
        Lock::Held(f, waited)
    } else {
        Lock::Again
    })
}

/// Whether the open file `f` is still the [`STAMP_LOCK`] of `real`.
fn is_lock_of(f: &File, real: &Path) -> bool {
    let there = fs::symlink_metadata(real.join(STAMP_LOCK));
    match (f.metadata(), there) {
        (Ok(a), Ok(b)) => same_inode(&a, &b),
        _ => false,
    }
}

/// Whether both describe the same file.
fn same_inode(a: &fs::Metadata, b: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (a.dev(), a.ino()) == (b.dev(), b.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        true
    }
}

/// Takes the exclusive lock, waiting until no other zex is building in `real`.
/// Every zex holds [`STAMP_LOCK`] shared while it runs ([`own_target`]), so we
/// never delete something in use, even with two `ZEX_HOME`s sharing one `target/`.
/// Where files have no locks there's no such protection.
fn alone(real: &Path) -> Result<Lock, Error> {
    take(real, false)
}

/// Non-blocking [`alone`]: `None` if another zex
/// holds the lock.
fn alone_now(real: &Path) -> Result<Option<Lock>, Error> {
    let f = match stamp_lock(real)? {
        LockFile::Open(f) => f,
        LockFile::Gone => return Ok(Some(Lock::Again)),
        LockFile::NoLocks => return Ok(Some(Lock::NoLocks)),
    };
    match f.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(None),
        Err(fs::TryLockError::Error(_)) => return Ok(Some(Lock::NoLocks)),
    }
    Ok(Some(if is_lock_of(&f, real) {
        Lock::Held(f, false)
    } else {
        Lock::Again
    }))
}

/// Locks `f`, the lock file of `real`, shared or exclusive, waiting as
/// described at [`Waiting`]. Returns whether it had to wait, or `None` where
/// files have no locks.
fn wait_for(f: &File, real: &Path, shared: bool) -> Result<Option<bool>, Error> {
    let mut w = Waiting::new(real);
    loop {
        let r = if shared { share(f) } else { f.try_lock() };
        match r {
            Ok(()) => return Ok(Some(w.waited())),
            Err(fs::TryLockError::WouldBlock) => w.wait()?,
            Err(fs::TryLockError::Error(_)) => return Ok(None),
        }
    }
}

/// Waits for the lock of an output directory. If it's still taken on the second
/// try, 50 ms after the first, print a line saying so and why that might be. The
/// first miss stays silent because other zex processes take the lock briefly just
/// to look at the stamp ([`good_target`]). After [`WAIT_FOR_BUILDS`] we give up
/// with an error that says the same.
struct Waiting<'a> {
    real: &'a Path,
    end: std::time::Instant,
    times: usize,
}

impl Waiting<'_> {
    fn new(real: &Path) -> Waiting<'_> {
        Waiting {
            real,
            end: std::time::Instant::now() + wait_for_builds(),
            times: 0,
        }
    }

    fn waited(&self) -> bool {
        self.times > 0
    }

    /// Restarts the timeout, because we did some work ourselves in between.
    fn anew(&mut self) {
        self.end = std::time::Instant::now() + wait_for_builds();
    }

    fn wait(&mut self) -> Result<(), Error> {
        let lock = self.real.join(STAMP_LOCK);
        let why = "another zex on this `target/` (a build, a test or `zex clean`), or a test \
                   that runs zex on it with another `ZEX_HOME`";
        if std::time::Instant::now() >= self.end {
            return Err(Error::Env(format!(
                "another zex has held `{}` for a minute: {why}; give each its own \
                 `ZEX_TARGET_DIR`",
                lock.display()
            )));
        }
        self.times += 1;
        if self.times == 2 {
            eprintln!("zex waits: another zex holds `{}`: {why}", lock.display());
        }
        std::thread::sleep(Duration::from_millis(50));
        Ok(())
    }
}

/// Result of [`good_target`].
enum Good {
    /// The directory's contents are good and stay that way while this is held. `None`
    /// where files have no locks.
    Shared(Option<File>),
    /// Like [`Good::Shared`], but nothing in there may be reused: we cleaned it and
    /// wrote a new stamp, and the stamp still doesn't check out (say, on a filesystem
    /// that reports other modes than the ones we set).
    Unkept(Option<File>),
    /// The directory or the path to it changed under us; check
    /// everything again.
    Again,
}

/// Takes the shared lock on the output directory `real` once its stamp is `good`. If it
/// isn't, `clean` deletes the contents and writes a new stamp, under the exclusive lock.
///
/// The decision is made afresh from the stamp as seen **under a lock** (where files
/// have locks). A zex waiting to clean may never get the exclusive lock while others
/// build, since their shared locks can overlap forever; this way it notices when one
/// of them has cleaned, and builds alongside them. We drop the shared lock before
/// asking for the exclusive one, or two zex processes doing this would deadlock.
///
/// `look` tells whether the path to the directory is still what it was, or why
/// nothing may be done there. It's called under the lock after a wait.
fn good_target(
    real: &Path,
    good: &dyn Fn() -> bool,
    look: &dyn Fn() -> Result<bool, Error>,
    clean: &dyn Fn() -> Result<(), Error>,
) -> Result<Good, Error> {
    let mut w = Waiting::new(real);
    let mut cleaned = 0;
    // Set if the stamp is bad right after a clean, under the same lock.
    let mut unkept = false;
    // Cleans if needed. Returns whether the stamp is good afterwards.
    let made_good = || -> Result<bool, Error> {
        if good() {
            return Ok(true);
        }
        clean()?;
        Ok(good())
    };
    // No locks here, so go ahead without one.
    let no_locks = |w: &Waiting| -> Result<Good, Error> {
        if w.waited() && !look()? {
            return Ok(Good::Again);
        }
        Ok(match made_good()? {
            true => Good::Shared(None),
            false => Good::Unkept(None),
        })
    };
    loop {
        let f = match stamp_lock(real)? {
            LockFile::Open(f) => f,
            LockFile::Gone => return Ok(Good::Again),
            LockFile::NoLocks => return no_locks(&w),
        };
        // Whether `f` is still the right lock file and the path still checks out.
        let right = |w: &Waiting| Ok(is_lock_of(&f, real) && (!w.waited() || look()?));
        let shares = match share(&f) {
            Ok(()) => {
                if !right(&w)? {
                    return Ok(Good::Again);
                }
                if good() {
                    return Ok(Good::Shared(Some(f)));
                }
                if unkept {
                    return Ok(Good::Unkept(Some(f)));
                }
                if f.unlock().is_err() {
                    return Ok(Good::Again);
                }
                true
            }
            // Someone is cleaning. Look at the result once they're done.
            Err(fs::TryLockError::WouldBlock) => {
                w.wait()?;
                continue;
            }
            // Exclusive locks may still work here.
            Err(fs::TryLockError::Error(_)) => false,
        };
        #[cfg(feature = "internal-switches")]
        debug_stop("unlocked");
        match f.try_lock() {
            Ok(()) => {
                if !right(&w)? {
                    return Ok(Good::Again);
                }
                // Another zex may have cleaned since we last looked.
                if !good() {
                    // Several `ZEX_HOME`s cleaning in turns.
                    if cleaned == TRIES {
                        return Err(again(real));
                    }
                    cleaned += 1;
                    unkept = !made_good()?;
                    w.anew();
                }
                if !shares {
                    return Ok(match unkept {
                        false => Good::Shared(None),
                        true => Good::Unkept(None),
                    });
                }
                // Release it here. The next round takes the shared lock and looks
                // at the stamp again.
                drop(f);
            }
            Err(fs::TryLockError::WouldBlock) => w.wait()?,
            Err(fs::TryLockError::Error(_)) => return no_locks(&w),
        }
    }
}

#[derive(Debug)]
pub enum Error {
    /// The program uses something the native backend doesn't support yet.
    Unsupported(Vec<String>),
    /// The program generates too much code (E0439).
    TooMuch(zex_cgen::TooMuch),
    /// A problem with the machine: no C compiler, an unwritable directory.
    Env(String),
    /// The C compiler can't make every large stack frame touch its pages in order
    /// (E1101). Without that, a frame could jump over the guard page below the stack
    /// and write into other memory.
    NoProbes(String),
    /// The stack probe check fails with this user-supplied flag and passes
    /// without it (E0805).
    Flag { flag: String, why: String },
    /// The C compiler or something it spawned was killed by a signal, or it couldn't
    /// spawn something (E1131). It didn't reject any code.
    Stopped(Box<Stopped>),
    /// The C compiler rejected generated code: a bug in zex.
    Internal { file: PathBuf, output: String },
    /// The C compiler rejected a package's C file.
    UserC { file: PathBuf, output: String },
    /// The program refers to a C function or library that doesn't exist.
    Link { output: String },
    /// `[ui]` in `zex.toml`, or something it names, is unusable.
    Ui { code: &'static str, message: String },
    /// Something zex refuses to do, with its error code and a hint.
    Refused {
        code: &'static str,
        message: String,
        help: String,
    },
}

/// A file we read, with its contents.
pub type Read = (PathBuf, Vec<u8>);

fn io_err(what: &str, p: &Path, e: &io::Error) -> Error {
    Error::Env(format!("cannot {what} `{}`: {e}", p.display()))
}

/// Writes a file unless it already has this text and only this user can write to it
/// ([`read_own`]). It's a new file renamed into place, so a symlink there gets
/// replaced, never written through.
fn write(p: &Path, text: &str) -> Result<(), Error> {
    if read_own(p).is_some_and(|b| b == text.as_bytes()) {
        return Ok(());
    }
    trust::put(p, text.as_bytes()).map_err(|e| io_err("write", p, &e))
}

/// Reads a file zex wrote to a cache, provided only this user can write to it;
/// same rule as for `ZEX_HOME` ([`trust::trusted_file`]). If another user owns
/// it or others can write to it, it's treated as missing and we print that zex
/// is making it again.
pub fn read_own(p: &Path) -> Option<Vec<u8>> {
    let mut f = trust::open_nofollow(p, File::options().read(true)).ok()?;
    let m = f.metadata().ok()?;
    if let Err(why) = trust::judge(&m, false, trust::is_me) {
        not_own(p, &why);
        return None;
    }
    let mut b = Vec::new();
    io::Read::read_to_end(&mut f, &mut b).ok()?;
    Some(b)
}

/// Whether a file zex wrote to a cache exists and only this user can write
/// to it ([`read_own`]).
pub fn own_file(p: &Path) -> bool {
    match trust::trusted_file(p) {
        Ok(()) => true,
        Err(why) => {
            not_own(p, &why);
            false
        }
    }
}

/// Tells the user we're remaking a file someone else could have written.
fn not_own(p: &Path, why: &trust::Distrust) {
    if why.is_security() {
        eprintln!("zex makes `{}` again: {why}", p.display());
    }
}

/// Marks a directory as made by zex, and tells backup tools that its contents can
/// be regenerated (bford.info/cachedir).
const TAG: &str = "\
Signature: 8a477f597d28d172789f06886806bc55
# This directory was made by zex and holds only what it builds.
";

/// Mode of the directories we create in the output directory: user-only,
/// whatever the umask.
const OWN_DIR: u32 = trust::DIR_MODE;

/// Creates a directory in the output directory with this mode.
fn make_dirs(d: &Path, mode: u32) -> Result<(), Error> {
    trust::make_dirs(d, mode).map_err(|e| io_err("create", d, &e))
}

/// Why [`claim`] failed.
enum Unclaimed {
    /// The directories above, once created, aren't safe ([`open_above`]).
    Above(Error),
    /// A level we had just created is gone, because a `zex clean` deleted `target/` in
    /// the meantime. Try again.
    Gone,
    /// Anything else, with its own cause: a level that can't be created (no
    /// write permission in its parent, disk full, read-only filesystem), or
    /// a file in the way.
    Other(Error),
}

/// Creates the output directory `dir`, which didn't exist. First the
/// missing levels above it; then `above` checks every directory on the
/// path, now that they all exist. (One may have been there already, reached
/// through a `..` as in `a/new/../open/target`, or another user may have
/// just created it in a sticky directory.) Only then `dir` itself.
/// `CACHEDIR.TAG` comes last, and only if we created `dir` just now and
/// `lstat` shows a directory of this user rather than a symlink. Nobody
/// else can change the directories above it, so a link can't be slipped in
/// to redirect the write.
fn claim(dir: &Path, above: impl Fn() -> Result<(), Error>) -> Result<(), Unclaimed> {
    // Only a level that existed and vanished means another zex deleted it. Report any
    // other error as it is.
    let failed = |what: &str, p: &Path, e: io::Error| match e.kind() {
        io::ErrorKind::NotFound => Unclaimed::Gone,
        _ => Unclaimed::Other(io_err(what, p, &e)),
    };
    if let Some(up) = dir.parent().filter(|u| !u.as_os_str().is_empty()) {
        trust::make_levels(up, OWN_DIR).map_err(|e| failed("create", up, e))?;
    }
    above().map_err(Unclaimed::Above)?;
    let made = match trust::make_dir(dir, OWN_DIR) {
        Ok(()) => true,
        // Another zex created it first. Treat it like any existing one.
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
        Err(e) => return Err(failed("create", dir, e)),
    };
    let m = fs::symlink_metadata(dir).map_err(|e| failed("find", dir, e))?;
    if made && trust::judge(&m, true, trust::is_me).is_ok() {
        // For backup tools. Written without the lock, so a concurrent `zex
        // clean` of `target/` may delete it. That's fine: nothing zex
        // reads depends on it.
        let _ = write(&dir.join(names::TAG_FILE), TAG);
    }
    Ok(())
}

/// Identifies a directory in the copy of its stamp: device, inode and
/// creation time in nanoseconds. The time is needed because ext4 hands the
/// inode of a deleted directory to the next one created, so a copy put back
/// in its place could get the same inode. `-` where the filesystem doesn't
/// record creation times.
fn dir_id(p: &Path) -> Option<String> {
    let m = fs::symlink_metadata(p).ok().filter(|m| m.is_dir())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let made = m.created().ok();
        let made = made.and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok());
        let made = made.map_or("-".into(), |d| d.as_nanos().to_string());
        Some(format!("{} {} {made}", m.dev(), m.ino()))
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        Some(String::new())
    }
}

/// Contents of the stamp copy in `ZEX_HOME/targets` for `real`: the 32 bytes, a
/// line with the directory's [`dir_id`], then its path, so that copies whose
/// directory is gone can be found ([`trim_targets`]).
fn stamp_copy(stamp: &[u8], id: &str, real: &Path) -> Vec<u8> {
    let mut kept = stamp.to_vec();
    kept.extend(format!("{id}\n").bytes());
    kept.extend(real.as_os_str().as_encoded_bytes());
    kept
}

/// Splits a [`stamp_copy`] into stamp, [`dir_id`] and directory.
fn read_copy(kept: &[u8]) -> Option<(&[u8], &str, PathBuf)> {
    let (stamp, rest) = (kept.get(..32)?, kept.get(32..)?);
    let n = rest.iter().position(|b| *b == b'\n')?;
    let id = std::str::from_utf8(&rest[..n]).ok()?;
    let place = &rest[n + 1..];
    #[cfg(unix)]
    let place = {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(place))
    };
    #[cfg(not(unix))]
    let place = PathBuf::from(std::str::from_utf8(place).ok()?);
    Some((stamp, id, place))
}

/// Whether the directory a copy in `ZEX_HOME/targets` belongs to still exists,
/// unchanged and with that stamp.
fn still_stamped(kept: &[u8]) -> bool {
    let Some((stamp, id, at)) = read_copy(kept) else {
        return false;
    };
    let here = trust::read_trusted(&at.join(STAMP)).ok();
    here.as_deref() == Some(stamp) && dir_id(&at).as_deref() == Some(id)
}

/// Deletes stamp copies whose directory is gone or has another stamp; otherwise
/// `ZEX_HOME/targets` would grow with every project and every `zex clean`. Runs
/// when `ZEX_HOME/build` is trimmed and when a stamp is made. A copy that another
/// zex rewrites in the meantime is left alone. Deleting one too early costs a full
/// rebuild of that `target/`.
pub(crate) fn trim_targets(targets: &Path) {
    for e in fs::read_dir(targets).into_iter().flatten().flatten() {
        let name = e.file_name();
        let name = name.to_str().unwrap_or_default();
        // Only touch files zex made.
        if name.len() != 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let p = e.path();
        let Ok(kept) = trust::read_trusted(&p) else {
            continue;
        };
        if !still_stamped(&kept) && trust::read_trusted(&p).ok() == Some(kept) {
            let _ = fs::remove_file(&p);
        }
    }
}

/// Makes sure we never read anything in the output directory that this user's
/// zex didn't write there. A project can ship with a `target/` (in a tarball,
/// or checked into the repository), and its objects would get linked if their
/// names matched, which they can: names are the same on every machine. So the
/// directory gets a stamp of 32 random bytes, and `ZEX_HOME/targets` keeps a
/// copy of it, named by a hash of the directory's real path. If either is
/// missing or they differ, we delete what zex made in the directories it
/// reads back, going by name and touching nothing else ([`forget`]), and
/// write a new stamp. Whoever ships a `target/` can't know the stamp on the
/// machine that builds it.
///
/// We never delete through a symlink, and never because of what a directory
/// contains (a `CACHEDIR.TAG` can be shipped too). If `target`, a directory
/// between it and what zex makes, or one the user named on the way to `target`
/// ([`above`]) is a symlink and the stamp doesn't match, that's an error, and
/// nothing is deleted or written. A link the user made to a directory carrying
/// their stamp is fine.
///
/// If another user owns one of the directories on the way, or others
/// can write to it, that's E1125. The stamp copy is deleted as well:
/// this user wasn't the only one who could write there, so the
/// contents get deleted and rebuilt once the modes are fixed. zex
/// never changes the modes. The sticky bit doesn't help here, since
/// others could still add files.
///
/// Returns whether the contents of the output directory may be reused. They may not
/// if `ZEX_HOME` can't hold the stamp copy.
pub fn own_target(o: &Options) -> Result<bool, Error> {
    // Start over if another zex had the exclusive lock, or `zex clean` deleted the
    // directory in the meantime.
    for _ in 0..TRIES {
        if let Some(reuse) = own_target_once(o)? {
            return Ok(reuse);
        }
    }
    Err(again(&o.cache_dir))
}

/// Decides where to build and cache for `o` ([`Options::cache_dir`]), before
/// anything is read:
///
/// - `target/` (`target_dir`), if the path to it is safe ([`trust::chain`]) and
///   so is every directory zex uses in it that already exists;
/// - otherwise `ZEX_HOME/cache/<key>`. The key covers the real path of `target/`
///   and the device and inode of its parent; [`PROJECT`] in there records both.
///   We print a note once, when the directory is created;
/// - if `ZEX_HOME` is unusable too, a fresh temporary directory only the user can
///   access. Nothing is reused, and it's deleted once we're done with the program
///   ([`Exe::done`]);
/// - E1125 only if even that can't be created.
///
/// Outside the first case nothing is read or run from `target/`, since whoever can
/// write there could have planted anything. Its stamp copy is deleted, so once it's
/// safe again its contents get deleted and rebuilt. The executable is copied there
/// only if every unsafe level is the user's own and open just to their group
/// ([`Moved::copy`]). `umask 002` causes exactly that, so the note is then short,
/// says how to fix it, and is the only one even if `ZEX_HOME` is out for the same
/// reason.
pub fn place(o: &mut Options) -> Result<(), Error> {
    o.cache_dir = o.target_dir.clone();
    o.moved = None;
    // Look before creating anything. The check walks missing components by
    // name, so it also covers a level the path only reaches once it exists
    // (`new/../shared/t`). Missing levels are then created only where
    // that's safe ([`claim`]).
    let bad = unsafe_levels(o);
    let Some(first) = bad.first() else {
        return Ok(());
    };
    let copy = bad.iter().all(trust::Unsafe::group_only_mine);
    let home_bad = if copy && o.home.is_absolute() {
        trust::chain(&o.home)
    } else {
        Vec::new()
    };
    let both = !home_bad.is_empty() && home_bad.iter().all(trust::Unsafe::group_only_mine);
    if both {
        // The note below covers it.
        shared::do_not_warn();
    }
    forget_copy(&o.home, &o.target_dir);
    let mut moved = Moved {
        at: first.at.clone(),
        why: first.why.of(&first.at),
        levels: bad.iter().map(|u| u.at.clone()).collect(),
        copy,
        temp: false,
    };
    let target = trust::name(&o.target_dir);
    let why = moved.why.clone();
    let home = home_cache(&o.home, &o.target_dir);
    let racing = home.as_ref().err() == Some(&NoCache::Racing);
    if let Ok((dir, new)) = home {
        if new && copy {
            eprintln!(
                "note: zex builds in `{}`, not in `{target}`: {why}, which is usual with \
                 umask 002; `zex build` still puts the program in `{target}` (said once for \
                 this project)\n  = help: {} ends this; if somebody else is in that group, \
                 run programs with `zex run`",
                trust::name(&dir),
                trust::chmod(Chmod::Group, &moved.levels)
            );
        } else if new {
            eprintln!(
                "note: zex builds in `{}`, not in `{target}`: {why}; programs stay there: \
                 set `ZEX_TARGET_DIR` to a directory of your own to have them elsewhere \
                 (said once for this project)",
                trust::name(&dir)
            );
        }
        o.cache_dir = dir;
        o.moved = Some(moved);
        return Ok(());
    }
    match trust::fresh_temp_named(names::TEMP_PREFIX).and_then(|d| hold_temp(&d).map(|()| d)) {
        Ok(dir) => {
            if let Some(base) = dir.parent() {
                sweep_temps(base, &dir);
            }
            if both {
                let home = home_bad.iter().map(|u| u.at.clone());
                let mut all: Vec<PathBuf> = moved.levels.iter().cloned().chain(home).collect();
                all.sort();
                all.dedup();
                eprintln!(
                    "note: zex keeps nothing between builds: {why}, which is usual with \
                     umask 002; `zex build` still puts the program in `{target}`\n  = help: \
                     {} ends this; if somebody else is in that group, run programs with \
                     `zex run`",
                    trust::chmod(Chmod::Group, &all)
                );
            } else if racing {
                eprintln!(
                    "note: zex builds in a new temporary directory `{}`: `{target}` cannot \
                     be used ({why}), and another zex is making this project's cache in \
                     `ZEX_HOME` just now; nothing of this build is kept",
                    trust::name(&dir)
                );
            } else {
                eprintln!(
                    "note: zex builds in a new temporary directory `{}`: neither `{target}` \
                     ({why}) nor `ZEX_HOME` can be used, so nothing is kept between builds",
                    trust::name(&dir)
                );
            }
            moved.temp = true;
            o.cache_dir = dir;
            o.moved = Some(moved);
            Ok(())
        }
        Err(_) => Err(open_to_others(&first.at, &first.why)),
    }
}

/// Takes a shared lock on the new temporary cache `dir` for the life of
/// this process, then marks it as deletable ([`names::TEMP_MARK`]). A mark
/// with nobody holding the lock was left by a zex that's gone
/// ([`sweep_temps`]). Where files have no locks we don't mark anything, so
/// nothing ever gets swept.
fn hold_temp(dir: &Path) -> Result<(), String> {
    static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());
    let fail = |e: io::Error| {
        let _ = fs::remove_dir_all(dir);
        format!("cannot use `{}`: {e}", dir.display())
    };
    let f = lock_file(&dir.join(STAMP_LOCK)).map_err(fail)?;
    if f.try_lock_shared().is_ok() {
        HELD.lock().unwrap_or_else(|e| e.into_inner()).push(f);
        trust::put(&dir.join(names::TEMP_MARK), b"").map_err(fail)?;
    }
    Ok(())
}

/// Deletes temporary caches in `base` that a killed zex left behind, e.g. after
/// Ctrl-C while `zex run` waited for the program. `base` is `TMPDIR`, and
/// [`trust::fresh_temp`] found the path to it safe. `new` is skipped. To qualify, an
/// entry must have a name zex gives ([`names::is_temp`]), be a directory and not a
/// symlink (`lstat`), belong to this user, be 0700, and have its mark
/// ([`names::TEMP_MARK`], a file of this user) with nobody holding its lock. One
/// that was kept has no mark. Goes by zex's own names ([`clean`]), and the directory
/// itself goes only if nothing else is left in it.
fn sweep_temps(base: &Path, new: &Path) {
    for e in fs::read_dir(base).into_iter().flatten().flatten() {
        let d = e.path();
        if d != new && may_sweep(&d) {
            let _ = clean(&d);
        }
    }
}

/// Whether [`sweep_temps`] may clean `d`: named like a temporary cache
/// ([`names::is_temp`]), a directory and not a symlink (`lstat`), owned
/// by this user, 0700, marked ([`names::TEMP_MARK`], a file of this
/// user), and its lock is free, meaning the zex that made it is gone.
/// Changes nothing in `d` except creating a missing lock file, and
/// releases the lock right away.
fn may_sweep(d: &Path) -> bool {
    let name = d.file_name().and_then(|n| n.to_str()).unwrap_or_default();
    if !names::is_temp(name) {
        return false;
    }
    let Ok(m) = fs::symlink_metadata(d) else {
        return false;
    };
    if !m.is_dir() || !own_level(&m) || !only_owner(&m) {
        return false;
    }
    let marked =
        fs::symlink_metadata(d.join(names::TEMP_MARK)).is_ok_and(|m| m.is_file() && own_level(&m));
    if !marked {
        return false;
    }
    let Ok(f) = lock_file(&d.join(STAMP_LOCK)) else {
        return false;
    };
    f.try_lock().is_ok()
}

/// Whether the mode is 0700.
fn only_owner(m: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.mode() & 0o777 == 0o700
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        true
    }
}

/// What makes the `target/` of `o` unsafe ([`place`]): levels of the path to it
/// ([`trust::chain`]), plus any existing directory inside that zex uses or deletes
/// under and that another user owns or others can write to. Those are [`levels`]
/// and the ones [`judge_levels`] checks for every machine and profile. Symlinks in
/// there are left to [`own_target`].
fn unsafe_levels(o: &Options) -> Vec<trust::Unsafe> {
    let t = &o.cache_dir;
    let mut bad = trust::chain(t);
    let mut all = levels(o);
    all.extend(target::NAMES.iter().map(|n| t.join(n)));
    all.extend(profiles(t));
    all.sort();
    all.dedup();
    for p in all.into_iter().filter(|p| p != t) {
        let Ok(m) = fs::symlink_metadata(&p) else {
            continue;
        };
        if m.is_symlink() {
            continue;
        }
        match trust::judge(&m, true, trust::is_me) {
            Err(why) if why.is_security() => bad.push(trust::Unsafe {
                at: p,
                why,
                owner: owner(&m),
            }),
            _ => {}
        }
    }
    bad
}

/// Owner's uid.
fn owner(m: &fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(m.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        None
    }
}

/// Deletes the stamp copy of directory `t` from `ZEX_HOME/targets`.
fn forget_copy(home: &Path, t: &Path) {
    let Ok(real) = t.canonicalize() else {
        return;
    };
    let name = zex_pkg::sha256::hex(real.as_os_str().as_encoded_bytes());
    if let Some(d) = shared::kept_dir(home, "targets") {
        let _ = fs::remove_file(d.join(name));
    }
}

/// File in each `ZEX_HOME/cache` directory that says which project it
/// belongs to: the real path of `target/`, and the device and inode of its
/// parent ([`cache_key`]).
pub(crate) const PROJECT: &str = names::PROJECT;

/// Directory name in `ZEX_HOME/cache` for the output directory `t`, and
/// the contents of its [`PROJECT`] file: the real path of `t` (resolved
/// up to the nearest level that exists, the rest as written) and the
/// device and inode of that level. A project that was moved or renamed,
/// or a different one in the same place, therefore gets a different key,
/// and so do machines that share a `ZEX_HOME`. Below the nearest existing
/// level the path is resolved by name, `..` included, because zex will
/// create directories there, not links: `new/../open/t` is `open/t`. If
/// `t` ends in `..`, it's resolved to where it points. `None` if it has
/// no last component.
fn cache_key(t: &Path) -> Option<(String, Vec<u8>)> {
    use std::path::Component;
    let abs = std::path::absolute(t).ok()?;
    if abs.ends_with(Component::ParentDir) {
        let real = abs.canonicalize().ok()?;
        return real.file_name().is_some().then(|| cache_key(&real))?;
    }
    let name = abs.file_name()?.to_owned();
    let parts: Vec<Component> = abs.parent()?.components().collect();
    let (real, rest) = (1..=parts.len()).rev().find_map(|k| {
        let up: PathBuf = parts[..k].iter().collect();
        up.canonicalize().ok().map(|r| (r, &parts[k..]))
    })?;
    let mut path = real;
    for c in rest {
        match c {
            Component::Normal(n) => path.push(n),
            Component::ParentDir => {
                path.pop();
            }
            _ => {}
        }
    }
    // The nearest level that exists: `real`, or one above it after a `..`.
    let id = path.ancestors().find_map(dir_id)?;
    path.push(name);
    let mut record = escaped(path.as_os_str().as_encoded_bytes());
    record.extend(format!("\n{id}\n").bytes());
    Some((zex_pkg::sha256::hex(&record), record))
}

/// Encodes a path for the first line of a [`PROJECT`] file. `\` and control bytes,
/// newlines above all, become `\xHH`, so the path always fits on one line.
/// [`unescaped`] reverses it.
fn escaped(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    for &c in b {
        if c == b'\\' || c < 0x20 || c == 0x7f {
            out.extend(format!("\\x{c:02x}").bytes());
        } else {
            out.push(c);
        }
    }
    out
}

/// Reverses [`escaped`]; `None` if `e` isn't valid output of it.
fn unescaped(e: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(e.len());
    let mut i = 0;
    while i < e.len() {
        match e[i] {
            b'\\' => {
                let hex = std::str::from_utf8(e.get(i + 1..i + 4)?)
                    .ok()?
                    .strip_prefix('x')?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 4;
            }
            c if c < 0x20 || c == 0x7f => return None,
            c => {
                out.push(c);
                i += 1;
            }
        }
    }
    Some(out)
}

/// The `ZEX_HOME/cache` directory for the output directory `t`, created if missing
/// (then `true`) along with its [`PROJECT`] file. `ZEX_HOME/cache` gets a
/// `CACHEDIR.TAG`. Fails if `ZEX_HOME` is unusable ([`shared::kept_dir`]) or the
/// directory isn't one zex made for `t`.
fn home_cache(home: &Path, t: &Path) -> Result<(PathBuf, bool), NoCache> {
    let cache = shared::kept_dir(home, "cache").ok_or(NoCache::Unusable)?;
    let tag = cache.join(names::TAG_FILE);
    if trust::read_trusted(&tag).ok().as_deref() != Some(TAG.as_bytes()) {
        let _ = trust::put(&tag, TAG.as_bytes());
    }
    let (key, record) = cache_key(t).ok_or(NoCache::Unusable)?;
    let dir = cache.join(key);
    let project = dir.join(PROJECT);
    if fs::symlink_metadata(&dir).is_err() {
        #[cfg(feature = "internal-switches")]
        cache_race(&dir);
        match trust::new_own_dir(&dir) {
            Ok(()) => {}
            // Another zex is still setting this one up; don't use it half-made.
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Err(NoCache::Racing),
            Err(_) => return Err(NoCache::Unusable),
        }
        trust::put(&project, &record).map_err(|_| NoCache::Unusable)?;
        trim_caches(&cache);
        return Ok((dir, true));
    }
    trust::trusted_dir(&dir).map_err(|_| NoCache::Unusable)?;
    match trust::read_trusted(&project) {
        Ok(r) if r == record => {}
        // A zex was killed before writing it.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            trust::put(&project, &record).map_err(|_| NoCache::Unusable)?
        }
        _ => return Err(NoCache::Unusable),
    }
    Ok((dir, false))
}

/// Test builds only (feature `internal-switches`): with `ZEX_DEBUG_CACHE_RACE`
/// set, pretends that another zex created the cache directory just now,
/// between our check and the `mkdir`. The `zex` we ship, debug or release,
/// doesn't have this switch.
#[cfg(feature = "internal-switches")]
#[doc(hidden)]
fn cache_race(dir: &Path) {
    if std::env::var_os("ZEX_DEBUG_CACHE_RACE").is_some() {
        let _ = trust::new_own_dir(dir);
    }
}

/// Why a project gets no cache in `ZEX_HOME` ([`home_cache`]).
#[derive(PartialEq)]
enum NoCache {
    /// `ZEX_HOME` is unusable, or the directory there isn't one zex made
    /// for this project.
    Unusable,
    /// Another zex created the directory between our check
    /// and the `mkdir`.
    Racing,
}

/// Deletes directories in `ZEX_HOME/cache` (`cache`) whose project was
/// moved, renamed or deleted: the place named in their [`PROJECT`] file
/// now has another key, and the directory that contained `target/` no
/// longer exists on this machine. So a project that's put back in the same
/// place keeps its old cache. Machines aren't meant to share a `ZEX_HOME`
/// for the cache. If another zex holds one we don't wait, it just stays.
/// Goes by zex's own names only ([`remove_cache`]). Runs whenever a
/// directory is created in there.
fn trim_caches(cache: &Path) {
    for e in fs::read_dir(cache).into_iter().flatten().flatten() {
        let name = e.file_name();
        let name = name.to_str().unwrap_or_default();
        if name.len() != 64 || !name.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let dir = e.path();
        let Ok(record) = trust::read_trusted(&dir.join(PROJECT)) else {
            continue;
        };
        let Some(n) = record.iter().position(|b| *b == b'\n') else {
            continue;
        };
        let Some(t) = unescaped(&record[..n]) else {
            continue;
        };
        let t = path_of(&t);
        let gone = t.parent().is_some_and(|up| {
            fs::symlink_metadata(up).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        });
        if gone && cache_key(&t).is_none_or(|(k, _)| k != name) {
            let _ = remove_cache(&dir);
        }
    }
}

/// Turns bytes stored in a file back into a path.
fn path_of(b: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(OsStr::from_bytes(b))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(b).into_owned())
    }
}

/// Deletes a directory in `ZEX_HOME/cache` the way `zex clean` deletes `target/`:
/// by zex's own names ([`clean`]; the [`PROJECT`] file has one), then the
/// directory itself if nothing else is left. If another zex holds the lock it does
/// nothing, and doesn't wait.
fn remove_cache(dir: &Path) -> Result<Cleaned, Error> {
    for _ in 0..TRIES {
        if let Some(c) = clean_once(dir, false)? {
            return Ok(c);
        }
    }
    Err(again(dir))
}

/// How many times we retry when other zex processes keep changing an output
/// directory under us.
const TRIES: usize = 5;

/// The error for when we run out of retries.
fn again(t: &Path) -> Error {
    Error::Env(format!(
        "other zex removed or locked `{}` each of the {TRIES} times zex looked at it; \
         run zex again when they are done",
        t.display()
    ))
}

/// One attempt at [`own_target`]; `None` means try again.
fn own_target_once(o: &Options) -> Result<Option<bool>, Error> {
    static DONE: Mutex<Vec<(PathBuf, bool)>> = Mutex::new(Vec::new());
    static HELD: Mutex<Vec<File>> = Mutex::new(Vec::new());
    let t = &o.cache_dir;
    // Anyone who can swap `target/` may have done so already, so forget
    // its stamp as well.
    let open = || -> Result<(), Error> {
        let Some((up, why)) = open_above(t) else {
            return Ok(());
        };
        let err = open_above_error(t, &up, &why);
        let real = t.canonicalize().ok();
        let name = real.map(|r| zex_pkg::sha256::hex(r.as_os_str().as_encoded_bytes()));
        if let Some(c) = name.and_then(|n| Some(shared::kept_dir(&o.home, "targets")?.join(n))) {
            let _ = fs::remove_file(c);
        }
        Err(err)
    };
    open()?;
    let up = above(t).into_iter().find(|p| is_link(p));
    // Only create a directory that didn't exist. Never write into an
    // existing one before we know whose it is, nor through a symlink
    // on the way to it.
    if fs::symlink_metadata(t).is_err() {
        if let Some(l) = &up {
            return Err(linked(l, t));
        }
        // `claim` checks the path again once the missing levels exist. If a `zex clean`
        // saw the new directory and deleted it (two cleans and two runs can do that),
        // start over and create it again.
        match claim(t, open) {
            Ok(()) => {}
            Err(Unclaimed::Gone) => return Ok(None),
            Err(Unclaimed::Above(e) | Unclaimed::Other(e)) => return Err(e),
        }
    }
    let link = up.or_else(|| levels(o).into_iter().find(|p| is_link(p)));
    let real = match t.canonicalize() {
        Ok(r) => r,
        Err(_) if link.is_some() => return Err(linked(&link.unwrap_or_default(), t)),
        // A `zex clean` just deleted it; create it again.
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(io_err("find", t, &e)),
    };
    let name = zex_pkg::sha256::hex(real.as_os_str().as_encoded_bytes());
    // A temporary cache is brand new and never reused, so it gets no
    // stamp copy. That also keeps us from ever calling [`alone`] on it:
    // we already hold its lock ([`hold_temp`]) and would wait on
    // ourselves for a minute.
    let temp = o.moved.as_ref().is_some_and(|m| m.temp);
    let copy = shared::kept_dir(&o.home, "targets")
        .filter(|_| !temp)
        .map(|d| d.join(name));
    // Others could have planted anything here, including before now.
    // Forget the stamp copy so that the contents get deleted and rebuilt
    // once the modes are fixed.
    let others = || -> Result<(), Error> {
        let Some((at, why)) = untrusted(o) else {
            return Ok(());
        };
        if let Some(c) = &copy {
            let _ = fs::remove_file(c);
        }
        Err(open_to_others(&at, &why))
    };
    others()?;
    let mut done = DONE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, reuse)) = done.iter().find(|d| d.0 == real) {
        return Ok(Some(*reuse));
    }
    let stamp = real.join(STAMP);
    // Keep the shared lock until we exit. A zex with a different stamp then waits
    // before deleting what we build ([`good_target`]).
    let hold = |f: File| HELD.lock().unwrap_or_else(|e| e.into_inner()).push(f);
    let Some(copy) = &copy else {
        if let Some(l) = &link {
            return Err(linked(l, t));
        }
        match take(&real, true)? {
            Lock::Held(f, false) => hold(f),
            Lock::NoLocks => {}
            // We had to wait, so check what the other zex did.
            Lock::Held(_, true) | Lock::Again => return Ok(None),
        }
        done.push((real, false));
        return Ok(Some(false));
    };
    let same = || {
        let here = trust::read_trusted(&stamp).ok()?;
        let kept = trust::read_trusted(copy).ok()?;
        let (kept, id, at) = read_copy(&kept)?;
        (here == kept && at == real && Some(id) == dir_id(&real).as_deref()).then_some(())
    };
    // Read without the lock: we don't create even a lock file where a link leads.
    // If a zex is cleaning there through the real path right now, this fails and
    // the next run won't.
    if same().is_none() {
        if let Some(l) = &link {
            return Err(linked(l, t));
        }
    }
    let links = || {
        let up = above(t).into_iter().find(|p| is_link(p));
        up.or_else(|| levels(o).into_iter().find(|p| is_link(p)))
    };
    let look = || -> Result<bool, Error> {
        open()?;
        others()?;
        Ok(links() == link && t.canonicalize().is_ok_and(|r| r == real))
    };
    let clean = || -> Result<(), Error> {
        if let Some(l) = &link {
            return Err(linked(l, t));
        }
        #[cfg(feature = "internal-switches")]
        debug_clean();
        forget(&real)?;
        let new = trust::random();
        trust::put_mode(&stamp, &new, 0o600).map_err(|e| io_err("write", &stamp, &e))?;
        if let Some(id) = dir_id(&real) {
            let kept = stamp_copy(&new, &id, &real);
            trust::put_mode(copy, &kept, 0o600).map_err(|e| io_err("write", copy, &e))?;
            // Don't check all the copies for every new stamp, just for a few.
            if copy.to_str().is_some_and(|n| n.ends_with('0')) {
                trim_targets(copy.parent().unwrap_or(copy));
            }
        }
        Ok(())
    };
    let (f, reuse) = match good_target(&real, &|| same().is_some(), &look, &clean)? {
        Good::Shared(f) => (f, true),
        Good::Unkept(f) => (f, false),
        Good::Again => return Ok(None),
    };
    f.into_iter().for_each(hold);
    done.push((real, reuse));
    Ok(Some(reuse))
}

/// First directory on the way to what zex makes for `o` that another user owns
/// or others can write to, and why. Any link there is the user's own, so we
/// check what it points to.
fn untrusted(o: &Options) -> Option<(PathBuf, trust::Distrust)> {
    levels(o).into_iter().find_map(|p| {
        let m = fs::metadata(&p).ok()?;
        let why = trust::judge(&m, true, trust::is_me).err()?;
        why.is_security().then_some((p, why))
    })
}

/// E1125 for a directory in the output directory that another user owns or others
/// can write to. zex never changes the modes.
fn open_to_others(at: &Path, why: &trust::Distrust) -> Error {
    let help = match why {
        trust::Distrust::Owner(_) => format!(
            "remove `{}`, or set `ZEX_TARGET_DIR` to an empty directory of your own",
            at.display()
        ),
        _ => format!(
            "{} makes it usable; what others could have put there is then removed and built \
             again",
            trust::chmod(Chmod::Others, &[at.to_path_buf()])
        ),
    };
    Error::Refused {
        code: "E1125",
        message: format!(
            "zex neither builds nor removes anything in `{}`: {why}",
            at.display()
        ),
        help,
    }
}

/// Refuses `zex build --pgo` with E1128 when the cache isn't in `target/`
/// ([`place`]). The command is the user's, and it may reach the program
/// in `target/` by some route other than its plain name (a script, `sh
/// -c`, `target/release/../release/a`), where anyone who can write there
/// could have planted another program. We can't tell what a command will
/// run, so we run none.
pub fn pgo_refused(o: &Options) -> Option<Error> {
    let m = o.moved.as_ref()?;
    let help = if m.copy {
        format!(
            "{} makes `{}` safe (with umask 002 the group can write every new directory), \
             or set `ZEX_TARGET_DIR` to a directory of your own that nobody else can write",
            trust::chmod(Chmod::Group, &m.levels),
            o.target_dir.display()
        )
    } else {
        format!(
            "make `{}` safe (`chmod go-w` on the directories that others can write, from \
             `{}`), or set `ZEX_TARGET_DIR` to a directory of your own that nobody else can \
             write",
            o.target_dir.display(),
            m.at.display()
        )
    };
    Some(Error::Refused {
        code: "E1128",
        message: format!(
            "`--pgo` runs a command, and zex does not build in `{}`: {}, so the \
             command could start a program that someone else put there",
            o.target_dir.display(),
            m.why
        ),
        help,
    })
}

/// First unsafe level strictly above the output directory `t`, and why.
/// [`trust::chain`] walks from `/` down using `lstat`, and judges links
/// and the entries of sticky directories by their owner. Whoever can write
/// to such a level could swap `target/` for another directory, even
/// between our checks and what we do next. `t` itself and what zex uses
/// inside it are checked along with the build's own levels
/// ([`untrusted`]). Known limit: zex works with paths, not with a
/// directory handle it keeps open.
fn open_above(t: &Path) -> Option<(PathBuf, trust::Distrust)> {
    let real = t.canonicalize().ok();
    trust::chain(t)
        .into_iter()
        .find(|u| Some(&u.at) != real.as_ref())
        .map(|u| (u.at, u.why))
}

/// E1125 for a directory above the output directory `t` that others can write to
/// or another user owns.
fn open_above_error(t: &Path, up: &Path, why: &trust::Distrust) -> Error {
    let elsewhere = "set `ZEX_TARGET_DIR` to a directory in a place that only you can write";
    let help = match why {
        // The link's owner can repoint it at any time, in `/tmp` too, even while
        // zex is writing there.
        trust::Distrust::Owner(_) if is_link(up) => format!(
            "use a path without the link `{}` (in `ZEX_TARGET_DIR` too): its owner can make \
             it lead elsewhere at any time",
            up.display()
        ),
        // Say what's wrong first, then give the most common case
        // as an example.
        trust::Distrust::Owner(_) => format!(
            "a directory above target/ belongs to another user (for example root in a \
             container building a project of another user): build as the user who owns \
             `{}`, or set `ZEX_TARGET_DIR` to a directory of your own",
            up.display()
        ),
        _ => format!(
            "{} makes it usable, or {} so that others cannot rename what is yours there, or \
             {elsewhere}",
            trust::chmod(Chmod::Others, &[up.to_path_buf()]),
            trust::chmod(Chmod::Sticky, &[up.to_path_buf()])
        ),
    };
    Error::Refused {
        code: "E1125",
        message: format!(
            "zex neither builds nor removes anything in `{}`: `{}` above it: {why}",
            t.display(),
            up.display()
        ),
        help,
    }
}

/// Whether `p` itself is a symlink.
fn is_link(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink())
}

/// Directories the user named on the way to the output directory `t`,
/// outermost first: each component of a path that is relative to the
/// current directory or lies below it. A package can ship with `sub ->
/// ../other`, and `zex build sub` would then write wherever that points.
/// `ZEX_TARGET_DIR` is the user's explicit choice, so its components
/// aren't checked. Neither are directories above the current one (on macOS
/// `/tmp` is a link).
fn above(t: &Path) -> Vec<PathBuf> {
    if std::env::var_os("ZEX_TARGET_DIR").is_some_and(|d| !d.is_empty()) {
        return Vec::new();
    }
    let here = if t.is_absolute() {
        match std::env::current_dir() {
            Ok(c) => Some(c),
            Err(_) => return Vec::new(),
        }
    } else {
        None
    };
    let mut all: Vec<PathBuf> = t
        .ancestors()
        .skip(1)
        .filter(|a| match &here {
            None => !a.as_os_str().is_empty(),
            Some(c) => a.starts_with(c) && a != c,
        })
        .map(Path::to_path_buf)
        .collect();
    all.reverse();
    all
}

/// The directories from the output directory down to the ones zex
/// creates for this build.
fn levels(o: &Options) -> Vec<PathBuf> {
    let t = &o.cache_dir;
    let mut all = vec![t.clone()];
    all.extend(o.target.iter().map(|m| t.join(m)));
    let top = o.top();
    all.extend([
        top.clone(),
        top.join(names::GEN_C),
        o.gen_dir(),
        top.join(names::GEN_O),
        o.pgo_dir(),
    ]);
    all
}

/// E1123: `at`, between the output directory `t` and what zex makes, is a symlink
/// and the stamp doesn't match.
fn linked(at: &Path, t: &Path) -> Error {
    let to = at
        .canonicalize()
        .or_else(|_| fs::read_link(at))
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    // Never suggest deleting what the link points to: zex
    // didn't make that.
    let help = if t.starts_with(at) {
        format!(
            "remove the link `{}`, or set `ZEX_TARGET_DIR` to an empty directory of your own",
            at.display()
        )
    } else {
        format!(
            "remove the link `{}`; zex makes the directory again",
            at.display()
        )
    };
    Error::Refused {
        code: "E1123",
        message: format!(
            "`{}` is a link to `{to}`, and zex of this user did not make what is there",
            at.display()
        ),
        help,
    }
}

/// Checks every level zex deletes under in the output directory `t` before
/// anything is deleted: `t` itself and the machine and profile directories. If
/// another user owns one or others can write to it, a directory below could be
/// swapped for a symlink while we're deleting its contents, so that's E1125. The
/// directories zex creates in there are checked along the way
/// ([`names::clear`]), the ones above `t` beforehand ([`open_above`]). A level
/// that disappeared since it was listed (another `zex clean`) has nothing left
/// to delete and isn't an error; `zex clean` will find `t` gone when it takes
/// the lock, and be done.
fn judge_levels(t: &Path) -> Result<(), Error> {
    let real_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let machines = target::NAMES.iter().map(|n| t.join(n));
    let all = std::iter::once(t.to_path_buf())
        .chain(machines.filter(|d| real_dir(d)))
        .chain(profiles(t));
    for d in all {
        let m = match fs::symlink_metadata(&d) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io_err("find", &d, &e)),
        };
        match trust::judge(&m, true, trust::is_me) {
            Ok(()) => {}
            Err(why) if why.is_security() => return Err(open_to_others(&d, &why)),
            Err(why) => {
                return Err(Error::Env(format!(
                    "zex removes nothing in `{}`: {why}",
                    d.display()
                )))
            }
        }
    }
    Ok(())
}

/// Profile directories of every machine in the output directory `t`. Real
/// directories only, no symlinks.
fn profiles(t: &Path) -> Vec<PathBuf> {
    let real_dir = |p: &Path| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir());
    let tops = std::iter::once(t.to_path_buf()).chain(target::NAMES.iter().map(|n| t.join(n)));
    let mut all = Vec::new();
    for top in tops.filter(|d| real_dir(d)) {
        for profile in ["debug", "release"] {
            let d = top.join(profile);
            if real_dir(&d) {
                all.push(d);
            }
        }
    }
    all
}

/// Deletes what zex made in the output directory `t`, in those
/// directories of each profile and machine that zex reads back
/// ([`names::MADE`]). Only files and links whose names zex gives out
/// ([`names::named`]) go, then the directories left empty; anything else
/// stays, whichever directory it's in. Symlinks are never followed. One
/// sitting where a zex directory should be is itself deleted, one in
/// place of a profile or machine directory is left alone. If something
/// with a zex name isn't a file or link, or is still there afterwards,
/// that's an error (E1127) and nothing there is used.
fn forget(t: &Path) -> Result<(), Error> {
    judge_levels(t)?;
    for d in profiles(t) {
        for (m, kind) in names::MADE {
            names::clear(&d.join(m), kind)?;
            #[cfg(feature = "internal-switches")]
            debug_stop("half");
        }
    }
    Ok(())
}

/// Whether an object exists as a regular file that only this user can
/// write to ([`own_file`]). A symlink in its place is deleted and the
/// object gets rebuilt.
fn have(obj: &Path) -> bool {
    match fs::symlink_metadata(obj) {
        Ok(m) if m.is_file() => own_file(obj),
        Ok(m) if m.is_symlink() => {
            let _ = fs::remove_file(obj);
            false
        }
        _ => false,
    }
}

/// Result of `zex clean`.
#[derive(Debug, PartialEq)]
pub enum Cleaned {
    /// There was no output directory.
    Nothing,
    /// The whole directory is gone.
    Whole,
    /// What zex made is gone. Other things were in there, so they and
    /// the directory stay.
    Part,
}

/// `zex clean`: deletes what zex made in the output directory, going by the
/// names zex gives out, like a build does on a stamp mismatch ([`forget`]). That
/// covers the stamp and its lock, the contents of the directories zex reads
/// back, and, by name, the executables of programs that have a directory in
/// `gen.c/`. Anything else stays, along with the directories it's in. Never
/// deletes through a symlink (E1123).
pub fn clean(t: &Path) -> Result<Cleaned, Error> {
    // Retry if another `zex clean` got in between.
    for _ in 0..TRIES {
        if let Some(c) = clean_once(t, true)? {
            return Ok(c);
        }
    }
    Err(again(t))
}

/// What `zex clean` did for a project ([`clean_project`]).
pub struct CleanedProject {
    /// Result for `target/`, or why it isn't safe, in which case nothing
    /// was deleted there.
    pub target: Result<Cleaned, String>,
    /// The project's directory in `ZEX_HOME/cache`, if it had one, and
    /// what was done there.
    pub cache: Option<(PathBuf, Cleaned)>,
}

/// `zex clean` for the output directory `t`. Runs [`clean`] on `t` if
/// the path to it is safe ([`trust::chain`]), and on the
/// `ZEX_HOME/cache` directory zex used in its place ([`place`]),
/// provided its [`PROJECT`] file says it belongs to `t`. Never touches
/// another project's files.
pub fn clean_project(t: &Path, home: &Path) -> Result<CleanedProject, Error> {
    let target = match trust::chain(t).into_iter().next() {
        Some(u) => Err(u.why.of(&u.at)),
        None => match clean(t) {
            Ok(c) => Ok(c),
            Err(Error::Refused {
                code: "E1125",
                message,
                ..
            }) => Err(message),
            Err(e) => return Err(e),
        },
    };
    let mut cache = None;
    if let (Some((key, record)), Some(dir)) = (cache_key(t), shared::kept_dir(home, "cache")) {
        let dir = dir.join(key);
        let ours = trust::trusted_dir(&dir).is_ok()
            && trust::read_trusted(&dir.join(PROJECT)).ok() == Some(record);
        if ours {
            let c = remove_cache(&dir)?;
            cache = Some((dir, c));
        }
    }
    Ok(CleanedProject { target, cache })
}

/// One attempt at [`clean`]; `None` means try again. Without `wait`, doesn't wait
/// for another zex that holds the lock ([`alone_now`]).
fn clean_once(t: &Path, wait: bool) -> Result<Option<Cleaned>, Error> {
    // Refuse a symlink at `target` or on the way to it, whatever is there.
    let through = |at: &Path| {
        let to = at.canonicalize().or_else(|_| fs::read_link(at));
        let to = to.map(|p| p.display().to_string()).unwrap_or_default();
        Error::Refused {
            code: "E1123",
            message: format!(
                "`{}` is a link to `{to}`, and zex removes nothing by going through a link",
                at.display()
            ),
            help: format!(
                "remove the link `{}` itself; zex removes nothing by going through it",
                at.display()
            ),
        }
    };
    if let Some(l) = above(t).into_iter().find(|p| is_link(p)) {
        return Err(through(&l));
    }
    if let Some((up, why)) = open_above(t) {
        return Err(open_above_error(t, &up, &why));
    }
    let m = match fs::symlink_metadata(t) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Some(Cleaned::Nothing)),
        Err(e) => return Err(io_err("find", t, &e)),
    };
    if m.is_symlink() {
        return Err(through(t));
    }
    if !m.is_dir() {
        return Err(Error::Env(format!("`{}` is not a directory", t.display())));
    }
    judge_levels(t)?;
    // Hold the exclusive lock while deleting; the lock file goes last. Without `wait`,
    // leave a directory alone if another zex holds it.
    let lock = if wait {
        alone(t)?
    } else {
        match alone_now(t)? {
            Some(l) => l,
            None => return Ok(Some(Cleaned::Nothing)),
        }
    };
    let _alone = match lock {
        Lock::Held(f, _) => Some(f),
        Lock::NoLocks => None,
        Lock::Again => return Ok(None),
    };
    names::clear(t, Dir::Target)?;
    let tag = t.join(names::TAG_FILE);
    let mut o = File::options();
    let ours = trust::open_nofollow(&tag, o.read(true)).and_then(|mut f| {
        let mut b = String::new();
        io::Read::read_to_string(&mut f, &mut b).map(|_| b)
    });
    if ours.is_ok_and(|b| b == TAG) {
        let _ = fs::remove_file(&tag);
    }
    let _ = fs::remove_dir(t);
    Ok(Some(if fs::symlink_metadata(t).is_err() {
        Cleaned::Whole
    } else {
        Cleaned::Part
    }))
}

impl Options {
    /// The profile directory within `dir`.
    fn profile_in(&self, dir: &Path) -> PathBuf {
        let mut top = dir.to_path_buf();
        top.extend(&self.target);
        top.push(if self.release { "release" } else { "debug" });
        top
    }

    /// Where the executable goes, in the cache.
    fn top(&self) -> PathBuf {
        self.profile_in(&self.cache_dir)
    }

    /// Where the user finds the executable in `target/` if the cache is elsewhere and
    /// copying is allowed ([`Moved::copy`]).
    pub fn out(&self) -> Option<PathBuf> {
        let copy = self.moved.as_ref().is_some_and(|m| m.copy);
        copy.then(|| self.in_target())
    }

    /// The executable's path in `target/`, whether or not we
    /// actually put it there.
    pub fn in_target(&self) -> PathBuf {
        self.profile_in(&self.target_dir).join(&self.name)
    }

    /// Directory for the program's generated files.
    pub fn gen_dir(&self) -> PathBuf {
        let d = names::gen_dir(&self.name, fnv(&self.which));
        self.top().join(names::GEN_C).join(d)
    }

    /// Held while a program is installed at its final path and started.
    pub fn lock(&self) -> PathBuf {
        // Only tests have a dot in their program name.
        self.top().join(names::GEN_C).join(names::lock(&self.name))
    }

    /// Working directory of a `--pgo` build while it runs.
    pub fn pgo_dir(&self) -> PathBuf {
        self.top().join(names::PGO)
    }

    /// What the front-end build cache stores about the program.
    pub fn front(&self) -> PathBuf {
        self.gen_dir().join(names::FRONT)
    }

    /// Where the executable is installed and run from, under the profile in the cache
    /// (`target/` if that's safe).
    pub fn exe(&self) -> PathBuf {
        self.top().join(&self.name)
    }

    /// Where the executable is linked. Only a `--pgo` build links it straight
    /// at its final path.
    pub fn made(&self) -> PathBuf {
        self.gen_dir().join(&self.name)
    }

    /// The executable, assuming it's there.
    pub fn built(&self) -> Exe {
        let temp = self.moved.as_ref().filter(|m| m.temp);
        Exe {
            path: self.exe(),
            made: Some(self.made()),
            lock: self.lock(),
            out: self.out().map(|o| (o, self.target_dir.clone())),
            temp: temp.map(|_| self.cache_dir.clone()),
            copied: AtomicBool::new(false),
            cache: self.cache_dir.clone(),
            stale: self
                .moved
                .as_ref()
                .filter(|m| !m.copy)
                .map(|_| self.in_target()),
        }
    }

    /// The result of a `--pgo` build, already at its final path.
    pub fn in_place(&self) -> Exe {
        Exe {
            made: None,
            ..self.built()
        }
    }
}

/// Identifies a file, so we notice when another build has replaced it.
/// Doesn't change on rename.
pub fn file_id(p: &Path) -> Option<String> {
    let m = fs::metadata(p).ok()?;
    let t = m.modified().ok()?;
    let t = t.duration_since(std::time::UNIX_EPOCH).ok()?.as_nanos();
    #[cfg(unix)]
    let n = std::os::unix::fs::MetadataExt::ino(&m);
    #[cfg(not(unix))]
    let n = 0;
    Some(format!("{n} {} {t}", m.len()))
}

/// Hashes of the headers that compiles read, each computed once per build. An
/// object in `gen.o/` is only reused while the headers the C compiler reported
/// for it are unchanged (like ccache's direct mode), and the front-end build
/// cache checks them too.
#[derive(Default)]
struct Headers {
    seen: Mutex<HashMap<PathBuf, Option<(String, String)>>>,
}

impl Headers {
    /// Hash of a header, plus its [`stat_of`] from before we read it.
    fn hash(&self, p: &Path) -> Option<(String, String)> {
        let mut seen = self.seen.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(h) = seen.get(p) {
            return h.clone();
        }
        let h = read_hash(p);
        seen.insert(p.to_path_buf(), h.clone());
        h
    }

    /// Whether a header's text is unchanged; returns its current
    /// [`stat_of`] if so. If the stat is what it was back then, we
    /// don't reread the file.
    fn same(&self, p: &Path, hash: &str, stat: &str) -> Option<String> {
        if stat != NOT_KNOWN && stat_of(p) == stat {
            return Some(stat.to_string());
        }
        let (now, stat) = self.hash(p)?;
        (now == hash).then_some(stat)
    }
}

/// What [`stat_of`] returns when only reading the file can tell whether it changed.
/// Never equal to a real stat.
pub const NOT_KNOWN: &str = "-";

/// Lets us tell that a file is unchanged without reading it, like
/// ccache does: device and inode, size, and mtime and ctime in
/// nanoseconds. Writing a file updates its ctime, and nobody can set
/// that back. Both times must be more than 2 s in the past, because on
/// a disk with one-second timestamps a file rewritten within the same
/// second would look the same. Otherwise, or if there's no telling, the
/// result is [`NOT_KNOWN`].
pub fn stat_of(p: &Path) -> String {
    let Ok(m) = fs::metadata(p) else {
        return NOT_KNOWN.into();
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        if m.mtime() + 2 >= now || m.ctime() + 2 >= now {
            return NOT_KNOWN.into();
        }
        format!(
            "{}:{}:{}:{}.{:09}:{}.{:09}",
            m.dev(),
            m.ino(),
            m.size(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec()
        )
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        NOT_KNOWN.into()
    }
}

/// Whether a file's text hashes to `hash`. Not read if its
/// [`stat_of`] still equals `stat`. Used for the headers recorded in
/// the front-end build cache.
pub fn same_text(p: &Path, hash: &str, stat: &str) -> bool {
    (stat != NOT_KNOWN && stat_of(p) == stat) || read_hash(p).is_some_and(|(h, _)| h == hash)
}

/// Hash of a file, plus its stat from before we read it.
pub(crate) fn read_hash(p: &Path) -> Option<(String, String)> {
    let stat = stat_of(p);
    let b = fs::read(p).ok()?;
    Some((shared::hash(&b), stat))
}

/// Headers, each with its hash and its [`stat_of`].
pub type Heard = Vec<(PathBuf, String, String)>;

const HEARD: &str = "zex headers 2";

/// Where an object's headers are recorded.
fn heard_file(obj: &Path) -> PathBuf {
    names::heard(obj)
}

/// Reads a file zex wrote, not through a symlink ([`read_own`]).
fn read_here(p: &Path) -> Option<Vec<u8>> {
    read_own(p)
}

/// The headers of an existing object, if they were recorded for this very object
/// and none has changed.
fn still(obj: &Path, h: &Headers) -> Option<Heard> {
    if !have(obj) {
        return None;
    }
    let text = String::from_utf8(read_here(&heard_file(obj))?).ok()?;
    let mut lines = text.lines();
    if lines.next()? != HEARD || lines.next()? != shared::hash(&read_here(obj)?) {
        return None;
    }
    let mut all = Vec::new();
    for l in lines {
        let (hash, l) = l.split_once(' ')?;
        let (stat, f) = l.split_once(' ')?;
        let stat = h.same(Path::new(f), hash, stat)?;
        all.push((PathBuf::from(f), hash.to_string(), stat));
    }
    Some(all)
}

/// Records the headers of a freshly built object. If this fails, the object just
/// gets rebuilt next time.
fn note_heard(obj: &Path, hash: &str, heard: &Heard) {
    let mut s = format!("{HEARD}\n{hash}\n");
    for (f, h, stat) in heard {
        match f.to_str() {
            Some(f) if !f.contains('\n') => s.push_str(&format!("{h} {stat} {f}\n")),
            _ => return,
        }
    }
    let _ = trust::put(&heard_file(obj), s.as_bytes());
}

/// Headers named by a `make` rule, with their hashes, leaving out those in `skip`:
/// their text is part of the key. `None` if one can't be read or changed during the
/// compile, since we then don't know what the compiler saw.
fn heard(deps: &str, skip: &Path, since: SystemTime, h: &Headers) -> Option<Heard> {
    let mut all = Vec::new();
    for f in shared::prerequisites(deps) {
        let p = PathBuf::from(f);
        if p.parent() == Some(skip) {
            continue;
        }
        let t = fs::metadata(&p).ok()?.modified().ok()?;
        if t + Duration::from_secs(2) >= since {
            return None;
        }
        let (hash, stat) = h.hash(&p)?;
        all.push((p, hash, stat));
    }
    Some(all)
}

/// Compiles to `obj` and returns the headers the C compiler read, if known. The
/// compiler lists them in `deps`.
fn compile_heard<S: AsRef<OsStr>>(
    cc: &Cc,
    flags: &[S],
    c: &Path,
    (obj, deps): (&Path, &Path),
    h: &Headers,
) -> Result<Option<Heard>, Error> {
    let since = SystemTime::now();
    let mut cmd = cc.command();
    cmd.args(flags).args(["-MD", "-MT", "o", "-MF"]);
    cmd.arg(trust::path_arg(deps));
    cmd.arg("-c").arg(trust::path_arg(c));
    cmd.arg("-o").arg(trust::path_arg(obj));
    let done = run(&mut cmd, c);
    let text = fs::read_to_string(deps);
    let _ = fs::remove_file(deps);
    done?;
    let skip = c.parent().unwrap_or(Path::new(""));
    Ok(text.ok().and_then(|t| heard(&t, skip, since, h)))
}

/// Result of a build.
pub struct Linked {
    /// [`file_id`] of the executable, which is at [`Options::made`].
    pub id: String,
    /// The packages' C files that went into it, and what they include.
    pub read: Vec<Read>,
    /// All other headers that were read, with hashes. `None` unless we know
    /// them for every object.
    pub heard: Option<Heard>,
}

/// What every kind of build needs.
struct Made {
    cc: Cc,
    /// The generated C files.
    files: zex_cgen::Files,
    /// Compiler flags for them; `mode` is the part that also applies to the
    /// package's own C files.
    flags: Vec<String>,
    mode: Vec<&'static str>,
    /// While we hold this, no other build of the same program writes these files. The
    /// source may have been edited between two builds, and the C compiler would then
    /// read one build's files for the other's objects.
    held: Option<File>,
    /// Native code behind the library modules the program uses. Their headers are
    /// already written, and the C files for their apps are in `files`.
    native: Vec<&'static native::Native>,
    /// Whether we may reuse what's in the output directory ([`own_target`]).
    reuse: bool,
    /// The stack probe flag, last in `flags` ([`probes`]).
    probes: &'static str,
}

/// The runtime's headers. Any runtime or generated C file may
/// include any of them.
const HEADERS: [(&str, &str); 4] = [
    (names::RT_H, zex_cgen::RT_H),
    (names::CTX_H, zex_cgen::CTX_H),
    (names::WAIT_H, zex_cgen::WAIT_H),
    (names::SWITCH_H, zex_cgen::SWITCH_H),
];

/// Generates the C code and creates the directories for it.
fn generate(m: &Module, o: &Options) -> Result<Made, Error> {
    let profile = if o.release {
        Profile::Release
    } else {
        Profile::Debug
    };
    let mut files =
        time::phase("generate C", || zex_cgen::generate(m, profile)).map_err(|e| match e {
            zex_cgen::Failed::Unsupported(v) => Error::Unsupported(v),
            zex_cgen::Failed::TooMuch(t) => Error::TooMuch(t),
        })?;
    // Files and processes; few programs need these.
    if files.iter().any(|(_, text)| text.contains("zx_os_")) {
        files.push((names::OS_C.into(), zex_cgen::OS_C.into()));
    }
    // Channels, threads and the scheduler. A program that only starts threads
    // doesn't get a scheduler.
    let uses = |name: &str| files.iter().any(|(_, text)| text.contains(name));
    let tasks = uses("zx_task_");
    let channels = uses("zx_chan_");
    let threads = ["zx_thread_", "zx_wait_", "zx_job_", "zx_chan_"]
        .iter()
        .any(|n| uses(n));
    // `abort` is out: waiters have to be told of a panic, and cancellation unwinds.
    if o.cflags.iter().any(|f| f == "-DZX_ABORT") {
        for (start, what) in [("zx_task_start", "tasks"), ("zx_thread_start", "threads")] {
            if uses(start) {
                return Err(Error::Refused {
                    code: "E0859",
                    message: format!(
                        "this program starts {what}, which `panic = \"abort\"` in `zex.toml` \
                         does not allow"
                    ),
                    help: "write `panic = \"unwind\"`, or leave the line out".into(),
                });
            }
        }
    }
    if uses("zx_io_") {
        files.push((names::NET_C.into(), zex_cgen::NET_C.into()));
    }
    if tasks || threads {
        files.push((names::WAIT_C.into(), zex_cgen::WAIT_C.into()));
        files.push((names::ACTIVE_C.into(), active_c(m)));
        files.push((names::THREAD_C.into(), zex_cgen::THREAD_C.into()));
    }
    if channels {
        files.push((names::CHAN_C.into(), zex_cgen::CHAN_C.into()));
    }
    if tasks {
        files.push((names::TASK_C.into(), zex_cgen::TASK_C.into()));
        files.push((names::POLL_C.into(), zex_cgen::POLL_C.into()));
        files.push((names::SET_C.into(), settings_c(&o.runtime, o.release)));
    }
    files.push((names::RT_C.into(), zex_cgen::RT_C.into()));
    let native = native::used(m);
    for n in &native {
        if !native::for_target(n, o.target.as_deref()) {
            return Err(Error::Unsupported(vec![format!(
                "`{}` can be built only for {} for now",
                n.module, n.os
            )]));
        }
        let app = match &o.ui {
            Some(Ok(app)) => Some(app),
            Some(Err(Error::Ui { code, message })) => {
                return Err(Error::Ui {
                    code,
                    message: message.clone(),
                })
            }
            Some(Err(e)) => return Err(Error::Env(format!("{e:?}"))),
            None => None,
        };
        let Some(app) = app else {
            return Err(Error::Ui {
                code: "E1450",
                message: format!(
                    "a program that uses `{}` needs `[ui]` with `dir` in `zex.toml`: the \
                     directory of its pages",
                    n.module
                ),
            });
        };
        files.push((n.app.into(), ui::c_file(app, !o.release)));
    }
    let cc = time::phase("find the C compiler", || {
        target::cc_for(o.target.as_deref(), o.release)
    })
    .map_err(|e| Error::Env(format!("{e}; see `zex doctor`")))?;

    let reuse = own_target(o)?;
    make_dirs(&o.top(), OWN_DIR)?;
    for d in [&o.gen_dir(), &o.top().join(names::GEN_O)] {
        make_dirs(d, OWN_DIR)?;
    }
    // Only use names that zex will recognize when deleting.
    if let Some((name, _)) = files.iter().find(|(n, _)| {
        names::named(Dir::Gen, n, &names::Known::default()) != Some(names::Named::File)
    }) {
        return Err(Error::Internal {
            file: o.gen_dir().join(name),
            output: "zex does not know this name of a generated file again".into(),
        });
    }
    let held = held(&o.gen_dir().join(names::LOCK));
    for (name, text) in HEADERS {
        write(&o.gen_dir().join(name), text)?;
    }
    for n in &native {
        write(&o.gen_dir().join(n.header.0), n.header.1)?;
    }

    let mode = if o.release {
        cc.release_flags()
    } else {
        cc.debug_flags()
    };
    let mut flags = c_flags(&cc, o.release, &o.cflags);
    // Check the stack probes using this build's own flags.
    let odir = o.top().join(names::GEN_O);
    let probes = probes(o.target.as_deref(), &cc, &odir, &flags, reuse);
    let probes = probes.map_err(|e| blame(e, &cc, o))?;
    // Last, so no user flag can turn it off.
    flags.push(probes.to_string());
    Ok(Made {
        cc,
        files,
        flags,
        mode,
        held,
        native,
        reuse,
        probes,
    })
}

/// The name a macOS program gets signed with. We link under a temporary name, and
/// Apple's linker signs with the name it sees, so without this no two builds would
/// be identical. The name must never be taken for an option or a response file.
fn signed_as(o: &Options) -> Vec<String> {
    if !target::is_macos(o.target.as_deref()) {
        return Vec::new();
    }
    let name = match o.name.starts_with(['-', '@']) {
        true => format!("./{}", o.name),
        false => o.name.clone(),
    };
    let words = ["-Xlinker", "-final_output", "-Xlinker"];
    words.map(String::from).into_iter().chain([name]).collect()
}

/// Everything on the link line after the objects: the C compiler's own arguments,
/// the flags, the library's native code, and whatever else the C compiler needs.
/// The program's libraries are tracked separately ([`Options::libs`]).
fn link_words(o: &Options, cc: &Cc, more: &[OsString]) -> Vec<String> {
    let mut w = cc.args.clone();
    w.extend(o.cflags.iter().cloned());
    w.push(probes_of(o).into());
    w.extend(more.iter().map(|m| m.to_string_lossy().into_owned()));
    w.extend(signed_as(o));
    w.extend(cc.link.iter().cloned());
    w
}

/// Builds the program.
pub fn build(m: &Module, o: &Options) -> Result<Linked, Error> {
    let at = std::time::Instant::now();
    let Made {
        cc,
        files,
        flags,
        mode,
        held: _held,
        native,
        reuse,
        probes,
    } = generate(m, o)?;
    time::say("generate C, lock, directories", at);
    let cdir = o.gen_dir();
    let odir = o.top().join(names::GEN_O);
    // Every key includes the environment variables that affect the C compiler's output.
    let env = env();
    let mut base = format!(
        "{}\n{}\n{}\n{}\n{env}\n{}\n{}\n{}\n{}",
        cc.shown(),
        cc.which(),
        cc.version,
        flags.join(" "),
        zex_cgen::RT_H,
        zex_cgen::CTX_H,
        zex_cgen::WAIT_H,
        zex_cgen::SWITCH_H
    );
    // The apps' C files include these.
    for n in &native {
        base.push('\n');
        base.push_str(n.header.1);
    }
    // The library's native code: has its own flags, shared like the runtime.
    let nflags: Vec<Vec<String>> = native
        .iter()
        .map(|n| {
            flags
                .iter()
                .cloned()
                .chain(n.cflags.iter().map(|f| f.to_string()))
                .collect()
        })
        .collect();
    let nshared: Vec<Option<Shared>> = nflags
        .iter()
        .map(|f| Shared::open(&o.home, &cc, f))
        .collect();

    let shared = time::phase("shared objects: open", || {
        Shared::open(&o.home, &cc, &flags)
    });
    let at = std::time::Instant::now();
    let h = Headers::default();
    let mut heard_all = Vec::new();
    let mut jobs = Vec::new();
    let mut objs = Vec::new();
    for (name, text) in &files {
        let c = cdir.join(name);
        write(&c, text)?;
        let key = format!("{base}\n{text}");
        // Two hashes of different texts, since 64 bits alone could collide.
        let obj = odir.join(names::object(fnv(&key), fnv(&key[1..])));
        if let Some(x) = still(&obj, &h).filter(|_| reuse) {
            heard_all.extend(x);
        } else {
            let shared = shared.as_ref().filter(|_| of_library(name));
            jobs.push(Job {
                c,
                obj: obj.clone(),
                shared: shared.map(|s| {
                    let own = [(&**name, &**text)];
                    (s, own.into_iter().chain(HEADERS).collect())
                }),
                flags: None,
            });
        }
        objs.push(obj);
    }
    for (i, n) in native.iter().enumerate() {
        let (name, text) = n.source;
        let c = cdir.join(name);
        write(&c, text)?;
        let key = format!("{base}\n{}\n{text}", nflags[i].join(" "));
        let obj = odir.join(names::object(fnv(&key), fnv(&key[1..])));
        if let Some(x) = still(&obj, &h).filter(|_| reuse) {
            heard_all.extend(x);
        } else {
            jobs.push(Job {
                c,
                obj: obj.clone(),
                shared: nshared[i].as_ref().map(|s| (s, vec![n.source, n.header])),
                flags: Some(&nflags[i]),
            });
        }
        objs.push(obj);
    }
    let more: Vec<OsString> = native
        .iter()
        .flat_map(|n| n.link.iter().map(OsString::from))
        .collect();
    time::say("write C files, hash them", at);
    let mut read = Vec::new();
    time::phase("C files of packages", || {
        let c = (&mut read, &h, &mut heard_all);
        own_c(o, &cc, (&mode, probes), &env, &odir, &mut objs, c, reuse)
    })?;
    let got = Mutex::new(Some(Vec::new()));
    time::phase(
        &format!(
            "C compiler, {} of {} files, at once",
            jobs.len(),
            objs.len()
        ),
        || {
            each(&jobs, |j| {
                let x = j.run(&cc, &flags, &h)?;
                let mut got = got.lock().unwrap_or_else(|e| e.into_inner());
                match (got.as_mut(), x) {
                    (Some(all), Some(x)) => all.extend(x),
                    _ => *got = None,
                }
                Ok(())
            })
        },
    )?;
    let heard = got.into_inner().unwrap_or_else(|e| e.into_inner());
    let heard = heard.map(|mut x| {
        x.extend(heard_all);
        x.sort();
        x.dedup();
        x
    });

    let exe = o.made();
    let stamp = cdir.join(names::LINK);
    let words = link_words(o, &cc, &more);
    let list = format!(
        "{}\n{}\n{env}{:?}\n{}\n{}",
        cc.shown(),
        cc.which(),
        words,
        o.libs
            .iter()
            .map(|l| format!("{} {}", l.path.display(), l.hash))
            .collect::<Vec<_>>()
            .join("\n"),
        // An object's name doesn't tell which headers went into it, so one rebuilt under
        // the same name must trigger a relink.
        objs.iter()
            .map(|p| format!("{} {}", p.display(), file_id(p).unwrap_or_default()))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let with_id = |id: &str| format!("{id}\n{list}");
    if let Some(id) = file_id(&exe).filter(|_| reuse && own_file(&exe)) {
        if read_own(&stamp).is_some_and(|s| s == with_id(&id).as_bytes()) {
            time::say(
                "link: not needed, nothing it reads changed",
                std::time::Instant::now(),
            );
            return Ok(Linked { id, read, heard });
        }
    }
    // The linker writes to a private directory.
    let tool = ToolDir::new(&cdir.join(&o.name))?;
    time::phase("link", || link(o, &cc, &objs, &more, &tool.out()))?;
    let id = tool.finish_program(&exe)?;
    write(&stamp, &with_id(&id))?;
    Ok(Linked { id, read, heard })
}

/// Flags for compiling the runtime and the generated code, without the
/// stack probe flag. Mode flags come first so that `ZEX_CFLAGS=-O1`
/// overrides the optimization level, then the user's flags, then the ones
/// generated code depends on, so that no user flag can undo them. `a * b +
/// c` rounds twice on every machine.
pub fn c_flags(cc: &Cc, release: bool, user: &[String]) -> Vec<String> {
    let mode = if release {
        cc.release_flags()
    } else {
        cc.debug_flags()
    };
    let mut flags: Vec<String> = mode.iter().map(|s| s.to_string()).collect();
    flags.extend(for_compiling(user).cloned());
    flags.extend(
        [
            "-std=c11",
            "-fexceptions",
            "-fno-strict-aliasing",
            "-ffp-contract=off",
        ]
        .map(String::from),
    );
    flags
}

/// The user's flags minus `-pie`, which is only for linking: a compile warns about
/// it, and with `-Werror` fails.
fn for_compiling(user: &[String]) -> impl Iterator<Item = &String> {
    user.iter().filter(|f| *f != "-pie")
}

/// Works out which user flag is to blame when the probe check fails with the flags
/// of `o` but passes without them: an unknown warning name, or a CPU or sanitizer
/// this C compiler doesn't have.
fn blame(e: Error, cc: &Cc, o: &Options) -> Error {
    let on_off = target::probe_flags(o.target.as_deref());
    let with = |user: &[String]| doctor::try_probes(cc, &c_flags(cc, o.release, user), on_off);
    let Error::NoProbes(all) = e else { return e };
    if o.cflags.is_empty() {
        return Error::NoProbes(all);
    }
    match with(&[]) {
        Ok(()) => {}
        Err(Why::Says(_)) => return Error::NoProbes(all),
        Err(Why::Stopped(s)) => return Error::Stopped(s),
    }
    for f in &o.cflags {
        match with(std::slice::from_ref(f)) {
            Ok(()) => {}
            Err(Why::Says(why)) => {
                let flag = f.clone();
                return Error::Flag { flag, why };
            }
            Err(Why::Stopped(s)) => return Error::Stopped(s),
        }
    }
    Error::Flag {
        flag: o.cflags.join(" "),
        why: all,
    }
}

/// The C compiler flag that turns on stack probes.
fn probes_of(o: &Options) -> &'static str {
    target::probe_flags(o.target.as_deref())[0]
}

/// [`probes_of`], once we know it works together with `flags`, the build's other
/// flags. The check runs once per compiler, target and set of flags, and its
/// result is stored next to the objects. That file contains the entire key and
/// is compared in full: having the right name isn't enough, and on any
/// difference we check again. It's only trusted if we may reuse what's in the
/// output directory (`reuse`).
fn probes(
    target: Option<&str>,
    cc: &Cc,
    odir: &Path,
    flags: &[String],
    reuse: bool,
) -> Result<&'static str, Error> {
    probes_with(target, cc, odir, flags, (&cc.toolchain(), reuse))
}

/// [`probes`], given the toolchain `tools` ([`Cc::toolchain`]).
fn probes_with(
    target: Option<&str>,
    cc: &Cc,
    odir: &Path,
    flags: &[String],
    (tools, reuse): (&str, bool),
) -> Result<&'static str, Error> {
    let [on, off] = target::probe_flags(target);
    let key = probe_key(cc, flags, [on, off], tools);
    let stamp = probe_stamp(odir, &key);
    if !reuse || read_own(&stamp).is_none_or(|b| b != key.as_bytes()) {
        doctor::try_probes(cc, flags, [on, off]).map_err(|e| match e {
            Why::Says(e) => Error::NoProbes(e),
            Why::Stopped(s) => Error::Stopped(s),
        })?;
        write(&stamp, &key)?;
    }
    Ok(on)
}

/// Everything the probe check depends on: the compiler and its version, the
/// toolchain behind it (its file and, on macOS, `SDKROOT` and `DEVELOPER_DIR`), the
/// build's flags, and the flags that turn probes on and off.
fn probe_key(cc: &Cc, flags: &[String], [on, off]: [&str; 2], tools: &str) -> String {
    let flags = flags.join(" ");
    format!(
        "{}\n{}\n{}\n{}{tools}{flags}\n{on}\n{off}\n",
        cc.shown(),
        cc.which(),
        cc.version,
        env()
    )
}

fn probe_stamp(odir: &Path, key: &str) -> PathBuf {
    odir.join(names::probes(fnv(key), fnv(&key[1..])))
}

/// Sets a freshly linked program to [`trust::EXE_MODE`]; the linker goes
/// by the umask. The file is still in an [`OWN_DIR`] directory, where
/// nobody else can open it.
pub(crate) fn private(exe: &Path) -> Result<(), Error> {
    trust::own_mode(exe, trust::EXE_MODE).map_err(|e| io_err("write", exe, &e))
}

/// Sets a file a tool made for us (an object) to [`trust::FILE_MODE`]; the
/// tool goes by the umask.
pub(crate) fn kept_mode(p: &Path) -> Result<(), Error> {
    trust::own_mode(p, trust::FILE_MODE).map_err(|e| io_err("write", p, &e))
}

/// A private directory ([`trust::tool_dir`]) for one run of a tool
/// whose output zex will read back or link. The tool writes
/// [`ToolDir::out`] there (and what it read, [`ToolDir::deps`]),
/// where nobody else can open them even if others can enter
/// `gen.o/`. When it's done, [`ToolDir::finish`] sets the mode on
/// the open file, hashes it and renames it into place. Dropping this
/// deletes the directory.
pub(crate) struct ToolDir {
    dir: PathBuf,
}

impl ToolDir {
    /// For a file bound for `dest`; created in the same directory.
    pub(crate) fn new(dest: &Path) -> Result<ToolDir, Error> {
        let dir = trust::tool_dir(dest).map_err(|e| io_err("create", dest, &e))?;
        Ok(ToolDir { dir })
    }

    /// Where the tool writes its output.
    pub(crate) fn out(&self) -> PathBuf {
        self.dir.join(names::TOOL_OUT)
    }

    /// Where the C compiler lists what it read (`-MF`).
    pub(crate) fn deps(&self) -> PathBuf {
        self.dir.join(names::TOOL_DEPS)
    }

    /// Sets the output file's `mode` (`fchmod`), hashes it and renames it to `dest`.
    /// The hash is that of the renamed file.
    pub(crate) fn finish(&self, dest: &Path, mode: u32) -> Result<String, Error> {
        let out = self.out();
        trust::own_mode(&out, mode).map_err(|e| io_err("write", dest, &e))?;
        let b = read_own(&out)
            .ok_or_else(|| Error::Env(format!("`{}` is not what the tool wrote", out.display())))?;
        let hash = shared::hash(&b);
        fs::rename(&out, dest).map_err(|e| io_err("write", dest, &e))?;
        Ok(hash)
    }

    /// [`ToolDir::finish`] for a program: returns its [`file_id`], since
    /// nobody needs the hash.
    pub(crate) fn finish_program(&self, dest: &Path) -> Result<String, Error> {
        let out = self.out();
        trust::own_mode(&out, trust::EXE_MODE).map_err(|e| io_err("write", dest, &e))?;
        let id = file_id(&out).unwrap_or_default();
        fs::rename(&out, dest).map_err(|e| io_err("write", dest, &e))?;
        Ok(id)
    }
}

impl Drop for ToolDir {
    fn drop(&mut self) {
        // We created it, 0700, so only the tool's output is in it.
        let _ = fs::remove_dir_all(&self.dir);
    }
}

/// `more` holds flags for this link only. Objects must be regular files; a
/// symlink to one is refused.
fn link(o: &Options, cc: &Cc, objs: &[PathBuf], more: &[OsString], to: &Path) -> Result<(), Error> {
    if let Some(p) = objs
        .iter()
        .find(|p| !fs::symlink_metadata(p).is_ok_and(|m| m.is_file()))
    {
        let what = format!("`{}` is not an object that zex made", p.display());
        return Err(Error::Env(what));
    }
    let mut cmd = cc.command();
    cmd.args(objs.iter().map(|p| trust::path_arg(p)))
        .arg("-o")
        .arg(trust::path_arg(to))
        // No warning flags: with `-Werror`, clang would fail on a flag that has no effect
        // on this link, like `-pie` on macOS.
        .args(o.cflags.iter().filter(|f| !f.starts_with("-W")))
        .args(more)
        .arg(probes_of(o))
        .args(o.libs.iter().map(|l| &l.path))
        .args(signed_as(o))
        .args(&cc.link);
    run(&mut cmd, &o.gen_dir())
        .map(|_| ())
        .map_err(|e| match e {
            // zex's own functions always exist. The ones in the library's native code don't if
            // a program declares them itself.
            Error::Internal { output, .. }
                if !["\"_zx_", "reference to `zx_", "symbol: zx_"]
                    .iter()
                    .any(|s| output.contains(s))
                    || native::NATIVE.iter().any(|n| {
                        let p = n.prefix;
                        [
                            format!("\"_{p}"),
                            format!("reference to `{p}"),
                            format!("symbol: {p}"),
                        ]
                        .iter()
                        .any(|s| output.contains(s))
                    }) =>
            {
                Error::Link { output }
            }
            Error::Stopped(mut s) => {
                s.doing = "while it linked the program".into();
                Error::Stopped(s)
            }
            e => e,
        })
}

/// Compiles the packages' C files. Objects are named after the preprocessor's
/// output, so a header change is noticed.
#[allow(clippy::too_many_arguments)]
fn own_c(
    o: &Options,
    cc: &Cc,
    (mode, probes): (&[&str], &str),
    env: &str,
    odir: &Path,
    objs: &mut Vec<PathBuf>,
    (read, h, heard): (&mut Vec<Read>, &Headers, &mut Heard),
    reuse: bool,
) -> Result<(), Error> {
    let all = o.c_code.iter();
    for (p, c) in all.flat_map(|p| p.sources.iter().map(move |c| (p, c))) {
        let mut cmd = cc.command();
        // Probes last, so no package flag can turn them off.
        cmd.args(mode)
            .args(for_compiling(&o.cflags))
            .args(p.args())
            .arg(probes);
        cmd.arg(trust::path_arg(c));
        let as_theirs = |e| match e {
            Error::Internal { file, output } => Error::UserC { file, output },
            e => e,
        };
        let flags: Vec<_> = cmd.get_args().map(|a| a.to_os_string()).collect();
        let text = run(cmd.arg("-E"), c).map_err(as_theirs)?.stdout;
        let mut key = format!(
            "{}\n{}\n{}\n{flags:?}\n{env}",
            cc.shown(),
            cc.which(),
            cc.version
        )
        .into_bytes();
        key.extend(&text);
        let obj = odir.join(names::object(fnv(&key), fnv(&key[1..])));
        // Store the object's hash next to it, as for the others. One that was rewritten in
        // place won't be linked.
        if still(&obj, h).filter(|_| reuse).is_none() {
            // Compile into a private directory.
            let tool = ToolDir::new(&obj)?;
            let mut cmd = cc.command();
            cmd.args(&flags).arg("-c").arg("-o");
            cmd.arg(trust::path_arg(&tool.out()));
            run(&mut cmd, c).map_err(as_theirs)?;
            let hash = tool.finish(&obj, trust::FILE_MODE)?;
            note_heard(&obj, &hash, &Vec::new());
        }
        objs.push(obj);
        for (p, system) in included(&text) {
            if system {
                // The front-end build cache checks these too.
                if let Some((x, stat)) = h.hash(&p) {
                    heard.push((p, x, stat));
                }
            } else if read.iter().all(|f| f.0 != p) {
                let b = fs::read(&p).map_err(|e| io_err("read", &p, &e))?;
                read.push((p, b));
            }
        }
    }
    Ok(())
}

/// The files that preprocessed C came from, and whether each is a system file: the
/// line marker `# 1 "file" 3` says that what follows is from one. With `-g`, gcc
/// also emits the directory, as `"dir//"`.
///
/// Works on bytes: a directory name needn't be UTF-8, and gcc writes
/// it out unchanged.
fn included(text: &[u8]) -> Vec<(PathBuf, bool)> {
    let mut out = Vec::new();
    for l in text.split(|b| *b == b'\n') {
        let Some(l) = l.strip_prefix(b"# ") else {
            continue;
        };
        // The name is between the first ` "` after the number and the last `"`.
        let Some(from) = l.windows(2).position(|w| w == b" \"").map(|n| n + 2) else {
            continue;
        };
        let Some(n) = l[from..].iter().rposition(|b| *b == b'"') else {
            continue;
        };
        let (file, flags) = (&l[from..from + n], &l[from + n + 1..]);
        let system = flags.split(|b| *b == b' ').any(|f| f == b"3");
        let p = path_of(&c_unescaped(file));
        if !file.starts_with(b"<")
            && !file.ends_with(b"/")
            && out.iter().all(|o: &(PathBuf, bool)| o.0 != p)
        {
            out.push((p, system));
        }
    }
    out
}

/// Decodes a file name from a preprocessor line marker. clang writes `\\`, `\"`,
/// `\n`, `\t`, and every byte that isn't printable ASCII (part of an `é`, a
/// `\r`) as `\ooo`; gcc leaves most of them alone. Without this, C code in a
/// directory named `é`, or with a tab in its name, wouldn't build: the name
/// wouldn't be the file's.
fn c_unescaped(b: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'\\' || i + 1 == b.len() {
            out.push(b[i]);
            i += 1;
            continue;
        }
        let c = b[i + 1];
        i += 2;
        match c {
            b'0'..=b'7' => {
                let mut v = u32::from(c - b'0');
                for _ in 0..2 {
                    match b.get(i) {
                        Some(d @ b'0'..=b'7') => {
                            v = v * 8 + u32::from(d - b'0');
                            i += 1;
                        }
                        _ => break,
                    }
                }
                out.push(u8::try_from(v).unwrap_or(u8::MAX));
            }
            b'x' => {
                let n = b[i..]
                    .iter()
                    .take_while(|d| d.is_ascii_hexdigit())
                    .take(2)
                    .count();
                let hex = std::str::from_utf8(&b[i..i + n]).unwrap_or_default();
                match u8::from_str_radix(hex, 16) {
                    Ok(v) => out.push(v),
                    Err(_) => out.extend(b"\\x"),
                }
                i += n;
            }
            b'n' => out.push(b'\n'),
            b't' => out.push(b'\t'),
            b'r' => out.push(b'\r'),
            b'a' => out.push(0x07),
            b'b' => out.push(0x08),
            b'f' => out.push(0x0c),
            b'v' => out.push(0x0b),
            other => out.push(other),
        }
    }
    out
}

/// Whether a generated file belongs to the runtime or a library module.
/// Library modules have names like `<alloc.text>`; all others are paths
/// ending in `.zex`.
fn of_library(file: &str) -> bool {
    let module = file.strip_prefix("m__").and_then(|f| f.rsplit_once('_'));
    names::RUNTIME_C.contains(&file) || module.is_some_and(|m| m.0.ends_with('_'))
}

/// One C file to compile.
struct Job<'a> {
    c: PathBuf,
    obj: PathBuf,
    /// Set for code other projects use too: the files it's made from.
    shared: Option<(&'a Shared, Vec<(&'a str, &'a str)>)>,
    /// Flags to use instead of the program's.
    flags: Option<&'a [String]>,
}

impl Job<'_> {
    /// Builds the object; returns the headers it was made from, if known.
    fn run(&self, cc: &Cc, flags: &[String], h: &Headers) -> Result<Option<Heard>, Error> {
        let flags = self.flags.unwrap_or(flags);
        let at = std::time::Instant::now();
        let (from, heard) = self.run_timed(cc, flags, h)?;
        if time::on() {
            let name = self.c.file_name().unwrap_or_default().to_string_lossy();
            time::say(&format!("  C file {name}: {from}"), at);
        }
        Ok(heard)
    }

    /// Builds the object and records its headers next to it. Returns where it came
    /// from, and those headers if they're known.
    fn run_timed(
        &self,
        cc: &Cc,
        flags: &[String],
        h: &Headers,
    ) -> Result<(&'static str, Option<Heard>), Error> {
        // The C compiler writes to a private directory, and so do we when
        // copying from ZEX_HOME.
        let tool = ToolDir::new(&self.obj)?;
        let (out, deps) = (tool.out(), tool.deps());
        let place = self.shared.as_ref().map(|(s, f)| (s, f, s.place(f)));
        let mut from = "compiled";
        let heard;
        if let Some((s, files, p)) = &place {
            let put = |b: &[u8]| {
                let f = trust::create_new(&out, trust::FILE_MODE);
                f.and_then(|mut f| io::Write::write_all(&mut f, b)).is_ok()
            };
            let had = s.get(p).filter(|(b, _)| put(b));
            if let Some((_, x)) = had {
                from = "from ZEX_HOME";
                heard = Some(x);
            } else if let Some(x) = self.keep(cc, flags, (&out, &deps), (s, &files[..], p), h) {
                from = "compiled, kept in ZEX_HOME";
                heard = x;
            } else {
                heard = compile_heard(cc, flags, &self.c, (&out, &deps), h)?;
            }
        } else {
            heard = compile_heard(cc, flags, &self.c, (&out, &deps), h)?;
        }
        let hash = tool.finish(&self.obj, trust::FILE_MODE)?;
        if let Some(x) = &heard {
            note_heard(&self.obj, &hash, x);
        }
        Ok((from, heard))
    }

    /// Compiles the file from the place all projects share. `None` if that produced no
    /// object; otherwise the headers it was made from, if known.
    fn keep(
        &self,
        cc: &Cc,
        flags: &[String],
        (out, deps): (&Path, &Path),
        (s, files, p): (&Shared, &[(&str, &str)], &Place),
        h: &Headers,
    ) -> Option<Option<Heard>> {
        let c = s.sources(p, files)?;
        let dir = c.parent()?;
        let out = std::path::absolute(out).ok()?;
        let deps = std::path::absolute(deps).ok()?;
        let since = SystemTime::now();
        let mut cmd = cc.command();
        cmd.args(flags).args(["-MD", "-MT", "o", "-MF"]);
        cmd.arg(trust::path_arg(&deps));
        cmd.arg("-c").arg(trust::path_arg(&c));
        cmd.arg("-o").arg(trust::path_arg(&out)).current_dir(dir);
        let done = run(&mut cmd, &c).is_ok();
        let d = fs::read_to_string(&deps);
        let _ = fs::remove_file(&deps);
        if !done {
            return None;
        }
        // Only share it if we know what the compiler read, which we don't if a header
        // changed during the compile.
        let fresh = d.ok().and_then(|d| Some((heard(&d, dir, since, h)?, d)));
        let kept = match (fs::read(&out), &fresh) {
            (Ok(b), Some((_, d))) => s.keep(p, &b, d),
            _ => None,
        };
        Some(kept.or(fresh.map(|f| f.0)))
    }
}

/// Returns the compiler's warnings.
fn compile<S: AsRef<OsStr>>(cc: &Cc, flags: &[S], c: &Path, obj: &Path) -> Result<String, Error> {
    let mut cmd = cc.command();
    cmd.args(flags).arg("-c").arg(trust::path_arg(c));
    cmd.arg("-o").arg(trust::path_arg(obj));
    run(&mut cmd, c).map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
}

/// Runs `f` on every item, several at a time.
fn each<T: Sync>(all: &[T], f: impl Fn(&T) -> Result<(), Error> + Sync) -> Result<(), Error> {
    let next = AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .min(all.len());
    let one = || -> Result<(), Error> {
        while let Some(x) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
            f(x)?;
        }
        Ok(())
    };
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..workers).map(|_| s.spawn(one)).collect();
        hs.into_iter().try_for_each(|h| {
            h.join()
                .unwrap_or_else(|_| Err(Error::Env("the build stopped".into())))
        })
    })
}

/// Runs the C compiler and returns its output.
fn run(cmd: &mut Command, about: &Path) -> Result<Output, Error> {
    let out = cmd
        .output()
        .map_err(|e| Error::Env(format!("cannot run the C compiler: {e}")))?;
    if out.status.success() {
        return Ok(out);
    }
    let cc = cmd.get_program().to_string_lossy();
    let doing = format!("while it built `{}`", about.display());
    if let Some(s) = stopped::stopped(&cc, &doing, out.status, &out.stderr) {
        return Err(Error::Stopped(s));
    }
    Err(Error::Internal {
        file: about.to_path_buf(),
        output: String::from_utf8_lossy(&out.stderr).into_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The machine's C compiler, wrapped so that the flag that turns probes off
    /// (`-fno-stack-clash-protection`, or `-fno-stack-check` on macOS) comes after
    /// all of zex's flags. That makes the probe check fail with both gcc and
    /// clang. Putting it in the build's flags wouldn't work, since the check adds
    /// its own flag after those.
    fn without_probes(cc: &Cc, dir: &Path) -> Cc {
        use std::os::unix::fs::PermissionsExt;
        let real = cc.resolved().expect("the file of the C compiler");
        let off = target::probe_flags(None)[1];
        fs::create_dir_all(dir).unwrap();
        let path = dir.join("cc-without-probes");
        let script = format!("#!/bin/sh\nexec '{}' \"$@\" {off}\n", real.display());
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        Cc {
            path: path.display().to_string(),
            ..cc.clone()
        }
    }

    /// The check ran and found no probes, as opposed to some other error like a
    /// compiler that didn't start.
    fn refused<T>(r: &Result<T, Error>) -> bool {
        matches!(r, Err(Error::NoProbes(e)) if e.contains("makes the same code"))
    }

    /// A compiler that accepts the probe flag and then ignores it is refused.
    /// How far apart the probes are isn't checked here
    /// ([`doctor::try_probes`]).
    #[test]
    fn probes_that_are_turned_off_are_seen() {
        let cc = target::cc_for(None, false).unwrap();
        let on_off = target::probe_flags(None);
        let dir = std::env::temp_dir().join(format!("zex-away-{}", std::process::id()));
        let off = without_probes(&cc, &dir);
        for release in [false, true] {
            let flags = c_flags(&cc, release, &[]);
            assert_eq!(doctor::try_probes(&cc, &flags, on_off), Ok(()));
            let e = doctor::try_probes(&off, &flags, on_off).unwrap_err();
            assert!(e.to_string().contains("makes the same code"), "{e}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// The file recording the check is compared in full. The right name with other text
    /// doesn't count, and the check runs again.
    #[test]
    fn the_stamp_of_the_probes_is_read_whole() {
        let dir = std::env::temp_dir().join(format!("zex-stamp-{}", std::process::id()));
        // The check fails with this compiler, so we can tell whether it ran.
        let cc = without_probes(&target::cc_for(None, false).unwrap(), &dir);
        let flags = c_flags(&cc, false, &[]);
        let key = probe_key(&cc, &flags, target::probe_flags(None), &cc.toolchain());
        let stamp = probe_stamp(&dir, &key);
        let other = key.replace("-std=c11", "-std=c99");
        assert_ne!(key, other);
        fs::write(&stamp, other).unwrap();
        let altered = probes(None, &cc, &dir, &flags, true);
        fs::write(&stamp, "").unwrap();
        let empty = probes(None, &cc, &dir, &flags, true);
        // The exact text the check itself writes is accepted.
        fs::write(&stamp, &key).unwrap();
        let whole = probes(None, &cc, &dir, &flags, true);
        let _ = fs::remove_dir_all(&dir);
        assert!(refused(&altered), "{altered:?}");
        assert!(refused(&empty), "{empty:?}");
        assert!(whole.is_ok(), "{whole:?}");
    }

    /// Another toolchain (a different file for `cc`, another `SDKROOT` or
    /// `DEVELOPER_DIR`) means another key, so the check runs again and the first
    /// one's stamp doesn't count (spec §39.2: the toolchain is trusted, and changes
    /// to it are noticed).
    #[test]
    fn another_toolchain_checks_the_probes_again() {
        let real = target::cc_for(None, false).unwrap();
        let tools = real.toolchain();
        assert!(tools.contains("cc file: /"), "{tools}");
        if cfg!(target_os = "macos") {
            assert!(tools.contains("SDKROOT: ") && tools.contains("DEVELOPER_DIR: "));
        }
        let dir = std::env::temp_dir().join(format!("zex-tools-{}", std::process::id()));
        let cc = without_probes(&real, &dir);
        let flags = c_flags(&cc, false, &[]);
        let on_off = target::probe_flags(None);
        let one = "cc file: /usr/bin/cc\nSDKROOT: /sdk/one\nDEVELOPER_DIR: (not set)\n";
        let two = "cc file: /usr/bin/cc\nSDKROOT: /sdk/two\nDEVELOPER_DIR: (not set)\n";
        let key = probe_key(&cc, &flags, on_off, one);
        assert_ne!(key, probe_key(&cc, &flags, on_off, two));
        fs::write(probe_stamp(&dir, &key), &key).unwrap();
        let same = probes_with(None, &cc, &dir, &flags, (one, true));
        let other = probes_with(None, &cc, &dir, &flags, (two, true));
        let _ = fs::remove_dir_all(&dir);
        assert!(same.is_ok(), "{same:?}");
        assert!(refused(&other), "{other:?}");
    }

    /// Empty directory for testing [`good_target`].
    fn lock_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zex-lock-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir(&d).unwrap();
        d
    }

    /// If the stamp is bad even right after it was made (a filesystem that
    /// reports other modes), we clean once and build without reusing anything,
    /// still holding the lock.
    #[test]
    fn a_stamp_that_is_never_good_does_not_stop_a_build() {
        let d = lock_dir("never-good");
        let cleans = std::cell::Cell::new(0);
        let clean = || {
            cleans.set(cleans.get() + 1);
            Ok(())
        };
        let g = good_target(&d, &|| false, &|| Ok(true), &clean);
        let held = matches!(g, Ok(Good::Unkept(Some(_))));
        let _ = fs::remove_dir_all(&d);
        assert!(held);
        assert_eq!(cleans.get(), 1);
    }

    /// Failing to create the lock file because the directory is gone doesn't
    /// mean "no locks here".
    #[test]
    fn a_directory_that_is_gone_is_not_one_without_locks() {
        let d = lock_dir("gone");
        assert!(matches!(stamp_lock(&d), Ok(LockFile::Open(_))));
        fs::remove_dir_all(&d).unwrap();
        assert!(matches!(stamp_lock(&d), Ok(LockFile::Gone)));
    }

    /// After a wait, the path is checked again even if the lock file can't
    /// be opened any more.
    #[cfg(unix)]
    #[test]
    fn after_a_wait_the_way_is_looked_at_without_locks_too() {
        use std::os::unix::fs::PermissionsExt;
        let d = lock_dir("no-more");
        let mode = |m| fs::set_permissions(&d, fs::Permissions::from_mode(m)).unwrap();
        let Ok(LockFile::Open(f)) = stamp_lock(&d) else {
            panic!("no lock");
        };
        f.lock().unwrap();
        let cleaned = std::cell::Cell::new(false);
        let g = std::thread::scope(|s| {
            s.spawn(|| {
                // Long enough for the other thread to start waiting, even on
                // a busy machine.
                std::thread::sleep(Duration::from_secs(3));
                fs::remove_file(d.join(STAMP_LOCK)).unwrap();
                mode(0o500);
                // Root can still create the file.
                drop(f);
            });
            let clean = || {
                cleaned.set(true);
                Ok(())
            };
            good_target(&d, &|| false, &|| Ok(false), &clean)
        });
        mode(0o700);
        let _ = fs::remove_dir_all(&d);
        assert!(matches!(g, Ok(Good::Again)));
        assert!(!cleaned.get());
    }

    /// File names in preprocessor line markers, as clang escapes them, decode to the
    /// file's actual bytes.
    #[test]
    fn a_file_name_of_a_line_marker_is_read_back_whole() {
        let cases: [(&str, &[u8]); 7] = [
            ("/a/b.c", b"/a/b.c"),
            ("/w/\\303\\251/x.c", "/w/\u{e9}/x.c".as_bytes()),
            ("/w/t\\tab/n\\nl/x.c", b"/w/t\tab/n\nl/x.c"),
            ("/w/c\\015r/x.c", b"/w/c\rr/x.c"),
            (r#"/w/q\"uo\\te/x.c"#, br#"/w/q"uo\te/x.c"#),
            ("/w/\\377\\0x", b"/w/\xff\0x"),
            ("/w/\\x41\\x4g", b"/w/A\x04g"),
        ];
        for (marker, bytes) in cases {
            assert_eq!(c_unescaped(marker.as_bytes()), bytes, "{marker}");
        }
        let text = "# 1 \"/w/\\303\\251 sp/x.c\" 2\n# 3 \"/usr/include/stdio.h\" 1 3 4\n";
        let all = included(text.as_bytes());
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].0, path_of("/w/\u{e9} sp/x.c".as_bytes()));
        assert!(!all[0].1 && all[1].1);
        // gcc writes non-UTF-8 bytes unchanged, as in this project on Linux.
        let all =
            included(b"int x;\n# 1 \"/w/n\xff\xfeu/x.c\"\n# 1 \"<built-in>\"\n# 1 \"/w//\"\n");
        assert_eq!(all, [(path_of(b"/w/n\xff\xfeu/x.c"), false)]);
    }

    /// A directory created where another was deleted counts as a different one, even if
    /// it gets the same inode (which ext4 does immediately).
    #[test]
    fn a_directory_made_again_has_another_id() {
        let d = std::env::temp_dir().join(format!("zex-id-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir(&d).unwrap();
        let (one, same) = (dir_id(&d).unwrap(), dir_id(&d).unwrap());
        let says_when = fs::metadata(&d).unwrap().created().is_ok();
        fs::remove_dir(&d).unwrap();
        // Filesystem timestamps advance in steps (4 ms on Linux with HZ=250). A stamped copy
        // of a `target/` can't exist yet within the step in which the directory was created.
        std::thread::sleep(Duration::from_millis(50));
        fs::create_dir(&d).unwrap();
        let two = dir_id(&d).unwrap();
        fs::remove_dir(&d).unwrap();
        assert_eq!(one, same);
        assert!(one != two || !says_when, "{one}");
    }

    /// The first line of `.zex-project` holds the whole path, newlines and other
    /// control bytes included, and decodes back to it.
    #[test]
    fn a_path_is_kept_on_one_line_and_read_back_whole() {
        for p in [&b"/a/b"[..], b"/a\nb/t", b"/x\\y\x01\x7f/\r", b"\\x41"] {
            let e = escaped(p);
            assert!(!e.iter().any(|c| *c < 0x20 || *c == 0x7f), "{e:?}");
            assert_eq!(unescaped(&e).as_deref(), Some(p));
        }
        assert_eq!(escaped(b"/a/b"), b"/a/b", "a plain path is as it was");
        for bad in [&b"\\x4"[..], b"\\y41", b"a\nb", b"\\xzz"] {
            assert_eq!(unescaped(bad), None, "{bad:?}");
        }
    }

    /// Tests the sweep's decision on its own, without `clean` and its
    /// own wait for the lock behind it. A directory whose lock is
    /// held by a live zex is never swept, nor is one that has no
    /// mark, is 0755, has another name, is a symlink, or has a mark
    /// that isn't a file.
    #[cfg(unix)]
    #[test]
    fn a_temporary_cache_is_swept_only_when_nobody_holds_it() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let base = std::env::temp_dir().join(format!("zex-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let mode = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m));
        let make = |c: char, mark: bool| {
            let d = base.join(format!(
                "{}{}",
                names::TEMP_PREFIX,
                c.to_string().repeat(32)
            ));
            fs::create_dir_all(&d).unwrap();
            mode(&d, 0o700).unwrap();
            if mark {
                fs::write(d.join(names::TEMP_MARK), "").unwrap();
            }
            d
        };
        let d = make('a', true);
        assert!(may_sweep(&d), "marked, 0700, nobody holds it");
        // A live zex holds the lock, so this stays false.
        let held = lock_file(&d.join(STAMP_LOCK)).unwrap();
        held.lock_shared().unwrap();
        assert!(!may_sweep(&d), "its lock is held");
        drop(held);
        // A child process another test is spawning right now also has the file open until
        // it execs: a few ms, measured on macOS.
        let end = std::time::Instant::now() + Duration::from_secs(10);
        while !may_sweep(&d) {
            assert!(std::time::Instant::now() < end, "its lock was let go");
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!may_sweep(&make('b', false)), "no mark");
        let open = make('c', true);
        mode(&open, 0o755).unwrap();
        assert!(!may_sweep(&open), "0755");
        let other = base.join("zex-build-x");
        fs::create_dir_all(&other).unwrap();
        mode(&other, 0o700).unwrap();
        fs::write(other.join(names::TEMP_MARK), "").unwrap();
        assert!(!may_sweep(&other), "not the name of zex");
        let link = base.join(format!("{}{}", names::TEMP_PREFIX, "d".repeat(32)));
        symlink(&d, &link).unwrap();
        assert!(!may_sweep(&link), "a link");
        fs::remove_file(d.join(names::TEMP_MARK)).unwrap();
        fs::create_dir(d.join(names::TEMP_MARK)).unwrap();
        assert!(!may_sweep(&d), "a mark that is not a file");
        let _ = fs::remove_dir_all(&base);
    }

    /// A `target/` that another `zex clean` deleted between two checks has nothing
    /// left to delete. That's not an error, and running `zex clean` on it gives
    /// `Cleaned::Nothing`.
    #[test]
    fn a_target_gone_meanwhile_is_nothing_to_clean() {
        let t = std::env::temp_dir().join(format!("zex_gone_{}", trust::random_hex(8)));
        assert!(judge_levels(&t).is_ok());
        assert_eq!(clean(&t).unwrap(), Cleaned::Nothing);
    }

    /// A symlink above `target/` that belongs to another user is E1125, and the help
    /// says to use a path without it.
    ///
    /// The test after this one has a directory of another user there: also E1125, with
    /// help that names the common case (root in a container building someone else's
    /// project) and what to do about it. Reproducing that takes two users (root), so we
    /// only check the text.
    #[cfg(unix)]
    #[test]
    fn a_link_of_another_user_above_says_to_go_without_it() {
        let d = std::env::temp_dir().join(format!("zex_links_{}", trust::random_hex(8)));
        trust::make_dirs(&d.join("a"), trust::DIR_MODE).unwrap();
        std::os::unix::fs::symlink(d.join("a"), d.join("zb")).unwrap();
        let Error::Refused {
            code,
            message,
            help,
        } = open_above_error(
            &d.join("zb/t"),
            &d.join("zb"),
            &trust::Distrust::Owner(4242),
        )
        else {
            panic!("not refused");
        };
        assert_eq!(code, "E1125");
        assert!(message.contains("another user (uid 4242)"), "{message}");
        assert!(help.contains("use a path without the link"), "{help}");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_level_above_of_another_user_says_what_to_do() {
        let up = Path::new("/work/ann");
        let e = open_above_error(&up.join("p/target"), up, &trust::Distrust::Owner(1000));
        let Error::Refused {
            code,
            message,
            help,
        } = e
        else {
            panic!("not refused");
        };
        assert_eq!(code, "E1125");
        assert!(message.contains("`/work/ann` above it"), "{message}");
        for s in [
            "a directory above target/ belongs to another user (for example root in a \
             container building a project of another user)",
            "build as the user who owns `/work/ann`",
            "`ZEX_TARGET_DIR` to a directory of your own",
        ] {
            assert!(help.contains(s), "{help}");
        }
    }

    /// A header whose stat hasn't changed isn't reread. `/usr` can't be read as a
    /// file, and it's old.
    #[test]
    fn a_header_the_system_says_the_same_of_is_not_read_again() {
        let d = Path::new("/usr");
        let stat = stat_of(d);
        assert_ne!(stat, NOT_KNOWN);
        let h = Headers::default();
        assert_eq!(h.same(d, "x", &stat), Some(stat.clone()));
        assert!(same_text(d, "x", &stat));
        for other in [NOT_KNOWN.to_string(), format!("1{stat}")] {
            assert_eq!(h.same(d, "x", &other), None);
            assert!(!same_text(d, "x", &other));
        }
        // A file written just now can't be recognized without reading it.
        let f = std::env::temp_dir().join(format!("zex-n6-{}", std::process::id()));
        fs::write(&f, "x").unwrap();
        assert_eq!(stat_of(&f), NOT_KNOWN);
        let _ = fs::remove_file(&f);
    }

    /// Stamp copies whose directory is gone or has another stamp get
    /// deleted from `ZEX_HOME/targets`. The others stay, and so do
    /// files zex didn't make.
    #[test]
    fn copies_of_stamps_that_are_gone_are_removed() {
        let d = std::env::temp_dir().join(format!("zex-targets-{}", trust::random_hex(8)));
        let home = d.join("home");
        let targets = trust::kept_dir(&home, "targets").unwrap();
        let target = |n: &str| {
            let t = d.join(n).join("target");
            fs::create_dir_all(&t).unwrap();
            let t = t.canonicalize().unwrap();
            let stamp = trust::random();
            trust::put_mode(&t.join(STAMP), &stamp, 0o600).unwrap();
            let name = zex_pkg::sha256::hex(t.as_os_str().as_encoded_bytes());
            let copy = targets.join(name);
            let kept = stamp_copy(&stamp, &dir_id(&t).unwrap(), &t);
            trust::put_mode(&copy, &kept, 0o600).unwrap();
            (t, copy)
        };
        let (gone, gone_copy) = target("gone");
        let (other, other_copy) = target("other");
        let (_, kept_copy) = target("kept");
        let (moved, moved_copy) = target("moved");
        fs::remove_dir_all(&gone).unwrap();
        trust::put_mode(&other.join(STAMP), &trust::random(), 0o600).unwrap();
        // The same stamp in a copy of the directory doesn't count.
        let elsewhere = d.join("elsewhere");
        fs::rename(&moved, &elsewhere).unwrap();
        fs::create_dir_all(&moved).unwrap();
        fs::copy(elsewhere.join(STAMP), moved.join(STAMP)).unwrap();
        // Old format, which didn't record the directory.
        let old = targets.join("0".repeat(64));
        let mut was = trust::random().to_vec();
        was.extend(b"1 2\n");
        trust::put_mode(&old, &was, 0o600).unwrap();
        let mine = targets.join("mine");
        fs::write(&mine, "not zex's").unwrap();
        trim_targets(&targets);
        for c in [&gone_copy, &other_copy, &moved_copy, &old] {
            assert!(!c.exists(), "{}", c.display());
        }
        assert!(kept_copy.is_file() && mine.is_file());
        assert!(still_stamped(&fs::read(&kept_copy).unwrap()));
        fs::remove_dir_all(&d).unwrap();
    }
}
