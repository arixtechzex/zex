//! Detects a C compiler that didn't get to finish (E1131): it was killed by a signal,
//! ran out of memory, or couldn't start a program it needs. None of that says anything
//! about the C code, so it has to be told apart from the compiler rejecting the code.
//!
//! `cc` runs other programs (`cc1`, `ld`) and survives when one of them is killed.
//! It then exits with an ordinary status and only mentions the signal in its output.
//!
//! Two cases go undetected and count as a rejection: a compiler that prints this in
//! a language other than English (`zex` passes `LANG` and `LC_*` through), and a
//! wrapper that just exits with 128 plus the signal number.

use std::process::ExitStatus;

/// What went wrong.
#[derive(Clone, Debug, PartialEq)]
enum How {
    /// Name of the signal, or as much as we know about it.
    Signal(String),
    /// Couldn't start a program, for this reason.
    NotStarted(String),
    /// An allocation failed and it exited by itself, as gcc does.
    NoMemory,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Stopped {
    /// What it was doing, e.g. "while it linked the program".
    pub doing: String,
    /// Its output, as meant for the user.
    pub output: String,
    cc: String,
    /// The program that got killed, if it was one `cc` started.
    program: Option<String>,
    how: How,
    /// Memory limit in bytes imposed on `cc`, and by whom.
    limit: Option<(u64, String)>,
}

/// Why a check of the C compiler has no result.
#[derive(Clone, Debug, PartialEq)]
pub enum Why {
    /// A full sentence.
    Says(String),
    Stopped(Box<Stopped>),
}

impl From<String> for Why {
    fn from(s: String) -> Why {
        Why::Says(s)
    }
}

impl std::fmt::Display for Why {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Why::Says(s) => f.write_str(s),
            Why::Stopped(s) => write!(f, "{}; {}", s.note(), s.help()),
        }
    }
}

/// Signals that can kill a compiler: name, number on Linux, number on macOS, and
/// what the C library calls it (glibc, musl, macOS).
const SIGNALS: &[(&str, i32, i32, &[&str])] = &[
    ("SIGHUP", 1, 1, &["Hangup"]),
    ("SIGINT", 2, 2, &["Interrupt"]),
    ("SIGQUIT", 3, 3, &["Quit"]),
    ("SIGILL", 4, 4, &["Illegal instruction"]),
    (
        "SIGTRAP",
        5,
        5,
        &["Trace/breakpoint trap", "Trace/BPT trap"],
    ),
    ("SIGABRT", 6, 6, &["Aborted", "Abort trap"]),
    ("SIGBUS", 7, 10, &["Bus error"]),
    (
        "SIGFPE",
        8,
        8,
        &["Floating point exception", "Arithmetic exception"],
    ),
    ("SIGKILL", 9, 9, &["Killed"]),
    ("SIGSEGV", 11, 11, &["Segmentation fault"]),
    ("SIGPIPE", 13, 13, &["Broken pipe"]),
    ("SIGTERM", 15, 15, &["Terminated"]),
    (
        "SIGXCPU",
        24,
        24,
        &["CPU time limit exceeded", "Cputime limit exceeded"],
    ),
    (
        "SIGXFSZ",
        25,
        25,
        &["File size limit exceeded", "Filesize limit exceeded"],
    ),
];

/// Signals a program gets for its own faults.
const CRASHES: &[&str] = &[
    "SIGILL", "SIGTRAP", "SIGABRT", "SIGBUS", "SIGFPE", "SIGSEGV",
];

fn by_number(n: i32) -> String {
    let here = |s: &&(&str, i32, i32, &[&str])| match cfg!(target_os = "linux") {
        true => s.1 == n,
        false => s.2 == n,
    };
    let known = SIGNALS.iter().find(here);
    known.map_or(format!("signal {n}"), |s| s.0.into())
}

