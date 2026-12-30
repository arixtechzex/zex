//! Helpers to build a test program, run it and check what it did. Apart from `suite.rs`, since
//! `known.rs` counts this file as the test runner, and a new test isn't a new runner.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use zex_guard::Guarded;

use crate::{common, known};

pub fn root() -> PathBuf {
    common::gate_env();
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

pub fn zex() -> Command {
    common::gate_env();
    Command::new(env!("CARGO_BIN_EXE_zex"))
}

/// Passes `program` to `zex` as if started from the root of the repository. Panic messages
/// contain the path, so a relative one makes every checkout build the same program (`known.rs`).
pub fn from_root(zex: &mut Command, program: &Path) {
    let root = root();
    zex.arg(program.strip_prefix(&root).unwrap_or(program));
    zex.current_dir(root);
}

/// The path of the program that `zex build` reports.
pub fn built_as(out: &std::process::Output) -> PathBuf {
    root().join(String::from_utf8_lossy(&out.stdout).trim())
}

pub fn sorted_entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = match fs::read_dir(dir) {
        Ok(rd) => rd.filter_map(|e| e.ok().map(|e| e.path())).collect(),
        Err(_) => Vec::new(),
    };
    v.sort();
    v
}

pub fn read(p: &Path) -> Option<String> {
    fs::read_to_string(p).ok()
}

/// The arguments and stdin for a `tests/run` file.
pub fn program_input(p: &Path) -> (Vec<String>, Vec<u8>) {
    let args = read(&p.with_extension("args")).unwrap_or_default();
    (
        args.lines()
            .filter(|l| !l.is_empty())
            .map(String::from)
            .collect(),
        fs::read(p.with_extension("in")).unwrap_or_default(),
    )
}

pub fn output_with(cmd: &mut Command, input: &[u8]) -> Result<std::process::Output, String> {
    first_run(Path::new(cmd.get_program()));
    let out = cmd.guarded_with(input).map_err(|e| e.to_string())?;
    match not_started(&out) {
        Some(why) => Err(why),
        None => Ok(out),
    }
}

/// Explains a process that was killed by signal 9 without printing anything. macOS scans a new
/// program when it first starts and occasionally refuses one, if several processes start the
/// same file at once or the file is being replaced at that moment.
#[cfg(unix)]
pub fn not_started(out: &std::process::Output) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    let silent = out.stdout.is_empty() && out.stderr.is_empty();
    (silent && out.status.signal() == Some(9)).then(|| {
        "killed by signal 9 when it started, or before it said anything. On macOS, look for \
         `Security policy would not allow process` in the log of the system (`log show --last 10m`)"
            .into()
    })
}

#[cfg(not(unix))]
pub fn not_started(_: &std::process::Output) -> Option<String> {
    None
}

/// Adds a line to `ZEX_TEST_FIRST_LOG` when this process starts the program `exe` for the first
/// time. macOS scans each new program before its first run, one at a time, which is most of the
/// time `suite` takes, so `tools/run-tests.py` reports how many there were.
#[cfg(unix)]
fn first_run(exe: &Path) {
    use std::io::Write;
    use std::os::unix::fs::MetadataExt;
    static SEEN: Mutex<BTreeSet<(u64, u64, i64, i64)>> = Mutex::new(BTreeSet::new());
    let Some(log) = std::env::var_os("ZEX_TEST_FIRST_LOG") else {
        return;
    };
    let Ok(m) = fs::metadata(exe) else { return };
    let file = (m.dev(), m.ino(), m.mtime(), m.mtime_nsec());
    if exe != Path::new(env!("CARGO_BIN_EXE_zex")) && SEEN.lock().unwrap().insert(file) {
        let f = fs::OpenOptions::new().create(true).append(true).open(log);
        let line = format!("{}\n", exe.display());
        f.and_then(|mut f| f.write_all(line.as_bytes())).unwrap();
    }
}

#[cfg(not(unix))]
fn first_run(_: &Path) {}

/// What a program did, minus one intended difference: a native program that overflows its stack
/// doesn't know its position in the source.
pub fn outcome(out: &std::process::Output) -> (String, String, Option<i32>) {
    let mut err = String::from_utf8_lossy(&out.stderr).into_owned();
    let so = "panic: stack overflow\n";
    if let Some(i) = err.find(so) {
        err.truncate(i + so.len());
    }
    (
        String::from_utf8_lossy(&out.stdout).into_owned(),
        err,
        out.status.code(),
    )
}

