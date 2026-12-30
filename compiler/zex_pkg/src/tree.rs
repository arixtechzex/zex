//! The files of a package: which ones we accept, how they're hashed, and how
//! they get into the cache.

use std::collections::HashSet;
use std::fs::{self, File, Metadata};
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};

use crate::git::{self, Repo};
use crate::sha256::{to_hex, Sha256};
use crate::store::FORMAT;
use crate::{scan, store, trust, Can, Fail, Options};

const MAX_PATH: usize = 512;
const MAX_DEPTH: usize = 64;

/// Device names, which exist in every directory on Windows.
const DEVICES: &[&str] = &["con", "prn", "aux", "nul", "conin$", "conout$", "clock$"];

/// Checks the path of a file in a package. It must refer to the same file on every
/// system and can't lead out of the package.
pub fn check_path(path: &[u8]) -> Result<&str, String> {
    let Ok(p) = std::str::from_utf8(path) else {
        return Err("a name that is not UTF-8".into());
    };
    if p.len() > MAX_PATH || p.split('/').count() > MAX_DEPTH {
        return Err(format!(
            "a path of more than {MAX_PATH} bytes or {MAX_DEPTH} parts"
        ));
    }
    for part in p.split('/') {
        check_name(part)?;
    }
    Ok(p)
}

fn check_name(n: &str) -> Result<(), String> {
    if matches!(n, "" | "." | "..") {
        return Err("a path with `.`, `..` or an empty part".into());
    }
    if n.len() > 255 {
        return Err("a name of more than 255 bytes".into());
    }
    if n.contains(|c: char| c.is_control() || "\\:<>\"|?*".contains(c)) {
        return Err("a name with a character that not every system has in names".into());
    }
    // Some file systems ignore these characters, so two names could be the same file.
    // And git treats a directory as `.git` if its name is that plus some of these.
    let unseen = |c: char| {
        matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{fff0}'..='\u{ffff}')
    };
    if n.contains(unseen) {
        return Err("a name with a character that is not seen".into());
    }
    if n.ends_with([' ', '.']) || n.starts_with(' ') {
        return Err("a name with a blank at an end, or a `.` at the end".into());
    }
    let low = fold(n);
    // If only some systems read a file under this name, it would be a module or a
    // `zex.toml` there that nobody looked at on the others.
    let ours = low.ends_with(".zex") && !n.ends_with(".zex");
    if ours || ["zex.toml", "zex.lock"].contains(&&low[..]) && n != low {
        return Err("a name with `.zex`, `zex.toml` or `zex.lock` in large letters".into());
    }
    // Windows' short name for `.git`.
    let short = low.strip_prefix("git~");
    if low == ".git" || short.is_some_and(|s| s.bytes().all(|b| b.is_ascii_digit())) {
        return Err("a file or directory `.git`".into());
    }
    let stem = low.split('.').next().unwrap_or_default().trim_end();
    let port = stem.strip_prefix("com").or(stem.strip_prefix("lpt"));
    let digit = |s: &str| matches!(s.chars().next(), Some('0'..='9' | '¹' | '²' | '³'));
    if DEVICES.contains(&stem) || port.is_some_and(|s| s.chars().count() == 1 && digit(s)) {
        return Err("a name that is a device on Windows".into());
    }
    Ok(())
}

/// Returns the same text for names that differ only in case. Goes through upper
/// case first, because only that turns `ſ` into an `s`.
fn fold(s: &str) -> String {
    s.to_uppercase().to_lowercase()
}

/// A name as shown in messages.
fn seen(path: &[u8]) -> String {
    let s = String::from_utf8_lossy(path);
    let s: String = s.chars().take(100).collect();
    s.escape_debug().to_string()
}

fn refused(why: &str, path: &[u8]) -> Fail {
    Fail::new("E1108", format!("{why}: `{}`", seen(path)))
}

/// The paths of a package so far, both files and directories.
#[derive(Default)]
struct Paths {
    seen: HashSet<String>,
    files: usize,
    dirs: usize,
    bytes: u64,
}

