//! Runs the C compiler, which expands the header and checks the result. It reads
//! from stdin and is never asked to create a file.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use crate::lex::letters;
use crate::{limits, shown, Options, Problem};

/// What it said when it rejected something, and which files that was about.
#[derive(Debug, Default)]
pub struct Said {
    pub lines: String,
    pub blamed: Vec<PathBuf>,
}

/// Why there's no result.
pub enum Failed {
    Refused(Said),
    Other(Problem),
}

/// Compilers differ in a few options.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Make {
    Clang,
    Gcc,
    Other,
}

impl Make {
    /// Messages shouldn't quote source lines, because `#line` can name any file. And
    /// `asm` is only copied, never assembled, as it can include files too.
    fn flags(self) -> &'static [&'static str] {
        match self {
            Make::Clang => &[
                "-fno-caret-diagnostics",
                "-fno-integrated-as",
                // Without this it leaves files behind when it crashes.
                "-fno-crash-diagnostics",
            ],
            Make::Gcc => &["-fno-diagnostics-show-caret"],
            Make::Other => &[],
        }
    }
}

/// Text for the reader, the include directories, and the compiler's messages if it
/// rejected the header.
pub struct Expanded {
    pub make: Make,
    pub text: Vec<u8>,
    pub search: Vec<PathBuf>,
    pub refused: Option<Said>,
}

/// Includes the header after a declaration of our own. That line shows the reader
/// which prefix symbols get for the linker. And because something precedes the
/// header, no precompiled version of it is ever used.
fn source(header: &str) -> String {
    format!(
        "struct zex_prefix {{ int zex; int __USER_LABEL_PREFIX__ ; }};\n#include \"{header}\"\n"
    )
}

pub fn expand(o: &Options, header: &str) -> Result<Expanded, Failed> {
    let args = ["-v", "-E", "-dD", "-x", "c", "-"];
    let (ok, text, said) = run(o, &args, source(header).into_bytes())?;
    let said = String::from_utf8_lossy(&said);
    const FROM: &str = "search starts here:";
    const TO: &str = "End of search list.";
    let (list, rest) = match said.split_once(TO) {
        Some((a, b)) => (a.split_once(FROM).map_or("", |x| x.1), b),
        None => ("", &said[..]),
    };
    let dir = |l: &str| {
        let l = l.strip_prefix(' ')?;
        Some(PathBuf::from(
            l.strip_suffix(" (framework directory)").unwrap_or(l),
        ))
    };
    let make = match said.split_once(FROM).map_or(&said[..], |x| x.0) {
        l if l.contains("clang version") => Make::Clang,
        l if l.contains("gcc version") => Make::Gcc,
        _ => Make::Other,
    };
    Ok(Expanded {
        make,
        text: letters(text),
        search: list.lines().filter_map(dir).collect(),
        refused: (!ok).then(|| heard(rest)),
    })
}

/// The full expansion of each macro, or `None` if that isn't a single line. `mark`
/// is a word the header can't contain; it's needed because a macro with a `_Pragma`
/// produces lines of its own.
pub fn constants(
    o: &Options,
    header: &str,
    names: &[&str],
    mark: &str,
) -> Result<Vec<Option<Vec<u8>>>, Failed> {
    let mut s = source(header);
    for (i, n) in names.iter().enumerate() {
        s.push_str(&format!("{mark} {i} {n} {mark}\n"));
    }
    // Some macros may be broken, for example by using another with too few arguments.
    // The compiler carries on after that.
    let (_, text, _) = run(o, &["-E", "-x", "c", "-"], s.into_bytes())?;
    let text = letters(text);
    let mut out = vec![None; names.len()];
    for l in text.split(|c| *c == b'\n') {
        let l = l.strip_prefix(mark.as_bytes()).map(<[u8]>::trim_ascii);
        let Some(l) = l.and_then(|l| l.strip_suffix(mark.as_bytes())) else {
            continue;
        };
        let n = l.iter().position(|c| *c == b' ').unwrap_or(l.len());
        let i = std::str::from_utf8(&l[..n])
            .ok()
            .and_then(|n| n.parse().ok());
        if let Some(x) = i.and_then(|i: usize| out.get_mut(i)) {
            *x = Some(l[n..].to_vec());
        }
    }
    Ok(out)
}