/// One way to build a program natively: a name, flags for `zex build`, and
/// flags for the C compiler.
pub type Build = (&'static str, &'static [&'static str], &'static str);

pub const BUILDS: &[Build] = &[
    ("debug", &[], ""),
    ("release", &["--release"], ""),
    ("O2", &["--release"], "-O2"),
];

/// Whether to build `program` this way. `-O2` is used only for the programs that
/// look for wrong aliasing assumptions in the C compiler, or for all with
/// `ZEX_TEST_O2=1`. Release builds use `-O3`.
pub fn wanted_build(build: &str, program: &Path) -> bool {
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    build != "O2" || name.starts_with("alias_") || std::env::var_os("ZEX_TEST_O2").is_some()
}

/// In the generated C, non-overlap may be promised to the C compiler only in the
/// parameter lists of named functions.
pub fn check_restrict(dir: &Path) -> Result<(), String> {
    for p in sorted_entries(dir) {
        let name = p.file_name().unwrap_or_default().to_string_lossy();
        if !name.ends_with(".c") || name == "zex_rt.c" {
            continue;
        }
        for l in read(&p).unwrap_or_default().lines() {
            let mut l = l;
            for w in ["FRESH", "PURE", "SMALL", "HINT", "APART", "COLD"] {
                let w = format!("ZX_{w} ");
                l = l.trim_start_matches(w.as_str());
            }
            // The body may start on the same line.
            let (l, body) = match l.split_once(" {") {
                Some((a, b)) if l.starts_with("ZX_FN ") => (a, b),
                _ => (l, ""),
            };
            let words = |w: &str| {
                l.split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
                    .any(|x| x == w)
            };
            let says = words("ZX_MUT") || words("ZX_REF");
            // A function specialized for a closure argument has the closure's
            // name appended to its own.
            let head = l.split('(').next().unwrap_or("");
            let head = head.split("_with_").next().unwrap_or("");
            let named = l.starts_with("ZX_FN ")
                && (l.ends_with(')') || l.ends_with(");"))
                && !body.contains("ZX_MUT(")
                && !body.contains("ZX_REF(")
                && !head.contains("_closure_")
                && !head.contains("_body_");
            if words("restrict") || (says && !named) {
                return Err(format!(
                    "{}: `restrict` where it may not be: {l}",
                    p.display()
                ));
            }
        }
    }
    Ok(())
}

/// Builds and runs a program from `tests/run` in every mode and compares it with the
/// interpreter. `Ok(false)` means there was nothing to build.
pub fn native_program(p: &Path, dir: &Path) -> Result<bool, String> {
    let (args, input) = program_input(p);
    let mut cmd = zex();
    from_root(cmd.args(["run", "--interp"]), p);
    if !args.is_empty() {
        cmd.arg("--").args(&args);
    }
    let interp = output_with(&mut cmd, &input)?;
    if interp.status.code() == Some(2) {
        return Ok(false);
    }
    let want = outcome(&interp);
    let user = std::env::var("ZEX_CFLAGS").unwrap_or_default();
    for (name, flags, cflags) in BUILDS {
        if !wanted_build(name, p) {
            continue;
        }
        let cflags = format!("-Wall -Wextra -Werror {cflags} {user}");
        let code = format!("{:?}", want.2);
        let compared = [want.0.as_bytes(), want.1.as_bytes(), code.as_bytes()];
        let given = [args.join("\n").into_bytes(), input.clone()];
        let all: Vec<&[u8]> = compared
            .into_iter()
            .chain(given.iter().map(|g| &**g))
            .collect();
        let new = match known::look(p, name, flags, &cflags, &all) {
            known::Seen::Same => continue,
            known::Seen::New(n) => Some(n),
            known::Seen::Not => None,
        };
        let dir = &dir.join(name);
        let mut build = zex();
        from_root(build.arg("build").args(*flags), p);
        build.env("ZEX_TARGET_DIR", dir).env("ZEX_CFLAGS", cflags);
        let built = build.guarded().map_err(|e| e.to_string())?;
        let warnings = String::from_utf8_lossy(&built.stderr).into_owned();
        if !built.status.success() {
            // Start at the error, since warnings about the program may precede it.
            let at = warnings.find("error: ").unwrap_or(0);
            let lines: Vec<&str> = warnings[at..].lines().take(8).collect();
            return Err(format!("{name}: {}", lines.join("\n")));
        }
        let exe = built_as(&built);
        check_restrict(&gen_dir(&exe))?;
        let out = output_with(Command::new(&exe).args(&args), &input)?;
        let mut got = outcome(&out);
        // `zex run --interp` prints compiler warnings to the same stderr.
        got.1.insert_str(0, &warnings);
        if got != want {
            return Err(format!(
                "{name}: the native program differs from the interpreter\n--- interpreter (exit {:?})\n{}{}--- native (exit {:?})\n{}{}",
                want.2, want.0, want.1, got.2, got.0, got.1
            ));
        }
        if *name == "debug" && std::env::var_os("ZEX_TEST_MEMORY").is_some() {
            check_memory(&exe, &args, &input, &want)?;
        }
        if let Some(n) = new {
            n.passed();
        }
    }
    Ok(true)
}

/// The directory with the C for an executable: in `gen.c`, named after the program plus a suffix
/// that tells programs of the same name apart.
pub fn gen_dir(exe: &Path) -> PathBuf {
    let name = format!("{}.", exe.file_name().unwrap().to_str().unwrap());
    let of = |p: &PathBuf| {
        let n = p.file_name().unwrap().to_string_lossy();
        p.is_dir() && n.strip_prefix(&name).is_some_and(|n| n.len() == 16)
    };
    let mut all = sorted_entries(&exe.with_file_name("gen.c"));
    all.retain(of);
    assert_eq!(all.len(), 1, "{}: {all:?}", exe.display());
    all.remove(0)
}

pub fn native_only(p: &Path, dir: &Path) -> Result<(), String> {
    native_only_in(p, dir, BUILDS)
}

/// The builds for the programs in `tests/attack`. With
/// `ZEX_TEST_BUILDS=debug` only the first one is made, for a quick check: the
/// C compiler spends most of its time on the others.
pub fn attack_builds() -> &'static [Build] {
    if crate::common::full() {
        return BUILDS;
    }
    match std::env::var("ZEX_TEST_BUILDS").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("") => BUILDS,
        Ok("debug") => &BUILDS[..1],
        v => panic!("ZEX_TEST_BUILDS is {v:?}, not `debug`"),
    }
}

