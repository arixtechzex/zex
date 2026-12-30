//! The store itself, and the program that stands in for `cc`.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{exit, Command, ExitStatus, Stdio};
use std::time::SystemTime;

use crate::plan::{self, Plan};
use zex_pkg::sha256::{self, to_hex, Sha256};

pub fn main() {
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let here = std::env::current_exe().unwrap_or_default();
    if let Some(c) = here.parent().and_then(Config::read) {
        exit(c.cc(&args));
    }
    if let Some(p) = here.parent().and_then(Plan::read) {
        exit(p.cc(&args));
    }
    let words: Vec<&str> = args.iter().filter_map(|a| a.to_str()).collect();
    let done = match words[..] {
        ["set-up", dir] => set_up(&here, Path::new(dir), None),
        ["set-up", dir, cc] => set_up(&here, Path::new(dir), Some(cc)),
        ["plan", dir] => set_up_plan(&here, Path::new(dir), None),
        ["plan", dir, cc] => set_up_plan(&here, Path::new(dir), Some(cc)),
        ["check", dir] => check(Path::new(dir)),
        ["ways", _, ..] if words.len() == args.len() => crate::ways::look(&args[1..]),
        ["clean", dir, most] if most.parse::<u64>().is_ok() => {
            clean(Path::new(dir), most.parse::<u64>().unwrap_or(0) << 20)
        }
        _ => {
            eprintln!(
                "cc-store set-up <folder> [<C compiler>] | plan <folder> [<C compiler>] | \
                 check <folder> | clean <folder> <MB> | ways <folder>..."
            );
            exit(2);
        }
    };
    match done {
        Ok(good) => exit(i32::from(!good)),
        Err(e) => {
            eprintln!("cc-store: {e}");
            exit(2);
        }
    }
}

/// What `set-up` wrote next to `cc`. `zex` passes few variables on to the C
/// compiler, so none of this comes from the environment.
struct Config {
    /// The folder that has `bin/`, `programs/` and `log`.
    dir: PathBuf,
    real: PathBuf,
    /// Its size and mtime, so that we notice right away if it's been replaced.
    stat: String,
    sdk: String,
    /// Hash of the C compiler, the linker and the SDK.
    tools: String,
}

/// A link we can cache.
struct Link {
    out: PathBuf,
    key: String,
}

impl Config {
    fn read(bin: &Path) -> Option<Config> {
        let text = fs::read_to_string(bin.join("config")).ok()?;
        let l: Vec<&str> = text.lines().collect();
        let [real, stat, sdk, tools] = l[..] else {
            return None;
        };
        Some(Config {
            dir: bin.parent()?.into(),
            real: real.into(),
            stat: stat.into(),
            sdk: sdk.into(),
            tools: tools.into(),
        })
    }

    fn command(&self, args: &[OsString]) -> Command {
        let mut c = Command::new(&self.real);
        c.args(args);
        if std::env::var_os("SDKROOT").is_none_or(|v| v.is_empty()) {
            c.env("SDKROOT", &self.sdk);
        }
        c
    }

    fn cc(&self, args: &[OsString]) -> i32 {
        if !is_link(args) {
            unshare(args);
            let e = self.command(args).exec();
            eprintln!("cc-store: {}: {e}", self.real.display());
            return 127;
        }
        let link = self.link(args);
        if let Some(l) = &link {
            match self.take(l) {
                Ok(true) => {
                    self.log("hit", &l.key);
                    return 0;
                }
                Ok(false) => {}
                Err(_) => {
                    self.log("damaged", &l.key);
                    let _ = fs::remove_dir_all(self.place(&l.key));
                }
            }
        }
        unshare(args);
        let out = match self.command(args).stdin(Stdio::inherit()).output() {
            Ok(out) => out,
            Err(e) => {
                eprintln!("cc-store: {}: {e}", self.real.display());
                return 127;
            }
        };
        let _ = io::stdout().write_all(&out.stdout);
        let _ = io::stderr().write_all(&out.stderr);
        let quiet = out.stdout.is_empty() && out.stderr.is_empty();
        match link {
            // A warning wouldn't be printed again on a hit.
            Some(l) if out.status.success() && quiet => {
                let kept = self.keep(&l).is_ok();
                self.log(if kept { "new" } else { "other" }, &l.key);
            }
            _ => self.log("other", ""),
        }
        ended(out.status)
    }

