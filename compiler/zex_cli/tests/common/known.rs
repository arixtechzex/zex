//! Skips test programs known to pass. Off unless `ZEX_TEST_KNOWN` names a folder and
//! `ZEX_TEST_KNOWN_PLAN` a plan in it from `cc-store plan` (`tools/run-tests.py --known-runs`).
//!
//! Most changes leave most test programs exactly as they were: same C, same flags, same C compiler.
//! Such a program behaves as it did before. So `zex` first builds it with `plan/<hash>/cc` as the C
//! compiler, which compiles nothing and records everything the program would be made of
//! (`compiler/zex_ccstore/src/plan.rs`). If a program with the same record and the same expected
//! results has passed before, it counts as passed and is reported as `same as <commit>`.
//!
//! This is sound only while all of the following hold. `known_runs.rs` tests each of them.
//!
//! 1. The key covers everything the result depends on: every C file and header that `zex`
//!    writes, which includes all of `runtime/` that goes into the program; the flags of each
//!    compile and of the link; the environment; the C compiler, linker and SDK; the output of
//!    `zex`; the expected output, exit code and stderr, or what `--interp` did; the arguments
//!    and stdin; how often it runs and with how many workers; the system and its limits; and the
//!    source of the test runner ([`RUNNER`]). `zex` is covered by its output, plus the source of
//!    the parts that start the C compiler and process its results ([`MAKERS`]), since with
//!    `plan/cc` those don't do everything they do in a real build.
//! 2. Only deterministic programs qualify ([`settled`]): every runtime function used must be
//!    listed in [`SAME_EACH_TIME`], and there may be no `unsafe` and no C code. It is an
//!    allow list, so new functions are excluded by default. This rules out tasks, threads,
//!    time, random numbers, files, sockets, other programs and environment variables, and
//!    also hash tables, whose key is random. The key covers every byte of the C and the names
//!    of its files. Those depend on the program's location only through the path passed to
//!    `zex`: in panic messages, in `#line`, and in the hash in file names. `zex` is therefore
//!    started at the root of the checkout with a relative path, so a panic says
//!    `tests/run/a.zex:3:5` in every checkout and the C is the same. An absolute path would
//!    give different C and a different key.
//! 3. A program is recorded only after it has passed every run of its test.
//! 4. The folder is outside the checkout. Each key is one file, written completely or not at all.
//! 5. None of this happens without the variable, or with `ZEX_TEST_FULL=1`: no key is computed
//!    and no record read or written. If `ZEX_TEST_MEMO=write` is set as well, every program
//!    runs, known or not, and passes are recorded for later runs.
//!
//! What it can't detect is a program with the same key that now behaves differently. That would
//! take a fault in the C compiler or the machine, or a hole in the memory safety of the
//! language. Regular full runs, and one before each release, look for that.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

use zex_guard::Guarded;
use zex_pkg::sha256::{to_hex, Sha256};

use crate::programs::{built_as, check_restrict, from_root, gen_dir, root, sorted_entries, zex};

/// The source of the runner is part of the key, since another version may check more.
const RUNNER: &[&str] = &[
    include_str!("known.rs"),
    include_str!("programs.rs"),
    include_str!("mod.rs"),
    include_str!("../../../zex_guard/src/lib.rs"),
    include_str!("../../../zex_guard/src/mem.rs"),
];

/// The parts of `zex` whose work a `plan/cc` build doesn't show. When `CC` names the compiler,
/// no `-arch` is passed, and nothing is done to a program that is only a text file.
const MAKERS: &[&str] = &["zex_build", "zex_ccstore", "zex_cli"];