/// [`native_only`] restricted to some of [`BUILDS`].
pub fn native_only_in(p: &Path, dir: &Path, builds: &[Build]) -> Result<(), String> {
    // Files that go with the program: `x.out` next to `x.zex`, `expected.out` in a package.
    let side = |ext: &str| match p.is_dir() {
        true => p.join(format!("expected.{ext}")),
        false => p.with_extension(ext),
    };
    // The message from `zex build` for a program that only the native build rejects.
    if let Some(want) = read(&side("refused")) {
        let out = zex()
            .arg("build")
            .arg(p)
            .env("ZEX_TARGET_DIR", dir)
            .guarded()
            .map_err(|e| e.to_string())?;
        let err = String::from_utf8_lossy(&out.stderr);
        // Rejecting the program must not look like an internal compiler error.
        let said = err.contains(want.trim()) && !err.contains("internal:");
        return match out.status.code() == Some(2) && said {
            true => Ok(()),
            false => Err(format!("exit {:?}\n{err}", out.status.code())),
        };
    }
    let expected = read(&side("out")).ok_or("missing .out file")?;
    let code: i32 = read(&side("exit"))
        .map(|s| s.trim().parse().unwrap_or(0))
        .unwrap_or(0);
    let err_sub = read(&side("err"));
    let only = read(&side("only"));
    let input = fs::read(side("in")).unwrap_or_default();
    // If `.only` named a build that isn't made here, the program would go untested.
    let mut made = 0;
    let user = std::env::var("ZEX_CFLAGS").unwrap_or_default();
    for (name, flags, cflags) in builds {
        if !wanted_build(name, p) || only.as_ref().is_some_and(|o| o.trim() != *name) {
            continue;
        }
        made += 1;
        let file = p.file_stem().unwrap_or_default();
        let runs = task_runs(&file.to_string_lossy());
        let cflags = format!("-Wall -Wextra -Werror {cflags} {user}");
        let how = format!("{code} {err_sub:?} {runs:?}");
        let all = [expected.as_bytes(), how.as_bytes(), &input];
        let new = match known::look(p, name, flags, &cflags, &all) {
            known::Seen::Same => continue,
            known::Seen::New(n) => Some(n),
            known::Seen::Not => None,
        };
        let dir = dir.join(name);
        let mut build = zex();
        from_root(build.arg("build").args(*flags), p);
        build.env("ZEX_TARGET_DIR", &dir).env("ZEX_CFLAGS", cflags);
        let built = build.guarded().map_err(|e| e.to_string())?;
        if !built.status.success() {
            let err = String::from_utf8_lossy(&built.stderr);
            return Err(format!("{name}: {err}"));
        }
        let exe = built_as(&built);
        // A failing run doesn't stop the rest, since a long test session would lose their results.
        // Its output is saved next to the program, and we give up after the 20th failure.
        let mut failed: Vec<String> = Vec::new();
        // Counts the rounds a test repeated because the machine stalled (28_lend_wake prints
        // "machine stalled: ..." on stderr) and the rounds with a late step ("late: ..."; in
        // 28_lend, a phase it repeated because its watching thread was held up too). Both are
        // compared with the number of runs that used as many workers.
        let mut rounds: BTreeMap<&str, Rounds> = BTreeMap::new();
        for (workers, seed) in runs {
            let mut cmd = Command::new(&exe);
            cmd.env("ZEX_WORKERS", workers)
                .env("ZEX_RT_CHAOS", seed.to_string());
            let out = output_with(&mut cmd, &input)?;
            rounds.entry(workers).or_default().add(&out.stderr);
            if let Err(e) = check_output(&out, &expected, code, err_sub.as_deref()) {
                // The time of day, to match a rare failure with what the machine was doing.
                let s = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs())
                    % 86400;
                let at = format!("{:02}:{:02}:{:02} UTC", s / 3600, s / 60 % 60, s % 60);
                let kept = dir.join(format!(
                    "failed-{}-{workers}-{seed}",
                    file.to_string_lossy()
                ));
                let _ = fs::write(kept.with_extension("out"), &out.stdout);
                let _ = fs::write(kept.with_extension("err"), &out.stderr);
                failed.push(format!(
                    "{name}, {workers} workers, seed {seed}, at {at}: {e} (kept in {})",
                    kept.display()
                ));
                if failed.len() == 20 {
                    break;
                }
            }
        }
        for (workers, r) in &rounds {
            r.tell(&format!("{} {name} w{workers}", file.to_string_lossy()));
            if late_gates() && r.late > r.late_allowed() {
                failed.push(format!(
                    "{name}, {workers} workers: {} late steps in {} runs, at most {} may be",
                    r.late,
                    r.runs,
                    r.late_allowed()
                ));
            }
        }
        if !failed.is_empty() {
            return Err(failed.join("\n"));
        }
        let out = output_with(&mut Command::new(&exe), &input)?;
        check_output(&out, &expected, code, err_sub.as_deref())
            .map_err(|e| format!("{name}: {e}"))?;
        let checked = !NOT_WITH_TOOLS.iter().any(|n| *n == file);
        if *name == "debug" && checked && std::env::var_os("ZEX_TEST_MEMORY").is_some() {
            check_memory(&exe, &[], &input, &outcome(&out))?;
        }
        if let Some(n) = new {
            n.passed();
        }
    }
    if made == 0 {
        let only = only.as_deref().unwrap_or_default().trim();
        return Err(format!(
            "no build is made: `.only` names `{only}`; the builds are debug, release and O2"
        ));
    }
    Ok(())
}

