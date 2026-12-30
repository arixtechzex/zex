//! Checks the scripts in `tools/`. Some contain a Zex program of
//! their own, which nothing else reads. A change to the language
//! syntax can break such a program unnoticed, and the script then
//! stops before it has checked anything.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use zex_guard::Guarded;

mod common;

#[test]
fn the_programs_inside_the_scripts_are_programs() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tools_programs");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut seen = Vec::new();
    for e in std::fs::read_dir(root.join("tools")).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_none_or(|x| x != "sh") {
            continue;
        }
        let script = path.file_name().unwrap().to_str().unwrap().to_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        // `cat > "….zex" <<'END'`, the program, `END`.
        let mut lines = text.lines();
        while let Some(line) = lines.next() {
            if !line.contains(".zex\" <<'END'") {
                continue;
            }
            let program: Vec<&str> = lines.by_ref().take_while(|l| *l != "END").collect();
            let file = dir.join(format!("p{}.zex", seen.len()));
            std::fs::write(&file, program.join("\n") + "\n").unwrap();
            let out = Command::new(env!("CARGO_BIN_EXE_zex"))
                .arg("check")
                .arg(&file)
                .env("ZEX_HOME", dir.join("home"))
                .guarded()
                .unwrap();
            let err = String::from_utf8_lossy(&out.stderr);
            assert!(out.status.success(), "the program in {script}: {err}");
            seen.push(script.clone());
        }
    }
    assert!(seen.iter().any(|s| s == "ubsan.sh"), "found in {seen:?}");
}

#[test]
fn the_parts_of_the_programs_are_apart_and_the_whole() {
    for (said, is) in [
        ("0/1", Some((0, 1))),
        ("3/4", Some((3, 4))),
        ("63/64", Some((63, 64))),
        ("4/4", None),
        ("0/0", None),
        ("0/65", None),
        ("-1/4", None),
        ("+1/4", None),
        (" 1/4", None),
        ("1/4/4", None),
        ("1", None),
        ("/", None),
        ("99999999999999999999/4", None),
    ] {
        assert_eq!(common::shard_of(said), is, "{said:?}");
    }
    // The names of the programs in tests/attack.
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut names = BTreeSet::new();
    for e in std::fs::read_dir(root.join("tests/attack")).unwrap() {
        let path = e.unwrap().path();
        let group = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let text = std::fs::read_to_string(&path).unwrap();
        for part in text.split("//# ").skip(1) {
            names.insert(format!("{group}/{}", part.lines().next().unwrap()));
        }
    }
    assert!(names.len() > 1200, "{}", names.len());
    for n in 1..=16 {
        let mut of = vec![0; n];
        for name in &names {
            let parts: Vec<usize> = (0..n).filter(|i| common::in_shard(name, (*i, n))).collect();
            let [i] = parts[..] else {
                panic!("{name} is in the parts {parts:?} of {n}")
            };
            of[i] += 1;
        }
        // Every part must be near its fair share: the largest one sets the total time.
        let share = names.len() / n;
        assert!(
            of.iter().all(|k| *k * 4 > share * 3 && *k * 3 < share * 4),
            "{n}: {of:?}"
        );
    }
}