/// Looks up a signal by the C library's text for it: `Killed`, or `Killed: 9` on macOS,
/// maybe followed by ` (core dumped)`. In other languages that text is all we know.
fn by_words(s: &str) -> String {
    let s = s.trim().trim_end_matches(" (core dumped)");
    let digits = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    let words = match s.rsplit_once(": ") {
        Some((w, n)) if digits(n) => w,
        _ => s,
    };
    let known = SIGNALS.iter().find(|s| s.3.contains(&words));
    known.map_or(format!("a signal (`{words}`)"), |s| s.0.into())
}

/// Whether `who`, from a line starting with `who: `, is the C compiler `cc`: either
/// its own name, or the way gcc and clang are usually named (`clang-18`,
/// `aarch64-linux-gnu-gcc-13`).
fn driver(who: &str, cc: &str) -> bool {
    if !who.is_empty() && cc.rsplit('/').next() == Some(who) {
        return true;
    }
    let version = |v: &str| v.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let name = match who.rsplit_once('-') {
        Some((name, v)) if version(v) => name,
        _ => who,
    };
    let (target, name) = name.rsplit_once('-').unwrap_or(("", name));
    let plain = |b: u8| b.is_ascii_alphanumeric() || b"-_.".contains(&b);
    target.bytes().all(plain) && ["cc", "gcc", "clang"].contains(&name)
}

/// Whether the line has the position of an error in C, like `x.c:1:2: ` or `x.c:1:
/// `. The C code picks the file name (`#line`), so it can be anything.
fn about_a_file(l: &str) -> bool {
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let mut before = l.split(": ").collect::<Vec<_>>();
    // Whatever follows the last one isn't a position.
    before.pop();
    let ends = |s: &&str| s.rsplit_once(':').is_some_and(|(_, n)| number(n));
    before.iter().any(ends)
}

/// Parses a line in which `cc`, or the `collect2` that gcc runs for linking,
/// reports on a program it started. Each form is matched from start to end
/// exactly as gcc and clang print it, because other programs print names
/// chosen by the user.
fn line(l: &str, before: Option<&str>, cc: &str) -> Option<(Option<String>, How)> {
    const NOT_RUN: &str = "error: unable to execute command: ";
    let own = |l: &'_ str| {
        let (who, rest) = l.split_once(": ")?;
        driver(who, cc).then(|| rest.to_string())
    };
    // A name, or a path without spaces.
    let known = |p: &str| {
        let plain = |c: char| !c.is_whitespace() && !"'\"`:".contains(c);
        (!p.is_empty() && p.chars().all(plain)).then(|| Some(format!("`{p}`")))
    };
    if about_a_file(l) {
        return None;
    }
    if let Some(r) = ["collect2: ", "lto-wrapper: "]
        .iter()
        .find_map(|w| l.strip_prefix(w))
    {
        // `ld terminated with signal 9 [Killed], core dumped`.
        let kinds = ["fatal error: ", "error: "];
        let r = kinds.iter().find_map(|k| r.strip_prefix(k)).unwrap_or(r);
        let (p, n) = r.split_once(" terminated with signal ")?;
        let n = n.strip_suffix(", core dumped").unwrap_or(n);
        let (n, words) = n.strip_suffix(']')?.split_once(" [")?;
        if words.contains(['[', ']']) {
            return None;
        }
        return Some((known(p)?, How::Signal(by_number(n.parse().ok()?))));
    }
    let rest = own(l)?;
    // clang prints the signal on one line and the program it hit on the next.
    if let Some(e) = rest.strip_prefix("error: ") {
        const USE: &str = " (use -v to see invocation)";
        let e = e.strip_suffix(USE).unwrap_or(e);
        if let Some(tool) = e.strip_suffix(" command failed due to signal") {
            let before = before.and_then(own);
            let words = before.as_deref().and_then(|b| b.strip_prefix(NOT_RUN));
            let signal = words.map_or("a signal".into(), by_words);
            return Some((Some(format!("the {tool}")), How::Signal(signal)));
        }
        // A clang that compiles in-process survives its own crash.
        if let Some(n) = e.strip_prefix("clang frontend command failed with exit code ") {
            let n: i32 = n.parse().ok()?;
            let signal = by_number(n.checked_sub(128)?);
            let crash = CRASHES.contains(&&*signal);
            return crash.then_some((None, How::Signal(signal)));
        }
    }
    if let Some(why) = rest.strip_prefix(NOT_RUN) {
        return Some((None, How::NotStarted(why.into())));
    }
    let fatal = rest.strip_prefix("fatal error: ");
    // `cannot execute 'cc1': execvp: No such file or directory`.
    if let Some(why) = fatal.filter(|r| r.starts_with("cannot execute ")) {
        let p = why.trim_start_matches("cannot execute ");
        let quoted = p.starts_with(['\'', '\u{2018}', '`']) && p.contains(": ");
        return quoted.then(|| (None, How::NotStarted(why.into())));
    }
    let r = fatal.or(rest.strip_prefix("internal compiler error: "))?;
    let (words, p) = match r.split_once(" signal terminated program ") {
        Some(x) => x,
        // gcc before version 8.
        None => r.strip_suffix(')')?.split_once(" (program ")?,
    };
    Some((known(p)?, How::Signal(by_words(words))))
}