/// Timing problems that a program reported on stderr, over all runs with one number of workers.
#[derive(Default)]
pub struct Rounds {
    runs: usize,
    /// Rounds repeated because the machine stalled.
    stalls: usize,
    /// Rounds with a late step that no machine stall explains (28_lend_wake), or that were
    /// repeated because the watching thread was held up as well (28_lend).
    late: usize,
}

impl Rounds {
    fn add(&mut self, stderr: &[u8]) {
        let err = String::from_utf8_lossy(stderr);
        let of = |start: &str| err.lines().filter(|l| l.starts_with(start)).count();
        self.runs += 1;
        self.stalls += of("machine stalled: ");
        self.late += of("late: ");
    }

    /// One late round, or one per 10,000 runs. With `late_gates`, more than that fails.
    fn late_allowed(&self) -> usize {
        (self.runs / 10_000).max(1)
    }

    /// If there is anything to report, prints a line and appends it to the file named by
    /// `ZEX_TEST_STALLS`, for the test report.
    fn tell(&self, what: &str) {
        let Rounds { runs, stalls, late } = self;
        if stalls + late == 0 {
            return;
        }
        let line = format!("{what} runs {runs} stalls {stalls} late {late}");
        eprintln!("{line}");
        if let Some(path) = std::env::var_os("ZEX_TEST_STALLS") {
            use std::io::Write;
            if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(path) {
                let _ = writeln!(f, "{line}");
            }
        }
    }
}