    /// The key of a link. `None` if we don't recognize an argument or a variable, since
    /// it could name a file whose contents aren't in the key.
    fn link(&self, args: &[OsString]) -> Option<Link> {
        let same = |k: &str, v: &str| std::env::var_os(k).is_none_or(|x| x.is_empty() || x == v);
        if !same("SDKROOT", &self.sdk)
            || !same("DEVELOPER_DIR", "")
            || stat(&self.real)? != self.stat
        {
            return None;
        }
        let mut h = Key::default();
        h.add(b"cc-store 1");
        h.add(self.tools.as_bytes());
        let mut env: Vec<_> = std::env::vars_os()
            .filter(|(k, _)| {
                !["TMPDIR", "HOME", "SDKROOT", "DEVELOPER_DIR"]
                    .iter()
                    .any(|n| k == n)
            })
            .collect();
        env.sort();
        for (k, v) in &env {
            h.add(k.as_bytes());
            h.add(v.as_bytes());
        }
        h.add(b"arguments");
        let mut out = None;
        let mut objects = 0;
        let mut args = args.iter();
        while let Some(a) = args.next() {
            let word = a.to_str()?;
            if word == "-o" {
                out = Some(PathBuf::from(args.next()?));
                h.add(b"-o");
            } else if word == "-arch" {
                let of = args.next()?.to_str().filter(|v| ARCHS.contains(v))?;
                h.add(a.as_bytes());
                h.add(of.as_bytes());
            } else if word == "-Xlinker" {
                // Only the name the program gets signed with.
                let (what, again, name) = (args.next()?, args.next()?, args.next()?);
                if what != "-final_output" || again != "-Xlinker" {
                    return None;
                }
                h.add(b"-final_output");
                h.add(name.as_bytes());
            } else if word.starts_with('-') {
                if word != FLAG {
                    return None;
                }
                h.add(a.as_bytes());
            } else {
                let p = Path::new(a);
                if p.extension() != Some(OsStr::new("o"))
                    || !fs::symlink_metadata(p).ok()?.is_file()
                {
                    return None;
                }
                h.add(b"object");
                h.add(&fs::read(p).ok()?);
                objects += 1;
            }
        }
        let out = out.filter(|_| objects > 0)?;
        // Without `-final_output`, the linker signs with this name.
        h.add(out.file_name()?.as_bytes());
        Some(Link { out, key: h.done() })
    }

    fn place(&self, key: &str) -> PathBuf {
        self.dir.join("programs").join(&key[..2]).join(key)
    }

    /// Installs the cached program if there is one. `Err` means it was modified.
    fn take(&self, l: &Link) -> io::Result<bool> {
        let at = self.place(&l.key);
        match whole(&at) {
            Some(true) => {}
            Some(false) => return Err(io::ErrorKind::InvalidData.into()),
            None => return Ok(false),
        }
        // Replace what's there atomically, or not at all.
        let new = beside(&l.out);
        let done = fs::hard_link(at.join("program"), &new).and_then(|()| fs::rename(&new, &l.out));
        // Left over after an error, or if both were already the same file.
        let _ = fs::remove_file(&new);
        if done.is_err() {
            return Ok(false);
        }
        // Last use, for `clean`. Not on the program itself, since `zex` checks its mtime.
        if let Ok(f) = fs::File::options().write(true).open(at.join("sum")) {
            let _ = f.set_modified(SystemTime::now());
        }
        Ok(true)
    }