/// One hash over every file of [`MAKERS`] in the checkout `root`, names included.
pub fn makers(root: &Path) -> String {
    let mut left: Vec<PathBuf> = MAKERS
        .iter()
        .map(|c| root.join("compiler").join(c).join("src"))
        .collect();
    assert!(
        left.iter().all(|p| p.is_dir()),
        "no source of zex: {left:?}"
    );
    let mut h = Sha256::default();
    while let Some(p) = left.pop() {
        if p.is_dir() {
            left.extend(sorted_entries(&p));
            continue;
        }
        let name = p.strip_prefix(root).unwrap_or(&p).to_string_lossy();
        let text = fs::read(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        for b in [name.as_bytes(), &text] {
            h.update(&(b.len() as u64).to_le_bytes());
            h.update(b);
        }
    }
    to_hex(&h.finish())
}

/// What a deterministic program may use from the runtime: functions that work only
/// on their arguments, print, or stop the program. `known_runs.rs` checks what
/// they call in `runtime/zex_rt.c`.
pub const SAME_EACH_TIME: &[&str] = &[
    // Types, and definitions that the header gets from the language itself.
    "zx_code",
    "zx_dyn",
    "zx_fn",
    "zx_nothing",
    "zx_str",
    "zx_void",
    "zx_vt",
    // Program start and exit.
    "zx_main",
    "zx_run",
    "zx_unreachable",
    "zx_catch",
    "zx_caught",
    "zx_caught_free",
    "zx_panic",
    "zx_panic_at",
    "zx_panic_cell",
    "zx_panic_index",
    "zx_panic_index_u64",
    "zx_panic_overflow",
    "zx_panic_overlap",
    "zx_panic_slice",
    // Values and their memory.
    "zx_copy_one",
    "zx_mem_copy",
    "zx_mem_set",
    "zx_overlap",
    "zx_same",
    "zx_dyn_drop",
    "zx_dyn_move",
    "zx_fn_drop",
    "zx_fn_move",
    "zx_give_back",
    "zx_last_back",
    "zx_count_add",
    "zx_count_change",
    "zx_count_gain",
    "zx_count_lose",
    "zx_count_read",
    "zx_cell_begin_edit",
    "zx_cell_begin_read",
    "zx_cell_check_edit",
    "zx_cell_check_read",
    "zx_str_drop",
    "zx_str_eq",
    "zx_str_retain",
    "zx_text_copy",
    "zx_text_end",
    // Numbers.
    "zx_count",
    "zx_len",
    "zx_range_len",
    "zx_pow_impl",
    "zx_is_char",
    "zx_f64_to_int",
    "zx_float_fixed",
    "zx_float_text",
    "zx_parse_float",
    "zx_parse_float32",
    // Output, and the arguments, which are part of the key.
    "zx_print",
    "zx_eprint",
    "zx_arg",
    "zx_arg_count",
];

/// The C functions that `lib/alloc` and `lib/core` call. A program that calls others has `extern`.
const OF_C: &[&str] = &[
    "aligned_alloc",
    "free",
    "malloc",
    "memchr",
    "memcmp",
    "realloc",
    "strlen",
];

/// The operations from `ZX_INT_OPS`, `ZX_WIDE_*` and `ZX_SAT_*` in `runtime/zex_rt.h`. Each
/// is followed by one of [`INTS`].
const OF_INTS: &[&str] = &[
    "abs", "div", "max", "min", "pow", "rem", "satadd", "satmul", "satsub", "shl", "shr", "wide",
];
const INTS: &[&str] = &["i8", "i16", "i32", "i64", "u8", "u16", "u32", "u64"];

/// Whether a deterministic program may contain the word `w`. Names defined by the generated C
/// itself start with `zx_f_`, or are `zx_retain_` plus a hash.
fn same_each_time(w: &str) -> bool {
    let Some(rest) = w.strip_prefix("zx_") else {
        return true;
    };
    let hash = |h: &str| h.len() == 16 && h.bytes().all(|b| b.is_ascii_hexdigit());
    SAME_EACH_TIME.contains(&w)
        || rest.starts_with("f_")
        || rest.strip_prefix("retain_").is_some_and(hash)
        || rest
            .split_once('_')
            .is_some_and(|(op, of)| OF_INTS.contains(&op) && INTS.contains(&of))
}

pub struct Known {
    dir: PathBuf,
    /// The folder with the C compiler that compiles nothing.
    plan: PathBuf,
    /// The C compiler, linker and SDK, as `plan` reported them at the start.
    tools: String,
    commit: String,
    /// The part shared by all keys.
    base: Vec<Vec<u8>>,
}

/// What we know about a program before building it.
pub enum Seen {
    /// It has passed before.
    Same,
    /// It hasn't. Call [`New::passed`] once it does.
    New(New),
    /// It doesn't qualify.
    Not,
}

pub struct New {
    of: &'static Known,
    key: String,
    what: String,
}

fn known() -> Option<&'static Known> {
    static KNOWN: OnceLock<Option<Known>> = OnceLock::new();
    KNOWN.get_or_init(Known::open).as_ref()
}

fn says(program: &str, args: &[&str]) -> Vec<u8> {
    let out = Command::new(program).args(args).output();
    out.unwrap_or_else(|e| panic!("{program}: {e}")).stdout
}