/// What gcc prints when it runs out of memory; it then exits with 1, as for an error
/// in C. The first form comes from its own allocator and has no program name in front.
fn no_memory(l: &str) -> Option<(Option<String>, How)> {
    const ASKED: &str = ": out of memory allocating ";
    if l == "virtual memory exhausted: Cannot allocate memory" {
        return Some((None, How::NoMemory));
    }
    let (who, r) = l.split_once(ASKED)?;
    let (n, all) = r
        .strip_suffix(" bytes")?
        .split_once(" bytes after a total of ")?;
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let name = !who.is_empty()
        && who
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+-_./".contains(&b));
    (name && number(n) && number(all)).then(|| (Some(format!("`{who}`")), How::NoMemory))
}

/// Scans the whole output like that, from the end. A killed program prints nothing
/// more, so we stop at an error in C (its position, its source line or the error
/// count) or at a linker that exited by itself: anything before those isn't the
/// compiler talking about itself.
fn said(output: &str, cc: &str) -> Option<(Option<String>, How)> {
    let all: Vec<&str> = output.lines().collect();
    for (i, l) in all.iter().enumerate().rev() {
        let ended = [
            "error: linker command failed with exit code ",
            "error: ld returned ",
        ];
        if l.starts_with(char::is_whitespace)
            || l.ends_with(" generated.")
            || about_a_file(l)
            || ended.iter().any(|e| l.contains(e))
        {
            return None;
        }
        let before = i.checked_sub(1).map(|i| all[i]);
        if let Some(x) = line(l, before, cc).or_else(|| no_memory(l)) {
            return Some(x);
        }
    }
    None
}

/// Checks whether `cc`, which exited with `status` and printed `output`, was cut
/// short while `doing` something. `None` if it finished or rejected its input.
pub fn stopped(cc: &str, doing: &str, status: ExitStatus, output: &[u8]) -> Option<Box<Stopped>> {
    if status.success() {
        return None;
    }
    let output = String::from_utf8_lossy(output).into_owned();
    #[cfg(unix)]
    let own = std::os::unix::process::ExitStatusExt::signal(&status);
    #[cfg(not(unix))]
    let own = None;
    let (program, how) = match own {
        Some(n) => (None, How::Signal(by_number(n))),
        None => said(&output, cc)?,
    };
    Some(Box::new(Stopped {
        doing: doing.to_string(),
        output,
        cc: cc.to_string(),
        program,
        how,
        limit: None,
    }))
}

