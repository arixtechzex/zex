//! Runs `git`. That's the only program this crate runs, apart from one line of
//! shell that ends it (`WAIT_AND_END`).
//!
//! Getting files out of a repository takes two steps with different
//! privileges. *Fetching* uses the network and the user's configuration
//! (proxy, keys, credential helpers), and creates no files except the objects
//! of a bare repository of ours. *Reading* uses neither of them and returns
//! the files as bytes. Since git never writes a work tree, there are no hooks,
//! no filters and no submodules.
//!
//! The configuration of such a repository is the one `git init` wrote.
//! Fetching doesn't change it, and nobody can push to it. Apart from that,
//! only the user can write to the cache directory. File modes never depend on
//! the umask: git creates files with `core.sharedRepository=0600`, and we set
//! the modes again afterwards ([`own_modes`]). If any part of a repository
//! belongs to another user or is writable by others, we don't reuse it and
//! fetch everything again ([`not_safe`]).

use std::cell::Cell;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use crate::address::{check_rev, is_hex, scrub, shown};
use crate::tree::Temp;
use crate::{sha256, Fail, Options};

/// Environment variables of git that are about reaching a server. Any others could
/// change what a command works on, as happens in a hook, or print what it sends.
const KEEP: &[&str] = &[
    "GIT_ASKPASS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_SYSTEM",
    "GIT_EXEC_PATH",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_SSH_VARIANT",
];
const KEEP_START: &[&str] = &[
    "GIT_CONFIG_KEY_",
    "GIT_CONFIG_VALUE_",
    "GIT_HTTP_",
    "GIT_PROXY_",
    "GIT_SSL_",
];

/// Limit on git's output for one question. A server has a few thousand tags at
/// most, and we don't wait for one that never stops.
const MAX_SAID: u64 = 16 << 20;

/// The first version with `GIT_CONFIG_GLOBAL` and `GIT_CONFIG_SYSTEM`.
pub const MIN_VERSION: (u32, u32) = (2, 32);

fn git(repo: &Path, network: bool) -> Command {
    let mut c = Command::new("git");
    for (name, _) in std::env::vars_os() {
        let n = name.to_string_lossy();
        let kept = KEEP.contains(&&*n) || KEEP_START.iter().any(|s| n.starts_with(s));
        if n.starts_with("GIT_") && !(network && kept) {
            c.env_remove(&name);
        }
    }
    c.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .args(["--no-replace-objects", "--no-pager", "--git-dir"])
        .arg(crate::trust::path_arg(repo));
    if network {
        // `file` is for addresses that the user's configuration redirects to a directory.
        // `check_url` rejects those written in a package.
        c.env("GIT_ALLOW_PROTOCOL", "https:ssh:file");
    } else {
        c.env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .env("GIT_CONFIG_GLOBAL", "/dev/null");
    }
    for x in [
        // Only for this user, whatever the umask is.
        "core.sharedRepository=0600",
        "core.hooksPath=/dev/null",
        "protocol.ext.allow=never",
        "gc.auto=0",
        "maintenance.auto=false",
        "submodule.recurse=false",
        // Everything arrives in a single file, so we can watch its size.
        "fetch.unpackLimit=1",
        // Give up on a server that sends nothing for a minute.
        "http.lowSpeedLimit=1",
        "http.lowSpeedTime=60",
    ] {
        c.args(["-c", x]);
    }
    c
}

fn failed(what: &str, notes: &str) -> Fail {
    // The reason is in the last lines.
    let lines: Vec<&str> = notes.lines().filter(|l| !l.trim().is_empty()).collect();
    let from = lines.len().saturating_sub(8);
    let mut f = Fail::new("E1110", what);
    f.notes.extend(
        lines[from..]
            .iter()
            .map(|l| l.chars().take(300).collect::<String>()),
    );
    f
}

/// Run by the shell in `Running::network`. Waits for a line or the end of its
/// input, then kills the process group whose id is the shell's own pid. No other
/// group can have that id while the shell exists. If the shell is in somebody
/// else's group, because creating one failed, then there is no such group and
/// nothing is killed. Never use `0` here, which means the group one is in.
#[cfg(unix)]
const WAIT_AND_END: &str = "read x; kill -s KILL -- -$$";