impl Known {
    fn open() -> Option<Known> {
        let dir = std::env::var_os("ZEX_TEST_KNOWN").filter(|d| !d.is_empty())?;
        // Check this first, because it fails if it is set outside a full run.
        let write = crate::common::memo_write();
        if crate::common::full() && !write {
            return None;
        }
        let dir = PathBuf::from(dir);
        assert!(dir.is_absolute(), "ZEX_TEST_KNOWN is not a whole path");
        let made = PathBuf::from(std::env::var_os("ZEX_TEST_KNOWN_PLAN").unwrap_or_default());
        assert!(
            made.is_absolute() && made.starts_with(&dir),
            "ZEX_TEST_KNOWN_PLAN is not in ZEX_TEST_KNOWN"
        );
        let plan = fs::read_to_string(made.join("plan"))
            .unwrap_or_else(|e| panic!("ZEX_TEST_KNOWN_PLAN: {}: {e}", made.display()));
        let tools = plan.lines().nth(3).unwrap_or_default().to_owned();
        // Real builds use the C compiler that `zex` finds, or `CC`. It must be the one the plan
        // was made for, or `cc-store/bin/cc`, which has the same description next to it.
        if let Some(cc) = std::env::var_os("CC").filter(|c| !c.is_empty()) {
            let real = plan.lines().next().unwrap_or_default();
            let store = fs::read_to_string(Path::new(&cc).with_file_name("config"));
            let same = fs::canonicalize(&cc).is_ok_and(|c| c == Path::new(real));
            assert!(
                same || store.is_ok_and(|t| t == plan),
                "ZEX_TEST_KNOWN is for {real}, and CC is {cc:?}"
            );
        }
        let mut base: Vec<Vec<u8>> = RUNNER.iter().map(|t| t.as_bytes().to_vec()).collect();
        base.push(makers(&root()).into_bytes());
        base.push(says("/usr/bin/uname", &["-srm"]));
        base.push(says("/bin/sh", &["-c", "ulimit -a"]));
        // Variables that change what is built or how it runs.
        let own = [
            "ZEX_HOME",
            "ZEX_TARGET_DIR",
            "ZEX_TEST_FILTER",
            "ZEX_TEST_JOBS",
            "ZEX_TEST_SHARD",
            "ZEX_TEST_SHARD_LOG",
            "ZEX_TEST_FIRST_LOG",
            "ZEX_TEST_BUILDS",
            "ZEX_TEST_FULL",
            "ZEX_TEST_MEMO",
            "ZEX_TEST_NOTES",
            "ZEX_GATE",
        ];
        let mut env: Vec<_> = std::env::vars_os()
            .filter(|(k, _)| {
                let k = k.to_string_lossy();
                let start = ["ZEX_", "LC_", "DYLD_", "LD_", "Malloc", "MALLOC_"];
                (start.iter().any(|s| k.starts_with(s)) || k == "LANG" || k == "TZ")
                    && !own.contains(&&*k)
                    && !k.starts_with("ZEX_TEST_KNOWN")
            })
            .collect();
        env.sort();
        base.push(format!("{env:?}").into_bytes());
        Some(Known {
            commit: std::env::var("ZEX_TEST_KNOWN_COMMIT").unwrap_or_default(),
            base,
            dir,
            plan: made,
            tools,
        })
    }

    fn at(&self, key: &str) -> PathBuf {
        self.dir.join("passed").join(&key[..2]).join(key)
    }

    /// Adds a line to the report, in a single `write` because many tests do so at once.
    fn tell(&self, line: &str) {
        use std::io::Write;
        let Some(p) = std::env::var_os("ZEX_TEST_KNOWN_LOG") else {
            return;
        };
        let f = fs::OpenOptions::new().create(true).append(true).open(p);
        let _ = f.and_then(|mut f| f.write_all(format!("{line}\n").as_bytes()));
    }
}

/// Builds `program` with the C compiler that compiles nothing and looks up whether the result
/// has passed with `want`: everything the test compares with or passes to the program.
pub fn look(program: &Path, build: &str, flags: &[&str], cflags: &str, want: &[&[u8]]) -> Seen {
    let Some(k) = known() else {
        return Seen::Not;
    };
    let name = program.file_name().unwrap_or_default().to_string_lossy();
    let what = format!("{name} {build}");
    match k.key(program, build, flags, cflags, want) {
        Err(why) => {
            k.tell(&format!("not {what}: {why}"));
            Seen::Not
        }
        // A full run that records results trusts no existing record and rewrites them all.
        Ok(key) => match fs::read_to_string(k.at(&key)) {
            Ok(said) if !crate::common::full() => {
                let commit = said.lines().next().unwrap_or_default();
                k.tell(&format!("same {what}: same as {commit}"));
                Seen::Same
            }
            _ => Seen::New(New { of: k, key, what }),
        },
    }
}

impl New {
    /// Call this after every run of the test has passed.
    pub fn passed(self) {
        let New { of, key, what } = self;
        let at = of.at(&key);
        let above = at.parent().unwrap_or(&of.dir);
        let new = above.join(format!(".{key}.{}", std::process::id()));
        let done = fs::create_dir_all(above)
            .and_then(|()| fs::write(&new, format!("{}\n{what}\n", of.commit)))
            .and_then(|()| fs::rename(&new, &at));
        if done.is_err() {
            let _ = fs::remove_file(&new);
        }
        of.tell(&format!("new {what}"));
    }
}

