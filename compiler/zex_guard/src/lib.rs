//! Runs a child process under a time limit and a memory limit. macOS doesn't
//! enforce `ulimit -v`, so we poll the memory of exactly that child, by the
//! pid we got when it started, and kill that pid if it goes over. Nothing
//! else ever gets killed.
//!
//! The test suite runs every process this way (`tests/*.rs` include this
//! crate). So does `zex test` for the program it runs, if the suite asks for it
//! through `ZEX_CHILD_LIMITS`.
//!
//! Processes that a child starts itself (`cc` under `zex build`, the program under
//! `leaks`) aren't watched: only the pid we started is ours to kill.

#![allow(unsafe_code)]

pub mod mem;

use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::time::{Duration, Instant};

/// Limits for one child.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub secs: u64,
    pub mb: u64,
}

impl Limits {
    /// For programs the suite runs: 60 seconds and 2 GB.
    pub const RUN: Limits = Limits { secs: 60, mb: 2048 };
    /// For the compiler, which does a build and calls `cc`; busy machines are slow.
    pub const BUILD: Limits = Limits {
        secs: 600,
        mb: 2048,
    };

    /// Parses `secs,mb` from the environment variable `ZEX_CHILD_LIMITS`.
    pub fn from_env() -> Option<Limits> {
        let v = std::env::var("ZEX_CHILD_LIMITS").ok()?;
        let (s, m) = v.split_once(',')?;
        Some(Limits {
            secs: s.trim().parse().ok()?,
            mb: m.trim().parse().ok()?,
        })
    }

    /// Value for `zex test` to pass on, so that the program it runs gets them too.
    pub fn env_value(&self) -> String {
        format!("{},{}", self.secs, self.mb)
    }
}

/// Memory of process `pid` in bytes, the way the system charges it to the machine;
/// `None` if it can't be read because the process is gone.
#[cfg(target_os = "macos")]
pub fn memory_of(pid: u32) -> Option<u64> {
    extern "C" {
        // libproc: `int proc_pid_rusage(int pid, int flavor, rusage_info_t *buffer)`.
        fn proc_pid_rusage(pid: i32, flavor: i32, buffer: *mut u64) -> i32;
    }
    // `struct rusage_info_v0` is a 16-byte uuid followed by 64-bit counters. The word
    // at index 9 is `ri_phys_footprint`. Our buffer is larger than v0.
    let mut buf = [0u64; 32];
    // SAFETY: the call writes no more than a `rusage_info_v0` (flavor 0), which fits
    // in the buffer, and the buffer outlives the call.
    let r = unsafe { proc_pid_rusage(pid as i32, 0, buf.as_mut_ptr()) };
    (r == 0).then_some(buf[9])
}

#[cfg(target_os = "linux")]
pub fn memory_of(pid: u32) -> Option<u64> {
    extern "C" {
        fn sysconf(name: i32) -> i64;
    }
    const SC_PAGESIZE: i32 = 30;
    let s = std::fs::read_to_string(format!("/proc/{pid}/statm")).ok()?;
    let pages: u64 = s.split_whitespace().nth(1)?.parse().ok()?;
    // SAFETY: `sysconf` reads a system constant and touches none of our memory.
    let page = unsafe { sysconf(SC_PAGESIZE) };
    Some(pages * u64::try_from(page).unwrap_or(4096))
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn memory_of(_pid: u32) -> Option<u64> {
    None
}

/// The limit the child exceeded, if any, as a message.
fn over(limits: Limits, started: Instant, child: &Child, peak: &mut u64) -> Option<String> {
    if let Some(m) = memory_of(child.id()) {
        *peak = (*peak).max(m);
        if m > limits.mb * 1024 * 1024 {
            return Some(format!(
                "stopped: it used {} MB, over the ceiling of {} MB",
                m / (1024 * 1024),
                limits.mb
            ));
        }
    }
    if started.elapsed() > Duration::from_secs(limits.secs) {
        return Some(format!(
            "stopped: it ran longer than {} seconds",
            limits.secs
        ));
    }
    None
}

/// Waits for `child`. If it exceeds one of `limits`, kills it by pid and returns
/// the reason as an error. Also returns the peak memory we saw.
pub fn wait(child: &mut Child, limits: Limits) -> io::Result<(ExitStatus, u64)> {
    let started = Instant::now();
    let mut peak = 0;
    let mut pause = Duration::from_millis(2);
    loop {
        if let Some(s) = child.try_wait()? {
            return Ok((s, peak));
        }
        if let Some(why) = over(limits, started, child, &mut peak) {
            // This is our own child and nobody has waited for it yet, so the pid
            // still belongs to it.
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other(why));
        }
        std::thread::sleep(pause);
        pause = (pause * 2).min(Duration::from_millis(50));
    }
}

/// `Command::output` with `limits`; `input`, if any, goes to stdin.
pub fn output(cmd: &mut Command, input: Option<&[u8]>, limits: Limits) -> io::Result<Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    cmd.stdin(if input.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut child = cmd.spawn()?;
    let feed = child.stdin.take().map(|mut si| {
        let input = input.unwrap_or_default().to_vec();
        // Ignore errors: a program that doesn't read its input may have exited.
        std::thread::spawn(move || {
            let _ = si.write_all(&input);
        })
    });
    let drain = |r: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut v = Vec::new();
            if let Some(mut r) = r {
                let _ = r.read_to_end(&mut v);
            }
            v
        })
    };
    let out = drain(
        child
            .stdout
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    let err = drain(
        child
            .stderr
            .take()
            .map(|r| Box::new(r) as Box<dyn Read + Send>),
    );
    // A killed child may leave behind a process of its own that keeps the pipes open
    // (`cc` under `zex build`), so in that case don't wait for the readers.
    let (status, _) = wait(&mut child, limits)?;
    let stdout = out.join().unwrap_or_default();
    let stderr = err.join().unwrap_or_default();
    if let Some(f) = feed {
        let _ = f.join();
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

/// `Command::status` with `limits`; the output isn't redirected.
pub fn status(cmd: &mut Command, limits: Limits) -> io::Result<ExitStatus> {
    let mut child = cmd.spawn()?;
    wait(&mut child, limits).map(|(s, _)| s)
}

/// Limits for running `cmd`: build limits for the compiler and the tools the suite
/// calls, 60 seconds for a program we built.
pub fn limits_for(cmd: &Command) -> Limits {
    let prog = std::path::Path::new(cmd.get_program());
    let name = prog
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default();
    match name {
        "zex" | "cc" | "clang" | "gcc" | "sh" | "leaks" | "nm" | "otool" => Limits::BUILD,
        _ => Limits::RUN,
    }
}

/// The test suite's `output()` and `output_with()`, with limits.
pub trait Guarded {
    fn guarded(&mut self) -> io::Result<Output>;
    fn guarded_with(&mut self, input: &[u8]) -> io::Result<Output>;
}

impl Guarded for Command {
    fn guarded(&mut self) -> io::Result<Output> {
        let l = limits_for(self);
        pass_on(self);
        output(self, None, l)
    }

    fn guarded_with(&mut self, input: &[u8]) -> io::Result<Output> {
        let l = limits_for(self);
        pass_on(self);
        output(self, Some(input), l)
    }
}

/// `zex test` runs the program it built by itself, so give it limits to pass on.
fn pass_on(cmd: &mut Command) {
    let prog = std::path::Path::new(cmd.get_program());
    if prog.file_name().and_then(|n| n.to_str()) == Some("zex") {
        cmd.env("ZEX_CHILD_LIMITS", Limits::RUN.env_value());
    }
}
