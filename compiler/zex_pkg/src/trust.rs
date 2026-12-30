//! Protects what zex stores for the user, and writes files safely.
//!
//! `ZEX_HOME` and its directories are only used if nobody else can write to
//! them. Each must be a directory, not a link, that belongs to the user running
//! zex and isn't writable by its group or others ([`trusted_dir`]). When
//! reading a file from there, we don't follow links and require the same owner
//! and modes ([`read_trusted`]).
//!
//! Everything zex writes goes through [`put`]: it creates a file
//! with an unguessable name in the same directory, makes sure it's
//! really new, and renames it. A link at the destination is
//! replaced, never written through.

use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

use zex_syntax::diag::plain;

/// The value of `O_NOFOLLOW`, which the standard library doesn't provide. Only for
/// systems and processors where it's known. We don't guess: for all others it's 0,
/// and then we check for a link before and after opening the file. One test opens a
/// link with this flag on every system the tests run on.
fn nofollow(os: &str, arch: &str) -> i32 {
    match os {
        "macos" | "ios" | "freebsd" | "openbsd" | "netbsd" | "dragonfly" => 0x100,
        "linux" | "android" => match arch {
            "aarch64" | "arm" | "powerpc" | "powerpc64" | "m68k" => 0o100000,
            "x86" | "x86_64" | "mips" | "mips64" | "mips32r6" | "mips64r6" | "riscv32"
            | "riscv64" | "s390x" | "sparc" | "sparc64" | "loongarch64" | "csky" | "hexagon" => {
                0o400000
            }
            _ => 0,
        },
        _ => 0,
    }
}

/// [`nofollow`] for the current system.
fn o_nofollow() -> i32 {
    nofollow(std::env::consts::OS, std::env::consts::ARCH)
}

/// 32 unguessable bytes from `/dev/urandom`. If that doesn't
/// exist, from the keys that the standard library gets from the
/// system for its hash maps.
pub fn random() -> [u8; 32] {
    let mut b = [0u8; 32];
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileTypeExt;
        let from_device = File::open("/dev/urandom").and_then(|mut f| {
            if !f.metadata()?.file_type().is_char_device() {
                return Err(io::ErrorKind::InvalidData.into());
            }
            f.read_exact(&mut b)
        });
        if from_device.is_ok() {
            return b;
        }
    }
    use std::hash::{BuildHasher, Hasher};
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    for (i, part) in b.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_usize(i);
        h.write_u128(now);
        h.write_u32(std::process::id());
        part.copy_from_slice(&h.finish().to_le_bytes());
    }
    b
}

/// `n` random bytes (at most 32) in hex.
pub fn random_hex(n: usize) -> String {
    random()[..n.min(32)]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// An unguessable name next to `p`: `.<name>.<random>.tmp`.
pub fn beside(p: &Path) -> PathBuf {
    let name = p.file_name().map(|n| n.to_string_lossy().into_owned());
    let name = format!(".{}.{}.tmp", name.unwrap_or_default(), random_hex(12));
    p.with_file_name(name)
}

/// Whether [`beside`] could have made this file name: `.<name>.<24 hex>.tmp`.
pub fn is_beside(name: &str) -> bool {
    beside_of(name).is_some()
}

/// Gets `<name>` out of a name made by [`beside`], `.<name>.<24 hex>.tmp`.
pub fn beside_of(name: &str) -> Option<&str> {
    let inner = name.strip_prefix('.')?.strip_suffix(".tmp")?;
    let (of, r) = inner.rsplit_once('.')?;
    let hex = r.len() == 24 && r.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    hex.then_some(of)
}

/// Opens a file that isn't a link, with the options `o`.
pub fn open_nofollow(p: &Path, o: &mut OpenOptions) -> io::Result<File> {
    let flag = o_nofollow();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(o, flag);
    if flag == 0 && fs::symlink_metadata(p).is_ok_and(|m| m.is_symlink()) {
        return Err(link_error(p));
    }
    let f = o.open(p)?;
    if flag == 0 && !same_file(&f.metadata()?, &fs::symlink_metadata(p)?) {
        return Err(link_error(p));
    }
    Ok(f)
}

fn link_error(p: &Path) -> io::Error {
    io::Error::other(format!("`{}` is a symbolic link", p.display()))
}

#[cfg(unix)]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

#[cfg(not(unix))]
fn same_file(a: &Metadata, b: &Metadata) -> bool {
    !b.is_symlink() && a.len() == b.len()
}

/// Creates a new file with exactly this mode, never through a link.
/// Sets the mode on the open file right away, because the umask may
/// have changed it.
pub fn create_new(p: &Path, mode: u32) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, mode & 0o700);
    let f = open_nofollow(p, &mut o)?;
    set_mode(&f, mode)?;
    Ok(f)
}

/// Creates a new file, never through a link, with `mode` reduced by the umask. For
/// the user's own files, not for a cache.
pub fn create_new_umask(p: &Path, mode: u32) -> io::Result<File> {
    let mut o = OpenOptions::new();
    o.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, mode);
    open_nofollow(p, &mut o)
}

/// Opens a lock file, creating it if necessary, never through a link. If it belongs
/// to this user, sets its mode to [`FILE_MODE`] with `fchmod` on the open file,
/// whatever the umask was.
pub fn lock_file(p: &Path) -> io::Result<File> {
    let mut o = OpenOptions::new();
    // Also open it for reading, because NFSv4 grants shared locks only on files that
    // are open for reading.
    o.create(true).truncate(false).read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut o, FILE_MODE);
    let f = open_nofollow(p, &mut o)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = f.metadata()?;
        if m.mode() & 0o7777 != FILE_MODE && is_me(m.uid()) {
            set_mode(&f, FILE_MODE)?;
        }
    }
    Ok(f)
}

/// Sets the mode of an open file (`fchmod`).
fn set_mode(f: &File, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        f.set_permissions(fs::Permissions::from_mode(mode))
    }
    #[cfg(not(unix))]
    {
        let _ = (f, mode);
        Ok(())
    }
}

