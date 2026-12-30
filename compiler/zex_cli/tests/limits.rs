//! No program can make the compiler run forever or use up all memory. Small programs that would
//! need a huge amount of work end quickly, with or without an error (`zex_syntax::limits`).

use std::fmt::Write;
use std::path::PathBuf;
use std::process::Command;
use zex_guard::Guarded;

mod common;

/// CPU time a program may take, in seconds. We don't use wall-clock time, so a busy
/// machine gives the same result.
const SECONDS: u32 = if cfg!(debug_assertions) { 200 } else { 20 };

struct Case {
    name: &'static str,
    /// `check`, or `build` with its flags.
    zex: &'static [&'static str],
    /// The error code and position expected, or `None` if the program is correct.
    says: Option<(&'static str, &'static str)>,
    text: String,
}

fn case(
    name: &'static str,
    zex: &'static [&'static str],
    says: Option<(&'static str, &'static str)>,
    text: String,
) -> Case {
    Case {
        name,
        zex,
        says,
        text,
    }
}

/// Concatenates `f(i)` for every `i` below `n`.
fn each(n: usize, f: impl Fn(usize) -> String) -> String {
    (0..n).fold(String::new(), |mut s, i| {
        let _ = write!(s, "{}", f(i));
        s
    })
}

fn main(body: &str) -> String {
    format!("fc main() {{\n{body}}}\n")
}

const CHECK: &[&str] = &["check"];
const BUILD: &[&str] = &["build"];
const RELEASE: &[&str] = &["build", "--release"];
const ZIR: &[&str] = &["build", "--emit", "zir"];
const MUCH: Option<(&str, &str)> = Some(("E0439", ""));