    /// Caches a program we just linked, under a temporary name first so that nobody
    /// sees half of it. If someone else got there before us, theirs stays.
    fn keep(&self, l: &Link) -> io::Result<()> {
        let at = self.place(&l.key);
        let above = at.parent().unwrap_or(&self.dir);
        let tmp = above.join(format!("tmp-{}", std::process::id()));
        fs::create_dir_all(&tmp)?;
        let made = (|| {
            let program = tmp.join("program");
            fs::hard_link(&l.out, &program)?;
            fs::write(tmp.join("sum"), sum(&program)?)?;
            fs::rename(&tmp, &at)
        })();
        if made.is_err() {
            let _ = fs::remove_dir_all(&tmp);
        }
        made
    }

    fn log(&self, what: &str, key: &str) {
        let line = format!("{what} {key}\n");
        let f = fs::File::options()
            .append(true)
            .create(true)
            .open(self.dir.join("log"));
        let _ = f.and_then(|mut f| f.write_all(line.as_bytes()));
    }
}

/// Each piece is prefixed with its length, so different lists never hash the same bytes.
#[derive(Default)]
pub struct Key(Sha256);

impl Key {
    pub fn add(&mut self, b: &[u8]) {
        self.0.update(&(b.len() as u64).to_le_bytes());
        self.0.update(b);
    }

    pub fn done(self) -> String {
        to_hex(&self.0.finish())
    }
}

/// Another name in the same folder as `p`, unique to this process.
fn beside(p: &Path) -> PathBuf {
    let mut name = OsString::from(format!(".cc-store-{}-", std::process::id()));
    name.push(p.file_name().unwrap_or_default());
    p.with_file_name(name)
}

/// The file the C compiler will write, if we can be sure it writes one of this
/// name when it succeeds.
fn writes(args: &[OsString]) -> Option<&OsStr> {
    let nothing = ["-fsyntax-only", "-###", "--version", "-dumpversion"];
    let asks = |a: &OsString| {
        nothing.iter().any(|n| a == n)
            || a.as_bytes().starts_with(b"-print")
            || a.as_bytes().starts_with(b"--print")
    };
    if args.iter().any(asks) {
        return None;
    }
    let mut to = None;
    let mut rest = args.iter();
    while let Some(a) = rest.next() {
        match a.as_bytes() {
            b"-o" => to = Some(rest.next()?.as_os_str()),
            [b'-', b'o', name @ ..] => to = Some(OsStr::from_bytes(name)),
            _ => {}
        }
    }
    let no_link = ["-c", "-S", "-E", "-M", "-MM", "-v"];
    let input = args.iter().any(|a| !a.as_bytes().starts_with(b"-"));
    let link = input && !args.iter().any(|a| no_link.iter().any(|n| a == n));
    to.or(link.then_some(OsStr::new("a.out")))
}

/// The linker writes into an existing file, which may be a cached one. So before the C
/// compiler starts, an output file with more than one name is replaced by a separate copy
/// with the same contents. The compiler then finds what it would have without the store.
fn unshare(args: &[OsString]) {
    let Some(p) = writes(args).map(Path::new) else {
        return;
    };
    if !fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.nlink() > 1) {
        return;
    }
    let new = beside(p);
    if fs::copy(p, &new).and_then(|_| fs::rename(&new, p)).is_err() {
        let _ = fs::remove_file(&new);
    }
}

/// Exits the way the C compiler did, even by the same signal, because `zex` distinguishes
/// a compiler that was killed from one that rejected the C. Without `unsafe`, only
/// another program can send a signal, so we exec a shell that sends it to itself.
fn ended(status: ExitStatus) -> i32 {
    let Some(n) = status.signal() else {
        return status.code().unwrap_or(1);
    };
    let e = Command::new("/bin/sh")
        .args(["-c", "kill -\"$0\" $$", &n.to_string()])
        .exec();
    eprintln!("cc-store: /bin/sh: {e}");
    128 + n
}