impl Paths {
    fn add(&mut self, path: &[u8], size: Option<u64>, o: &Options) -> Result<String, Fail> {
        let p = check_path(path).map_err(|why| refused(&why, path))?;
        if !self.seen.insert(fold(p)) {
            let why = "two names that differ only in the case of letters, or not at all";
            return Err(refused(why, path));
        }
        match size {
            Some(n) => {
                self.files += 1;
                self.bytes = self.bytes.saturating_add(n);
            }
            None => self.dirs += 1,
        }
        if self.files.max(self.dirs) > o.max_files {
            let msg = format!("it has more than {} files or directories", o.max_files);
            return Err(Fail::new("E1109", msg));
        }
        if self.bytes > o.max_bytes {
            return Err(git::too_large("it"));
        }
        Ok(p.to_string())
    }
}

/// The content hash of a package is the SHA-256 of the following bytes. For
/// each file, in byte order of the paths: length of the path (8 bytes,
/// big-endian), the path with `/` as separator, length of the content (8
/// bytes), the content. Since everything is preceded by its length, different
/// packages never give the same bytes. Directories only count through the files
/// in them. The executable bit doesn't count.
#[derive(Default)]
struct TreeHash(Sha256);

impl TreeHash {
    fn file(&mut self, path: &str, size: u64) {
        self.0.update(&(path.len() as u64).to_be_bytes());
        self.0.update(path.as_bytes());
        self.0.update(&size.to_be_bytes());
    }

    fn text(self) -> String {
        format!("sha256:{}", to_hex(&self.0.finish()))
    }
}

/// A directory that's deleted at the end, unless it got its real name.
pub struct Temp(pub PathBuf);

impl Temp {
    /// In one of the user's own directories, with modes from the umask.
    pub fn new(inside: &Path) -> Result<Temp, Fail> {
        // An unguessable name, created new, so never something that was there before.
        let dir = inside.join(format!(".tmp-{}", trust::random_hex(16)));
        fs::create_dir(&dir).map_err(|e| cannot_write(&dir, &e))?;
        Ok(Temp(dir))
    }

