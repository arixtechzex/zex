//! Tests for `common/known.rs`: what has passed isn't run again, and what isn't deterministic is
//! never recorded. macOS only, like `cc-store plan`.
#![cfg(target_os = "macos")]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

mod common;
#[allow(dead_code)]
#[path = "common/known.rs"]
mod known;
#[allow(dead_code)]
#[path = "common/programs.rs"]
mod programs;

/// Runs the program named by `KNOWN_RUNS_PROGRAM` the way `suite` does. [`Place::run`] starts it
/// as a separate process, because `ZEX_TEST_KNOWN` is read only once per process.
#[test]
#[ignore = "the other tests here start it"]
fn one_program() {
    let p = PathBuf::from(std::env::var_os("KNOWN_RUNS_PROGRAM").unwrap());
    if let Err(e) = programs::native_only(&p, &p.with_extension("built")) {
        panic!("{e}");
    }
}

struct Place {
    dir: PathBuf,
    plan: PathBuf,
}

const HELLO: &str = "fc main() { print(\"one {1 + 1}\") }\n";

impl Place {
    fn new(name: &str) -> Place {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("known-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("known")).unwrap();
        let root = programs::root();
        let mut c = Command::new(std::env::var_os("CARGO").unwrap_or("cargo".into()));
        // Another package's program, which cargo doesn't build for these tests.
        c.args([
            "run",
            "-q",
            "--release",
            "--offline",
            "-p",
            "zex_ccstore",
            "--",
            "plan",
        ]);
        // One at a time: when several started this new program at once, macOS once refused one
        // of them (`Security policy would not allow process`, signal 9).
        static ONE: Mutex<()> = Mutex::new(());
        let one = ONE.lock().unwrap_or_else(|e| e.into_inner());
        let out = c.arg(dir.join("known")).current_dir(root).output().unwrap();
        drop(one);
        let why = programs::not_started(&out);
        assert!(out.status.success(), "{out:?} {}", why.unwrap_or_default());
        let cc = PathBuf::from(String::from_utf8(out.stdout).unwrap().trim());
        let plan = cc.parent().unwrap().to_path_buf();
        let p = Place { dir, plan };
        p.put("a.zex", HELLO);
        p.put("a.out", "one 2\n");
        p
    }

    fn put(&self, name: &str, text: &str) {
        fs::write(self.dir.join(name), text).unwrap();
    }

    /// Returns whether `<name>.zex` passed, and the first word of each line it
    /// reported, one line per build.
    fn run_with(&self, name: &str, env: &[(&str, &str)]) -> (bool, String) {
        self.start(name, Command::new(std::env::current_exe().unwrap()), env)
    }

    /// With these variables and those for the record, but no others.
    fn run_in(&self, name: &str, env: &[(&str, &str)]) -> (bool, String) {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.env_clear();
        self.start(name, c, env)
    }

    fn start(&self, name: &str, mut c: Command, env: &[(&str, &str)]) -> (bool, String) {
        let log = self.dir.join("log");
        let _ = fs::remove_file(&log);
        c.args(["--exact", "one_program", "--ignored"])
            .env(
                "KNOWN_RUNS_PROGRAM",
                self.dir.join(name).with_extension("zex"),
            )
            .env("ZEX_TEST_KNOWN", self.dir.join("known"))
            .env("ZEX_TEST_KNOWN_PLAN", &self.plan)
            .env("ZEX_TEST_KNOWN_LOG", &log)
            .env("ZEX_TEST_KNOWN_COMMIT", "c0")
            .env_remove("CC")
            .env_remove("ZEX_TEST_FULL")
            .env_remove("ZEX_TEST_MEMO")
            // A gate run forbids `ZEX_CFLAGS`, to protect the real test programs. The
            // ones here aren't part of that.
            .env_remove("ZEX_GATE")
            .env_remove("ZEX_TEST_BUILDS")
            .envs(env.iter().copied());
        let out = c.output().unwrap();
        let said = fs::read_to_string(&log).unwrap_or_default();
        let words: Vec<&str> = said.lines().filter_map(|l| l.split(' ').next()).collect();
        // Shown if the test fails.
        if !out.status.success() {
            let text = |b: &[u8]| String::from_utf8_lossy(b).into_owned();
            let (o, e) = (text(&out.stdout), text(&out.stderr));
            // Indented, so that nobody takes these for output of this test binary.
            let all = format!("{o}{e}").replace('\n', "\n  | ");
            println!("{name}: {}, it told {said:?}\n  | {all}", out.status);
        }
        (out.status.success(), words.join(" "))
    }

    fn run(&self, name: &str) -> (bool, String) {
        self.run_with(name, &[])
    }

    fn kept(&self) -> BTreeSet<PathBuf> {
        let dirs = |p: PathBuf| {
            fs::read_dir(p)
                .into_iter()
                .flatten()
                .map(|e| e.unwrap().path())
        };
        dirs(self.dir.join("known/passed")).flat_map(dirs).collect()
    }
}

/// A program killed right at the start is reported differently from one that misbehaved.
#[test]
fn a_program_that_did_not_start_says_so() {
    let run = |c: &str| {
        let mut sh = Command::new("/bin/sh");
        programs::output_with(sh.args(["-c", c]), b"")
    };
    let why = run("kill -9 $$").unwrap_err();
    assert!(why.contains("would not allow process"), "{why}");
    assert!(run("echo a; kill -9 $$").is_ok());
    assert!(run("kill -15 $$").is_ok());
}

fn is(passed: bool, words: &str) -> (bool, String) {
    (passed, words.to_string())
}

#[test]
fn what_passed_is_not_run_again() {
    let p = Place::new("again");
    assert_eq!(p.run("a"), is(true, "new new"));
    let kept = p.kept();
    assert_eq!(kept.len(), 2);
    for k in &kept {
        assert!(fs::read_to_string(k).unwrap().starts_with("c0\na.zex "));
    }
    assert_eq!(p.run("a"), is(true, "same same"));
    let log = fs::read_to_string(p.dir.join("log")).unwrap();
    assert_eq!(log.lines().next(), Some("same a.zex debug: same as c0"));
    // A full run reads and writes no records.
    let full = ("ZEX_TEST_FULL", "1");
    let at = ("ZEX_TEST_KNOWN_COMMIT", "c1");
    assert_eq!(p.run_with("a", &[full, at]), is(true, ""));
    assert_eq!(p.kept(), kept);
    for k in &kept {
        assert!(fs::read_to_string(k).unwrap().starts_with("c0\na.zex "));
    }
    // With recording on, it runs the program as well and records it again. If it used the C
    // compiler from `cc-store`, it wouldn't be a full run.
    let store = p.dir.join("store/bin");
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join("config"), "").unwrap();
    std::os::unix::fs::symlink("/usr/bin/cc", store.join("cc")).unwrap();
    let cc = ("CC", store.join("cc").to_str().unwrap().to_owned());
    assert!(!p.run_with("a", &[full, (cc.0, &cc.1)]).0);
    assert!(p.run_with("a", &[full, ("CC", "/usr/bin/cc")]).0);
    let write = ("ZEX_TEST_MEMO", "write");
    assert_eq!(p.run_with("a", &[full, write, at]), is(true, "new new"));
    assert!(!p.run_with("a", &[write]).0);
    assert_eq!(p.kept(), kept);
    for k in &kept {
        assert!(fs::read_to_string(k).unwrap().starts_with("c1\na.zex "));
    }
    assert_eq!(p.run("a"), is(true, "same same"));
}

