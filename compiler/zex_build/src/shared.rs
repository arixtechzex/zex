//! Object files shared by all of a user's projects, so that the runtime and the
//! library are compiled once per C compiler and set of flags instead of again
//! in every `target/`.
//!
//! They live in `$ZEX_HOME/build`, each in a directory named by a hash of its
//! inputs: the text, the flags, the C compiler, and the parts of the environment it
//! looks at. We only learn which system headers were used after the compiler has
//! run, so a hash of each is stored with the object, and the object is reused only
//! while they still match. File times never decide that.
//!
//! Nothing here can fail a build. If something goes wrong, the file is compiled as
//! if this directory didn't exist.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

use zex_cgen::fnv;
use zex_pkg::sha256::{to_hex, Sha256};
use zex_pkg::trust;

use crate::target::{Cc, MORE_INLINE};

/// Size limit for these directories; above it, the least recently used
/// ones are deleted.
const MOST: u64 = 256 << 20;

const FIRST: &str = "zex object 1";

pub struct Shared {
    dir: PathBuf,
    /// What all files of this build have in common.
    base: String,
    /// Headers read so far, with their hashes.
    seen: Mutex<HashMap<String, Option<(String, String)>>>,
}

/// An object file's location, whether or not it exists yet.
pub struct Place {
    dir: PathBuf,
}

impl Shared {
    /// `None` if the objects would depend on where they're built, or if others may
    /// write to the directory.
    pub fn open(home: &Path, cc: &Cc, flags: &[String]) -> Option<Shared> {
        if !home.is_absolute() || !cc.args.iter().chain(flags).all(|a| plain(a)) {
            return None;
        }
        let dir = kept_dir(home, "build")?;
        let mut base = format!("{FIRST}\n{}\n{}\n{}\n", cc.shown(), cc.about, cc.id()?);
        for f in flags {
            base.push_str(f);
            base.push('\n');
        }
        base.push_str(&env());
        Some(Shared {
            dir,
            base,
            seen: Mutex::default(),
        })
    }

    /// Where the object built from `files` belongs. The first file is the one
    /// that gets compiled.
    pub fn place(&self, files: &[(&str, &str)]) -> Place {
        let mut h = Sha256::default();
        let mut add = |s: &str| {
            h.update(&(s.len() as u64).to_le_bytes());
            h.update(s.as_bytes());
        };
        add(&self.base);
        for (name, text) in files {
            add(name);
            add(text);
        }
        Place {
            dir: self.dir.join(to_hex(&h.finish())),
        }
    }

    /// The object and the headers it was built from, provided it exists, is intact, and
    /// none of those headers has changed.
    pub fn get(&self, p: &Place) -> Option<(Vec<u8>, crate::Heard)> {
        trust::trusted_dir(&p.dir).ok()?;
        let path = p.dir.join("object");
        let all = trust::read_trusted(&path).ok()?;
        let end = all.windows(2).position(|w| w == b"\n\n")? + 2;
        let mut lines = std::str::from_utf8(&all[..end]).ok()?.lines();
        let (first, object) = (lines.next()?, &all[end..]);
        if first != FIRST || lines.next()? != hash(object) {
            return None;
        }
        let mut heard = Vec::new();
        for l in lines.take_while(|l| !l.is_empty()) {
            let (h, file) = l.split_once(' ')?;
            let (now, stat) = self.header(file)?;
            if now != h {
                return None;
            }
            heard.push((PathBuf::from(file), now, stat));
        }
        used(&path);
        Some((object.to_vec(), heard))
    }

    /// Writes the sources to where they're compiled. Debuggers will find them there,
    /// and the object doesn't mention any project.
    pub fn sources(&self, p: &Place, files: &[(&str, &str)]) -> Option<PathBuf> {
        make(&p.dir)?;
        for (name, text) in files {
            let f = p.dir.join(name);
            if !trust::read_trusted(&f).is_ok_and(|b| b == text.as_bytes()) {
                put(&f, text.as_bytes())?;
            }
        }
        Some(p.dir.join(files.first()?.0))
    }

    /// Stores the object. `deps` is the C compiler's list of the files it read, as a
    /// `make` rule. Returns the headers with their hashes.
    pub fn keep(&self, p: &Place, object: &[u8], deps: &str) -> Option<crate::Heard> {
        let mut all = format!("{FIRST}\n{}\n", hash(object));
        let mut heard = Vec::new();
        for f in prerequisites(deps) {
            if Path::new(&f).parent() == Some(&*p.dir) {
                continue;
            }
            // Don't store a path that depends on the directory or doesn't fit on one line.
            if !Path::new(&f).is_absolute() || f.contains('\n') {
                return None;
            }
            let (h, stat) = self.header(&f)?;
            all.push_str(&format!("{h} {f}\n"));
            heard.push((PathBuf::from(f), h, stat));
        }
        all.push('\n');
        let mut all = all.into_bytes();
        all.extend(object);
        put(&p.dir.join("object"), &all)?;
        // Don't scan everything each time, only now and then.
        if p.dir.to_str()?.ends_with('0') {
            trim(&self.dir, MOST);
            if let Some(t) = self.dir.parent().and_then(|h| kept_dir(h, "targets")) {
                crate::trim_targets(&t);
            }
        }
        Some(heard)
    }