impl Stopped {
    /// What happened, as a sentence.
    pub fn note(&self) -> String {
        let (cc, doing) = (&self.cc, &self.doing);
        let who = match &self.program {
            Some(p) => format!("{p}, which `{cc}` started,"),
            None => format!("`{cc}`"),
        };
        match &self.how {
            How::Signal(s) if CRASHES.contains(&&**s) => format!("{who} crashed with {s} {doing}"),
            How::Signal(s) => format!("{who} was stopped by {s} {doing}"),
            How::NotStarted(why) => {
                format!("{who} could not start a program that it needs {doing}: {why}")
            }
            How::NoMemory => format!("{who} got no more memory {doing}"),
        }
    }

    /// Records that `who` capped the C compiler's memory at this many bytes. It can't
    /// get more than that, so a crash makes us suspect the limit first.
    pub fn limited(mut self, bytes: u64, who: &str) -> Stopped {
        self.limit = Some((bytes, who.to_string()));
        self
    }

    /// What the user can do about it.
    pub fn help(&self) -> String {
        let crash = matches!(&self.how, How::Signal(s) if CRASHES.contains(&&**s));
        let full = matches!(&self.how, How::NotStarted(w) if no_room(w));
        let short = crash || full || self.how == How::NoMemory;
        if let Some((bytes, who)) = self.limit.as_ref().filter(|_| short) {
            return format!(
                "{who} lets the C compiler use {} MB of memory at most, and it may have \
                 needed more: try a header that includes less",
                bytes >> 20
            );
        }
        match &self.how {
            How::Signal(s) if s == "SIGKILL" => {
                "the system usually does this when memory is short: free some memory and build \
                 again; to split a very long function can help too"
            }
            How::Signal(s) if CRASHES.contains(&&**s) => {
                "a crash is usually a fault in the C compiler, though the C code that it was \
                 given may have set it off: try another version of it, or set CC to another one"
            }
            How::Signal(_) => {
                "zex did not send the signal: a person, another program or a limit of the \
                 system may have; build again"
            }
            How::NotStarted(w) if no_room(w) => {
                "the machine has too many processes or too little memory for another one: close \
                 some programs and build again"
            }
            How::NotStarted(_) => "see whether the C compiler is installed whole",
            How::NoMemory => {
                "free some memory and build again; to split a very long function can help too"
            }
        }
        .into()
    }
}