/// Sets the mode of a file that a tool wrote for zex, like an object
/// file from the C compiler or a program from the linker, because tools
/// use the umask. Works on the open file, and only if it belongs to this
/// user and isn't a link.
pub fn own_mode(p: &Path, mode: u32) -> io::Result<()> {
    let f = open_nofollow(p, OpenOptions::new().read(true))?;
    let m = f.metadata()?;
    if !m.is_file() {
        return Err(io::Error::other(format!("`{}` is not a file", p.display())));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !is_me(m.uid()) {
            let e = format!("`{}` belongs to another user", p.display());
            return Err(io::Error::other(e));
        }
        if m.mode() & 0o7777 == mode {
            return Ok(());
        }
    }
    set_mode(&f, mode)
}

/// For files that zex writes to its caches, in `target/` and `ZEX_HOME`. Only this
/// user can read or write them.
pub const FILE_MODE: u32 = 0o600;
/// For the directories zex creates there.
pub const DIR_MODE: u32 = 0o700;
/// For programs linked by zex, which others can run.
pub const EXE_MODE: u32 = 0o755;

/// Writes a file atomically, even if others write the same one: creates a
/// new file next to it, then renames it. A link at `p` is replaced. The
/// mode is [`FILE_MODE`].
pub fn put(p: &Path, b: &[u8]) -> io::Result<()> {
    put_mode(p, b, FILE_MODE)
}

/// [`put`] with a given mode.
pub fn put_mode(p: &Path, b: &[u8], mode: u32) -> io::Result<()> {
    let tmp = beside(p);
    let done = create_new(&tmp, mode)
        .and_then(|mut f| f.write_all(b))
        .and_then(|()| fs::rename(&tmp, p));
    if done.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    done
}

/// The user running zex, which is the owner of a pipe created by this process. The
/// standard library has no other way to find out without `unsafe`.
#[cfg(unix)]
pub fn uid() -> Option<u32> {
    use std::os::unix::fs::MetadataExt;
    static UID: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    *UID.get_or_init(|| {
        let (r, _w) = io::pipe().ok()?;
        let f = File::from(std::os::fd::OwnedFd::from(r));
        Some(f.metadata().ok()?.uid())
    })
}

/// A path for use in messages. Characters that shouldn't reach a terminal as they
/// are, including line breaks, are each replaced by a visible one ([`plain`]).
pub fn name(p: &Path) -> String {
    plain(&p.display().to_string()).replace('\n', "\u{fffd}")
}

/// A path as one word of a POSIX shell command shown in a message. It's left as is
/// if it only has letters, digits and `/ . _ - +`. Otherwise it goes in single
/// quotes, where nothing has a special meaning, with `'\''` for each `'`. The name
/// may come from a stranger (a repository that was fetched), and the user may paste
/// the command. A relative path starting with `-` gets a `./` so that it isn't an
/// option. `None` if we'd show something other than the path, because it isn't
/// UTF-8 or [`name`] would change it.
fn shell_word(p: &Path) -> Option<String> {
    let s = p.to_str().filter(|s| name(p) == *s)?;
    let s = match s.starts_with('-') {
        true => format!("./{s}"),
        false => s.to_string(),
    };
    let bare = |b: u8| b.is_ascii_alphanumeric() || b"/._-+".contains(&b);
    Some(match !s.is_empty() && s.bytes().all(bare) {
        true => s,
        false => format!("'{}'", s.replace('\'', "'\\''")),
    })
}

/// A mode change that a message suggests to the user. zex never
/// does it itself.
#[derive(Clone, Copy)]
pub enum Chmod {
    /// `g-w`
    Group,
    /// `go-w`
    Others,
    /// `+t`
    Sticky,
}

/// The command that applies it to all of `dirs`, in backticks. If one of them can't
/// be a word of a command ([`shell_word`]), a description of what to do. Both can
/// be the subject of a sentence.
pub fn chmod(what: Chmod, dirs: &[PathBuf]) -> String {
    let words: Option<Vec<String>> = dirs.iter().map(|d| shell_word(d)).collect();
    let (mode, act) = match what {
        Chmod::Group => ("g-w", "taking the write permission of the group from"),
        Chmod::Others => (
            "go-w",
            "taking the write permission of the group and of others from",
        ),
        Chmod::Sticky => ("+t", "setting the sticky bit of"),
    };
    match words {
        Some(w) => format!("`chmod {mode} {}`", w.join(" ")),
        None => {
            let names: Vec<String> = dirs.iter().map(|d| format!("`{}`", name(d))).collect();
            format!(
                "{act} {} (with characters that no command can show)",
                names.join(" and ")
            )
        }
    }
}

/// Why a directory or file isn't used.
#[derive(Debug)]
pub enum Distrust {
    Link,
    NotDir,
    NotFile,
    /// The user who owns it.
    Owner(u32),
    Group,
    Others,
    /// We can't find out what it is.
    Io(io::Error),
}

impl fmt::Display for Distrust {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Distrust::Link => write!(f, "it is a symbolic link"),
            Distrust::NotDir => write!(f, "it is not a directory"),
            Distrust::NotFile => write!(f, "it is not a file"),
            Distrust::Owner(u) => write!(f, "it belongs to another user (uid {u})"),
            Distrust::Group => write!(f, "its group can write it"),
            Distrust::Others => write!(f, "anybody can write it"),
            Distrust::Io(e) => write!(f, "{e}"),
        }
    }
}

impl Distrust {
    /// A complete sentence with the reason why `p` isn't used. After a colon, when `p`
    /// has been mentioned already, use just the reason ([`fmt::Display`]).
    pub fn of(&self, p: &Path) -> String {
        let shown = name(p);
        match self {
            Distrust::Link => format!("`{shown}` is a symbolic link"),
            Distrust::NotDir => format!("`{shown}` is not a directory"),
            Distrust::NotFile => format!("`{shown}` is not a file"),
            Distrust::Owner(u) => format!("`{shown}` belongs to another user (uid {u})"),
            Distrust::Group => format!("the group of `{shown}` can write to it"),
            Distrust::Others => format!("anybody can write to `{shown}`"),
            Distrust::Io(e) => format!("`{shown}`: {e}"),
        }
    }