fn cases() -> Vec<Case> {
    let doubled = |first: &str, next: &dyn Fn(usize) -> String, n: usize, last: &str| {
        format!(
            "const A0 = {first}\n{}{}",
            each(n, |i| format!("const A{} = {}\n", i + 1, next(i))),
            main(&format!("    print({last})\n"))
        )
    };
    let twice = |n: usize| each(n, |i| format!("type T{}<T> = (T{i}<T>, T{i}<T>)\n", i + 1));
    let ones = |n: usize| vec!["1"; n].join(", ");
    vec![
        // ---- types
        case(
            "type_names",
            CHECK,
            MUCH,
            format!(
                "type T0<T> = (T, T)\n{}fc f(x: T40<int>) {{}}\n{}",
                twice(40),
                main("")
            ),
        ),
        case(
            "type_fields",
            BUILD,
            MUCH,
            format!(
                "type R0 {{\n    a: int\n}}\n{}{}",
                each(70, |i| format!(
                    "type R{0} {{\n    a: R{i}\n    b: R{i}\n}}\n",
                    i + 1
                )),
                main("    fix x: R70? = none\n    if x == none {\n        print(1)\n    }\n")
            ),
        ),
        // 2^24 numbers in 25 records. The second borrow check looks only at the
        // parts that contain a `&mut`.
        case(
            "record_leaves",
            BUILD,
            None,
            format!(
                "type R0 {{\n    a: int\n}}\n{}{}",
                each(24, |i| format!(
                    "type R{0} {{\n    a: R{i}\n    b: R{i}\n}}\n",
                    i + 1
                )),
                main("    fix x: R24? = none\n    if x == none {\n        print(1)\n    }\n")
            ),
        ),
        case(
            "type_layout",
            CHECK,
            None,
            format!(
                "@layout(c)\ntype R0 {{\n    a: i32\n}}\n{}{}",
                each(40, |i| format!(
                    "@layout(c)\ntype R{0} {{\n    a: R{i}\n    b: R{i}\n}}\n",
                    i + 1
                )),
                main("")
            ),
        ),
        case(
            "interfaces",
            CHECK,
            None,
            format!(
                "interface A0 {{\n    fc f(self)\n}}\ninterface B0 {{\n    fc g(self)\n}}\n{}\
                 fc f<T: A200>(x: T) {{\n    x.f()\n}}\n{}",
                each(200, |i| format!(
                    "interface A{0}: A{i}, B{i} {{\n}}\ninterface B{0}: A{i}, B{i} {{\n}}\n",
                    i + 1
                )),
                main("")
            ),
        ),
        // ---- constants
        case(
            "const_text",
            CHECK,
            MUCH,
            doubled(
                "\"0123456789\"",
                &|i| format!("A{i} + A{i}"),
                40,
                "A40.len()",
            ),
        ),
        case(
            "const_number",
            CHECK,
            None,
            doubled("1", &|i| format!("A{i} - A{i} + 1"), 60, "1"),
        ),
        case(
            "const_list",
            CHECK,
            None,
            doubled("[1]", &|i| format!("[A{i}, A{i}]"), 8, "1"),
        ),
        // ---- code
        case(
            "fields_of_fields",
            CHECK,
            Some(("E0402", "")),
            main(&format!(
                "    fix a = 1\n    print(a{})\n",
                ".b".repeat(9000)
            )),
        ),
        case(
            "match_of_tuples",
            CHECK,
            MUCH,
            format!(
                "fc f(a: int, b: int): int {{\n    match (a, b) {{\n{}        _ -> 0\n    }}\n}}\n{}",
                each(20_000, |i| format!("        ({i}, {i}) -> {i}\n")),
                main("    print(f(1, 1))\n")
            ),
        ),
        case(
            "match_of_variants",
            CHECK,
            None,
            format!(
                "type T {{\n{}}}\nfc f(t: T): int {{\n    match t {{\n{}    }}\n}}\n{}",
                each(5000, |i| format!("    | A{i}\n")),
                each(5000, |i| format!("        A{i} -> {i}\n")),
                main("    print(f(T.A1))\n")
            ),
        ),
        // ---- ownership
        case(
            "lent_from_many",
            CHECK,
            None,
            format!(
                "fc f(a: List<int>) {{\n    fix x0 = a[0..1]\n{}    print(x1000)\n}}\n{}",
                each(1000, |i| format!(
                    "    fix x{} = if a.len() > {i} {{ x{i} }} else {{ x{i} }}\n",
                    i + 1
                )),
                main("")
            ),
        ),
        case(
            "moved_in_branches",
            CHECK,
            None,
            format!(
                "fc g(own a: List<int>) {{}}\nfc f(n: int) {{\n{}{}}}\n{}",
                each(1000, |i| format!("    fix x{i} = [{i}]\n")),
                each(1000, |i| format!(
                    "    if n == {i} {{\n        g(own x{i})\n    }}\n"
                )),
                main("")
            ),
        ),
        // ---- generated code
        case(
            "endless_functions",
            CHECK,
            Some(("E0439", ":5:11")),
            format!(
                "fc g<T>(own x: T): int {{\n    return g([own x])\n}}\n{}",
                main("    print(g(1))\n")
            ),
        ),
        case(
            "endless_types",
            BUILD,
            MUCH,
            format!(
                "type P<A> {{\n    a: A\n    b: List<P<(A, A)>>\n}}\n{}",
                main("    fix x = P(a: 1, b: [])\n    print(x.a)\n")
            ),
        ),
        case(
            "many_instances",
            BUILD,
            MUCH,
            format!(
                "type A<T> {{\n    a: T?\n}}\ntype B<T> {{\n    a: T?\n}}\n\
                 fc g0<T>(a: T?): int {{ 1 }}\n{}{}",
                each(30, |i| format!(
                    "fc g{}<T>(a: T?): int {{\n    fix x: A<T>? = none\n    fix y: B<T>? = none\n\
                     \x20   return g{i}(x) + g{i}(y)\n}}\n",
                    i + 1
                )),
                main("    fix x: int? = none\n    print(g30(x))\n")
            ),
        ),
        case(
            "errors_on_the_way",
            BUILD,
            MUCH,
            format!(
                "fc g(): int! {{ 1 }}\nfc f(a: int) ! {{\n{}}}\n{}",
                each(3000, |i| format!(
                    "    fix x{i} = [a]\n    fix y{i} = try g()\n"
                )),
                main("    f(1) else { print(1) }\n")
            ),
        ),
        case(
            "generators",
            RELEASE,
            None,
            format!(
                "fc s0(a: int): Seq<int> {{\n    yield a\n}}\n{}{}",
                each(40, |i| format!(
                    "fc s{}(a: int): Seq<int> {{\n    loop x in s{i}(a) {{\n        yield x + 1\n    }}\n}}\n",
                    i + 1
                )),
                main("    loop x in s40(1) {\n        print(x)\n    }\n")
            ),
        ),
        case(
            "large_array",
            BUILD,
            MUCH,
            main(&format!(
                "    fix x: {}int{}? = none\n    if x == none {{\n        print(1)\n    }}\n",
                "[".repeat(12),
                "; 1000000]".repeat(12)
            )),
        ),
        // ---- large but valid code, which has to build in time that grows with its size.
        // 20,000 statements go as far as ZIR (about 1.5 s), and 2,000 also through the C
        // compiler, which takes most of a build. Ubuntu's gcc takes 1.3, 3.7 and 23 to 37 s
        // for 1,000, 2,000 and 4,000 of them (`gcc_and_a_long_function`), and this test has
        // to stay well below its limit.
        case(
            "long_main",
            ZIR,
            None,
            main(&format!(
                "    var acc = 0\n{}    print(acc)\n",
                each(20_000, |i| format!("    acc += {i} * 3\n"))
            )),
        ),
        case(
            "long_main_built",
            BUILD,
            None,
            main(&format!(
                "    var acc = 0\n{}    print(acc)\n",
                each(2_000, |i| format!("    acc += {i} * 3\n"))
            )),
        ),
        case(
            "long_repeat",
            BUILD,
            None,
            main("    fix s = \"ab\"\n    fix a = [s; 1000000]\n    print(a.len())\n"),
        ),
        // ---- files
        case(
            "long_file",
            CHECK,
            Some(("E0215", ":1:1")),
            format!("{}{}", "// nothing\n".repeat(400_000), main("")),
        ),
        case(
            "long_list",
            CHECK,
            None,
            format!("const X = [{}]\n{}", ones(300_000), main("    print(X.len())\n")),
        ),
    ]
}