/// Whether the C compiler is asked for a program, as opposed to an object, text or an answer.
fn is_link(args: &[OsString]) -> bool {
    let not = [
        "-c",
        "-S",
        "-E",
        "-M",
        "-MM",
        "-fsyntax-only",
        "-v",
        "-###",
        "--version",
        "-dumpversion",
    ];
    let asks = |a: &OsString| {
        not.iter().any(|n| a == n)
            || a.as_bytes().starts_with(b"-print")
            || a.as_bytes().starts_with(b"--print")
    };
    args.iter().any(|a| a == "-o") && !args.iter().any(asks)
}

/// What `zex` passes to a link on macOS besides the objects, the name and
/// `-Xlinker`: the stack check flag, and `-arch` with one of these. With any other
/// flag, such as one from `ZEX_CFLAGS`, the C compiler links and nothing is cached,
/// because the flag could pull in a library that isn't in the key.
const FLAG: &str = "-fstack-check";
pub const ARCHS: &[&str] = &["arm64", "x86_64"];

/// The record for a program.
fn sum(p: &Path) -> io::Result<String> {
    let b = fs::read(p)?;
    Ok(format!("{} {}\n", b.len(), sha256::hex(&b)))
}

/// Whether a cached program is unmodified; `None` if there is none.
fn whole(at: &Path) -> Option<bool> {
    let said = fs::read_to_string(at.join("sum")).ok()?;
    let program = at.join("program");
    let file = fs::symlink_metadata(&program).is_ok_and(|m| m.is_file());
    Some(file && sum(&program).is_ok_and(|s| s == said))
}

pub fn stat(p: &Path) -> Option<String> {
    let m = fs::metadata(p).ok()?;
    Some(format!("{} {}.{}", m.len(), m.mtime(), m.mtime_nsec()))
}