/// A running `git`. Killed on drop.
struct Running {
    git: Child,
    /// Set for a `git` that uses the network.
    dog: Option<Child>,
    ended: bool,
}

impl Running {
    fn local(c: Command) -> Result<Running, Fail> {
        Running::start(c, None)
    }

    /// When `git` talks to a server it starts other processes: `ssh` or
    /// `git-remote-https`, and the one that writes the incoming data. If we only killed
    /// `git`, those would go on with nobody watching how much they write. So all of
    /// them are in one process group, together with a process that waits for us. It
    /// kills the group when we tell it to, and also when we're gone, whether by Ctrl-C
    /// or in any other way.
    ///
    /// Without `unsafe`, only a program can kill a group. That's why we start a shell,
    /// for this one purpose: `kill` is built into every shell but isn't a file on every
    /// system. The script it runs is constant.
    fn network(c: Command) -> Result<Running, Fail> {
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            let mut c = c;
            let mut sh = Command::new("/bin/sh");
            let dog = sh
                .args(["-c", WAIT_AND_END])
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(|e| Fail::new("E1110", format!("cannot start /bin/sh: {e}")))?;
            if let Ok(group) = i32::try_from(dog.id()) {
                c.process_group(group);
            }
            Running::start(c, Some(dog))
        }
        #[cfg(not(unix))]
        Running::start(c, None)
    }

    fn start(mut c: Command, dog: Option<Child>) -> Result<Running, Fail> {
        match c.spawn() {
            Ok(git) => Ok(Running {
                git,
                dog,
                ended: false,
            }),
            Err(e) => {
                end(dog);
                Err(match e.kind() {
                    std::io::ErrorKind::NotFound => {
                        let mut f = Fail::new("E1110", "there is no `git` on this machine");
                        f.help = Some("install git; `zex doctor` shows whether it is found".into());
                        f
                    }
                    _ => Fail::new("E1110", format!("`git` did not start: {e}")),
                })
            }
        }
    }

    /// Waits for git to exit and returns whether it succeeded. `look` can stop it.
    fn wait(
        &mut self,
        most: Duration,
        mut look: impl FnMut() -> Result<(), Fail>,
    ) -> Result<bool, Fail> {
        let start = Instant::now();
        let mut looked = start;
        loop {
            match self.git.try_wait() {
                Ok(Some(s)) => {
                    self.ended = true;
                    end(self.dog.take());
                    return Ok(s.success());
                }
                Ok(None) => {}
                Err(e) => return Err(Fail::new("E1110", format!("`git` was lost: {e}"))),
            }
            if start.elapsed() >= most {
                return Err(too_slow());
            }
            std::thread::sleep(Duration::from_millis(2));
            if looked.elapsed() > Duration::from_millis(100) {
                looked = Instant::now();
                look()?;
            }
        }
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        if let Some(mut dog) = self.dog.take() {
            // Write a line instead of just closing the pipe. Another process could have the
            // pipe too, if it was started while we created it.
            let told = dog.stdin.take().map(|mut i| i.write_all(b"\n"));
            if !matches!(told, Some(Ok(()))) {
                let _ = dog.kill();
            }
            let _ = dog.wait();
        }
        let _ = self.git.kill();
        let _ = self.git.wait();
    }
}

/// Ends only the process that waits. git may have started something that's meant to
/// stay, like a credential cache.
fn end(dog: Option<Child>) {
    if let Some(mut d) = dog {
        let _ = d.kill();
        let _ = d.wait();
    }
}

fn too_slow() -> Fail {
    Fail::new("E1110", "the server takes too long, so `git` was ended")
}

/// The last 64 KB of a command's stderr. Doesn't wait for it long, since something
/// started by git may hold on to the pipe and keep running.
struct Said(Receiver<String>);