#[test]
fn every_program_ends_soon() {
    common::gate_env();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("limits");
    std::fs::create_dir_all(&dir).unwrap();
    let mut bad = Vec::new();
    for c in cases() {
        let file = dir.join(format!("{}.zex", c.name));
        std::fs::write(&file, &c.text).unwrap();
        // The shell kills anything that uses more CPU time than that.
        let out = Command::new("sh")
            .args(["-c", "ulimit -t $0; exec \"$@\"", &SECONDS.to_string()])
            .arg(env!("CARGO_BIN_EXE_zex"))
            .args(c.zex)
            .arg(&file)
            .env("ZEX_TARGET_DIR", dir.join("out"))
            .guarded()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let ok = match c.says {
            None => out.status.code() == Some(0),
            Some((code, at)) => {
                out.status.code() == Some(2)
                    && err.contains(&format!("error[{code}]"))
                    && err.contains(at)
            }
        };
        if !ok {
            let err: String = err.chars().take(600).collect();
            bad.push(format!("{}: {:?}\n{err}", c.name, out.status));
        }
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// Measures how long the C compiler takes for a function of 4,000 statements. The time grows
/// with the square of the length, and faster with gcc and its stack protector, so we record it
/// to notice when it gets worse. Runs only if `ZEX_TEST_TIMES` names a file for the result, and
/// fails only if there is nothing to write.
#[test]
fn gcc_and_a_long_function() {
    let Some(to) = std::env::var_os("ZEX_TEST_TIMES").filter(|v| !v.is_empty()) else {
        return;
    };
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("long_function");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("long_main_4000.zex");
    let text = main(&format!(
        "    var acc = 0\n{}    print(acc)\n",
        each(4_000, |i| format!("    acc += {i} * 3\n"))
    ));
    std::fs::write(&file, text).unwrap();
    // Reuse nothing from an earlier run. `times` prints the shell's own times first and then
    // those of its children, each as user and system time.
    let _ = std::fs::remove_dir_all(dir.join("out"));
    let out = Command::new("sh")
        .args([
            "-c",
            "ulimit -t 300; \"$@\" >&2; r=$?; times; exit $r",
            "sh",
        ])
        .arg(env!("CARGO_BIN_EXE_zex"))
        .arg("build")
        .arg(&file)
        .env("ZEX_TARGET_DIR", dir.join("out"))
        .guarded()
        .unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    let took = said.lines().nth(1).unwrap_or("no time");
    let line = format!(
        "a function of 4,000 statements, debug build: user and system {took}, {}\n",
        out.status
    );
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&to)
        .unwrap();
    std::io::Write::write_all(&mut f, line.as_bytes()).unwrap();
}

/// A program that allocates without end is stopped, by its pid, at the test suite's memory limit
/// of 2 GB, well before it reaches 3 GB.
#[test]
fn the_ceiling_stops_a_hungry_program() {
    common::gate_env();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("ceiling");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("hungry.zex");
    // Each string is twice as long as the one before, and all are kept.
    let text = "fc main() {\n    var xs = [\"y\".repeat(4096)]\n    loop {\n        fix t = xs[xs.len() - 1]\n        xs.push(t + t)\n    }\n}\n";
    std::fs::write(&file, text).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["build", "--release"])
        .arg("hungry.zex")
        .current_dir(&dir)
        .env("ZEX_TARGET_DIR", dir.join("out"))
        .guarded()
        .unwrap();
    assert_eq!(
        built.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&built.stderr)
    );
    let exe = dir.join(String::from_utf8_lossy(&built.stdout).trim());
    let mut child = Command::new(&exe)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let err = zex_guard::wait(&mut child, zex_guard::Limits::RUN)
        .unwrap_err()
        .to_string();
    let used: u64 = err
        .split("used ")
        .nth(1)
        .and_then(|s| s.split(' ').next())
        .and_then(|s| s.parse().ok())
        .unwrap_or_else(|| panic!("not stopped for its memory: {err}"));
    assert!((2048..3072).contains(&used), "{err}");
}