    fn header(&self, f: &str) -> Option<(String, String)> {
        let mut seen = self.seen.lock().ok()?;
        if let Some(h) = seen.get(f) {
            return h.clone();
        }
        let h = crate::read_hash(Path::new(f));
        seen.insert(f.to_string(), h.clone());
        h
    }
}

/// Whether a C compiler argument means the same in every directory and on every
/// machine, and names no file. The list has the ones `zex` passes itself, plus
/// common ones from tests and users. With any other argument nothing is shared.
fn plain(a: &str) -> bool {
    const WHOLE: &[&str] = &[
        "-Werror=unguarded-availability-new",
        "-arch",
        "-fexceptions",
        "-fobjc-arc",
        "-fstack-check",
        "-fstack-clash-protection",
        "-global-isel=0",
        "-ffp-contract=off",
        "-fno-omit-frame-pointer",
        "-fno-strict-aliasing",
        "-g",
        "-mllvm",
        "-mmacosx-version-min=11.0",
        "-std=c11",
        "-target",
        "-unroll-threshold=400",
        MORE_INLINE[1],
    ];
    let word = |a: &str| {
        let ok = |c: char| c.is_ascii_alphanumeric() || "-_.=".contains(c);
        !a.starts_with('-') && a.chars().all(ok)
    };
    let after = |start| a.strip_prefix(start).is_some_and(word);
    WHOLE.contains(&a)
        || word(a)
        || after("-D")
        || after("-O")
        || a.strip_prefix("-fsanitize=")
            .is_some_and(|l| l.split(',').all(word))
}

/// Good enough unless someone constructs a collision on purpose; objects and
/// headers are the user's own files.
pub(crate) fn hash(b: &[u8]) -> String {
    let more = [b".", b].concat();
    format!("{:016x}{:016x}", fnv(b), fnv(&more))
}

/// Directory `name` in `home`, for things zex keeps for all projects, provided
/// nobody else can write there ([`trust::trusted_dir`]). If others can, we warn
/// once and build as if it didn't exist.
pub(crate) fn kept_dir(home: &Path, name: &str) -> Option<PathBuf> {
    if !home.is_absolute() {
        // Without `HOME` the path is relative, so keep nothing.
        let why = match std::env::var_os("ZEX_HOME").filter(|h| !h.is_empty()) {
            Some(h) => format!(
                "`ZEX_HOME` ({}) is not a full path",
                Path::new(&h).display()
            ),
            None => "neither `HOME` nor `ZEX_HOME` is set".to_string(),
        };
        warn_once(&format!("zex keeps nothing between builds: {why}"));
        return None;
    }
    match trust::kept_dir(home, name) {
        Ok(dir) => Some(dir),
        Err((at, why)) => {
            if why.is_security() {
                let fix = why.fix(&at, home);
                let at = trust::where_kept(&at, home);
                warn_once(&format!(
                    "zex does not use what it keeps in {at}: {why}; {fix}"
                ));
            }
            None
        }
    }
}

/// Set once [`warn_once`] has printed.
static SAID: std::sync::Once = std::sync::Once::new();

/// Silences [`warn_once`], because a note about `target/` already covers it.
pub(crate) fn do_not_warn() {
    SAID.call_once(|| {});
}

/// Warns, once per run of zex, that nothing kept is being used and what that
/// costs (spec §39.2).
fn warn_once(what: &str) {
    SAID.call_once(|| {
        eprintln!("warning: {what}; until then every build compiles everything again");
    });
}

/// Creates a directory only its owner can access; `None` if others
/// can write to it.
fn make(dir: &Path) -> Option<()> {
    trust::make_dirs(dir, trust::DIR_MODE).ok()?;
    trust::trusted_dir(dir).ok()
}

/// The environment variables that affect what a C compiler reads or produces,
/// with their values, as one string that goes into every cache key. Tools only
/// ever get the variables listed in [`crate::target::tool`], and of those only
/// the macOS ones matter here.
pub fn env() -> String {
    let mut s = String::new();
    let all: &[&str] = match cfg!(target_os = "macos") {
        true => crate::target::MAC_ENV,
        false => &[],
    };
    for e in all {
        if let Some(v) = std::env::var_os(e) {
            s.push_str(&format!("{e}={v:?}\n"));
        }
    }
    s
}

/// Writes a file atomically, even if others are writing the same one.
pub(crate) fn put(p: &Path, b: &[u8]) -> Option<()> {
    trust::put(p, b).ok()
}