impl Known {
    fn key(
        &self,
        program: &Path,
        build: &str,
        flags: &[&str],
        cflags: &str,
        want: &[&[u8]],
    ) -> Result<String, String> {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        settled_source(program)?;
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = root().join(format!("target/known-plan/{}-{n}", std::process::id()));
        let mut plan = zex();
        from_root(plan.arg("build").args(flags), program);
        plan.env("ZEX_TARGET_DIR", &dir)
            .env("ZEX_CFLAGS", cflags)
            .env("CC", self.plan.join("cc"));
        let key = plan.guarded().map_err(|e| e.to_string());
        let key = key.and_then(|out| {
            let said = String::from_utf8_lossy(&out.stderr).into_owned();
            if !out.status.success() {
                let first = said.lines().find(|l| l.contains("cc-plan: "));
                return Err(first.unwrap_or("not built").to_string());
            }
            let exe = built_as(&out);
            let gen = gen_dir(&exe);
            check_restrict(&gen)?;
            settled(&gen)?;
            let text = fs::read(&exe).map_err(|e| format!("{}: {e}", exe.display()))?;
            of_tools(&text, &self.tools)?;
            let mut h = Sha256::default();
            let mut add = |b: &[u8]| {
                h.update(&(b.len() as u64).to_le_bytes());
                h.update(b);
            };
            self.base.iter().for_each(|b| add(b));
            let file = program.file_stem().unwrap_or_default().to_string_lossy();
            add(build.as_bytes());
            add(file.as_bytes());
            add(&text);
            add(said.as_bytes());
            want.iter().for_each(|w| add(w));
            Ok(to_hex(&h.finish()))
        });
        let _ = fs::remove_dir_all(&dir);
        key
    }
}

/// Checks that `text` is a `plan/<hash>/cc` record made for the C compiler that `CC` was compared
/// with at the start. Otherwise, a result from one compiler would be recorded under another.
pub fn of_tools(text: &[u8], tools: &str) -> Result<(), String> {
    let Some(rest) = text.strip_prefix(b"#!/usr/bin/false\ncc-plan program 1\n") else {
        return Err("what was built is not a plan".into());
    };
    let line = rest.split(|b| *b == b'\n').next().unwrap_or_default();
    match line == format!("tools {tools}").as_bytes() && !tools.is_empty() {
        true => Ok(()),
        false => Err("the C compiler is another one than at the start".into()),
    }
}

/// Accepts a single file with no `unsafe` and no C, whose behaviour the language defines. This
/// is a plain text search: a match in a comment only means that the test runs.
fn settled_source(program: &Path) -> Result<(), String> {
    if !program.is_file() {
        return Err("a package".into());
    }
    let text = fs::read_to_string(program).map_err(|e| e.to_string())?;
    match ["unsafe", "extern"].iter().find(|w| text.contains(**w)) {
        Some(w) => Err(format!("it has `{w}`")),
        None => Ok(()),
    }
}

/// Whether the C in `gen` is deterministic; see point 2 at the top.
pub fn settled(gen: &Path) -> Result<(), String> {
    let mut seen = 0;
    for e in fs::read_dir(gen).map_err(|e| e.to_string())? {
        let p = e.map_err(|e| e.to_string())?.path();
        let name = p
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        if !name.ends_with(".c") || name == "zex_rt.c" {
            continue;
        }
        if name != "program.c" && !name.starts_with("m_") {
            return Err(format!("it has {name}"));
        }
        let text = fs::read_to_string(&p).map_err(|e| format!("{name}: {e}"))?;
        settled_c(&text)?;
        seen += 1;
    }
    match seen {
        0 => Err("no C".into()),
        _ => Ok(()),
    }
}

/// [`settled`] for a single file.
pub fn settled_c(text: &str) -> Result<(), String> {
    let of_name = |c: char| c.is_ascii_alphanumeric() || c == '_';
    for w in text.split(|c| !of_name(c)) {
        // These two reveal where the C file is, which isn't part of the key.
        if !same_each_time(w) || w.starts_with("__FILE") || w == "__BASE_FILE__" {
            return Err(format!("it has {w}"));
        }
    }
    // This is how functions from outside the generated C are declared.
    for l in text.lines().filter(|l| !l.trim_start().starts_with('#')) {
        if let Some((_, name)) = l.split_once("ZX_SYMBOL(\"") {
            let name = name.split('"').next().unwrap_or_default();
            if !name.starts_with("zx_") && !OF_C.contains(&name) {
                return Err(format!("it has {name}"));
            }
        }
    }
    Ok(())
}