/// `zex` counts its own memory use. Above `ZEX_MEM_MB` the compiler stops with
/// E0439 (exit 2) and the interpreter panics (exit 101). It never aborts and
/// never uses more than the limit.
#[test]
fn the_compiler_counts_its_memory() {
    common::gate_env();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("counted");
    std::fs::create_dir_all(&dir).unwrap();
    let hello = dir.join("hello.zex");
    std::fs::write(&hello, "fc main() {\n    print(\"hello\")\n}\n").unwrap();
    // Each string is twice as long as the one before, and all are kept.
    let hungry = dir.join("hungry.zex");
    let text = "fc main() {\n    var xs = [\"y\".repeat(4096)]\n    loop {\n        fix t = xs[xs.len() - 1]\n        xs.push(t + t)\n    }\n}\n";
    std::fs::write(&hungry, text).unwrap();
    let zex = |args: &[&str], mb: &str| {
        let out = Command::new(env!("CARGO_BIN_EXE_zex"))
            .args(args)
            .env("ZEX_TARGET_DIR", dir.join("out"))
            .env("ZEX_MEM_MB", mb)
            .guarded()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        (out.status.code(), err)
    };
    let h = hello.to_str().unwrap();
    let mut bad = Vec::new();
    // Not even enough for the library: rejected, whichever phase it happens in.
    for mb in ["1", "4", "8", "16"] {
        for cmd in [&["check", h][..], &["build", h], &["run", "--interp", h]] {
            let (code, err) = zex(cmd, mb);
            if code != Some(2) || !err.contains("error[E0439]") || !err.contains("ZEX_MEM_MB") {
                bad.push(format!("{cmd:?} with {mb} MB: {code:?}\n{err}"));
            }
        }
    }
    // Enough for the compiler, but the program in the interpreter wants more.
    let (code, err) = zex(&["run", "--interp", hungry.to_str().unwrap()], "256");
    if code != Some(101) || !err.contains("out of memory") {
        bad.push(format!("hungry in the interpreter: {code:?}\n{err}"));
    }
    // The compiler itself has no problem with a small program at this limit.
    let (code, err) = zex(&["check", h], "256");
    if code != Some(0) {
        bad.push(format!("hello with 256 MB: {code:?}\n{err}"));
    }
    let (code, err) = zex(&["check", h], "many");
    if code != Some(2) || !err.contains("ZEX_MEM_MB must be") {
        bad.push(format!("ZEX_MEM_MB=many: {code:?}\n{err}"));
    }
    assert!(bad.is_empty(), "{}", bad.join("\n\n"));
}