impl Said {
    fn of(git: &mut Child) -> Said {
        const MOST: usize = 1 << 16;
        let err = git.stderr.take();
        let (to, from) = mpsc::channel();
        std::thread::spawn(move || {
            let mut said = Vec::new();
            let mut buf = [0; 4096];
            let mut err = err;
            while let Some(Ok(n @ 1..)) = err.as_mut().map(|e| e.read(&mut buf)) {
                said.extend_from_slice(&buf[..n]);
                if said.len() > 2 * MOST {
                    said.drain(..said.len() - MOST);
                }
            }
            let _ = to.send(scrub(&String::from_utf8_lossy(&said)));
        });
        Said(from)
    }

    fn all(self) -> String {
        self.0
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_default()
    }
}

/// git's output, or its error messages if it failed.
fn ask(mut git: Running, most: Duration) -> Result<Result<Vec<u8>, String>, Fail> {
    let start = Instant::now();
    let said = Said::of(&mut git.git);
    let (to, from) = mpsc::channel();
    let out = git.git.stdout.take();
    std::thread::spawn(move || {
        let mut all = Vec::new();
        let r = out.map(|o| o.take(MAX_SAID + 1).read_to_end(&mut all));
        let _ = to.send(matches!(r, Some(Ok(_))).then_some(all));
    });
    let out = match from.recv_timeout(most) {
        Ok(Some(all)) if all.len() as u64 <= MAX_SAID => all,
        Ok(_) => return Err(failed("git says more than can be right", "")),
        Err(_) => return Err(too_slow()),
    };
    let ok = git.wait(most.saturating_sub(start.elapsed()), || Ok(()))?;
    Ok(if ok { Ok(out) } else { Err(said.all()) })
}

/// Same for a command that only looks at local data.
fn ask_local(mut c: Command) -> Result<Result<Vec<u8>, String>, Fail> {
    c.stdout(Stdio::piped()).stderr(Stdio::piped());
    ask(Running::local(c)?, Duration::from_secs(600))
}

/// `ssh` reads passwords from the terminal, which it can't do in a process group of
/// its own. It would be suspended without anyone seeing why. So tell it not to ask,
/// unless the user has configured their own ssh command.
fn never_ask(c: &mut Command, dir: &Path) -> Result<(), Fail> {
    let set = |n| std::env::var_os(n).is_some();
    if set("GIT_SSH") || set("GIT_SSH_COMMAND") {
        return Ok(());
    }
    let mut own = git(dir, true);
    own.args(["config", "--get", "core.sshCommand"])
        .current_dir(dir);
    if ask_local(own)?.is_err() {
        c.env("GIT_SSH_COMMAND", "ssh -oBatchMode=yes");
    }
    Ok(())
}

/// A bare repository of ours with everything fetched from one address. Locked,
/// so no other process uses it at the same time. All commits passed to it are
/// ids of 40 or 64 digits.
pub struct Repo {
    dir: PathBuf,
    url: String,
    _lock: File,
}

impl Drop for Repo {
    /// Still holding the lock, set the modes of what git wrote in the meantime.
    fn drop(&mut self) {
        own_modes(&self.dir);
    }
}

/// The output of `git --version`.
pub fn version() -> Option<String> {
    let mut c = Command::new("git");
    c.arg("--version")
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped());
    let mut child = c.spawn().ok()?;
    let mut said = String::new();
    let read = child.stdout.take()?.take(1000).read_to_string(&mut said);
    let done = child.wait().ok()?;
    (read.is_ok() && done.success()).then(|| scrub(said.lines().next().unwrap_or_default()))
}

/// Checks that git is new enough to be told not to read the user's configuration.
/// An older one would read it anyway.
fn new_enough() -> Result<(), Fail> {
    static SAID: OnceLock<Option<String>> = OnceLock::new();
    let Some(said) = SAID.get_or_init(version) else {
        // Starting it again will show what's wrong.
        return Ok(());
    };
    let number = said.split(' ').nth(2).unwrap_or_default();
    let mut n = number.split('.').map(|n| n.parse::<u32>().unwrap_or(0));
    let v = (n.next().unwrap_or(0), n.next().unwrap_or(0));
    if v < MIN_VERSION {
        let (a, b) = MIN_VERSION;
        let msg = format!("this is {said}, and packages need git {a}.{b} or a newer one");
        return Err(Fail::new("E1110", msg));
    }
    Ok(())
}