/// The files listed after the colon in a `make` rule.
pub(crate) fn prerequisites(rule: &str) -> Vec<String> {
    let rule = rule.split_once(": ").map_or("", |r| r.1);
    let mut out = vec![String::new()];
    let mut cs = rule.chars().peekable();
    while let Some(c) = cs.next() {
        let next = cs.peek().copied();
        let last = out.last_mut().expect("there is always one");
        match (c, next) {
            ('\\', Some('\n')) => {
                cs.next();
                out.push(String::new());
            }
            ('\\', Some(x @ (' ' | '#'))) | ('$', Some(x @ '$')) => {
                cs.next();
                last.push(x);
            }
            ('\n', _) => break,
            (' ', _) => out.push(String::new()),
            (c, _) => last.push(c),
        }
    }
    out.retain(|f| !f.is_empty());
    out
}

/// Updates the object's mtime, at most once a day, so that [`trim`] can find the oldest.
fn used(p: &Path) {
    let now = SystemTime::now();
    let old = fs::metadata(p)
        .and_then(|m| m.modified())
        .is_ok_and(|t| now.duration_since(t).unwrap_or_default() > Duration::from_secs(86400));
    if old {
        let _ = trust::open_nofollow(p, fs::File::options().append(true))
            .and_then(|f| f.set_modified(now));
    }
}

/// Deletes the least recently used objects until the rest take up no more than
/// three quarters of `most`.
fn trim(dir: &Path, most: u64) {
    let mut all = Vec::new();
    let mut sum = 0;
    for d in fs::read_dir(dir).into_iter().flatten().flatten() {
        let files = fs::read_dir(d.path()).into_iter().flatten().flatten();
        let (mut size, mut last) = (0, SystemTime::UNIX_EPOCH);
        for m in files.filter_map(|f| f.metadata().ok()) {
            size += m.len();
            last = last.max(m.modified().unwrap_or(last));
        }
        sum += size;
        all.push((last, size, d.path()));
    }
    if sum <= most {
        return;
    }
    all.sort();
    for (_, size, d) in all {
        if sum <= most / 4 * 3 {
            return;
        }
        // Only touch directories we made.
        let name = d.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if name.len() == 64 && name.bytes().all(|b| b.is_ascii_hexdigit()) {
            let _ = fs::remove_dir_all(&d);
            sum -= size;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn what_a_rule_names() {
        let r = "o: /a/b.c \\\n  /a\\ c/d.h /x$$y.h /z\\#.h \\\n /last.h\n\n/a/b.h: /c\n";
        let want = ["/a/b.c", "/a c/d.h", "/x$y.h", "/z#.h", "/last.h"];
        assert_eq!(prerequisites(r), want);
        for r in ["", "o:", "o: ", "o: \\\n\n", "no rule"] {
            assert!(prerequisites(r).is_empty(), "{r}");
        }
    }

    #[test]
    fn arguments_that_mean_the_same_everywhere() {
        for a in [
            "-O0",
            "-g",
            "-arch",
            "arm64",
            "-DZX_ABORT",
            "-std=c11",
            "cc",
            "-fsanitize=address,undefined",
            "-mllvm",
            "-inline-threshold=400",
        ] {
            assert!(plain(a), "{a}");
        }
        for a in [
            "-Iinc",
            "-I",
            "-include",
            "-isystem",
            "-Binc",
            "@file",
            "-fplugin=x",
            "a/b.h",
            "-fprofile-use=/x",
            "-fprofile-use=x",
            "-fprofile-arcs",
            "-gsplit-dwarf",
            "-march=native",
            "-Wp,-include,x",
            "-fsanitize-ignorelist=x",
            "-Xclang",
            "--sysroot=x",
            "-L.",
            "-D\"a b\"=c/d",
            "-fdebug-prefix-map=/a=b",
        ] {
            assert!(!plain(a), "{a}");
        }
    }

    #[test]
    fn the_oldest_go() {
        let d = std::env::temp_dir().join(format!("zex-shared-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        let name = |i: usize| d.join(format!("{i:064x}"));
        for i in 0..8 {
            fs::create_dir_all(name(i)).unwrap();
            let f = fs::File::create(name(i).join("object")).unwrap();
            (&f).write_all(&[0; 100]).unwrap();
            let day = Duration::from_secs(86400);
            f.set_modified(SystemTime::now() - day * (10 - i as u32))
                .unwrap();
        }
        fs::create_dir_all(d.join("mine")).unwrap();
        fs::write(d.join("mine/x"), [0; 100]).unwrap();
        trim(&d, 900);
        assert!((0..8).all(|i| name(i).is_dir()));
        used(&name(0).join("object"));
        trim(&d, 800);
        let left: Vec<_> = (0..8).filter(|i| name(*i).is_dir()).collect();
        assert_eq!(left, [0, 4, 5, 6, 7]);
        assert!(d.join("mine/x").is_file());
        fs::remove_dir_all(&d).unwrap();
    }
}