/// Builds a program at the root of `tree`. Returns its record and its exit code and output.
fn in_tree(tree: &Path, plan: &Path, program: &Path, flags: &[&str]) -> (String, String) {
    let build = |cc: Option<PathBuf>| {
        let mut c = programs::zex();
        c.arg("build").args(flags).arg(program).current_dir(tree);
        c.env("ZEX_TARGET_DIR", tree.join("built")).env_remove("CC");
        if let Some(cc) = cc {
            c.env("ZEX_TARGET_DIR", tree.join("plan")).env("CC", cc);
        }
        let out = c.output().unwrap();
        assert!(out.status.success(), "{out:?}");
        tree.join(String::from_utf8_lossy(&out.stdout).trim())
    };
    let plan = fs::read_to_string(build(Some(plan.join("cc")))).unwrap();
    let out = Command::new(build(None)).output().unwrap();
    let said = format!("{} {}", out.status, String::from_utf8_lossy(&out.stderr));
    (plan, said)
}

/// The checkout's directory is part of the program if a panic message contains it. Only then may
/// two checkouts fail to recognize each other's programs.
#[test]
fn the_folder_of_a_tree_is_known_where_it_is_said() {
    let p = Place::new("trees");
    let trees = ["one", "two/more"].map(|t| p.dir.join(t));
    let text = "fc at(xs: [int], i: int): int { xs[i] }\nfc main() { print(at([1, 2], 7)) }\n";
    for t in &trees {
        fs::create_dir_all(t.join("tests")).unwrap();
        fs::write(t.join("tests/a.zex"), text).unwrap();
    }
    let away = p.dir.join("away");
    fs::create_dir(&away).unwrap();
    for flags in [&[][..], &["--release"]] {
        // Named the way the tests do it: the same program with the same output.
        let [a, b] = [0, 1].map(|i| in_tree(&trees[i], &p.plan, Path::new("tests/a.zex"), flags));
        assert!(a.1.contains(" tests/a.zex:1:"), "{}", a.1);
        assert_eq!(a, b);
        // Started from elsewhere, a panic shows the full path, so it is a different program.
        let [a, b] = [0, 1].map(|i| {
            let whole = trees[i].join("tests/a.zex");
            in_tree(&away, &p.plan, &whole, flags)
        });
        assert_ne!(a.1, b.1);
        assert_ne!(a.0, b.0);
    }
}