/// The repository for `url`. `id` is a commit in it, because longer ids need a
/// different kind of repository.
pub fn open(o: &Options, url: &str, id: &str) -> Result<Repo, Fail> {
    check_rev(id).map_err(|e| Fail::new("E1117", e))?;
    new_enough()?;
    let home = o.store("git")?;
    let mut name = sha256::hex(url.as_bytes());
    if id.len() == 64 {
        name.push_str("-sha256");
    }
    let dir = home.join(&name);
    let lock = home.join(format!("{name}.lock"));
    let bad = |e| Fail::new("E1110", format!("cannot use {}: {e}", lock.display()));
    // The system releases the lock when the process ends, however that happens.
    let file = crate::trust::lock_file(&lock).map_err(bad)?;
    file.lock().map_err(bad)?;
    let kept = fs::symlink_metadata(&dir).is_ok();
    let why = kept.then(|| not_safe(&dir)).flatten();
    if let Some(why) = &why {
        eprintln!(
            "zex fetches {} again: the repository kept for it in `{}` {why}",
            shown(url),
            dir.display()
        );
    }
    if why.is_some() || !dir.join("HEAD").is_file() {
        let _ = fs::remove_dir_all(&dir);
        if fs::symlink_metadata(&dir).is_ok() {
            let msg = format!("cannot remove {}", dir.display());
            return Err(Fail::new("E1110", msg));
        }
        // Create it with mode 0700 and check it before git puts anything in, like
        // in `ignored`. git would create it with modes from the umask and only
        // fix them afterwards.
        crate::trust::new_own_dir(&dir)
            .map_err(|e| Fail::new("E1110", format!("cannot make {}: {e}", dir.display())))?;
        let mut c = git(&dir, false);
        c.args(["init", "--quiet", "--bare", "--template="]);
        if id.len() == 64 {
            c.arg("--object-format=sha256");
        }
        if let Err(said) = ask_local(c)? {
            return Err(failed("git could not make a repository", &said));
        }
    }
    own_modes(&dir);
    Ok(Repo {
        dir,
        url: url.to_string(),
        _lock: file,
    })
}

impl Repo {
    /// Whether we have the commit including all of its files.
    pub fn has(&self, commit: &str) -> Result<bool, Fail> {
        let mut c = git(&self.dir, false);
        c.args(["rev-parse", "--verify", "--quiet"]);
        c.arg(format!("{commit}^{{commit}}"));
        // git takes any id with 40 digits as is, even the one of a tag object, and that
        // would give us a different commit.
        Ok(ask_local(c)?.is_ok_and(|out| out.trim_ascii() == commit.as_bytes()))
    }

    /// Fetches the commit from the address. If the server only gives out things that
    /// have a name, fetches everything that has one. Adds the number of bytes to
    /// `came`, which never exceeds what ten packages may have.
    pub fn fetch(&self, commit: &str, o: &Options, came: &Cell<u64>) -> Result<(), Fail> {
        let end = Instant::now() + Duration::from_secs(o.seconds);
        let get = |how: &[&str], what: &[&str], most: u64| {
            let left = o.max_bytes.saturating_mul(10).saturating_sub(came.get());
            let (n, r) = self.fetch_as(how, what, most.min(left), end);
            came.set(came.get().saturating_add(n));
            r
        };
        let one = get(&["--depth=1"], &[commit], o.max_bytes);
        if self.has(commit)? {
            return Ok(());
        }
        if let Err(f) = one {
            if f.code != "E1110" || Instant::now() >= end {
                return Err(f);
            }
        }
        // As deep as possible. Commits we fetched on their own have no history here, and
        // otherwise the server wouldn't send it.
        let deep = ["--depth=2147483647", "--prune"];
        let all = [
            "+refs/heads/*:refs/zex/heads/*",
            "+refs/tags/*:refs/zex/tags/*",
        ];
        let r = get(&deep, &all, o.max_bytes.saturating_mul(8));
        // We may have it even if one of the names can't be a file name here.
        if self.has(commit)? {
            return Ok(());
        }
        r?;
        let url = shown(&self.url);
        let msg = format!("{url} does not have the commit {commit}");
        Err(Fail::new("E1117", msg))
    }