/// `SHARDED` in tools/run-tests.py must list the tests that call `of_shard`. `--shards` must
/// fail if the parts don't add up to the whole, or if a test file didn't run exactly once.
#[test]
fn the_script_knows_the_tests_that_run_in_parts() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let script = root.join("tools/run-tests.py");
    let text = std::fs::read_to_string(&script).unwrap();
    let (_, list) = text.split_once("\nSHARDED = {\n").unwrap();
    let (list, _) = list.split_once("\n}\n").unwrap();
    let mut listed = BTreeSet::new();
    let mut file = "";
    for (i, word) in list.split('"').enumerate() {
        match i % 2 {
            0 => {}
            _ if word.contains('/') => file = word,
            _ => drop(listed.insert(format!("{file} {word}"))),
        }
    }
    let mut called = BTreeSet::new();
    for e in std::fs::read_dir(root.join("compiler/zex_cli/tests")).unwrap() {
        let path = e.unwrap().path();
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        if path.extension().is_none_or(|x| x != "rs") || name == "tools" {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        for call in text.split("of_shard(\"").skip(1) {
            let test = call.split('"').next().unwrap();
            assert!(
                text.contains(&format!("\nfn {test}() {{")),
                "{name}: {test}"
            );
            called.insert(format!("zex_cli/{name} {test}"));
        }
    }
    assert_eq!(listed, called);
    assert!(called.len() > 8, "{called:?}");

    // Logs for three parts of every test: first correct, then wrong in each possible way.
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tools_shards");
    let tests: Vec<&str> = called
        .iter()
        .map(|c| c.split_once(' ').unwrap().1)
        .collect();
    let line = |i: usize, k: usize, of: usize, sum: u64, test: &str| {
        format!(
            "shard {i}/3: {k} of {of} programs, {sum:016x} of {:016x}, {test}\n",
            5
        )
    };
    // The sums 7, 2^64 - 4 and 2 wrap around to 5.
    let right = [(0, 2, 7), (1, 1, u64::MAX - 3), (2, 3, 2)];
    // The `files.txt` of each part. The first part built the workspace.
    let of: BTreeSet<&str> = called
        .iter()
        .map(|c| c.split_once(' ').unwrap().0)
        .collect();
    let files = |i: usize| {
        let mut all = String::new();
        if i == 0 {
            all += "whole\nis zex_cli/args\nran zex_cli/args 0/3\n";
        }
        for f in &of {
            all += &format!("is {f}\nran {f} {i}/3\n");
        }
        all
    };
    let says_of = |change: &dyn Fn(usize, String) -> String,
                   other: &dyn Fn(usize, String) -> String| {
        let _ = std::fs::remove_dir_all(&dir);
        for (i, k, sum) in right {
            let at = dir.join(format!("part-{i}"));
            std::fs::create_dir_all(&at).unwrap();
            let all: String = tests.iter().map(|t| line(i, k, 6, sum, t)).collect();
            std::fs::write(at.join("zex_cli-suite.log"), change(i, all)).unwrap();
            std::fs::write(at.join("files.txt"), other(i, files(i))).unwrap();
        }
        let out = Command::new("python3")
            .args(["-I", script.to_str().unwrap(), "--shards"])
            .arg(&dir)
            .guarded()
            .unwrap();
        let text = String::from_utf8_lossy(&out.stdout).into_owned();
        (out.status.code(), text)
    };
    let says = |change: &dyn Fn(usize, String) -> String| says_of(change, &|_, s| s);
    let (code, text) = says(&|_, s| s);
    assert_eq!(code, Some(0), "{text}");
    let right_files = format!("files: {}, each ran once", of.len() + 1);
    assert!(text.contains(&right_files), "{text}");
    assert_eq!(
        text.matches(": 2 + 1 + 3 = 6\n").count(),
        tests.len(),
        "{text}"
    );
    let red = |what: &str, change: &dyn Fn(usize, String) -> String| {
        let (code, text) = says(change);
        let one = text.matches("RED shards attack_tests: ").count() == 1;
        assert!(code == Some(1) && one, "{what}: {code:?}\n{text}");
    };
    let own = |s: String, f: &dyn Fn(&str) -> String| {
        let lines = s.lines().map(|l| match l.ends_with(" attack_tests") {
            true => f(l),
            false => format!("{l}\n"),
        });
        lines.collect::<String>()
    };
    let in_1 = |f: &'static dyn Fn(&str) -> String| {
        move |i: usize, s: String| if i == 1 { own(s, f) } else { s }
    };
    red("a part is not there", &in_1(&|_| String::new()));
    red("a part is there twice", &in_1(&|l| format!("{l}\n{l}\n")));
    red(
        "one program less",
        &in_1(&|l| l.replace(": 1 of", ": 0 of") + "\n"),
    );
    red(
        "another program",
        &in_1(&|l| l.replace("fffc of", "fffd of") + "\n"),
    );
    red(
        "of other programs",
        &in_1(&|l| l.replace("of 6 ", "of 7 ") + "\n"),
    );
    red(
        "another number of parts",
        &in_1(&|l| l.replace("1/3", "1/4") + "\n"),
    );
    red("no part at all", &|_, s| own(s, &|_| String::new()));

    let red_file = |why: &str, other: &dyn Fn(usize, String) -> String| {
        let (code, text) = says_of(&|_, s| s, other);
        let one = text.matches("RED ").count() == 1 && text.contains(&format!("RED files: {why}"));
        assert!(code == Some(1) && one, "{why}: {code:?}\n{text}");
    };
    red_file("zex_cli/args ran nowhere", &|_, s| {
        s.replace("ran zex_cli/args 0/3\n", "")
    });
    red_file("zex_cli/args ran 2 times: 0/3 0/3", &|_, s| {
        s.replace(
            "ran zex_cli/args 0/3\n",
            "ran zex_cli/args 0/3\nran zex_cli/args 0/3\n",
        )
    });
    red_file("zex_cli/suite ran 2 times: 0/3 2/3", &|_, s| {
        s.replace("ran zex_cli/suite 1/3\n", "")
    });
    red_file("zex_cli/suite ran 3 times: 0/3 0/3 2/3", &|_, s| {
        s.replace("ran zex_cli/suite 1/3\n", "ran zex_cli/suite 0/3\n")
    });
    red_file("no run built the workspace", &|_, s| {
        s.replace("whole\n", "")
    });
}