#[test]
fn another_result_or_program_is_run() {
    let p = Place::new("other");
    assert_eq!(p.run("a"), is(true, "new new"));
    // The expected output, exit code, stderr and stdin are part of the key.
    p.put("a.out", "one 3\n");
    assert_eq!(p.run("a"), is(false, ""));
    p.put("a.out", "one 2\n");
    p.put("a.exit", "1");
    assert_eq!(p.run("a"), is(false, ""));
    fs::remove_file(p.dir.join("a.exit")).unwrap();
    p.put("a.err", "a word\n");
    assert_eq!(p.run("a"), is(false, ""));
    fs::remove_file(p.dir.join("a.err")).unwrap();
    p.put("a.in", "input");
    assert_eq!(p.run("a"), is(true, "new new"));
    fs::remove_file(p.dir.join("a.in")).unwrap();
    p.put("a.zex", &HELLO.replace("one", "two"));
    p.put("a.out", "two 2\n");
    assert_eq!(p.run("a"), is(true, "new new"));
    // Back to the original.
    p.put("a.zex", HELLO);
    p.put("a.out", "one 2\n");
    assert_eq!(p.run("a"), is(true, "same same"));
    // Different C compiler flags, and a different variable.
    assert_eq!(
        p.run_with("a", &[("ZEX_CFLAGS", "-O1")]),
        is(true, "new new")
    );
    assert_eq!(p.run_with("a", &[("TZ", "UTC")]), is(true, "new new"));
}

/// A record is valid for one environment. Each terminal session has its own language, time zone
/// and PATH, so `tools/run-tests.py` gives the suite the same values in all of them.
#[test]
fn what_one_session_knows_another_one_knows() {
    let p = Place::new("sessions");
    // The environment the suite gets if the script is started from a session with these values.
    let suite = |lang: &str, zone: &str, more: &str, malloc: &str| {
        let path = format!("{more}:{}", std::env::var("PATH").unwrap());
        let mut c = Command::new("python3");
        c.args(["-I", "tools/run-tests.py", "--known-env"]);
        c.current_dir(programs::root()).env("PATH", path);
        c.env("LANG", lang).env("LC_CTYPE", lang).env("TZ", zone);
        let out = c.env("MallocNanoZone", malloc).output().unwrap();
        assert!(out.status.success(), "{out:?}");
        let text = String::from_utf8(out.stdout).unwrap();
        let pairs = text.split_terminator('\0').map(|l| {
            let (k, v) = l.split_once('=').unwrap();
            (k.to_string(), v.to_string())
        });
        // Gate variables don't come from a session, and `ZEX_TEST_FULL=1` turns off all records.
        let gate = [
            "ZEX_TEST_FULL",
            "ZEX_TEST_MEMO",
            "ZEX_GATE",
            "ZEX_TEST_BUILDS",
        ];
        pairs
            .filter(|(k, _)| !gate.contains(&k.as_str()))
            .collect::<Vec<_>>()
    };
    let run = |env: &[(String, String)]| {
        let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (&**k, &**v)).collect();
        p.run_in("a", &env)
    };
    let one = suite("vi_VN.UTF-8", "Asia/Ho_Chi_Minh", "/one/bin", "0");
    assert_eq!(run(&one), is(true, "new new"));
    let two = suite("en_US.UTF-8", "America/New_York", "/two/bin", "1");
    assert_eq!(run(&two), is(true, "same same"));
    // Without the script, each of these makes it a different program, which is run.
    for (k, v) in [
        ("LANG", "vi_VN.UTF-8"),
        ("LC_CTYPE", "C"),
        ("TZ", "Asia/Ho_Chi_Minh"),
        ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin:/one/bin"),
        ("MallocNanoZone", "0"),
    ] {
        let mut env = one.clone();
        env.retain(|(n, _)| n != k);
        env.push((k.into(), v.into()));
        assert_eq!(run(&env), is(true, "new new"), "{k}");
    }
}

