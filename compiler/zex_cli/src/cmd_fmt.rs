//! `zex fmt [--check] [file | dir]...` and `zex fmt --stdin` (spec §39.3).

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use zex_fmt::Refused;

use crate::said::name;

use crate::{sort_diags, summary, usage_error, STACK_SIZE};

const MAX_FILE: u64 = zex_fmt::MAX_BYTES as u64;

pub fn run(args: &[String]) -> u8 {
    let (mut check, mut stdin, mut paths) = (false, false, Vec::new());
    for a in args {
        match a.as_str() {
            "--check" => check = true,
            "--stdin" => stdin = true,
            a if a.starts_with('-') => {
                return usage_error(&format!("unknown option `{a}` of `zex fmt`"))
            }
            a => paths.push(PathBuf::from(a)),
        }
    }
    if stdin {
        if !paths.is_empty() {
            return usage_error("`zex fmt --stdin` takes no files");
        }
        return from_stdin(check);
    }
    let mut found = Found::default();
    if paths.is_empty() {
        if !Path::new("zex.toml").is_file() {
            return usage_error("there is no package here; name the files to format");
        }
        found.package(Path::new(""));
    }
    for p in paths {
        if p.join("zex.toml").is_file() {
            found.package(&p);
        } else if p.is_dir() {
            found.below(&p);
        } else if p.is_file() {
            found.files.push(p);
        } else {
            let why = match p.exists() {
                true => "is not a file and not a directory",
                false => "does not exist",
            };
            say(format_args!("error: `{}` {why}\n", name(&p)));
            return 2;
        }
    }
    // The same file reached by two paths would be written twice at once.
    let mut seen = std::collections::HashSet::new();
    let mut files = found.files;
    files.retain(|f| seen.insert(f.canonicalize().unwrap_or_else(|_| f.clone())));
    for why in &found.unread {
        say(format_args!("{why}"));
    }
    let mut code = if found.unread.is_empty() { 0 } else { 2 };
    for (f, r) in files.iter().zip(all(&files, check)) {
        match r {
            Ok(Done::Same | Done::Written) => {}
            Ok(Done::Differs) => {
                // Ignore errors: the reader may have closed the pipe.
                let _ = writeln!(io::stdout(), "{}", name(f));
                code = code.max(1);
            }
            Err(said) => {
                say(format_args!("{said}"));
                code = 2;
            }
        }
    }
    code
}

/// Prints to stderr, which may be closed.
fn say(what: std::fmt::Arguments) {
    let _ = io::stderr().write_fmt(what);
}

/// Files to format, plus errors from directories we couldn't read.
#[derive(Default)]
struct Found {
    files: Vec<PathBuf>,
    unread: Vec<String>,
}

impl Found {
    /// Adds a package's files, in order.
    fn package(&mut self, dir: &Path) {
        for d in ["src", "tests", "benches"] {
            let d = dir.join(d);
            if d.is_dir() && !d.is_symlink() {
                self.below(&d);
            }
        }
    }

    fn below(&mut self, dir: &Path) {
        let entries = fs::read_dir(dir).and_then(|es| es.collect::<io::Result<Vec<_>>>());
        let mut entries: Vec<PathBuf> = match entries {
            Ok(es) => es.iter().map(|e| e.path()).collect(),
            Err(e) => {
                let why = format!("error: cannot read `{}`: {e}\n", name(dir));
                return self.unread.push(why);
            }
        };
        entries.sort();
        for p in entries {
            let name = p.file_name().unwrap_or_default().to_string_lossy();
            // A symlink could lead outside the directory, or back into it.
            if name.starts_with('.') || p.is_symlink() {
                continue;
            }
            if p.is_dir() {
                if name != "target" {
                    self.below(&p);
                }
            } else if name.ends_with(".zex") && p.is_file() {
                self.files.push(p);
            }
        }
    }
}

enum Done {
    Same,
    /// `--check` only.
    Differs,
    Written,
}

/// What happened to a file, or the error message.
type Outcome = Result<Done, String>;

fn all(files: &[PathBuf], check: bool) -> Vec<Outcome> {
    let n = std::thread::available_parallelism().map_or(1, |n| n.get());
    let next = AtomicUsize::new(0);
    let work = || {
        let mut done = Vec::new();
        loop {
            let i = next.fetch_add(1, Ordering::Relaxed);
            match files.get(i) {
                Some(f) => done.push((i, one(f, check))),
                None => return done,
            }
        }
    };
    let done: Vec<(usize, Outcome)> = std::thread::scope(|s| {
        let spawn = || {
            let t = std::thread::Builder::new().stack_size(STACK_SIZE);
            t.spawn_scoped(s, work).ok()
        };
        let threads: Vec<_> = (1..n.min(files.len())).map_while(|_| spawn()).collect();
        let mut done = work();
        for t in threads {
            done.extend(t.join().unwrap_or_default());
        }
        done
    });
    // Results from a thread that panicked are lost.
    let lost = |f: &PathBuf| format!("internal error: zex fmt failed on {}\n", name(f));
    let mut out: Vec<Outcome> = files.iter().map(|f| Err(lost(f))).collect();
    for (i, o) in done {
        out[i] = o;
    }
    out
}

