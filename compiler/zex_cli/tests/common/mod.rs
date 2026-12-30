//! Shared by the test files: `ZEX_TEST_FILTER`, `ZEX_TEST_SHARD`, the number of threads, and the
//! variables that must not be set in a gate run (the full check before a merge).

// Each test file uses only part of this.
#![allow(dead_code)]

use std::fmt::Display;

/// `ZEX_TEST_FILTER`, if set and not empty: only programs whose name
/// contains it are tested.
pub fn filter() -> Option<String> {
    std::env::var("ZEX_TEST_FILTER")
        .ok()
        .filter(|s| !s.is_empty())
}

/// Fails if no program was checked, because the filter matched nothing or everything it matched
/// was skipped. Such a test would pass without showing anything.
pub fn some_checked(filt: Option<&str>, matched: usize, checked: usize, dir: impl Display) {
    // `of_shard` has already reported that there are fewer programs than shards.
    if matched == 0 && shard().1 > 1 {
        return;
    }
    let by = filt.map_or(String::new(), |f| format!("ZEX_TEST_FILTER `{f}` "));
    assert!(
        matched > 0,
        "{}no program in {dir}",
        filt.map_or(String::new(), |f| format!("ZEX_TEST_FILTER `{f}` matches "))
    );
    assert!(
        checked > 0,
        "{by}matches {matched} programs in {dir}, and the test skips every one: it checked nothing"
    );
}

/// The largest `n` allowed in `ZEX_TEST_SHARD`.
const MOST_SHARDS: usize = 64;

/// `ZEX_TEST_SHARD=i/n`, with `i` from 0 to `n - 1`: this run tests one of `n` parts, and other
/// machines test the rest. Without it, `(0, 1)`: everything.
pub fn shard() -> (usize, usize) {
    match std::env::var("ZEX_TEST_SHARD") {
        Ok(v) if !v.is_empty() => shard_of(&v).unwrap_or_else(|| {
            panic!("ZEX_TEST_SHARD {v:?} is not `i/n` with i below n and n at most {MOST_SHARDS}")
        }),
        Ok(_) | Err(std::env::VarError::NotPresent) => (0, 1),
        Err(std::env::VarError::NotUnicode(v)) => panic!("ZEX_TEST_SHARD {v:?} is not text"),
    }
}

pub fn shard_of(v: &str) -> Option<(usize, usize)> {
    let number = |s: &str| {
        let digits = !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        digits.then(|| s.parse::<usize>().ok()).flatten()
    };
    let (i, n) = v.split_once('/')?;
    let (i, n) = (number(i)?, number(n)?);
    (i < n && n <= MOST_SHARDS).then_some((i, n))
}

/// FNV-1a. A program's shard depends only on its name, so adding or removing
/// one doesn't move the others.
fn name_hash(name: &str) -> u64 {
    name.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| {
        (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
    })
}

/// Whether the program belongs to part `i` of `n`. The hash bits are mixed first, with the last
/// step of MurmurHash3: the final letters of a name change few bits of FNV-1a, so similar names
/// would otherwise end up in the same part.
pub fn in_shard(name: &str, (i, n): (usize, usize)) -> bool {
    let mut h = name_hash(name);
    for by in [0xff51_afd7_ed55_8ccd_u64, 0xc4ce_b9fe_1a85_ec53] {
        h = (h ^ (h >> 33)).wrapping_mul(by);
    }
    ((h ^ (h >> 33)) % n as u64) as usize == i
}

/// The programs of `all` that this run tests. Every test that loops over many programs
/// calls this with its own name. `SHARDED` in tools/run-tests.py lists the same names and
/// runs all other tests only in the first part. `run-tests.py --shards` adds up the
/// printed values over all parts; the sum of the hashes shows that the parts don't
/// overlap and together cover everything.
pub fn of_shard<T>(test: &str, all: Vec<T>, name: impl Fn(&T) -> &str) -> Vec<T> {
    gate_env();
    let (i, n) = shard();
    let sum = |v: &[T]| {
        v.iter()
            .fold(0_u64, |s, x| s.wrapping_add(name_hash(name(x))))
    };
    let (m, whole) = (all.len(), sum(&all));
    assert!(m > 0, "{test}: no program at all; is ZEX_TEST_FILTER set?");
    let part: Vec<T> = all
        .into_iter()
        .filter(|x| in_shard(name(x), (i, n)))
        .collect();
    println!(
        "shard {i}/{n}: {} of {m} programs, {:016x} of {whole:016x}, {test}",
        part.len(),
        sum(&part)
    );
    // A test with nothing to do must fail. A part may be empty only if there are
    // fewer programs than parts.
    assert!(
        !part.is_empty() || m < n,
        "{test}: no program of {m} is in part {i}/{n}"
    );
    part
}

/// The largest value for `ZEX_TEST_JOBS`. Each thread has a stack of up to 256 MB, so a typo
/// must not be able to use up the machine's memory.
const MOST_JOBS: usize = 64;