/// The compiler written in Zex must remain a program that this compiler accepts.
/// The test creates `src/embed.zex` itself, exactly as `selfhost/tools/embed.py`
/// would, so it doesn't need Python.
#[test]
fn the_compiler_in_zex_is_a_program() {
    let from = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../selfhost");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tools_selfhost");
    let _ = std::fs::remove_dir_all(&dir);
    let mut files = 0;
    for part in ["", "c", "src", "base", "base/src", "back", "back/src"] {
        std::fs::create_dir_all(dir.join(part)).unwrap();
        for e in std::fs::read_dir(from.join(part)).unwrap() {
            let e = e.unwrap();
            if e.path().is_file() && e.file_name() != "embed.zex" {
                std::fs::copy(e.path(), dir.join(part).join(e.file_name())).unwrap();
                files += usize::from(e.path().extension().is_some_and(|x| x == "zex"));
            }
        }
    }
    assert!(files > 80, "only {files} files of the compiler in Zex");
    let kept = from.join("lib-0x");
    let text = |path: &str| {
        let t = std::fs::read_to_string(kept.join(path)).unwrap();
        if !t.contains("\"\"\"") {
            return format!("r\"\"\"\n{t}\n\"\"\"\n");
        }
        let t = t.replace('\\', "\\\\").replace('{', "\\{");
        let t = t.replace("\"\"\"", "\\\"\\\"\\\"");
        format!("\"\"\"\n{t}\n\"\"\"\n")
    };
    let list = std::fs::read_to_string(kept.join("modules.txt")).unwrap();
    let rows: Vec<(&str, &str)> = list.lines().map(|l| l.split_once(' ').unwrap()).collect();
    let mut embed = format!("pub const LIB: [(str, str); {}] = [\n", rows.len());
    for (i, (name, _)) in rows.iter().enumerate() {
        embed += &format!("    (\"{name}\", LIB_{i}),\n");
    }
    embed += "]\n";
    for (i, (_, path)) in rows.iter().enumerate() {
        embed += &format!("const LIB_{i}: str = {}", text(path));
    }
    for (name, path) in [
        ("RT_H", "runtime/zex_rt.h"),
        ("RT_C", "runtime/zex_rt.c"),
        ("OS_C", "runtime/zex_os.c"),
        ("WV_H", "runtime/zex_wv.h"),
        ("WV_MACOS_M", "runtime/zex_wv_macos.m"),
        ("ERRORS_MD", "docs/ERRORS.md"),
    ] {
        embed += &format!("pub const {name}: str = {}", text(path));
    }
    std::fs::write(dir.join("src/embed.zex"), embed).unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_zex"))
        .arg("check")
        .arg(&dir)
        .env("ZEX_HOME", dir.join("home"))
        .guarded()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{err}");
}

/// Before running tests, `tools/run-tests.py` checks by zex's own rule whether zex would use the
/// folders they are in. If others can write a parent folder, as easily happens on Linux with
/// umask 002, about 140 tests fail without saying why.
#[cfg(unix)]
#[test]
fn a_folder_that_others_can_write_stops_the_script() {
    use std::os::unix::fs::PermissionsExt;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("tools_ways");
    let _ = std::fs::remove_dir_all(&dir);
    let made = |name: &str, mode: u32| {
        let d = dir.join(name);
        std::fs::create_dir_all(d.join("below")).unwrap();
        std::fs::set_permissions(&d, std::fs::Permissions::from_mode(mode)).unwrap();
        d.to_str().unwrap().to_owned()
    };
    let own = made("own", 0o755);
    // Like `/tmp`: everybody can write there, but not to other people's files.
    let shared = made("shared", 0o1777);
    let group = made("group", 0o775);
    let all = made("all", 0o757);
    let ways = |folders: &[String]| {
        let mut c = Command::new("python3");
        c.arg("-I").arg(root.join("tools/run-tests.py"));
        c.args(["--ways", &folders.join(",")]).current_dir(&root);
        if cfg!(debug_assertions) {
            c.arg("--debug");
        }
        let out = c.output().unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned();
        (
            out.status.code(),
            said,
            String::from_utf8_lossy(&out.stderr).into_owned(),
        )
    };
    let below = |d: &str| format!("{d}/below");
    // A folder that doesn't exist yet is fine if its parent is.
    let good = [
        own.clone(),
        below(&own),
        format!("{own}/new/newer"),
        shared.clone(),
        below(&shared),
    ];
    let (code, said, err) = ways(&good);
    assert_eq!((code, said.as_str()), (Some(0), ""), "{err}");
    for (bad, line) in [
        (
            &group,
            format!("the group of `{group}` can write to it (mode 0775)"),
        ),
        (&all, format!("anybody can write to `{all}` (mode 0757)")),
    ] {
        for asked in [bad.clone(), below(bad), format!("{bad}/new")] {
            let (code, said, err) = ways(&[own.clone(), asked.clone()]);
            assert_eq!(code, Some(2), "{asked}: {said}{err}");
            assert_eq!(said.trim_end(), format!("RED {asked}: {line}"), "{err}");
            assert!(err.contains("only you can write"), "{err}");
        }
    }
}