    /// Removes leftovers of an interrupted fetch. No other
    /// fetch is running.
    fn clean(&self, packs: &Path) {
        let _ = fs::remove_file(self.dir.join("shallow.lock"));
        for e in fs::read_dir(packs).into_iter().flatten().flatten() {
            if e.file_name().to_string_lossy().starts_with("tmp_") {
                let _ = fs::remove_file(e.path());
            }
        }
    }

    /// Returns how many bytes came, even if they weren't kept, and
    /// whether it succeeded.
    fn fetch_as(
        &self,
        how: &[&str],
        what: &[&str],
        most: u64,
        end: Instant,
    ) -> (u64, Result<(), Fail>) {
        let packs = self.dir.join("objects").join("pack");
        self.clean(&packs);
        let before = size(&packs);
        let came = Cell::new(0);
        let look = || {
            came.set(came.get().max(size(&packs).saturating_sub(before)));
            // Packs are smaller than the files in them.
            match came.get() > most {
                true => Err(too_large(&shown(&self.url))),
                false => Ok(()),
            }
        };
        let r = self.run_fetch(how, what, end, look);
        // The last bytes came in after the last check.
        let r = r.and(look());
        self.clean(&packs);
        own_modes(&self.dir);
        (came.get(), r)
    }

    fn run_fetch(
        &self,
        how: &[&str],
        what: &[&str],
        end: Instant,
        look: impl Fn() -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        let mut c = git(&self.dir, true);
        c.args(["fetch", "--quiet", "--no-tags", "--no-recurse-submodules"])
            .args(["--no-write-fetch-head", "--no-auto-maintenance"])
            .args(how)
            .args(["--", &self.url])
            .args(what)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .current_dir(&self.dir);
        never_ask(&mut c, &self.dir)?;
        let mut git = Running::network(c)?;
        let said = Said::of(&mut git.git);
        let left = end.saturating_duration_since(Instant::now());
        match git.wait(left, look)? {
            true => Ok(()),
            false => {
                let what = format!("cannot fetch from {}", shown(&self.url));
                Err(failed(&what, &said.all()))
            }
        }
    }

    /// Calls `each` for every file and directory of a commit until it
    /// returns an error.
    pub fn list(
        &self,
        commit: &str,
        mut each: impl FnMut(Listed) -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        let mut c = git(&self.dir, false);
        // Include directories (`-t`), as there may be thousands without any files.
        c.args(["ls-tree", "-r", "-t", "-z", "-l", "--full-tree", commit])
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut git = Running::local(c)?;
        let said = Said::of(&mut git.git);
        if let Some(out) = git.git.stdout.take() {
            let mut out = BufReader::new(out);
            let mut line = Vec::new();
            loop {
                line.clear();
                // Longer than any path we accept.
                let n = out.by_ref().take(8192).read_until(0, &mut line);
                if !matches!(n, Ok(1..)) {
                    break;
                }
                let cut = line.pop() != Some(0);
                match Listed::read(&line) {
                    _ if cut => {
                        let why = "a file has a name of 8000 bytes or more";
                        return Err(Fail::new("E1108", why));
                    }
                    Some(l) => each(l)?,
                    None => {
                        let why = "git gives a list of files that cannot be read";
                        return Err(failed(why, ""));
                    }
                }
            }
        }
        match git.wait(Duration::from_secs(60), || Ok(()))? {
            true => Ok(()),
            false => {
                let what = "git cannot read the files of the commit";
                Err(failed(what, &said.all()))
            }
        }
    }