/// Whether the preprocessed text is valid C, and the assembly for it. There are no
/// macros left at this point, so what we add to a header means what it says.
/// Nothing gets assembled.
pub fn check(o: &Options, make: Make, text: Vec<u8>) -> Result<Vec<u8>, Failed> {
    let args = ["-S", "-o", "-", "-w", "-x", "cpp-output", "-"];
    match run(o, &[make.flags(), &args].concat(), text)? {
        (true, asm, _) => Ok(asm),
        (false, _, said) => Err(Failed::Refused(heard(&String::from_utf8_lossy(&said)))),
    }
}

/// Reads the linker names from the table `label`, which has `n` addresses.
pub fn symbols<'a>(asm: &'a [u8], label: &str, n: usize) -> Vec<&'a [u8]> {
    let label = format!("{label}:");
    let mut lines = asm.split(|c| *c == b'\n').map(<[u8]>::trim_ascii);
    lines.by_ref().find(|l| *l == label.as_bytes());
    let address = |l: &'a [u8]| {
        const WORDS: &[&[u8]] = &[b".quad", b".xword", b".8byte", b".dword"];
        let at = l.iter().position(u8::is_ascii_whitespace)?;
        let (word, name) = l.split_at(at);
        WORDS.contains(&word).then(|| name.trim_ascii())
    };
    lines.map_while(address).take(n).collect()
}

/// Memory limit for the C compiler in bytes, on systems where we can set one.
pub fn memory_limit() -> Option<u64> {
    cfg!(target_os = "linux").then_some(limits::MEMORY)
}

/// `cc`, with a memory limit on Linux. This is the only way to set one without
/// `unsafe`, and other systems don't have it.
fn command(o: &Options) -> Command {
    let Some(most) = memory_limit() else {
        return Command::new(&o.cc);
    };
    let script = format!("ulimit -v {} 2>/dev/null; exec \"$0\" \"$@\"", most >> 10);
    let mut sh = Command::new("/bin/sh");
    sh.args(["-c", &script, &o.cc]);
    sh
}

/// Returns whether it succeeded, its output, and its messages.
pub fn run(o: &Options, args: &[&str], input: Vec<u8>) -> Result<(bool, Vec<u8>, Vec<u8>), Failed> {
    let other = |code, message, help| {
        Failed::Other(Problem {
            code,
            message,
            help,
        })
    };
    let mut cc = command(o);
    if let Some(env) = &o.env {
        cc.env_clear().envs(env.iter().map(|(k, v)| (k, v)));
    }
    cc.args(&o.cflags)
        .args(args)
        // We only display the messages and never compare them, but in a single language
        // they're easier to ask about.
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut running = Running::start(cc)
        .map_err(|e| other("E1201", format!("cannot start `{}`: {e}", o.cc), None))?;
    let (Some(mut stdin), Some(stdout), Some(mut stderr)) = (
        running.cc.stdin.take(),
        running.cc.stdout.take(),
        running.cc.stderr.take(),
    ) else {
        return Err(other("E1201", format!("cannot talk to `{}`", o.cc), None));
    };
    // Each pipe gets its own thread, which ends along with the compiler. If the
    // compiler takes too long we don't wait for them.
    std::thread::spawn(move || stdin.write_all(&input));
    let (tx, said) = mpsc::channel();
    std::thread::spawn(move || {
        let mut s = Vec::new();
        let _ = stderr.by_ref().take(64 << 10).read_to_end(&mut s);
        let _ = tx.send(s);
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
    });
    let (tx, made) = mpsc::channel();
    std::thread::spawn(move || {
        let mut s = Vec::new();
        let r = stdout.take(limits::BYTES as u64 + 1).read_to_end(&mut s);
        let _ = tx.send(r.map(|_| s));
    });
    let end = Instant::now() + Duration::from_secs(limits::SECONDS);
    let left = || end.saturating_duration_since(Instant::now());
    let out = made.recv_timeout(left());
    let big = matches!(&out, Ok(Ok(s)) if s.len() > limits::BYTES);
    let status = loop {
        if big || left().is_zero() {
            drop(running);
            let why = if big {
                format!("it has more than {} MB", limits::BYTES >> 20)
            } else {
                format!("`{}` did not end in {} seconds", o.cc, limits::SECONDS)
            };
            return Err(other("E1202", why, None));
        }
        match running.look() {
            Ok(Some(s)) => break s,
            Ok(None) => std::thread::sleep(Duration::from_millis(2)),
            Err(e) => return Err(other("E1201", format!("`{}`: {e}", o.cc), None)),
        }
    };
    let said = said.recv_timeout(left()).unwrap_or_default();
    if let Some(p) = o.stopped.and_then(|f| f(&o.cc, status, &said)) {
        return Err(Failed::Other(p));
    }
    match out {
        // The shell in between can't report it any other way.
        Ok(Ok(_)) if matches!(status.code(), Some(126 | 127)) => {
            Err(other("E1201", format!("cannot start `{}`", o.cc), None))
        }
        Ok(Ok(s)) => Ok((status.success(), s, said)),
        _ => Err(other("E1201", format!("cannot read from `{}`", o.cc), None)),
    }
}