    /// What the user can do about it. `p` is `home`, something inside it, or a
    /// directory above it. zex never changes modes itself.
    pub fn fix(&self, p: &Path, home: &Path) -> String {
        let shown = name(p);
        let chmod = |what| chmod(what, &[p.to_path_buf()]);
        let elsewhere = "set `ZEX_HOME` to a directory of your own, which only you can write";
        if !p.starts_with(home) {
            let away = "or set `ZEX_HOME` to a directory of your own in another place";
            return match self {
                Distrust::Group | Distrust::Others => {
                    let (shut, sticky) = (chmod(Chmod::Others), chmod(Chmod::Sticky));
                    format!("{shut} or {sticky} makes it usable; {away}")
                }
                _ => away.trim_start_matches("or ").into(),
            };
        }
        match self {
            Distrust::Group | Distrust::Others => {
                format!("{} makes it usable", chmod(Chmod::Others))
            }
            Distrust::Owner(_) => elsewhere.into(),
            Distrust::Link if p == home => {
                "set `ZEX_HOME` to the directory itself, not to a link".into()
            }
            Distrust::Link => format!("remove the link `{shown}`; zex makes the directory again"),
            Distrust::NotDir | Distrust::NotFile | Distrust::Io(_) => {
                format!("remove `{shown}`; zex makes it again")
            }
        }
    }

    /// Whether it means that someone else could have written there, as opposed to the
    /// place just being unusable.
    pub fn is_security(&self) -> bool {
        !matches!(self, Distrust::Io(_) | Distrust::NotDir | Distrust::NotFile)
    }
}

/// Checks that `m` describes a directory (`dir`) or a regular file, that its owner
/// is accepted by `mine`, and that neither its group nor others can write to it.
/// `m` must not come from following a link. `mine` is a parameter so that tests
/// can play another user.
///
/// This only looks at the modes. On Linux they cover POSIX ACLs too: with
/// an ACL, the group bits of `st_mode` are its mask, which limits all
/// named user and group entries. So an entry that lets another user write
/// shows up as `g+w`. On macOS an ACL can let others write without any
/// mode bit. zex doesn't read ACLs, because it's Rust without `unsafe`, so
/// that case isn't detected.
pub fn judge(m: &Metadata, dir: bool, mine: impl Fn(u32) -> bool) -> Result<(), Distrust> {
    if m.is_symlink() {
        return Err(Distrust::Link);
    }
    if dir && !m.is_dir() {
        return Err(Distrust::NotDir);
    }
    if !dir && !m.is_file() {
        return Err(Distrust::NotFile);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !mine(m.uid()) {
            return Err(Distrust::Owner(m.uid()));
        }
        if m.mode() & 0o002 != 0 {
            return Err(Distrust::Others);
        }
        if m.mode() & 0o020 != 0 {
            return Err(Distrust::Group);
        }
    }
    #[cfg(not(unix))]
    let _ = mine;
    Ok(())
}

/// The user running zex and nobody else.
#[cfg(unix)]
pub fn is_me(u: u32) -> bool {
    uid() == Some(u)
}

#[cfg(not(unix))]
pub fn is_me(_: u32) -> bool {
    true
}

/// Whether to go through something on the way to a directory we write
/// to. `is_link` says if it's a link, `owner` who created it, and `me`
/// is the user running zex. We only go through links that belong to `me`
/// or root (on macOS, `/tmp` is root's link to `private/tmp`). Another
/// user could point their own link somewhere else at any time, even in a
/// directory with the sticky bit such as `/tmp`, and even between our
/// check and our write.
pub fn link_is_followed(is_link: bool, owner: u32, me: u32) -> bool {
    !is_link || owner == me || owner == 0
}

/// Something that makes the way to a directory unsafe ([`chain`]).
#[derive(Debug)]
pub struct Unsafe {
    /// The directory, the link, or the entry of a directory with the sticky bit that
    /// we would go through.
    pub at: PathBuf,
    pub why: Distrust,
    /// Its owner at the time of the check.
    pub owner: Option<u32>,
}

impl Unsafe {
    /// Whether it's one of the user's own directories that only its group can write to
    /// as well, which is what `umask 002` produces.
    pub fn group_only_mine(&self) -> bool {
        matches!(self.why, Distrust::Group) && self.owner.is_some_and(is_me)
    }
}

/// Finds what makes the way to the directory `p` unsafe, in order.
/// Empty if it's safe. Goes from `/` down to `p` the way the
/// system would, and checks every level with `lstat`, never
/// following links blindly:
///
/// - Each directory above `p` must belong to the user running zex or to root.
///   Its group and others can't have write access unless it has the sticky bit
///   (`/tmp`). In that case the entry we go through, whether directory or link,
///   must belong to the user or root. Others can't rename those, but they can
///   create and change their own.
/// - A link must belong to the user or root ([`link_is_followed`]; on macOS
///   `/tmp` and `/var` are root's links). We then continue with its target, and
///   a `..` after the link goes up from there. The limit is 40 links.
/// - `p` itself, after following links, must be a directory of the user that
///   neither its group nor others can write to, sticky or not ([`judge`]).
///
/// From the first missing level on, the rest of the path is only
/// followed by name, because zex would create directories there and
/// never links. If a `..` leads back to an existing level, the
/// checks resume: with `new/../open/t`, we check `open` before
/// creating anything.
///
/// The same rules apply to `target/`, `ZEX_TARGET_DIR` and
/// `ZEX_HOME`, on macOS and Linux. If a level is merely
/// too open we go on, to find all of them. (When an
/// executable is copied to `target/`, we ask whether each
/// is only open to the user's group.) We stop at a level
/// we can't go through.
pub fn chain(p: &Path) -> Vec<Unsafe> {
    #[cfg(unix)]
    {
        match uid() {
            Some(me) => chain_by(p, me, |_, u| u),
            None => vec![Unsafe {
                at: p.to_path_buf(),
                why: Distrust::Io(io::Error::other("the user who runs zex is not known")),
                owner: None,
            }],
        }
    }
    #[cfg(not(unix))]
    {
        let _ = p;
        Vec::new()
    }
}

/// The first problem found by [`chain`], as an error.
pub fn chain_first(p: &Path) -> Result<(), (PathBuf, Distrust)> {
    match chain(p).into_iter().next() {
        Some(u) => Err((u.at, u.why)),
        None => Ok(()),
    }
}