/// With `ZEX_TEST_LATE_GATES=1`, too many rounds with a late step fail the test. Set it only
/// when nothing else runs on the machine: their number depends on how busy it is, so normally
/// they are just counted and reported. A step of 90 ms always fails.
pub fn late_gates() -> bool {
    std::env::var_os("ZEX_TEST_LATE_GATES").is_some_and(|v| v == "1")
}

#[test]
fn late_rounds_are_counted() {
    let mut r = Rounds::default();
    r.add(b"after sleeping: longest step 7 ms\nmachine stalled: canary 40 ms, step 61 ms\n");
    r.add(b"after sleeping: longest step 61 ms\nlate: step 61 ms\n");
    assert_eq!((r.runs, r.stalls, r.late), (2, 1, 1));
    assert_eq!(r.late_allowed(), 1);
    r.runs = 20_000;
    assert_eq!(r.late_allowed(), 2);
    // The output of 28_lend for one phase that it repeated.
    let mut r = Rounds::default();
    r.add(
        b"main: a step of 505 ms, the watching thread did not look for 506 ms\n\
          late: step 505 ms\n",
    );
    assert_eq!((r.stalls, r.late), (0, 1));
}

/// Extra runs for programs about concurrency (names starting with 28 to 32, or ending in
/// `_tasks`): one, two and eight workers. `ZEX_TEST_CHAOS=200` adds 200 task orders for each.
pub fn task_runs(file: &str) -> Vec<(&'static str, u32)> {
    let part = file.split('_').next().and_then(|n| n.parse::<u32>().ok());
    if !part.is_some_and(|n| (28..=32).contains(&n)) && !file.ends_with("_tasks") {
        return Vec::new();
    }
    let seeds = std::env::var("ZEX_TEST_CHAOS").ok();
    let mut seeds: u32 = seeds.and_then(|n| n.parse().ok()).unwrap_or(0);
    // These are slow. macOS takes 5 seconds to notice that a client is gone, once per
    // process. 28_pack_many waits 2.5 seconds for the rounds that put stacks away,
    // 28_main_leaves for four programs that end 200 ms late, and 37_5_net_connect_next_tasks
    // for addresses that never answer.
    if [
        "37_5_bad_clients_tasks",
        "30_2_every_wait",
        "28_pack_many",
        "28_main_leaves",
        "37_5_net_connect_next_tasks",
    ]
    .contains(&file)
    {
        seeds = seeds.min(20);
    }
    let of = |w| (0..=seeds).map(move |s| (w, s));
    ["1", "2", "8"].into_iter().flat_map(of).collect()
}

/// Programs that can't do their job under `libgmalloc`: it stops a program that requests too
/// much memory, and it writes to stderr, which one of these has closed.
pub const NOT_WITH_TOOLS: &[&str] = &["21_1_odd_requests", "37_5_sigpipe"];