fn one(f: &Path, check: bool) -> Outcome {
    let shown = name(f);
    let cannot = |what: &str, e: io::Error| format!("error: cannot {what} `{shown}`: {e}\n");
    let bytes = File::open(f)
        .and_then(read)
        .map_err(|e| cannot("read", e))?;
    let text = text(&shown, bytes)?;
    match zex_fmt::format(&shown, &text) {
        Ok(new) if new == text => Ok(Done::Same),
        Ok(_) if check => Ok(Done::Differs),
        Ok(new) => match write(f, &text, &new) {
            Ok(()) => Ok(Done::Written),
            Err(e) => Err(cannot("write", e)),
        },
        Err(r) => Err(refused(&shown, r)),
    }
}

fn read(from: impl Read) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    from.take(MAX_FILE + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        let why = format!("it has more than {} MiB", MAX_FILE >> 20);
        return Err(io::Error::new(ErrorKind::FileTooLarge, why));
    }
    Ok(bytes)
}

fn text(shown: &str, bytes: Vec<u8>) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|e| {
        let good = &e.as_bytes()[..e.utf8_error().valid_up_to()];
        let line = 1 + good.iter().filter(|&&b| b == b'\n').count();
        format!(
            "error: `{shown}` is not UTF-8: line {line} has a byte that cannot be there\n  = help: save it as UTF-8 in your editor\n"
        )
    })
}

fn refused(shown: &str, r: Refused) -> String {
    match r {
        Refused::Syntax(sm, mut diags) => {
            sort_diags(&mut diags);
            let mut said = String::new();
            for (n, d) in diags.list().iter().enumerate() {
                // Every error prints its source line, and they could all be on the same huge one.
                if n == 100 || said.len() > 1 << 20 {
                    let all = diags.list().len();
                    said.push_str(&format!("  = note: the first {n} of {all} are shown\n"));
                    break;
                }
                said.push_str(&d.render(&sm));
            }
            said + &summary(&diags)
        }
        Refused::Internal(why) => format!(
            "internal error: zex fmt would change the meaning of {shown}: {why}\n  = note: the file is as it was; this is a bug in zex\n"
        ),
    }
}

/// Replaces a file atomically: write the new text to a temp file alongside, then
/// rename it. A crash leaves the old contents or the new, never half of each.
fn write(f: &Path, old: &str, new: &str) -> io::Result<()> {
    // Write to the real file, not over a symlink to it.
    let f = &f.canonicalize()?;
    // Rename would happily replace a read-only file, so check that we may write to it.
    drop(File::options().write(true).open(f)?);
    let (tmp, mut t) = beside(f)?;
    let r = t
        .write_all(new.as_bytes())
        .and_then(|()| t.set_permissions(f.metadata()?.permissions()))
        .and_then(|()| t.sync_all())
        .and_then(|()| match File::open(f).and_then(read)? == old.as_bytes() {
            true => fs::rename(&tmp, f),
            false => Err(io::Error::other("it was changed at the same time")),
        });
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

/// Creates a temp file in the same directory as `f`. It's private to the owner,
/// because `f` might be.
fn beside(f: &Path) -> io::Result<(PathBuf, File)> {
    let mut how = File::options();
    how.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut how, 0o600);
    let mut tries = 0;
    loop {
        let mut name = OsString::from(".zex-fmt-");
        name.push(format!("{}-{tries}", std::process::id()));
        let tmp = f.with_file_name(name);
        match how.open(&tmp) {
            // Taken by another thread, or left behind by an interrupted `zex fmt`.
            Err(e) if e.kind() == ErrorKind::AlreadyExists && tries < 1000 => tries += 1,
            r => return r.map(|t| (tmp, t)),
        }
    }
}

fn from_stdin(check: bool) -> u8 {
    let given =
        read(io::stdin()).map_err(|e| format!("error: cannot read the standard input: {e}\n"));
    let new = given
        .and_then(|bytes| text("<stdin>", bytes))
        .and_then(|old| match zex_fmt::format("<stdin>", &old) {
            Ok(new) => Ok((old, new)),
            Err(r) => Err(refused("<stdin>", r)),
        });
    match new {
        Ok((old, new)) if check => u8::from(new != old),
        Ok((_, new)) => match io::stdout().write_all(new.as_bytes()) {
            Ok(()) => 0,
            Err(_) => 2,
        },
        Err(said) => {
            say(format_args!("{said}"));
            2
        }
    }
}