#[test]
fn a_program_that_failed_is_not_known() {
    let p = Place::new("failed");
    p.put("a.out", "something else\n");
    assert_eq!(p.run("a"), is(false, ""));
    assert_eq!(p.run("a"), is(false, ""));
    assert!(p.kept().is_empty());
}

#[test]
fn another_c_compiler_knows_nothing() {
    let p = Place::new("compiler");
    assert_eq!(p.run("a"), is(true, "new new"));
    let config = p.plan.join("plan");
    let text = fs::read_to_string(&config).unwrap();
    let tools = text.lines().nth(3).unwrap();
    let other = tools.replace(
        &tools[..4],
        if tools.starts_with("0000") {
            "1111"
        } else {
            "0000"
        },
    );
    fs::write(&config, text.replace(tools, &other)).unwrap();
    assert_eq!(p.run("a"), is(true, "new new"));
    // A C compiler that no longer matches the one `cc-store plan` recorded.
    let time = text.lines().nth(1).unwrap();
    fs::write(&config, text.replace(time, "1 1.1")).unwrap();
    assert_eq!(p.run("a"), is(true, "not not"));
    // Programs built by a different compiler than the one the plan was made for.
    fs::write(&config, &text).unwrap();
    assert_eq!(p.run_with("a", &[("CC", "/usr/bin/true")]), is(false, ""));
}

/// The C compiler that `CC` is compared with must be the one in the key.
#[test]
fn a_plan_of_another_c_compiler_is_refused() {
    let text = |tools: &str| format!("#!/usr/bin/false\ncc-plan program 1\ntools {tools}\nflag\n");
    let is = |text: &str, tools: &str| known::of_tools(text.as_bytes(), tools).is_ok();
    assert!(is(&text("ab12"), "ab12"));
    for other in ["ab13", "ab1", "ab123", ""] {
        assert!(!is(&text(other), "ab12"), "{other}");
    }
    assert!(!is(&text(""), ""));
    assert!(!is("tools ab12\n", "ab12"));
}

/// The part of `zex` that picks the flags when `CC` isn't set doesn't show in a program made
/// with `plan/cc`, so its source has to be in the key.
#[test]
fn another_way_to_start_the_compiler_knows_nothing() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("known-makers");
    let _ = fs::remove_dir_all(&dir);
    for c in ["zex_build", "zex_ccstore", "zex_cli"] {
        let part = Path::new("compiler").join(c).join("src");
        fs::create_dir_all(dir.join(&part)).unwrap();
        for f in programs::sorted_entries(&programs::root().join(&part)) {
            fs::copy(&f, dir.join(&part).join(f.file_name().unwrap())).unwrap();
        }
    }
    let same = known::makers(&dir);
    assert_eq!(same, known::makers(&programs::root()));
    let target = dir.join("compiler/zex_build/src/target.rs");
    let text = fs::read_to_string(&target).unwrap();
    let flag = "cc.args.extend([\"-arch\".to_string(), arch.to_string()]);";
    assert!(text.contains(flag));
    fs::write(&target, text.replacen(flag, "", 1)).unwrap();
    assert_ne!(same, known::makers(&dir));
    fs::write(&target, &text).unwrap();
    assert_eq!(same, known::makers(&dir));
    // A new file in a new folder.
    let new = dir.join("compiler/zex_cli/src/more");
    fs::create_dir(&new).unwrap();
    assert_eq!(same, known::makers(&dir));
    fs::write(new.join("a.rs"), "").unwrap();
    assert_ne!(same, known::makers(&dir));
}