/// [`chain`] for the user `me`. `owner_of` returns the owner of each level: the one
/// from `lstat`, but in tests some levels belong to another user.
#[cfg(unix)]
pub(crate) fn chain_by(p: &Path, me: u32, owner_of: impl Fn(&Path, u32) -> u32) -> Vec<Unsafe> {
    use std::os::unix::fs::MetadataExt;
    use std::path::Component;
    let mut bad = Vec::new();
    let start = match std::path::absolute(p) {
        Ok(s) => s,
        Err(e) => {
            let at = p.to_path_buf();
            bad.push(Unsafe {
                at,
                why: Distrust::Io(e),
                owner: None,
            });
            return bad;
        }
    };
    let push = |todo: &mut Vec<PathBuf>, p: &Path| {
        let parts: Vec<PathBuf> = p
            .components()
            .map(|c| PathBuf::from(c.as_os_str()))
            .collect();
        todo.extend(parts.into_iter().rev());
    };
    let ours = |u: u32| u == me || u == 0;
    // Checks a directory, where `last` means it's `p` itself. Returns whether it
    // has the sticky bit.
    let level = |d: &Path, m: &Metadata, last: bool, bad: &mut Vec<Unsafe>| {
        let owner = owner_of(d, m.uid());
        let sticky = m.mode() & 0o1000 != 0 && !last;
        let why = if !m.is_dir() {
            Some(Distrust::NotDir)
        } else if if last { owner != me } else { !ours(owner) } {
            Some(Distrust::Owner(owner))
        } else if !sticky && m.mode() & 0o002 != 0 {
            Some(Distrust::Others)
        } else if !sticky && m.mode() & 0o020 != 0 {
            Some(Distrust::Group)
        } else {
            None
        };
        if let Some(why) = why {
            let at = d.to_path_buf();
            bad.push(Unsafe {
                at,
                why,
                owner: Some(owner),
            });
        }
        sticky
    };
    let io = |at: &Path, e: io::Error| Unsafe {
        at: at.to_path_buf(),
        why: Distrust::Io(e),
        owner: None,
    };
    let mut todo = Vec::new();
    push(&mut todo, &start);
    let mut done = PathBuf::new();
    let mut sticky = false;
    let mut links = 0;
    // How many levels at the end of `done` don't exist.
    let mut missing = 0usize;
    while let Some(part) = todo.pop() {
        match part.components().next() {
            Some(Component::RootDir) => {
                done = PathBuf::from("/");
                match fs::symlink_metadata(&done) {
                    Ok(m) => sticky = level(&done, &m, todo.is_empty(), &mut bad),
                    Err(e) => {
                        bad.push(io(&done, e));
                        break;
                    }
                }
            }
            Some(Component::ParentDir) => {
                done.pop();
                if missing > 1 {
                    missing -= 1;
                    continue;
                }
                missing = 0;
                let m = match fs::symlink_metadata(&done) {
                    Ok(m) => m,
                    Err(e) => {
                        bad.push(io(&done, e));
                        break;
                    }
                };
                // If this was the last part, we've arrived at `p` itself, so check it as such and
                // not as a level on the way.
                sticky = if todo.is_empty() {
                    level(&done, &m, true, &mut bad)
                } else {
                    m.mode() & 0o1000 != 0
                };
            }
            Some(Component::Normal(n)) => {
                let at = done.join(n);
                if missing > 0 {
                    missing += 1;
                    done = at;
                    continue;
                }
                let m = match fs::symlink_metadata(&at) {
                    Ok(m) => m,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        missing = 1;
                        done = at;
                        continue;
                    }
                    Err(e) => {
                        bad.push(io(&at, e));
                        break;
                    }
                };
                let owner = owner_of(&at, m.uid());
                // An entry or link of another user in a sticky directory. They can
                // replace it at any time.
                let theirs =
                    !ours(owner) && (sticky || !link_is_followed(m.is_symlink(), owner, me));
                if theirs {
                    bad.push(Unsafe {
                        at,
                        why: Distrust::Owner(owner),
                        owner: Some(owner),
                    });
                    break;
                }
                if m.is_symlink() {
                    links += 1;
                    let to = match fs::read_link(&at) {
                        Ok(to) if links <= 40 => to,
                        Ok(_) => {
                            bad.push(io(&at, io::Error::other("more than 40 links on the way")));
                            break;
                        }
                        Err(e) => {
                            bad.push(io(&at, e));
                            break;
                        }
                    };
                    push(&mut todo, &to);
                    continue;
                }
                sticky = level(&at, &m, todo.is_empty(), &mut bad);
                if !m.is_dir() {
                    break;
                }
                done = at;
            }
            _ => {}
        }
    }
    bad
}

/// Creates `dir` and everything missing above it. The new directories get exactly
/// `mode`, set with `fchmod` once they exist, whatever the umask is. Existing
/// ones aren't changed.
pub fn make_dirs(dir: &Path, mode: u32) -> io::Result<()> {
    let mut missing = Vec::new();
    for d in dir.ancestors() {
        if d.as_os_str().is_empty() || fs::symlink_metadata(d).is_ok() {
            break;
        }
        missing.push(d);
    }
    for d in missing.into_iter().rev() {
        match make_dir(d, mode) {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && d.is_dir() => {}
            r => r?,
        }
    }
    // Follows links, like `create_dir_all`.
    if dir.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "`{}` is not a directory",
            dir.display()
        )))
    }
}

/// Creates the missing levels of `dir`, one at a time, starting below the first
/// one that exists, and never through a link. The system resolves the path as
/// written; existing levels, links included, have been checked by [`chain`]
/// before. Each new level is created with `mkdir`, which doesn't follow a link
/// in its place, and then checked with `lstat`: it must be the user's
/// directory, not a link, with mode `mode`. If another process created it in
/// the meantime, it must be the user's directory, not a link, and not writable
/// by its group or others.
pub fn make_levels(dir: &Path, mode: u32) -> io::Result<()> {
    let mut at = PathBuf::new();
    for c in dir.components() {
        at.push(c);
        if !matches!(c, std::path::Component::Normal(_)) || fs::symlink_metadata(&at).is_ok() {
            continue;
        }
        let made = match make_dir(&at, mode) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => false,
            Err(e) => return Err(e),
        };
        let m = fs::symlink_metadata(&at)?;
        let fits = if made {
            m.is_dir() && is_mine(&m) && mode_bits(&m) == mode & 0o777
        } else {
            judge(&m, true, is_me).is_ok()
        };
        if !fits {
            return Err(io::Error::other(format!(
                "`{}` is not a directory of yours that only you can write",
                at.display()
            )));
        }
    }
    if fs::metadata(dir)?.is_dir() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "`{}` is not a directory",
            dir.display()
        )))
    }
}