    /// In the package cache. Only this user can access it,
    /// whatever the umask is.
    pub fn cache(inside: &Path) -> Result<Temp, Fail> {
        let dir = inside.join(format!(".tmp-{}", trust::random_hex(16)));
        trust::make_dir(&dir, trust::DIR_MODE).map_err(|e| cannot_write(&dir, &e))?;
        Ok(Temp(dir))
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn cannot_write(p: &Path, e: &std::io::Error) -> Fail {
    Fail::new("E1110", format!("cannot write {}: {e}", p.display()))
}

/// The files of a commit in their own directory, which is deleted at the
/// end unless it's kept.
pub struct Unpacked {
    dir: Temp,
    /// `sha256:...`
    pub hash: String,
    pub bytes: u64,
}

impl Unpacked {
    pub fn dir(&self) -> &Path {
        &self.dir.0
    }

    /// Gives the directory its real name.
    pub fn keep(self, to: &Path) -> Result<(), Fail> {
        match fs::rename(&self.dir.0, to) {
            Ok(()) => Ok(()),
            // Another process was faster with the same files.
            Err(_) if to.is_dir() => Ok(()),
            Err(e) => Err(cannot_write(to, &e)),
        }
    }
}

/// Writes the files of a commit to a new directory inside `at`.
pub fn unpack(repo: &Repo, commit: &str, at: &Path, o: &Options) -> Result<Unpacked, Fail> {
    let mut paths = Paths::default();
    let (mut files, mut dirs) = (Vec::new(), Vec::new());
    repo.list(commit, |l| {
        match l.mode {
            b"040000" => dirs.push(paths.add(l.path, None, o)?),
            b"100644" | b"100755" | b"100664" => {
                let Some(size) = l.size else {
                    return Err(refused("a file that is not there", l.path));
                };
                files.push((paths.add(l.path, Some(size), o)?, l.id.to_string(), size));
            }
            b"120000" => return Err(refused("a symbolic link", l.path)),
            b"160000" => return Err(refused("a submodule", l.path)),
            _ => return Err(refused("neither a file nor a directory", l.path)),
        }
        Ok(())
    })?;
    files.sort();
    dirs.sort();
    let tmp = Temp::cache(at)?;
    // Two names that are only the same on this system, like the two forms of `é` on
    // macOS, are caught when we create the second one. And since every directory is in
    // the list, one that's missing has a `/` in its own name.
    let no = |to: &Path, path: &str, e: std::io::Error| match e.kind() {
        ErrorKind::AlreadyExists | ErrorKind::NotADirectory | ErrorKind::NotFound => {
            refused("a name that is that of another file here", path.as_bytes())
        }
        _ => cannot_write(to, &e),
    };
    for path in &dirs {
        let to = tmp.0.join(path);
        trust::make_dir(&to, trust::DIR_MODE).map_err(|e| no(&to, path, e))?;
    }
    let mut blobs = repo.blobs()?;
    let mut hash = TreeHash::default();
    for (path, id, size) in &files {
        let to = tmp.0.join(path);
        let f = File::options().write(true).create_new(true).open(&to);
        let mut f = f.map_err(|e| no(&to, path, e))?;
        hash.file(path, *size);
        blobs.read(id, *size, |piece| {
            hash.0.update(piece);
            f.write_all(piece).map_err(|e| cannot_write(&to, &e))
        })?;
        let mut may = f
            .metadata()
            .map_err(|e| cannot_write(&to, &e))?
            .permissions();
        may.set_readonly(true);
        // Read-only, and only for this user.
        #[cfg(unix)]
        std::os::unix::fs::PermissionsExt::set_mode(&mut may, 0o400);
        f.set_permissions(may).map_err(|e| cannot_write(&to, &e))?;
    }
    Ok(Unpacked {
        dir: tmp,
        hash: hash.text(),
        bytes: paths.bytes,
    })
}

fn make_dirs(file: &Path, root: &Path) -> std::io::Result<()> {
    match file.parent() {
        Some(d) if d != root => fs::create_dir_all(d),
        _ => Ok(()),
    }
}

/// A file of a tree on disk.
struct Found {
    path: String,
    meta: Metadata,
}

fn cannot_read(p: &Path, e: &std::io::Error) -> Fail {
    Fail::new("E1105", format!("cannot read {}: {e}", p.display()))
}

/// The files in a directory, sorted. It must be a tree that `unpack`
/// could have created.
fn files(dir: &Path, o: &Options) -> Result<Vec<Found>, Fail> {
    let mut paths = Paths::default();
    let mut files = Vec::new();
    let mut dirs = vec![(dir.to_path_buf(), String::new())];
    while let Some((d, at)) = dirs.pop() {
        for e in fs::read_dir(&d).map_err(|e| cannot_read(&d, &e))? {
            let e = e.map_err(|e| cannot_read(&d, &e))?;
            let path = format!("{at}{}", e.file_name().to_string_lossy());
            // For a link this is about the link itself, not its target.
            let meta = e.metadata().map_err(|x| cannot_read(&e.path(), &x))?;
            if meta.is_dir() {
                paths.add(path.as_bytes(), None, o)?;
                dirs.push((e.path(), path + "/"));
            } else if meta.is_file() {
                let path = paths.add(path.as_bytes(), Some(meta.len()), o)?;
                files.push(Found { path, meta });
            } else {
                return Err(refused("neither a file nor a directory", path.as_bytes()));
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// The paths of the files in a directory.
pub fn paths(dir: &Path, o: &Options) -> Result<Vec<String>, Fail> {
    Ok(files(dir, o)?.into_iter().map(|f| f.path).collect())
}

/// The hash of the files in a directory.
pub fn hash_dir(dir: &Path, o: &Options) -> Result<String, Fail> {
    hash_files(dir, &files(dir, o)?)
}

fn hash_files(dir: &Path, files: &[Found]) -> Result<String, Fail> {
    let mut hash = TreeHash::default();
    let mut buf = vec![0; 1 << 16];
    for Found { path, meta } in files {
        let p = dir.join(path);
        let mut f = File::open(&p).map_err(|e| cannot_read(&p, &e))?;
        hash.file(path, meta.len());
        let mut got = 0;
        loop {
            let n = f.read(&mut buf).map_err(|e| cannot_read(&p, &e))?;
            if n == 0 {
                break;
            }
            got += n as u64;
            hash.0.update(&buf[..n]);
        }
        if got != meta.len() {
            let why = "a file that changes while it is read";
            return Err(refused(why, path.as_bytes()));
        }
    }
    Ok(hash.text())
}

/// Asserts that a directory has the files with that hash, and that they can do what
/// `zex.lock` says. Every build does this, because whoever sends a change to
/// `vendor/` can also send one to `zex.lock`. Reading all files takes ten times as
/// long as looking at their change times, so those are saved in the cache under the
/// directory's path, and we only read the files if they're different. We use
/// `ctime`, which is set by the system and can't be chosen by anything a project is
/// copied or cloned with.
pub fn same(dir: &Path, want: &str, can: &Can, o: &Options) -> Result<(), Fail> {
    let files = files(dir, o)?;
    let state = state(&format!("{FORMAT} {want} {can}"), &files);
    let note = o.store("seen").ok().map(|d| {
        let name = dir.to_string_lossy();
        d.join(crate::sha256::hex(name.as_bytes()))
    });
    if let (Some(state), Some(n)) = (&state, &note) {
        if trust::read_trusted(n).is_ok_and(|s| s == state.as_bytes()) {
            return Ok(());
        }
    }
    let hash = hash_files(dir, &files)?;
    if hash != want {
        return Err(changed(want, &hash));
    }
    let is = scan::scan(dir, &store::manifest_in(dir));
    if is != *can {
        return Err(can.but(&is));
    }
    if let (Some(state), Some(n)) = (&state, &note) {
        // If this fails, the next build just reads the files again.
        let _ = write_whole(n, state);
    }
    Ok(())
}

/// Changes whenever a file is replaced. `None` if the system doesn't provide
/// enough information.
#[cfg(unix)]
fn state(want: &str, files: &[Found]) -> Option<String> {
    use std::os::unix::fs::MetadataExt;
    let mut h = Sha256::default();
    h.update(want.as_bytes());
    for Found { path, meta: m } in files {
        h.update(&(path.len() as u64).to_be_bytes());
        h.update(path.as_bytes());
        for n in [m.dev(), m.ino(), m.len()] {
            h.update(&n.to_be_bytes());
        }
        for n in [m.mtime(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()] {
            h.update(&n.to_be_bytes());
        }
    }
    Some(to_hex(&h.finish()))
}

#[cfg(not(unix))]
fn state(_: &str, _: &[Found]) -> Option<String> {
    None
}

/// The error for files that don't match a hash.
pub fn changed(want: &str, is: &str) -> Fail {
    let mut f = Fail::new("E1105", "these are not the files they should be");
    f.notes.push(format!("the hash should be {want}"));
    f.notes.push(format!("the hash is {is}"));
    f
}

/// Copies a tree from the cache to `to`, which must not exist. Nobody will see
/// a partial copy there.
pub fn copy(from: &Path, to: &Path, want: &str, o: &Options) -> Result<(), Fail> {
    let at = to.parent().unwrap_or(to);
    fs::create_dir_all(at).map_err(|e| cannot_write(at, &e))?;
    let tmp = Temp::new(at)?;
    for f in files(from, o)? {
        let (a, b) = (from.join(&f.path), tmp.0.join(&f.path));
        // `fs::copy` would also copy the read-only mode.
        let done = make_dirs(&b, &tmp.0)
            .and_then(|()| File::open(a))
            .and_then(|mut a| {
                let mut b = File::options().write(true).create_new(true).open(&b)?;
                std::io::copy(&mut a, &mut b)
            });
        done.map_err(|e| cannot_write(&b, &e))?;
    }
    let is = hash_dir(&tmp.0, o)?;
    if is != want {
        return Err(changed(want, &is));
    }
    fs::rename(&tmp.0, to).map_err(|e| cannot_write(to, &e))
}

/// Writes a file atomically: it has either all of `text` or its old content.
/// Replaces a link at `file` instead of writing through it.
pub fn write_whole(file: &Path, text: &str) -> std::io::Result<()> {
    trust::put(file, text.as_bytes())
}

/// Where to write `file` of the package in `root`. Follows links like an
/// editor does, but only if the target is in the package too. Otherwise
/// someone could send you a package whose `zex.lock` is a link to the one
/// of another project.
pub fn in_package(root: &Path, file: &Path) -> Result<PathBuf, Fail> {
    let is_link = fs::symlink_metadata(file).is_ok_and(|m| m.is_symlink());
    if !is_link {
        return Ok(file.to_path_buf());
    }
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let refused = || {
        let mut f = Fail::new(
            "E1121",
            format!("`{name}` is a link that leads out of the package, so it is not written"),
        );
        f.help = Some(format!("make `{name}` a file of its own"));
        f
    };
    let real = file.canonicalize().map_err(|_| refused())?;
    let root = root.canonicalize().map_err(|_| refused())?;
    if real.starts_with(&root) {
        Ok(real)
    } else {
        Err(refused())
    }
}

/// A file that's been written but only gets its name with `done`.
pub struct Prepared {
    tmp: PathBuf,
    file: PathBuf,
}

impl Prepared {
    /// Replaces `file` itself. Use [`in_package`] to find out which file that is.
    pub fn new(file: &Path, text: &str) -> std::io::Result<Prepared> {
        let tmp = trust::beside(file);
        let mut f = trust::create_new_umask(&tmp, 0o666)?;
        let p = Prepared {
            tmp,
            file: file.to_path_buf(),
        };
        f.write_all(text.as_bytes())?;
        if let Ok(m) = fs::metadata(&p.file) {
            f.set_permissions(m.permissions())?;
        }
        Ok(p)
    }

    pub fn done(self) -> std::io::Result<()> {
        fs::rename(&self.tmp, &self.file)
    }
}

impl Drop for Prepared {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.tmp);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        for s in [
            "a",
            ".gitignore",
            ".github/x.yml",
            "src/lib.zex",
            "tài liệu/đọc tôi.md",
            "common.c",
            "comx",
            "com10",
            "git~a",
            "a..b",
        ] {
            assert_eq!(check_path(s.as_bytes()), Ok(s));
        }
        for s in [
            "",
            "/a",
            "a/",
            "a//b",
            ".",
            "..",
            "../a",
            "a/../b",
            "a/./b",
            "a\\b",
            "..\\a",
            "c:a",
            "a\nb",
            "a\u{1b}[2J",
            "a\0",
            ".git",
            ".GIT/config",
            "a/.Git/hooks/x",
            ".g\u{200c}it",
            ".git\u{feff}",
            "GIT~1",
            "git~12/x",
            ".git ",
            ".git.",
            ".git::$INDEX_ALLOCATION",
            "nul",
            "NUL.txt",
            "a/Aux",
            "com1",
            "LPT9.zex",
            "com¹",
            "con .txt",
            "a ",
            " a",
            "a.",
            "a?",
            "a*",
        ] {
            assert!(check_path(s.as_bytes()).is_err(), "{s:?}");
        }
        assert!(check_path(b"a\xff").is_err());
        assert!(check_path("a/".repeat(64).as_bytes()).is_err());
        assert!(check_path(&[b'a'; 256]).is_err());
        assert!(check_path("abcdefg/".repeat(70).as_bytes()).is_err());
    }

    #[test]
    fn names_that_are_one_somewhere() {
        for (a, b) in [
            ("a", "A"),
            ("ß", "SS"),
            ("é", "É"),
            ("s", "ſ"),
            ("K", "\u{212a}"),
        ] {
            assert_eq!(fold(a), fold(b));
        }
    }
}