#[test]
fn without_the_variable_nothing_is_known() {
    let p = Place::new("off");
    assert_eq!(p.run_with("a", &[("ZEX_TEST_KNOWN", "")]), is(true, ""));
    assert!(p.kept().is_empty());
}

#[test]
fn what_may_do_something_else_is_not_known() {
    let p = Place::new("unsettled");
    let programs = [
        (
            "time",
            "import std.time\nfc main() { time.sleep(1ms); print(1) }\n",
            "1\n",
        ),
        (
            "map",
            "fc main() {\n    fix m = {\"a\": 1}\n    print(m.len())\n}\n",
            "1\n",
        ),
        (
            "task",
            "fc f(): int { 1 }\nfc main() ! {\n    fix t = spawn f()\n    print(try t.wait())\n}\n",
            "1\n",
        ),
        ("words", "// unsafe\nfc main() { print(1) }\n", "1\n"),
    ];
    for (name, text, out) in programs {
        p.put(&format!("{name}.zex"), text);
        p.put(&format!("{name}.out"), out);
        for _ in 0..2 {
            assert_eq!(p.run(name), is(true, "not not"), "{name}");
        }
    }
    assert!(p.kept().is_empty());
}

#[test]
fn a_name_that_is_new_is_not_in_the_list() {
    let good =
        "zx_f_main_1(); zx_str_drop(s); zx_retain_00da932095dee87f(p); zx_satadd_u8(1, 2);\n\
                void c_1(void *) ZX_SYMBOL(\"free\");";
    assert_eq!(known::settled_c(good), Ok(()));
    for bad in [
        "zx_random(p, 4);",
        "zx_something_new();",
        "zx_retain_all(p);",
        "zx_now_i64();",
        "zx_hash_key[0]",
        "zx_print(__FILE__);",
        "int32_t rand(void) ZX_SYMBOL(\"rand\");",
        "int c(void) ZX_SYMBOL(\"getpid\");",
    ] {
        assert!(known::settled_c(bad).is_err(), "{bad}");
    }
}

/// `l` without its quoted parts.
fn without_text(l: &str) -> String {
    let (mut out, mut quote, mut taken) = (String::new(), None, false);
    for c in l.chars() {
        match quote {
            Some(_) if taken => taken = false,
            Some(_) if c == '\\' => taken = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == '"' || c == '\'' => quote = Some(c),
            None => out.push(c),
        }
    }
    out
}

/// Where the first `/*` of a line is that is outside a string and a character literal.
fn comment_start(l: &str) -> Option<usize> {
    let (mut quote, mut taken) = (None, false);
    let b = l.as_bytes();
    for (i, &c) in b.iter().enumerate() {
        match quote {
            Some(_) if taken => taken = false,
            Some(_) if c == b'\\' => taken = true,
            Some(q) if c == q => quote = None,
            Some(_) => {}
            None if c == b'"' || c == b'\'' => quote = Some(c),
            None if c == b'/' && b.get(i + 1) == Some(&b'*') => return Some(i),
            None => {}
        }
    }
    None
}

type Words = BTreeMap<String, BTreeSet<String>>;