/// Whether what `m` describes belongs to the user.
fn is_mine(m: &fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        is_me(m.uid())
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        true
    }
}

/// The permission bits of what `m` describes.
fn mode_bits(m: &fs::Metadata) -> u32 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        m.mode() & 0o777
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0o700
    }
}

/// Creates a directory with exactly `mode`. Fails if it
/// already exists.
pub fn make_dir(d: &Path, mode: u32) -> io::Result<()> {
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, mode & 0o700);
    b.create(d)?;
    let f = open_nofollow(d, OpenOptions::new().read(true))?;
    if !f.metadata()?.is_dir() {
        return Err(io::Error::other(format!(
            "`{}` is not a directory",
            d.display()
        )));
    }
    set_mode(&f, mode)
}

/// Whether only the user running zex can write to the directory `p`: a real
/// directory, not a link, that belongs to them, without `g+w` and `o+w`.
pub fn trusted_dir(p: &Path) -> Result<(), Distrust> {
    let m = fs::symlink_metadata(p).map_err(Distrust::Io)?;
    judge(&m, true, is_me)
}

/// Whether `p` is a file, not a link, that only the user running zex can write to:
/// it belongs to them, without `g+w` and `o+w` ([`judge`]). Cached files are only
/// used again if this holds.
pub fn trusted_file(p: &Path) -> Result<(), Distrust> {
    let m = fs::symlink_metadata(p).map_err(Distrust::Io)?;
    judge(&m, false, is_me)
}

/// Reads a file in a [`trusted_dir`]. Doesn't follow links, and requires the same
/// owner and modes as for the directory.
pub fn read_trusted(p: &Path) -> io::Result<Vec<u8>> {
    let f = open_nofollow(p, OpenOptions::new().read(true))?;
    read_judged(f, is_me)
}

fn read_judged(mut f: File, mine: impl Fn(u32) -> bool) -> io::Result<Vec<u8>> {
    judge(&f.metadata()?, false, mine).map_err(|e| io::Error::other(e.to_string()))?;
    let mut b = Vec::new();
    f.read_to_end(&mut b)?;
    Ok(b)
}

/// Creates a directory that only its owner can use, and everything
/// missing above it.
fn make(dir: &Path) -> io::Result<()> {
    make_dirs(dir, DIR_MODE)
}

/// The directory `name` in `home`, created if necessary. The way to `home` must be
/// safe ([`chain`]) and the directory a [`trusted_dir`]. The error has the
/// offending level and the reason.
pub fn kept_dir(home: &Path, name: &str) -> Result<PathBuf, (PathBuf, Distrust)> {
    if !home.is_absolute() {
        let e = io::Error::other("it is not a full path");
        return Err((home.to_path_buf(), Distrust::Io(e)));
    }
    let dir = home.join(name);
    // Check this before creating anything in it, and again
    // once it exists.
    chain_first(home)?;
    make(home).map_err(|e| (home.to_path_buf(), Distrust::Io(e)))?;
    chain_first(home)?;
    make(&dir).map_err(|e| (dir.clone(), Distrust::Io(e)))?;
    trusted_dir(&dir).map_err(|e| (dir.clone(), e))?;
    Ok(dir)
}

/// Where to find something that [`kept_dir`] rejected, for messages: just `at` if
/// that's `home` or inside it, otherwise `home` and `at`.
pub fn where_kept(at: &Path, home: &Path) -> String {
    if at.starts_with(home) {
        format!("`{}`", name(at))
    } else {
        format!("`{}`, because of `{}` above it", name(home), name(at))
    }
}

/// Creates a new directory in `inside` with an unguessable name that only its owner
/// can use. Fails if it already exists, or if the result isn't a directory of this
/// user that nobody else can use.
pub fn fresh_dir(inside: &Path) -> io::Result<PathBuf> {
    fresh_dir_named(inside, "")
}

/// [`fresh_dir`] with a name made of `prefix` and the random part.
pub fn fresh_dir_named(inside: &Path, prefix: &str) -> io::Result<PathBuf> {
    let d = inside.join(format!("{prefix}{}", random_hex(16)));
    new_own_dir(&d)?;
    Ok(d)
}

/// Creates a directory next to `dest` ([`beside`]) for one run of a tool whose
/// output zex reads or links, i.e. the C compiler or the linker. The tool writes
/// there, where nobody else can open the output no matter which modes the umask
/// gives it. When it's done, zex sets the modes and renames the file to `dest`.
/// Checks the new directory with `lstat`: it must belong to this user, not be a
/// link, and be usable only by them.
pub fn tool_dir(dest: &Path) -> io::Result<PathBuf> {
    let d = beside(dest);
    new_own_dir(&d)?;
    Ok(d)
}

/// Creates the new directory `d` with [`DIR_MODE`] and checks it. If it isn't
/// a directory of this user, not a link, that only they can use, deletes it
/// and returns an error.
pub fn new_own_dir(d: &Path) -> io::Result<()> {
    make_dir(d, DIR_MODE)?;
    let m = fs::symlink_metadata(d)?;
    let mut only_mine = judge(&m, true, is_me).is_ok();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        only_mine &= m.mode() & 0o077 == 0;
    }
    if !only_mine {
        let _ = fs::remove_dir(d);
        let e = format!("`{}` is not a directory that only you can use", d.display());
        return Err(io::Error::other(e));
    }
    Ok(())
}

/// A [`fresh_dir`] in the system's temporary directory (`TMPDIR`), for when
/// `ZEX_HOME` can't be used.
pub fn fresh_temp() -> Result<PathBuf, String> {
    fresh_temp_named("")
}