    /// A reader for the contents of files.
    pub fn blobs(&self) -> Result<Blobs, Fail> {
        let mut c = git(&self.dir, false);
        c.args(["cat-file", "--batch"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let mut git = Running::local(c)?;
        match (git.git.stdin.take(), git.git.stdout.take()) {
            (Some(i), Some(o)) => Ok(Blobs {
                _git: git,
                ask: i,
                answer: BufReader::with_capacity(1 << 16, o),
            }),
            _ => Err(failed("`git cat-file` has no pipes", "")),
        }
    }
}

/// The commit that the tag `tag` at `url` points to.
pub fn commit_of_tag(o: &Options, url: &str, tag: &str) -> Result<String, Fail> {
    let full = format!("refs/tags/{tag}");
    let peeled = format!("{full}^{{}}");
    let all = remote(o, url, &[&full, &peeled])?;
    // The second one exists if it's an annotated tag.
    let find = |n: &str| all.iter().find(|r| r.1 == n).map(|r| r.0.clone());
    find(&peeled).or_else(|| find(&full)).ok_or_else(|| {
        let msg = format!("{} has no tag `{tag}`", shown(url));
        Fail::new("E1117", msg)
    })
}

/// The refs at `url` that match the patterns, with the ids they point to.
pub fn remote(o: &Options, url: &str, names: &[&str]) -> Result<Vec<(String, String)>, Fail> {
    new_enough()?;
    // Run it in a directory of ours. The project's own may be a repository, and we
    // don't want to use its configuration.
    let home = o.store("git")?;
    let mut c = git(&home, true);
    c.args(["ls-remote", "--quiet", "--", url])
        .args(names)
        .current_dir(&home)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    never_ask(&mut c, &home)?;
    let out = ask(Running::network(c)?, Duration::from_secs(o.seconds))?
        .map_err(|said| failed(&format!("cannot ask {} for its tags", shown(url)), &said))?;
    let text = String::from_utf8_lossy(&out);
    let refs = text.lines().filter_map(|l| {
        let (id, name) = l.split_once('\t')?;
        let ok = is_hex(id, 40) || is_hex(id, 64);
        ok.then(|| (id.to_string(), name.to_string()))
    });
    Ok(refs.collect())
}

/// Which of the files below `top`, the root of the project's repository,
/// git would ignore when adding everything. Reads nothing from that
/// repository's configuration, which may have come with the project and can
/// name programs to run. Instead git gets an empty repository of ours and
/// just the files, with every `.gitignore` among them. The user's global
/// ignore rules apply too.
pub fn ignored(o: &Options, top: &Path, files: &[String]) -> Result<Vec<String>, Fail> {
    new_enough()?;
    let ours = Temp::cache(&o.store("git")?)?;
    let mut c = git(&ours.0, false);
    c.args(["init", "--quiet", "--bare", "--template="]);
    if let Err(said) = ask_local(c)? {
        return Err(failed("git could not make a repository", &said));
    }
    let mut c = git(&ours.0, true);
    c.arg("--work-tree")
        .arg(crate::trust::path_arg(top))
        .args(["check-ignore", "--no-index", "-z", "--stdin"])
        .current_dir(top)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut git = Running::local(c)?;
    let names = files.join("\0");
    let to = git.git.stdin.take();
    std::thread::spawn(move || to.map(|mut t| t.write_all(names.as_bytes())));
    // It also fails if there are none.
    let out = ask(git, Duration::from_secs(60))?.unwrap_or_default();
    let out = String::from_utf8_lossy(&out);
    Ok(out.split_terminator('\0').map(String::from).collect())
}

/// Why the repository in `dir` can't be used again: some part of it belongs
/// to another user, can be written by others (`g+w`, `o+w`), or is a link
/// or something else that's neither file nor directory. Someone who can
/// write there, for example to its configuration, could make git run a
/// program of theirs.
fn not_safe(dir: &Path) -> Option<String> {
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let m = match fs::symlink_metadata(&d) {
            Ok(m) => m,
            Err(e) => return Some(format!("cannot be read: `{}`: {e}", d.display())),
        };
        let is_dir = m.is_dir();
        if let Err(why) = crate::trust::judge(&m, is_dir, crate::trust::is_me) {
            return Some(format!("is not only yours: `{}`: {why}", d.display()));
        }
        if is_dir {
            let all = match fs::read_dir(&d) {
                Ok(all) => all,
                Err(e) => return Some(format!("cannot be read: `{}`: {e}", d.display())),
            };
            for e in all {
                match e {
                    Ok(e) => todo.push(e.path()),
                    Err(e) => return Some(format!("cannot be read: `{}`: {e}", d.display())),
                }
            }
        }
    }
    None
}

/// Sets the mode of every directory of the repository in `dir` to 0700, and of
/// every file to 0600, or 0700 if it's executable, whatever git and the umask
/// made of them. Works on open files with `fchmod`; directories are opened for
/// reading. Called after git creates the repository, after every fetch, and
/// when we're done with it. Skips anything that doesn't belong to this user or
/// is neither file nor directory. [`not_safe`] finds that before the
/// repository is used again.
fn own_modes(dir: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let mut todo = vec![dir.to_path_buf()];
        while let Some(d) = todo.pop() {
            let Ok(m) = fs::symlink_metadata(&d) else {
                continue;
            };
            // Never open a fifo or a device, since that could block.
            if !(m.is_dir() || m.is_file()) {
                continue;
            }
            let mut how = File::options();
            how.read(true);
            let Ok(f) = crate::trust::open_nofollow(&d, &mut how) else {
                continue;
            };
            let Ok(m) = f.metadata() else {
                continue;
            };
            if !crate::trust::is_me(m.uid()) {
                continue;
            }
            let want = if m.is_dir() || m.mode() & 0o111 != 0 {
                0o700
            } else {
                0o600
            };
            if m.mode() & 0o7777 != want {
                let _ = f.set_permissions(fs::Permissions::from_mode(want));
            }
            if m.is_dir() {
                let all = fs::read_dir(&d).into_iter().flatten().flatten();
                todo.extend(all.map(|e| e.path()));
            }
        }
    }
    #[cfg(not(unix))]
    let _ = dir;
}