/// EAGAIN and ENOMEM.
fn no_room(why: &str) -> bool {
    ["Resource temporarily unavailable", "Cannot allocate memory"]
        .iter()
        .any(|s| why.contains(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn said(output: &str) -> Option<(Option<String>, How)> {
        super::said(output, "/usr/bin/cc")
    }

    fn signal(program: Option<&str>, name: &str) -> Option<(Option<String>, How)> {
        Some((program.map(String::from), How::Signal(name.into())))
    }

    #[test]
    fn what_a_driver_says_of_a_program_that_was_stopped() {
        let clang = |words: &str, tool: &str| {
            said(&format!(
                "clang: error: unable to execute command: {words}\n\
                 clang: error: {tool} command failed due to signal (use -v to see invocation)\n\
                 Apple clang version 17.0.0 (clang-1700.0.13.5)\nTarget: arm64-apple-darwin\n"
            ))
        };
        // Actual macOS output.
        for (words, name) in [
            ("Killed: 9", "SIGKILL"),
            ("Segmentation fault: 11", "SIGSEGV"),
            ("Abort trap: 6", "SIGABRT"),
            ("Illegal instruction: 4", "SIGILL"),
            ("Bus error: 10", "SIGBUS"),
            ("Terminated: 15", "SIGTERM"),
            ("Trace/BPT trap: 5", "SIGTRAP"),
            // The same on Linux.
            ("Killed", "SIGKILL"),
            ("Segmentation fault (core dumped)", "SIGSEGV"),
            ("Get\u{f6}tet", "a signal (`Get\u{f6}tet`)"),
        ] {
            assert_eq!(clang(words, "linker"), signal(Some("the linker"), name));
        }
        let front = signal(Some("the clang frontend"), "SIGKILL");
        assert_eq!(clang("Killed: 9", "clang frontend"), front);
        let own = "PLEASE submit a bug report\nclang-18: error: clang frontend command failed \
                   with exit code 139 (use -v to see invocation)\n";
        assert_eq!(said(own), signal(None, "SIGSEGV"));
        for (l, program, name) in [
            (
                "gcc: fatal error: Killed signal terminated program cc1\ncompilation terminated.",
                "`cc1`",
                "SIGKILL",
            ),
            (
                "x.c:1:1: warning: w\n    1 | int x\n      | ^\naarch64-linux-gnu-gcc-13: internal \
                 compiler error: Aborted signal terminated program cc1\nPlease submit a full bug \
                 report, with preprocessed source.\nSee <file:///usr/share/doc> for instructions.",
                "`cc1`",
                "SIGABRT",
            ),
            (
                "gcc: internal compiler error: Killed (program cc1)",
                "`cc1`",
                "SIGKILL",
            ),
            (
                "collect2: fatal error: ld terminated with signal 9 [Killed]\ncompilation terminated.",
                "`ld`",
                "SIGKILL",
            ),
            (
                "collect2: error: ld terminated with signal 11 [Segmentation fault], core dumped",
                "`ld`",
                "SIGSEGV",
            ),
        ] {
            assert_eq!(said(l), signal(Some(program), name), "{l}");
        }
    }

    #[test]
    fn what_a_driver_says_when_it_starts_nothing() {
        for (l, why) in [
            (
                "clang: error: unable to execute command: posix_spawn failed: Resource \
                 temporarily unavailable",
                "posix_spawn failed: Resource temporarily unavailable",
            ),
            (
                "gcc: fatal error: cannot execute 'cc1': vfork: Cannot allocate memory\n\
                 compilation terminated.",
                "cannot execute 'cc1': vfork: Cannot allocate memory",
            ),
        ] {
            assert_eq!(said(l), Some((None, How::NotStarted(why.into()))), "{l}");
        }
    }

    /// Output of gcc 13.3.0 for a list of 3,000,000 numbers, with 100 MB and 420 MB of
    /// address space (Ubuntu 24.04, ARM64). The second starts with an empty line.
    #[test]
    fn what_gcc_says_without_memory() {
        let own = "virtual memory exhausted: Cannot allocate memory\n";
        assert_eq!(said(own), Some((None, How::NoMemory)));
        let one = "\ncc1: out of memory allocating 6000 bytes after a total of 122253312 bytes\n";
        let of_cc1 = Some((Some("`cc1`".into()), How::NoMemory));
        assert_eq!(said(one), of_cc1);
        assert_eq!(said(&format!("x.c:1:1: warning: w\n{one}")), of_cc1);
    }

    #[test]
    fn errors_in_c_are_not_that() {
        for l in [
            "x.c:1:2: error: #error virtual memory exhausted: Cannot allocate memory",
            "x.c:1:2: error: a\nvirtual memory exhausted: Cannot allocate memory\n    2 | _S\n",
            "ld: library 'virtual memory exhausted: Cannot allocate memory' not found",
            "ld: library 'x\nvirtual memory exhausted: Cannot allocate memory\ny' not found\n\
             collect2: error: ld returned 1 exit status",
            "x.c:1:1: error: cc1: out of memory allocating 1 bytes after a total of 2 bytes",
            "a b: out of memory allocating 1 bytes after a total of 2 bytes",
            "cc1: out of memory allocating x bytes after a total of 2 bytes",
            "",
            "x.c:1:2: error: #error gcc: fatal error: Killed signal terminated program cc1",
            "x.c:1:2: error: a\nclang: error: unable to execute command: Killed: 9\n    2 | _S\n",
            "x.c:1:2: error: a\nclang: error: unable to execute command: Killed: 9\n1 error generated.",
            "clang: error: linker command failed with exit code 1 (use -v to see invocation)",
            "clang: error: clang frontend command failed with exit code 70 (use -v to see invocation)",
            "collect2: error: ld returned 1 exit status",
            "x.c:3:1: internal compiler error: in f, at g.cc:7",
            // User-chosen names: a library's, and a file's via `#line`.
            "ld: library 'x terminated with signal 9 y' not found",
            "ld: library 'collect2: ld terminated with signal 9 [Killed]' not found",
            "collect2: ld: library 'ld terminated with signal 9 [Killed]' not found",
            "ld terminated with signal 9 [Killed]",
            "ld: ld terminated with signal 9 [Killed]",
            "x: fatal error: Killed signal terminated program cc1",
            "ld: library 'x\ncollect2: fatal error: ld terminated with signal 9 [Killed]\ny' not \
             found\nclang: error: linker command failed with exit code 1 (use -v to see invocation)",
            "gcc: fatal error: cannot execute x:1:1: error: expected ';'",
            "gcc: fatal error: cannot execute 'x': y:1:1: error: expected ';'",
            "gcc: fatal error: cannot execute 'x': y:1: error: expected ';'",
            "gcc: fatal error: cannot execute 'x': y: In function 'f':\n\
             gcc: fatal error: cannot execute 'x': y:1:1: error: expected ';'",
            "gcc: fatal error: Killed signal terminated program cc1:1:1: error: expected ';'",
            "clang: error: unable to execute command: Killed: 9:1:1: error: expected ';'",
            "collect2: ld terminated with signal 9 [Killed]:1:1: error: expected ';'",
            "gcc: fatal error: cannot execute x",
            "gcc: fatal error: no input files\ncompilation terminated.",
        ] {
            assert_eq!(said(l), None, "{l}");
        }
    }

    #[test]
    fn the_names_of_a_driver() {
        for (who, cc, want) in [
            ("gcc", "cc", true),
            ("cc", "gcc", true),
            ("clang-18", "cc", true),
            ("aarch64-linux-gnu-gcc-13", "cc", true),
            ("x86_64-linux-musl-gcc", "cc", true),
            ("gcc-13.2.0", "cc", true),
            ("my cc.sh", "/a/my cc.sh", true),
            ("my cc.sh", "/a/b.sh", false),
            ("ld", "cc", false),
            ("collect2", "cc", false),
            ("cc1", "cc", false),
            ("x.c", "cc", false),
            ("a b-gcc", "cc", false),
            ("", "/a/", false),
        ] {
            assert_eq!(driver(who, cc), want, "{who} {cc}");
        }
    }

    /// Whoever ran the compiler with little memory gets the blame before the compiler
    /// does, but not for failures unrelated to memory.
    #[test]
    fn a_limit_of_memory() {
        let by = |how| Stopped {
            doing: String::new(),
            output: String::new(),
            cc: "cc".into(),
            program: None,
            how,
            limit: None,
        };
        let missing = "cannot execute 'cc1': execvp: No such file or directory";
        for (how, limited) in [
            (How::Signal("SIGABRT".into()), true),
            (How::Signal("SIGSEGV".into()), true),
            (How::NotStarted("x: Cannot allocate memory".into()), true),
            (How::NoMemory, true),
            (How::Signal("SIGTERM".into()), false),
            (How::NotStarted(missing.into()), false),
        ] {
            let s = by(how.clone());
            assert!(!s.help().contains(" MB "), "{how:?}");
            let help = s.limited(4 << 30, "`zex bindgen`").help();
            assert_eq!(help.contains("lets the C compiler use 4096 MB"), limited);
            assert!(!limited || !help.contains("another version"), "{help}");
        }
    }
}