fn says(cc: &Path, args: &[&str]) -> io::Result<String> {
    let out = Command::new(cc).args(args).output()?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "{} {}: {}",
            cc.display(),
            args.join(" "),
            out.status
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Finds the C compiler and the SDK and hashes both together with the linker. This
/// is what goes in `config` and `plan`.
fn tools(cc: Option<&str>) -> io::Result<(PathBuf, String)> {
    if !cfg!(target_os = "macos") {
        return Err(io::Error::other(
            "only for macOS: another system does not look at new programs",
        ));
    }
    let xcrun = Path::new("/usr/bin/xcrun");
    let real = match cc {
        Some(cc) => PathBuf::from(cc),
        None => says(xcrun, &["-f", "clang"])?.into(),
    };
    let real = real.canonicalize()?;
    let sdk = says(xcrun, &["--show-sdk-path"])?;
    let mut h = Key::default();
    h.add(real.as_os_str().as_bytes());
    h.add(&fs::read(&real)?);
    h.add(says(&real, &["--version"])?.as_bytes());
    let ld = PathBuf::from(says(&real, &["-print-prog-name=ld"])?);
    h.add(ld.as_os_str().as_bytes());
    h.add(&fs::read(&ld)?);
    h.add(sdk.as_bytes());
    h.add(&fs::read(Path::new(&sdk).join("SDKSettings.json"))?);
    let runtime = Path::new(&says(&real, &["-print-resource-dir"])?).join("lib/darwin");
    for d in [Path::new(&sdk).join("usr/lib"), runtime] {
        let mut all: Vec<_> = fs::read_dir(&d)?
            .filter_map(|e| Some(e.ok()?.path()))
            .collect();
        all.sort();
        for p in all {
            h.add(p.as_os_str().as_bytes());
            h.add(stat(&p).unwrap_or_default().as_bytes());
        }
    }
    let at = stat(&real).unwrap_or_default();
    let config = format!("{}\n{at}\n{sdk}\n{}\n", real.display(), h.done());
    Ok((real, config))
}

/// Writes a file atomically.
pub fn put_all(p: &Path, b: &[u8]) -> io::Result<()> {
    let new = beside(p);
    let done = fs::write(&new, b)
        .and_then(|()| fs::set_permissions(&new, fs::Permissions::from_mode(0o755)))
        .and_then(|()| fs::rename(&new, p));
    if done.is_err() {
        let _ = fs::remove_file(&new);
    }
    done
}

/// Doesn't rewrite unchanged files: `zex` would query a C compiler that looks new to it.
fn put_new(dir: &Path, bin: &Path, files: &[(&str, Vec<u8>)]) -> io::Result<()> {
    fs::create_dir_all(bin)?;
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    for (name, new) in files {
        let p = bin.join(name);
        if !fs::read(&p).is_ok_and(|old| old == *new) {
            put_all(&p, new)?;
        }
    }
    Ok(())
}

fn set_up(me: &Path, dir: &Path, cc: Option<&str>) -> io::Result<bool> {
    let (_, config) = tools(cc)?;
    let bin = dir.join("bin");
    let files = [("cc", fs::read(me)?), ("config", config.into_bytes())];
    put_new(dir, &bin, &files)?;
    println!("{}", bin.join("cc").display());
    Ok(true)
}

/// `<folder>/plan/<hash>/cc`, which compiles nothing (`plan.rs`). The hash covers everything
/// in that folder, so nothing in it is ever overwritten with something else: two runs with one
/// `<folder>` but different C compilers, or a different `cc-store` in their trees, don't interfere.
fn set_up_plan(me: &Path, dir: &Path, cc: Option<&str>) -> io::Result<bool> {
    let (real, config) = tools(cc)?;
    let version = Command::new(&real).arg("--version").output()?.stdout;
    let files = [
        ("cc", fs::read(me)?),
        (plan::CONFIG, config.into_bytes()),
        ("version", version),
    ];
    let mut h = Key::default();
    files.iter().for_each(|(_, b)| h.add(b));
    let bin = dir.join("plan").join(h.done());
    fs::create_dir_all(bin.join("answers"))?;
    put_new(dir, &bin, &files)?;
    println!("{}", bin.join("cc").display());
    Ok(true)
}

/// The programs' folders. Deletes leftovers of processes that got killed.
fn all(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut found = Vec::new();
    let Ok(some) = fs::read_dir(dir.join("programs")) else {
        return Ok(found);
    };
    for d in some {
        for e in fs::read_dir(d?.path())? {
            let p = e?.path();
            match p
                .file_name()
                .is_some_and(|n| n.as_bytes().starts_with(b"tmp-"))
            {
                true => fs::remove_dir_all(&p)?,
                false => found.push(p),
            }
        }
    }
    Ok(found)
}

/// Don't run this during a test.
fn check(dir: &Path) -> io::Result<bool> {
    let (mut size, mut bad) = (0, 0);
    let all = all(dir)?;
    for p in &all {
        if whole(p) == Some(true) {
            size += fs::metadata(p.join("program"))?.len();
        } else {
            bad += 1;
            println!("damaged: {}", p.display());
        }
    }
    println!("{} programs, {} MB, {bad} damaged", all.len(), size >> 20);
    Ok(bad == 0)
}

/// Don't run this during a test.
fn clean(dir: &Path, most: u64) -> io::Result<bool> {
    let mut found = Vec::new();
    let mut size = 0;
    for p in all(dir)? {
        let len = fs::metadata(p.join("program")).map_or(0, |m| m.len());
        let used = fs::metadata(p.join("sum")).and_then(|m| m.modified());
        size += len;
        found.push((used.unwrap_or(SystemTime::UNIX_EPOCH), p, len));
    }
    found.sort();
    let mut gone = 0;
    for (_, p, len) in &found {
        if size <= most {
            break;
        }
        fs::remove_dir_all(p)?;
        size -= len;
        gone += 1;
    }
    println!(
        "{gone} of {} programs removed, {} MB left",
        found.len(),
        size >> 20
    );
    Ok(true)
}