/// How many threads a test uses to run programs in parallel: `ZEX_TEST_JOBS`, which limits the
/// load on a shared machine, or else one per core.
pub fn jobs() -> usize {
    let all = || std::thread::available_parallelism().map_or(4, |n| n.get());
    let bad = |v: &dyn std::fmt::Debug| -> ! {
        panic!("ZEX_TEST_JOBS {v:?} is not a whole number from 1 to {MOST_JOBS}")
    };
    match std::env::var("ZEX_TEST_JOBS") {
        Ok(v) if !v.is_empty() => match v.parse::<usize>() {
            Ok(n) if (1..=MOST_JOBS).contains(&n) => n,
            _ => bad(&v),
        },
        Ok(_) | Err(std::env::VarError::NotPresent) => all(),
        Err(std::env::VarError::NotUnicode(v)) => bad(&v),
    }
}

/// `ZEX_TEST_FULL=1`: skip nothing to save time. No earlier results are used, the C compiler
/// isn't the one from `cc-store`, both kinds of build are made, and optional checks run every
/// time. The top of `tools/run-tests.py` lists what it turns off. What `zex` itself caches in a
/// build folder is still reused while `zex` and the source stay the same, so runs before a
/// release start with an empty `target/`.
pub fn full() -> bool {
    match std::env::var("ZEX_TEST_FULL").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("") => false,
        Ok("1") => {
            let cc = std::env::var_os("CC").unwrap_or_default();
            assert!(
                !of_store(std::path::Path::new(&cc)),
                "ZEX_TEST_FULL=1, and CC is {cc:?}"
            );
            true
        }
        v => panic!("ZEX_TEST_FULL is {v:?}, not `1`"),
    }
}

/// Whether `cc` is the C compiler from `cc-store set-up`, which has a `config` file next to it.
fn of_store(cc: &std::path::Path) -> bool {
    cc.is_absolute() && cc.with_file_name("config").is_file()
}

/// `ZEX_TEST_MEMO=write`: a full run records what passed for later runs. It
/// still trusts no existing record.
pub fn memo_write() -> bool {
    match std::env::var("ZEX_TEST_MEMO").as_deref() {
        Err(std::env::VarError::NotPresent) | Ok("") => false,
        Ok("write") => {
            assert!(full(), "ZEX_TEST_MEMO goes with ZEX_TEST_FULL=1");
            true
        }
        v => panic!("ZEX_TEST_MEMO is {v:?}, not `write`"),
    }
}

/// Reports how much a test covered, even when it passes. `tools/run-tests.py` names a file for
/// this in `ZEX_TEST_NOTES` and prints it at the end.
pub fn note(text: &str) {
    println!("{text}");
    if let Some(p) = std::env::var_os("ZEX_TEST_NOTES").filter(|p| !p.is_empty()) {
        let f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(p);
        let line = format!("{text}\n");
        f.and_then(|mut f| std::io::Write::write_all(&mut f, line.as_bytes()))
            .unwrap();
    }
}

/// Whether this is a gate run: `ZEX_GATE` is set to any value, even an empty one. With `fast` it
/// is a quick check, which may cover less.
fn gate() -> bool {
    std::env::var_os("ZEX_GATE").is_some()
}

/// Whether `name` is set, a variable that makes a test rewrite its expected
/// results. Not allowed in a gate run, where the test would pass by
/// rewriting what it compares with.
pub fn rewrites(name: &str) -> bool {
    let set = std::env::var_os(name).is_some();
    assert!(
        !(set && gate()),
        "{name} rewrites expected results; not allowed in a gate run"
    );
    set
}

/// Variables that change what the tests check: other programs (`ZEX_ORDER_*`), a weaker second
/// borrow check (`ZEX_ZIR_BORROW*`), modules that programs can't import (`ZEX_LIB_IMPORTS`),
/// other C flags (`ZEX_CFLAGS`, `ZEX_LDFLAGS`), another memory limit (`ZEX_MEM_MB`) for every
/// `zex` the tests start, or only some of the programs (`ZEX_TEST_SHARD`). `CC` isn't listed,
/// since a gate may choose its C compiler.
const NOT_IN_A_GATE: &[&str] = &[
    "ZEX_ORDER_DIR",
    "ZEX_ORDER_SEED",
    "ZEX_ZIR_BORROW",
    "ZEX_ZIR_BORROW_AT",
    "ZEX_LIB_IMPORTS",
    "ZEX_CFLAGS",
    "ZEX_LDFLAGS",
    "ZEX_MEM_MB",
    "ZEX_TEST_SHARD",
];

/// In a gate run, none of `NOT_IN_A_GATE` may be set.
pub fn gate_env() {
    if !gate() {
        return;
    }
    for name in NOT_IN_A_GATE {
        assert!(
            std::env::var_os(name).is_none(),
            "{name} changes what the tests check; not allowed in a gate run"
        );
    }
    let fast = std::env::var_os("ZEX_GATE").is_some_and(|v| v == "fast");
    assert!(
        fast || std::env::var_os("ZEX_TEST_BUILDS").is_none(),
        "ZEX_TEST_BUILDS leaves builds out; only allowed in the fast gate"
    );
}