/// A path as an argument for another program. Relative ones get a `./` in
/// front, so that no program takes them for anything other than a path:
/// not an option (`-x`), and not a file with arguments (`@x`, which gcc
/// and clang read anywhere, even after `-o`). Use this for every path
/// passed to the C compiler, the linker, `llvm-profdata`, git and the
/// tools used by `zex bundle`.
pub fn path_arg(p: &Path) -> std::borrow::Cow<'_, std::ffi::OsStr> {
    let b = p.as_os_str().as_encoded_bytes();
    let plain = p.is_absolute()
        || b.is_empty()
        || b == b"."
        || b == b".."
        || b.starts_with(b"./")
        || b.starts_with(b"../");
    if plain {
        std::borrow::Cow::Borrowed(p.as_os_str())
    } else {
        std::borrow::Cow::Owned(Path::new(".").join(p).into_os_string())
    }
}

/// [`fresh_temp`] with a name made of `prefix` and the random part.
pub fn fresh_temp_named(prefix: &str) -> Result<PathBuf, String> {
    // Make it absolute. A relative `TMPDIR` like `-t` would reach the C
    // compiler as an option.
    let base = std::env::temp_dir();
    let base = std::path::absolute(&base).unwrap_or(base);
    // `TMPDIR` itself may be root's sticky `/tmp`, so first check what's above it.
    let real = base.canonicalize().unwrap_or_else(|_| base.clone());
    if let Some(u) = chain(&base).into_iter().find(|u| u.at != real) {
        return Err(format!("`{}`: {}", u.at.display(), u.why));
    }
    let fresh = fresh_dir_named(&base, prefix)
        .map_err(|e| format!("cannot make a directory in `{}`: {e}", base.display()))?;
    // Check the way to it as for every directory zex uses, including a `TMPDIR` with
    // the sticky bit (`/tmp`).
    if let Err((at, why)) = chain_first(&fresh) {
        let _ = fs::remove_dir(&fresh);
        return Err(format!("`{}`: {why}", at.display()));
    }
    Ok(fresh)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whatever the name of a path is, in a command shown by a message it's one word
    /// for the shell, and stands for exactly that path. If we can't show the path,
    /// there's no command. Has a real shell read each one.
    #[cfg(unix)]
    #[test]
    fn a_path_in_a_command_is_one_word_and_nothing_runs() {
        use std::os::unix::ffi::OsStrExt;
        let d = dir("shell_word");
        fs::create_dir_all(&d).unwrap();
        for p in ["/a/b_c-1.2+3", "target/debug"] {
            assert_eq!(shell_word(Path::new(p)).unwrap(), p, "as it is");
        }
        assert_eq!(shell_word(Path::new("/it's")).unwrap(), r"'/it'\''s'");
        assert_eq!(shell_word(Path::new("-rf")).unwrap(), "./-rf");
        for p in [
            "/a/b_c-1.2+3",
            "/a b",
            "/it's",
            "/''",
            "/$(touch ran)",
            "/`touch ran`",
            "/';touch ran;'",
            "/a;touch ran",
            "/a&touch ran",
            "/a|touch ran",
            "/a>ran",
            "/$HOME",
            "/a\\",
            "/a\"b",
            "/*",
            "~",
            "#a",
            "!a",
            "/d\u{1ef1} \u{e1}n",
        ] {
            let w = shell_word(Path::new(p)).unwrap();
            let o = std::process::Command::new("/bin/sh")
                .args(["-c", &format!("printf '[%s]' {w}")])
                .current_dir(&d)
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&o.stdout), format!("[{p}]"), "{w}");
            assert!(o.status.success() && o.stderr.is_empty(), "{w}");
            assert_eq!(fs::read_dir(&d).unwrap().count(), 0, "{w}: something ran");
        }
        let bytes = Path::new(std::ffi::OsStr::from_bytes(b"/a\xff"));
        let odd = ["/a\nb", "/a\tb", "/\u{1b}[2J", "/\u{7f}", "/\u{202e}a"];
        for p in odd.iter().map(Path::new).chain([bytes]) {
            assert_eq!(shell_word(p), None, "{p:?}");
            for what in [Chmod::Group, Chmod::Others, Chmod::Sticky] {
                let said = chmod(what, &["/ok".into(), p.to_path_buf()]);
                assert!(!said.contains("chmod"), "{said:?}");
                assert!(said.contains(&format!("`{}`", name(p))), "{said:?}");
                assert!(!said.contains(char::is_control), "{said:?}");
            }
        }
        assert_eq!(
            chmod(Chmod::Group, &["/a b".into(), "/c".into()]),
            "`chmod g-w '/a b' /c`"
        );
        fs::remove_dir_all(&d).unwrap();
    }

    /// A relative path passed to another program starts with `./`.
    #[test]
    fn a_path_argument_is_never_an_option_or_a_file_of_arguments() {
        for (p, want) in [
            ("@x.c", "./@x.c"),
            ("-t/debug/a.o", "./-t/debug/a.o"),
            ("target/a.o", "./target/a.o"),
            (".hidden", "./.hidden"),
            ("./@x", "./@x"),
            ("../@x", "../@x"),
            ("/abs/@x", "/abs/@x"),
            (".", "."),
        ] {
            assert_eq!(path_arg(Path::new(p)), std::ffi::OsStr::new(want), "{p}");
        }
    }

    /// The checks along the way to a directory. `owner_of` pretends that
    /// some levels belong to another user, because a single account
    /// can't create those.
    #[cfg(unix)]
    #[test]
    fn the_chain_is_safe_only_when_every_level_is() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let me = uid().unwrap();
        let d = dir("chain").canonicalize().unwrap();
        let mode =
            |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m)).unwrap();
        let of = |p: &Path| chain_by(p, me, |_, u| u);
        let whys = |v: Vec<Unsafe>| -> Vec<(PathBuf, String)> {
            v.into_iter()
                .map(|u| (u.at, format!("{:?}", u.why)))
                .collect()
        };
        assert!(of(&d).is_empty(), "{:?}", whys(of(&d)));
        assert!(of(&d.join("missing/t")).is_empty());
        let open = d.join("open");
        make(&open).unwrap();
        // Too open further up: finds each one and goes on.
        mode(&open, 0o777);
        let got = whys(of(&open.join("t")));
        assert_eq!(got, [(open.clone(), "Others".to_string())]);
        mode(&open, 0o775);
        let v = of(&open.join("t"));
        assert!(v.len() == 1 && v[0].group_only_mine(), "{:?}", whys(v));
        // Sticky is enough for a level above, but the next entry must be ours.
        mode(&open, 0o1777);
        assert!(of(&open.join("t")).is_empty());
        let t = open.join("t");
        make(&t).unwrap();
        assert!(of(&t).is_empty());
        let theirs = chain_by(&t, me, |p, u| if p == t { 4242 } else { u });
        assert_eq!(whys(theirs), [(t.clone(), "Owner(4242)".to_string())]);
        // For the directory itself, sticky isn't enough, and it has to be the user's.
        let v = whys(of(&open));
        assert_eq!(v, [(open.clone(), "Others".to_string())]);
        let v = whys(chain_by(&t, me, |p, u| if p == open { 0 } else { u }));
        assert!(v.is_empty(), "root's sticky directory above: {v:?}");
        let v = whys(chain_by(&open, me, |p, u| if p == open { 0 } else { u }));
        assert_eq!(v, [(open.clone(), "Owner(0)".to_string())]);
        mode(&open, 0o700);
        // Links: goes through those of the user and root, but not through others.
        let a = d.join("a");
        make(&a.join("b")).unwrap();
        let l = d.join("l");
        symlink(&a, &l).unwrap();
        symlink("a/b", d.join("rel")).unwrap();
        for p in [
            l.join("t"),
            d.join("rel/t"),
            d.join("rel/../b/t"),
            l.join("b/../t"),
        ] {
            assert!(of(&p).is_empty(), "{}: {:?}", p.display(), whys(of(&p)));
        }
        let theirs = |p: &Path, owner: u32| {
            let l = &l;
            chain_by(p, me, move |q, u| if q == l { owner } else { u })
        };
        assert_eq!(
            whys(theirs(&l.join("t"), 4242)),
            [(l.clone(), "Owner(4242)".to_string())]
        );
        assert!(theirs(&l.join("t"), 0).is_empty(), "root's link");
        // If the directory itself is a link, its target is checked.
        mode(&a, 0o777);
        assert_eq!(whys(of(&l)), [(a.clone(), "Others".to_string())]);
        mode(&a, 0o700);
        // A loop of links, and a file on the way.
        symlink(d.join("loop"), d.join("loop")).unwrap();
        let v = whys(of(&d.join("loop/t")));
        assert!(v.len() == 1 && v[0].1.starts_with("Io("), "{v:?}");
        fs::write(d.join("f"), "").unwrap();
        assert_eq!(
            whys(of(&d.join("f/t"))),
            [(d.join("f"), "NotDir".to_string())]
        );
        // Everything above `d` (the system's temporary directory) is safe.
        assert!(chain(&d).is_empty(), "{:?}", whys(chain(&d)));
        fs::remove_dir_all(&d).unwrap();
    }

    /// A link on the way is only followed if it belongs to
    /// the user or root.
    #[test]
    fn only_a_link_of_the_user_or_of_root_is_followed() {
        assert!(link_is_followed(true, 501, 501));
        assert!(link_is_followed(true, 0, 501));
        assert!(!link_is_followed(true, 502, 501));
        assert!(!link_is_followed(true, 501, 0));
        assert!(link_is_followed(false, 502, 501));
        assert!(link_is_followed(true, 0, 0));
    }

    #[test]
    fn names_beside_are_known_again() {
        for n in ["a", ".zex-stamp", "x.o", "front.txt", ""] {
            let b = beside(&Path::new("d").join(n));
            let b = b.file_name().unwrap().to_str().unwrap();
            assert!(is_beside(b), "{b}");
            if !n.is_empty() {
                assert_eq!(beside_of(b), Some(n), "{b}");
            }
        }
        for n in [
            ".a.tmp",
            "a.0123456789abcdef01234567.tmp",
            ".a.0123456789ABCDEF01234567.tmp",
        ] {
            assert!(!is_beside(n), "{n}");
        }
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("zex-trust-{name}-{}", random_hex(8)));
        make(&d).unwrap();
        d
    }

    /// `O_NOFOLLOW` is never guessed. m68k has the same value as arm. alpha,
    /// parisc and all processors not listed have none, so we check for a link
    /// before and after opening.
    #[test]
    fn o_nofollow_is_known_or_not_used() {
        for (os, arch, flag) in [
            ("macos", "aarch64", 0x100),
            ("freebsd", "x86_64", 0x100),
            ("linux", "x86_64", 0o400000),
            ("linux", "aarch64", 0o100000),
            ("linux", "m68k", 0o100000),
            ("linux", "powerpc64", 0o100000),
            ("linux", "sparc64", 0o400000),
            ("linux", "riscv64", 0o400000),
            ("linux", "alpha", 0),
            ("linux", "parisc", 0),
            ("linux", "what-comes-next", 0),
            ("solaris", "x86_64", 0),
        ] {
            assert_eq!(nofollow(os, arch), flag, "{os} {arch}");
        }
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        assert_ne!(o_nofollow(), 0);
    }

    #[test]
    fn random_is_not_the_same_twice() {
        assert_ne!(random(), random());
        assert_ne!(random(), [0; 32]);
        let (a, b) = (beside(Path::new("/x/y.o")), beside(Path::new("/x/y.o")));
        assert_ne!(a, b);
        assert_eq!(a.parent(), Some(Path::new("/x")));
        assert!(a.to_string_lossy().starts_with("/x/.y.o."));
    }

    #[test]
    #[cfg(unix)]
    fn the_user_is_the_one_who_runs_this() {
        let out = std::process::Command::new("/usr/bin/id")
            .arg("-u")
            .output()
            .unwrap();
        let id: u32 = String::from_utf8(out.stdout)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        assert_eq!(uid(), Some(id));
    }

    #[test]
    #[cfg(unix)]
    fn links_are_not_opened() {
        let d = dir("links");
        let (f, l) = (d.join("f"), d.join("l"));
        fs::write(&f, "x").unwrap();
        std::os::unix::fs::symlink(&f, &l).unwrap();
        assert!(open_nofollow(&f, OpenOptions::new().read(true)).is_ok());
        assert!(open_nofollow(&l, OpenOptions::new().read(true)).is_err());
        assert!(read_trusted(&l).is_err());
        assert_eq!(read_trusted(&f).unwrap(), b"x");
        // `create_new` never opens an existing file or a link.
        assert!(create_new(&f, 0o600).is_err());
        assert!(create_new(&l, 0o600).is_err());
        let dangling = d.join("dangling");
        std::os::unix::fs::symlink(d.join("nowhere"), &dangling).unwrap();
        assert!(create_new(&dangling, 0o600).is_err());
        assert!(!d.join("nowhere").exists());
        // `put` replaces the link and doesn't touch its target.
        put(&l, b"new").unwrap();
        assert_eq!(fs::read(&f).unwrap(), b"x");
        assert_eq!(fs::read(&l).unwrap(), b"new");
        assert!(!fs::symlink_metadata(&l).unwrap().is_symlink());
        let left: Vec<_> = fs::read_dir(&d).unwrap().flatten().collect();
        assert_eq!(left.len(), 3, "no temporary file stays");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn only_what_nobody_else_can_write_is_trusted() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = dir("modes");
        let mode = |p: &Path, m: u32| fs::set_permissions(p, fs::Permissions::from_mode(m));
        assert!(trusted_dir(&d).is_ok());
        for (m, want) in [(0o775, "group"), (0o757, "anybody"), (0o777, "anybody")] {
            mode(&d, m).unwrap();
            let e = trusted_dir(&d).unwrap_err().to_string();
            assert!(e.contains(want), "{m:o}: {e}");
        }
        mode(&d, 0o755).unwrap();
        assert!(trusted_dir(&d).is_ok());
        let f = d.join("f");
        fs::write(&f, "x").unwrap();
        mode(&f, 0o664).unwrap();
        assert!(read_trusted(&f).is_err());
        mode(&f, 0o644).unwrap();
        assert!(read_trusted(&f).is_ok());
        assert!(matches!(trusted_dir(&f), Err(Distrust::NotDir)));
        let l = d.join("l");
        symlink(&d, &l).unwrap();
        assert!(matches!(trusted_dir(&l), Err(Distrust::Link)));
        // Another user, by passing a different owner check.
        let me = uid().unwrap();
        let m = fs::symlink_metadata(&d).unwrap();
        assert!(judge(&m, true, |u| u == me).is_ok());
        assert!(matches!(
            judge(&m, true, |u| u == me + 1),
            Err(Distrust::Owner(u)) if u == me
        ));
        let file = File::open(&f).unwrap();
        assert!(read_judged(file, |u| u == me + 1).is_err());
        let file = File::open(&f).unwrap();
        assert_eq!(read_judged(file, |u| u == me).unwrap(), b"x");
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    #[cfg(unix)]
    fn kept_dirs_and_fresh_ones() {
        use std::os::unix::fs::PermissionsExt;
        let d = dir("kept");
        let home = d.join("home");
        let b = kept_dir(&home, "build").unwrap();
        for p in [&home, &b] {
            let m = fs::metadata(p).unwrap().permissions().mode();
            assert_eq!(m & 0o777, 0o700, "{}", p.display());
        }
        fs::set_permissions(&b, fs::Permissions::from_mode(0o770)).unwrap();
        let (at, why) = kept_dir(&home, "build").unwrap_err();
        assert_eq!(at, b);
        assert!(why.is_security() && why.fix(&at, &home).contains("chmod go-w"));
        // What to do about a link depends on where it is.
        let to_home = Distrust::Link.fix(&home, &home);
        assert!(
            to_home.contains("set `ZEX_HOME` to the directory itself"),
            "{to_home}"
        );
        let in_home = Distrust::Link.fix(&b, &home);
        let want = format!("remove the link `{}`", b.display());
        assert!(
            in_home.contains(&want) && !in_home.contains("ZEX_HOME"),
            "{in_home}"
        );
        let above = Distrust::Others.fix(&d, &home);
        assert!(
            above.contains("chmod +t") && above.contains("ZEX_HOME"),
            "{above}"
        );
        assert_eq!(where_kept(&b, &home), format!("`{}`", b.display()));
        assert!(where_kept(&d, &home).contains("above it"));
        assert!(kept_dir(Path::new("rel"), "build").is_err());
        let f = fresh_dir(&home).unwrap();
        let m = fs::metadata(&f).unwrap().permissions().mode();
        assert_eq!(m & 0o777, 0o700);
        assert_ne!(fresh_dir(&home).unwrap(), f);
        fs::remove_dir_all(&d).unwrap();
    }

    /// The user's own home isn't used if it's in a directory that anybody can write to.
    /// A directory with the sticky bit, like `/tmp`, is safe.
    #[test]
    #[cfg(unix)]
    fn every_directory_above_home_is_judged() {
        use std::os::unix::fs::{symlink, PermissionsExt};
        let d = dir("above").canonicalize().unwrap();
        let open = d.join("open");
        let home = open.join("deep").join("home");
        let set = |m: u32| fs::set_permissions(&open, fs::Permissions::from_mode(m)).unwrap();
        assert!(kept_dir(&home, "build").is_ok());
        for (m, ok) in [
            (0o777, false),
            (0o775, false),
            (0o1777, true),
            (0o755, true),
        ] {
            set(m);
            match kept_dir(&home, "build") {
                Ok(_) => assert!(ok, "{m:o}"),
                Err((at, why)) => {
                    assert!(
                        !ok && at == open && why.is_security(),
                        "{m:o}: {at:?} {why}"
                    )
                }
            }
        }
        // Through a link: checks the target directory, and also the
        // directory the link is in.
        let link = d.join("link");
        symlink(open.join("deep"), &link).unwrap();
        assert!(kept_dir(&link.join("home"), "build").is_ok());
        set(0o777);
        let (at, _) = kept_dir(&link.join("home"), "build").unwrap_err();
        assert_eq!(at, open);
        set(0o755);
        fs::set_permissions(&d, fs::Permissions::from_mode(0o777)).unwrap();
        let (at, _) = kept_dir(&link.join("home"), "build").unwrap_err();
        assert_eq!(at, d);
        fs::set_permissions(&d, fs::Permissions::from_mode(0o700)).unwrap();
        fs::remove_dir_all(&d).unwrap();
    }
}