/// `ZEX_TEST_MEMORY=1 cargo test native_tests` (macOS) runs each program with every
/// memory block placed between inaccessible pages, then once more to look for
/// blocks that were never freed.
pub fn check_memory(
    exe: &Path,
    args: &[String],
    input: &[u8],
    want: &(String, String, Option<i32>),
) -> Result<(), String> {
    // Stack overflow detection doesn't work under these tools.
    if want.1.contains("stack overflow") {
        return Ok(());
    }
    let mut guarded = Command::new(exe);
    guarded
        .args(args)
        .env("DYLD_INSERT_LIBRARIES", "/usr/lib/libgmalloc.dylib");
    let out = output_with(&mut guarded, input)?;
    if out.status.code() != want.2 || out.stdout != want.0.as_bytes() {
        return Err(format!("with guarded memory: {:?}", out.status));
    }
    // `leaks` pauses a process that is about to exit. If that is a `fork` child that failed to
    // start its program, nobody resumes it.
    if exe.to_string_lossy().ends_with("_proc") {
        return Ok(());
    }
    let mut leaks = Command::new("leaks");
    leaks.args(["--atExit", "--"]).arg(exe).args(args);
    let out = output_with(&mut leaks, input)?;
    let text = String::from_utf8_lossy(&out.stdout);
    if !text.contains(": 0 leaks for 0 total") {
        let at = text.find("leaks Report").unwrap_or(0);
        let lines: Vec<&str> = text[at..].lines().take(20).collect();
        return Err(format!("memory is not freed\n{}", lines.join("\n")));
    }
    Ok(())
}

/// Replaces test durations such as `(12ms)` with `(3ms)`, so that timing doesn't matter.
pub fn normalize(s: &str) -> String {
    let mut out = String::new();
    for line in s.split_inclusive('\n') {
        if line.starts_with("ok    ") {
            if let Some(i) = line.rfind(" (") {
                let tail = &line[i..];
                if tail.trim_end().ends_with("ms)") {
                    out.push_str(&line[..i]);
                    out.push_str(" (3ms)");
                    if line.ends_with('\n') {
                        out.push('\n');
                    }
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    out
}

pub fn check_output(
    out: &std::process::Output,
    expected: &str,
    code: i32,
    err_sub: Option<&str>,
) -> Result<(), String> {
    let stdout = normalize(&String::from_utf8_lossy(&out.stdout));
    let stderr = String::from_utf8_lossy(&out.stderr);
    let got = out.status.code().unwrap_or(-1);
    let mut problems = Vec::new();
    if stdout != normalize(expected) {
        problems.push(format!(
            "stdout differs\n--- expected\n{expected}--- got\n{stdout}"
        ));
    }
    if got != code {
        problems.push(format!("exit code {got}, expected {code}"));
    }
    if let Some(e) = err_sub {
        // Each line of the `.err` file must appear in stderr.
        for line in e.lines().filter(|l| !l.is_empty()) {
            if !stderr.contains(line) {
                problems.push(format!("stderr does not contain\n{line}"));
            }
        }
    }
    if stderr.matches("panic: deadlock: ").count() > 1 {
        problems.push("the deadlock is told more than once".into());
    }
    if problems.is_empty() {
        return Ok(());
    }
    // EADDRNOTAVAIL as macOS and Linux word it, and EADDRINUSE.
    let of_ports = ["assign requested address", "ddress already in use"];
    if of_ports
        .iter()
        .any(|m| stdout.contains(m) || stderr.contains(m))
    {
        problems.push(sockets_now());
    }
    Err(format!("{}\n--- stderr\n{stderr}", problems.join("\n")))
}

/// How many TCP sockets the machine has right now. If a test got no port or address, another
/// program may have used them all up: macOS has 16,384 client ports, and each stays taken for 30
/// seconds after its connection ends (`TIME_WAIT`).
pub fn sockets_now() -> String {
    let (all, ended) = if cfg!(target_os = "linux") {
        let files = ["/proc/net/tcp", "/proc/net/tcp6"].map(fs::read_to_string);
        let lines = files.iter().flatten().flat_map(|t| t.lines().skip(1));
        lines.fold((0, 0), |(n, e), l| {
            let ended = l.split_whitespace().nth(3) == Some("06");
            (n + 1, e + i32::from(ended))
        })
    } else {
        let mut netstat = Command::new("netstat");
        let Ok(out) = netstat.args(["-an", "-p", "tcp"]).guarded() else {
            return "the sockets of the machine are not known: no `netstat`".into();
        };
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        let lines = text.lines().filter(|l| l.starts_with("tcp"));
        lines.fold((0, 0), |(n, e), l| {
            (n + 1, e + i32::from(l.contains("TIME_WAIT")))
        })
    };
    format!("the machine has {all} sockets of TCP just now, {ended} of them in TIME_WAIT")
}