/// The functions and macros of the runtime, each with the words it contains. A function starts
/// at the beginning of a line and ends with its closing brace.
fn functions(c: &str) -> Words {
    let of_word = |c: char| c.is_ascii_alphanumeric() || c == '_';
    let words = |s: &str| -> Vec<String> {
        let all = s.split(|c| !of_word(c)).filter(|w| !w.is_empty());
        all.map(String::from).collect()
    };
    let attribute = "__attribute__((";
    let mut all = Words::new();
    let (mut name, mut macro_name) = (String::new(), String::new());
    let (mut depth, mut body, mut comment) = (0, false, false);
    for l in c.lines() {
        // The comment is cut off before the text is: an apostrophe in a comment starts no
        // character literal, and must not hide the end of the comment.
        let (code, opens, closes) = match (comment, comment_start(l)) {
            (true, _) => ("", false, l.contains("*/")),
            (false, Some(at)) => (&l[..at], true, l[at..].contains("*/")),
            (false, None) => (l, false, false),
        };
        comment = (comment || opens) && !closes;
        let mut code = without_text(code).trim_end().to_string();
        while let Some((before, rest)) = code.split_once(attribute) {
            let after = rest.split_once("))").map_or("", |(_, a)| a);
            code = format!("{before}{}", after.trim_start());
        }
        let here = words(&code);
        if code.starts_with("#define ") {
            macro_name = here[1].clone();
        }
        if !macro_name.is_empty() {
            all.entry(macro_name.clone()).or_default().extend(here);
            if !code.ends_with('\\') {
                macro_name.clear();
            }
            continue;
        }
        if name.is_empty() && code.starts_with(|c: char| c.is_ascii_alphabetic()) {
            let Some((head, _)) = code.split_once('(') else {
                continue;
            };
            // `ZX_PARSE(zx_parse_float, ...)` defines functions.
            if head.starts_with("ZX_") && !head.contains(' ') {
                for w in &here[1..] {
                    all.entry(w.clone()).or_default().insert(here[0].clone());
                }
                continue;
            }
            name = words(head).pop().unwrap();
            (depth, body) = (0, false);
        }
        if name.is_empty() {
            continue;
        }
        all.entry(name.clone()).or_default().extend(here);
        depth += code.matches('{').count() as i64 - code.matches('}').count() as i64;
        body |= code.contains('{');
        if (body && depth == 0) || (!body && code.ends_with(';')) {
            name.clear();
        }
    }
    all
}

/// Nothing on the list may reach a system call whose answer varies.
#[test]
fn what_is_in_the_list_asks_the_system_nothing() {
    let outside = [
        "getentropy",
        "clock_gettime",
        "gettimeofday",
        "time",
        "getenv",
        "environ",
        "nanosleep",
        "poll",
        "open",
        "read",
        "getcwd",
        "mkdtemp",
        "nftw",
        "getpid",
        "rand",
        "syscall",
        "stat",
        "zx_hash_key",
    ];
    let of = |f: &str| fs::read_to_string(programs::root().join("runtime").join(f)).unwrap();
    let all = functions(&(of("zex_rt.h") + &of("zex_rt.c")));
    // Finds the path to the first of `outside` that is reached.
    let reaches = |from: &str| {
        let (mut seen, mut left) = (BTreeSet::new(), vec![from.to_string()]);
        while let Some(path) = left.pop() {
            let f = path.rsplit(' ').next().unwrap();
            // Picks the random key for hash tables, which no recorded program uses.
            if f == "start" || !seen.insert(f.to_string()) {
                continue;
            }
            // Waits, with a time limit, only while another thread holds a lock or ends the
            // program. Recorded programs have a single thread, as the check below confirms.
            if f == "may_wait" {
                continue;
            }
            for w in all.get(f).into_iter().flatten() {
                if outside.contains(&w.as_str()) {
                    return Some(format!("{path} {w}"));
                }
                if all.contains_key(w) {
                    left.push(format!("{path} {w}"));
                }
            }
        }
        None
    };
    // Check that the C reader really finds things.
    for f in [
        "zx_random",
        "zx_now_ms",
        "zx_sleep",
        "zx_temp_dir",
        "zx_open",
        "zx_read_line",
    ] {
        assert!(reaches(f).is_some(), "{f}");
    }
    assert!(all["start"].contains("getentropy"));
    assert!(reaches("zx_main").is_none() && all["may_wait"].contains("nanosleep"));
    assert!(!all.values().any(|w| w.contains("pthread_create")));
    // The runtime never uses the location of a C file.
    let files = programs::sorted_entries(&programs::root().join("runtime"));
    for f in files.iter().filter(|f| f.is_file()) {
        let c = fs::read_to_string(f).unwrap();
        assert!(!c.contains("__FILE") && !c.contains("__BASE_FILE__") && !c.contains("assert.h"));
    }
    // Types, and functions defined in the program's own C.
    let not_there = [
        "zx_code",
        "zx_dyn",
        "zx_fn",
        "zx_nothing",
        "zx_str",
        "zx_void",
        "zx_vt",
        "zx_run",
        "zx_give_back",
        "zx_last_back",
    ];
    for f in known::SAME_EACH_TIME {
        assert_eq!(all.contains_key(*f), !not_there.contains(f), "{f}");
        assert_eq!(reaches(f), None, "{f}");
    }
}