/// Comments and blank space don't raise a phase's step limit; only the tokens of the
/// code do (`lexer::code_bytes`).
#[test]
fn comments_give_no_steps() {
    common::gate_env();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("steps");
    // A build cached by an earlier run would report no steps.
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let code = "fc f(x: int): int {\n    x * 2\n}\nfc main() {\n    print(f(3))\n}\n";
    let noise = format!(
        "{}{}",
        "// a comment that says nothing at all, again and again\n".repeat(4000),
        "\n        \t\n".repeat(4000)
    );
    let steps = |name: &str, text: &str| {
        let file = dir.join(name);
        std::fs::write(&file, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_zex"))
            .arg("build")
            .arg(&file)
            .env("ZEX_TARGET_DIR", dir.join("out"))
            .env("ZEX_WORK", "1")
            .guarded()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr).to_string();
        assert_eq!(out.status.code(), Some(0), "{err}");
        // `work: <used> of <steps>` for each phase.
        let all: Vec<String> = err
            .lines()
            .filter_map(|l| l.strip_prefix("work: "))
            .filter_map(|l| l.split_once(" of ").map(|(_, n)| n.to_string()))
            .collect();
        assert!(all.len() >= 3, "{err}");
        all
    };
    let plain = steps("plain.zex", code);
    let noisy = steps("noisy.zex", &format!("{noise}{code}{noise}"));
    assert_eq!(plain, noisy);
}

/// The interpreter gets through a long chain of records without using up the
/// Rust stack. The native program finishes too, or panics with a stack
/// overflow. Neither may abort. If the compiler runs out of its memory limit in
/// any phase, it stops with E0439.
#[test]
fn long_chains_end_cleanly() {
    common::gate_env();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("chains");
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("chain.zex");
    let text = "type Node {\n    v: int\n    next: Node?\n}\nfc main() {\n    var head: Node? = none\n    loop i in 0..1000000 {\n        head = Node(v: i, next: own head)\n    }\n    print(\"built\")\n    head = none\n    print(\"dropped\")\n}\n";
    std::fs::write(&file, text).unwrap();
    let zex = |args: &[&str], mb: Option<&str>| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_zex"));
        cmd.args(args).env("ZEX_TARGET_DIR", dir.join("out"));
        if let Some(mb) = mb {
            cmd.env("ZEX_MEM_MB", mb);
        }
        cmd.guarded().unwrap()
    };
    let f = file.to_str().unwrap();
    let out = zex(&["run", "--interp", f], None);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(
        (out.status.code(), said.as_ref()),
        (Some(0), "built\ndropped\n"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let built = zex(&["build", f], None);
    assert_eq!(built.status.code(), Some(0));
    let exe = String::from_utf8_lossy(&built.stdout).trim().to_string();
    let out = Command::new(&exe).guarded().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    let ok = match out.status.code() {
        Some(0) => true,
        Some(101) => err.contains("stack overflow"),
        _ => false,
    };
    assert!(ok, "native: {:?}\n{err}", out.status);
    // A long function with too little memory gives E0439 in some phase, never an abort.
    let long = dir.join("long.zex");
    let body = (0..3000).fold(String::new(), |s, i| {
        s + &format!("    acc += l[0][{}] + {i}\n", i % 4)
    });
    let text = format!("fc main() {{\n    var l: List<List<int>> = [[1, 2, 3, 4]]\n    var acc = 0\n{body}    print(acc)\n}}\n");
    std::fs::write(&long, text).unwrap();
    let out = zex(&["build", long.to_str().unwrap()], Some("64"));
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.code() == Some(2) && err.contains("error[E0439]") && err.contains("ZEX_MEM_MB"),
        "{:?}\n{err}",
        out.status
    );
}