/// Script for the shell in `Running::start`. It waits for a line or for the end of
/// its input, then kills the process group whose id is its own pid. While the shell
/// is alive no other group can have that id. If the shell ended up in somebody
/// else's group, because creating one failed, then no such group exists and nothing
/// gets killed. Never use `0` here, that would be the current group.
#[cfg(unix)]
pub const WAIT_AND_END: &str = "read x; kill -s KILL -- -$$";

/// A running compiler. Dropping this kills it.
pub struct Running {
    pub cc: Child,
    dog: Option<Child>,
    ended: bool,
}

impl Running {
    /// `cc` launches the actual compiler, which keeps running if only `cc` is killed,
    /// and nobody else enforces the time limit. So both go in a process group, along
    /// with a third process that watches us. It kills the group when we tell it to, and
    /// also when we're gone, whether by Ctrl-C or anything else.
    ///
    /// Without `unsafe`, it takes another program to kill a group. We use a shell
    /// because `kill` is built into every shell, but isn't a file on every system. The
    /// script it runs is always the same few words.
    pub fn start(mut c: Command) -> std::io::Result<Running> {
        #[cfg(unix)]
        let mut dog = {
            use std::os::unix::process::CommandExt;
            let dog = Command::new("/bin/sh")
                .args(["-c", WAIT_AND_END])
                .env_clear()
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .process_group(0)
                .spawn()
                .map_err(|e| std::io::Error::new(e.kind(), format!("/bin/sh: {e}")))?;
            if let Ok(group) = i32::try_from(dog.id()) {
                c.process_group(group);
            }
            Some(dog)
        };
        #[cfg(not(unix))]
        let mut dog = None;
        match c.spawn() {
            Ok(cc) => Ok(Running {
                cc,
                dog,
                ended: false,
            }),
            Err(e) => {
                end(&mut dog);
                Err(e)
            }
        }
    }

    /// Its exit status, if it has finished.
    pub fn look(&mut self) -> std::io::Result<Option<ExitStatus>> {
        let s = self.cc.try_wait()?;
        if s.is_some() {
            self.ended = true;
            end(&mut self.dog);
        }
        Ok(s)
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        if let Some(mut dog) = self.dog.take() {
            // Send a line, because closing may not be enough: a process that was started at
            // the same moment can have the pipe open too.
            let told = dog.stdin.take().map(|mut i| i.write_all(b"\n"));
            if !matches!(told, Some(Ok(()))) {
                let _ = dog.kill();
            }
            let _ = dog.wait();
        }
        let _ = self.cc.kill();
        let _ = self.cc.wait();
    }
}

/// Kills the watcher, and nothing else.
fn end(dog: &mut Option<Child>) {
    if let Some(mut d) = dog.take() {
        let _ = d.kill();
        let _ = d.wait();
    }
}

/// Finds the files in `In file included from a.h:1:` and `b.h:2:3: error: ...`. A
/// name can contain `:1` itself, so there may be several candidates.
fn blamed(line: &str) -> impl Iterator<Item = PathBuf> + '_ {
    let line = line.trim_start();
    let line = line.strip_prefix("In file included ").unwrap_or(line);
    let line = line.strip_prefix("from ").unwrap_or(line);
    let digit = |i: usize| line.as_bytes().get(i + 1).is_some_and(u8::is_ascii_digit);
    line.match_indices(':')
        // Paths don't get longer than this.
        .filter(move |(i, _)| *i <= 4096 && digit(*i))
        .map(|(i, _)| PathBuf::from(&line[..i]))
        .filter(|p| p.is_file())
}

/// The compiler's first few messages, without the source lines it prints along with
/// them. They can contain text from the header, so remove anything that could
/// control the terminal.
fn heard(s: &str) -> Said {
    let message = |l: &&str| {
        let is = |w| l.contains(w);
        !l.starts_with(char::is_whitespace) && (is(" error: ") || is(" note: "))
    };
    let all: Vec<String> = s
        .lines()
        .filter(message)
        .take(20)
        .map(|l| shown(l, 300))
        .collect();
    let lines = match all.is_empty() {
        true => "nothing that can be shown".into(),
        false => all.join("\n"),
    };
    Said {
        lines,
        blamed: s.lines().flat_map(blamed).collect(),
    }
}