pub fn too_large(what: &str) -> Fail {
    let mut f = Fail::new("E1109", format!("{what} is larger than a package may be"));
    f.help = Some("`--max-size 500mb` gives another limit".into());
    f
}

/// Total size of the files in the pack directory, which only git writes to. When a
/// pack is complete, git gives it its final name first and removes the temporary
/// one after that. Such a file was only transferred once, so we count it once.
///
/// Don't use this for the files of a package, where every name counts (`tree::Paths`).
fn size(dir: &Path) -> u64 {
    let all = fs::read_dir(dir).into_iter().flatten().flatten();
    let all = all.filter_map(|e| e.metadata().ok());
    #[cfg(unix)]
    let all = {
        use std::os::unix::fs::MetadataExt;
        let mut seen = std::collections::HashSet::new();
        all.filter(move |m| seen.insert((m.dev(), m.ino())))
    };
    all.map(|m| m.len()).sum()
}

/// One line from `git ls-tree`.
pub struct Listed<'a> {
    pub mode: &'a [u8],
    pub id: &'a str,
    /// For files only.
    pub size: Option<u64>,
    pub path: &'a [u8],
}

impl Listed<'_> {
    /// `mode type id size`, a tab, and the path.
    fn read(line: &[u8]) -> Option<Listed<'_>> {
        let tab = line.iter().position(|b| *b == b'\t')?;
        let mut words = std::str::from_utf8(&line[..tab])
            .ok()?
            .split_ascii_whitespace();
        let (mode, _) = (words.next()?, words.next()?);
        let (id, size) = (words.next()?, words.next()?);
        if !is_hex(id, 40) && !is_hex(id, 64) {
            return None;
        }
        Some(Listed {
            mode: mode.as_bytes(),
            id,
            size: size.parse().ok(),
            path: &line[tab + 1..],
        })
    }
}

/// `git cat-file --batch`.
pub struct Blobs {
    _git: Running,
    ask: ChildStdin,
    answer: BufReader<ChildStdout>,
}