/// How many generic functions the walk in `zex_check/src/sizes.rs` visits for a program that
/// only prints an `int`. All of them are from the library. On Linux arm64, where `c_char` is
/// `u8`, three functions for `i8` are missing.
const OF_THE_LIBRARY: usize = if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
    111
} else {
    114
};

/// The limit of that walk (`MOST`).
const INSTANCES: usize = 16384;

/// Library functions count towards the E0439 limit just like the program's own, so each one
/// added to `lib/core` or `lib/alloc` leaves one less for every program. This test reports that
/// directly. Otherwise only three programs in `attack_tests` would fail, without saying why.
#[test]
fn the_library_takes_no_more_of_the_instances() {
    common::gate_env();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("instances");
    std::fs::create_dir_all(&dir).unwrap();
    // `d<k><1>()` creates 2^(k+1) - 1 functions, and no two calls here share any.
    let ks = [12, 11, 10, 9, 8, 7, 5, 4, 3, 2];
    let made: usize = ks.iter().map(|k| (2 << k) - 1).sum();
    // Whether `zex check` accepts a program with `n` functions of its own.
    let taken = |n: usize| {
        let text = format!(
            "fc d0<const N: int>(): int {{\n    fix _a: [u8; N]? = none\n    1\n}}\n{}{}",
            each(12, |k| format!(
                "fc d{}<const N: int>(): int {{\n    d{k}<2 * N>() + d{k}<2 * N + 1>()\n}}\n",
                k + 1
            )),
            main(&format!(
                "    print(0{}{})\n",
                each(ks.len(), |i| format!(" + d{}<1>()", ks[i])),
                each(n - made, |i| format!(" + d0<{}>()", 100_000 + i))
            ))
        );
        let file = dir.join(format!("own_{n}.zex"));
        std::fs::write(&file, text).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_zex"))
            .arg("check")
            .arg(&file)
            .guarded()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let refused = out.status.code() == Some(2) && err.contains("error[E0439]");
        assert!(refused || out.status.code() == Some(0), "{n}: {err}");
        !refused
    };
    let room = INSTANCES - OF_THE_LIBRARY;
    if taken(room) && !taken(room + 1) {
        return;
    }
    // Only on failure: find the current number.
    let (mut fits, mut not) = (made, INSTANCES + 1);
    while not - fits > 1 {
        let n = fits.midpoint(not);
        if taken(n) {
            fits = n;
        } else {
            not = n;
        }
    }
    panic!(
        "the library takes {} of the {INSTANCES} generic functions of a program (E0439), \
         not {OF_THE_LIBRARY}. Can the change in lib/core or lib/alloc do without a new one? \
         If not, change OF_THE_LIBRARY here (it has two numbers), the calls of d0 and the text in \
         `instances_16384_ok`, `instances_16385` and `instances_16384_last_bad` of \
         tests/attack/h13j_limits.zexs, and the two numbers in the text of E0439 in \
         compiler/zex_syntax/src/codes.rs, which docs/ERRORS.md is made from.",
        INSTANCES - fits
    );
}