impl Blobs {
    /// Passes on the content of a file of `size` bytes in pieces.
    pub fn read(
        &mut self,
        id: &str,
        size: u64,
        mut piece: impl FnMut(&[u8]) -> Result<(), Fail>,
    ) -> Result<(), Fail> {
        let bad = |_| failed("git cannot read a file of the commit", "");
        writeln!(self.ask, "{id}").map_err(bad)?;
        let mut line = String::new();
        let mut head = self.answer.by_ref().take(200);
        head.read_line(&mut line).map_err(bad)?;
        if line != format!("{id} blob {size}\n") {
            return Err(failed("git cannot read a file of the commit", ""));
        }
        let mut left = size;
        while left > 0 {
            let buf = self.answer.fill_buf().map_err(bad)?;
            let n = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            if n == 0 {
                return Err(failed("git stopped in the middle of a file", ""));
            }
            piece(&buf[..n])?;
            self.answer.consume(n);
            left -= n as u64;
        }
        let mut end = [0];
        self.answer.read_exact(&mut end).map_err(bad)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn alive(pid: &str) -> bool {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid]);
        c.status().unwrap().success()
    }

    /// A shell that starts another program, prints its pid and waits.
    fn two() -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "sleep 600 & echo $!; wait"])
            .stdout(Stdio::piped());
        c
    }

    fn line(c: &mut Child) -> String {
        let mut l = String::new();
        let mut out = BufReader::new(c.stdout.take().unwrap());
        out.read_line(&mut l).unwrap();
        l.trim().to_string()
    }

    /// git gives a pack its final name before it removes the temporary one.
    #[cfg(unix)]
    #[test]
    fn a_file_with_two_names_came_once() {
        let d = std::env::temp_dir().join(format!("zex-size-{}", crate::trust::random_hex(16)));
        fs::create_dir(&d).unwrap();
        fs::write(d.join("tmp_pack_x"), [1; 1000]).unwrap();
        fs::write(d.join("pack-y.idx"), [2; 30]).unwrap();
        let one = size(&d);
        fs::hard_link(d.join("tmp_pack_x"), d.join("pack-x.pack")).unwrap();
        let two = size(&d);
        // Separate files all count, even with the same content.
        fs::write(d.join("pack-z.pack"), [1; 1000]).unwrap();
        let three = size(&d);
        fs::remove_dir_all(&d).unwrap();
        assert_eq!((one, two, three), (1030, 1030, 2030));
    }

    #[test]
    fn only_what_git_started_is_ended() {
        // One in our group and one in a group of its own.
        let mut ours = Command::new("sleep").arg("600").spawn().unwrap();
        let mut other = Running::network(two()).unwrap();
        let others = line(&mut other.git);
        let mut git = Running::network(two()).unwrap();
        let below = line(&mut git.git);
        assert!(alive(&below) && alive(&others));
        drop(git);
        let end = Instant::now() + Duration::from_secs(5);
        while alive(&below) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ours.try_wait().unwrap().is_none());
        assert!(other.git.try_wait().unwrap().is_none() && alive(&others));
        drop(other);
        ours.kill().unwrap();
        ours.wait().unwrap();
    }

    /// In a group that isn't its own, the shell kills nobody, not even itself.
    #[test]
    fn a_group_of_someone_else_is_not_ended() {
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", &format!("{WAIT_AND_END}; echo here")])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        let out = sh.output().unwrap();
        assert_eq!(out.stdout, b"here\n");
    }

    /// When `git` is done, whatever it left running stays.
    #[test]
    fn what_stays_is_left_alone() {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "sleep 600 >/dev/null & echo $!"])
            .stdout(Stdio::piped());
        let mut git = Running::network(c).unwrap();
        let below = line(&mut git.git);
        assert!(git.wait(Duration::from_secs(60), || Ok(())).unwrap());
        drop(git);
        assert!(alive(&below));
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "kill \"$1\"", "sh", &below]);
        assert!(c.status().unwrap().success());
    }
}
