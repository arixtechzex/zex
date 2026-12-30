//! Tests `<folder>/plan/<hash>/cc`, which compiles nothing and reports what a program
//! would be made from (`src/plan.rs`).
#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

struct Plan {
    dir: PathBuf,
    cc: PathBuf,
}

/// Runs `cc-store plan known` in `dir` and returns the C compiler it made.
fn plan(dir: &Path, cc: Option<&str>) -> PathBuf {
    let mut c = Command::new(env!("CARGO_BIN_EXE_cc-store"));
    let out = c.args(["plan", "known"]).args(cc).current_dir(dir).output();
    let out = out.unwrap();
    assert!(out.status.success(), "{out:?}");
    dir.join(String::from_utf8_lossy(&out.stdout).trim())
}

const C: &str = "#include \"rt.h\"\n#include <stdio.h>\nint main(void) { return ONE; }\n";

impl Plan {
    fn new(name: &str) -> Plan {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("ccplan-{name}"));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("gen.c/p")).unwrap();
        let cc = plan(&dir, None);
        let p = Plan { dir, cc };
        p.put("gen.c/p/a.c", C);
        p.put("gen.c/p/rt.h", "#define ONE 1\n");
        p
    }

    fn put(&self, name: &str, text: &str) {
        fs::write(self.dir.join(name), text).unwrap();
    }

    fn cc(&self, args: &[&str]) -> Output {
        let mut c = Command::new(&self.cc);
        c.args(args).current_dir(&self.dir).env_clear();
        c.env("PATH", "/usr/bin:/bin").output().unwrap()
    }

    /// What the program would be made from, or why that can't be determined.
    fn program(&self, flags: &[&str]) -> Result<String, String> {
        let c = [flags, &["-c", "gen.c/p/a.c", "-o", "a.o"]].concat();
        for args in [&c[..], &["a.o", "-o", "x", "-fstack-check"]] {
            let out = self.cc(args);
            if !out.status.success() {
                return Err(String::from_utf8_lossy(&out.stderr).into_owned());
            }
        }
        Ok(fs::read_to_string(self.dir.join("x")).unwrap())
    }
}

#[test]
fn everything_a_program_is_made_of_is_in_it() {
    let p = Plan::new("all");
    let first = p.program(&["-O0"]).unwrap();
    assert_eq!(p.program(&["-O0"]).as_ref(), Ok(&first));
    // It can't be mistaken for the real program.
    let run = Command::new(p.dir.join("x")).output().unwrap();
    assert_eq!((run.status.code(), run.stdout.len()), (Some(1), 0));
    // A change to the C, to a header next to it whether included or not, or to a flag.
    assert_ne!(p.program(&["-O1"]).unwrap(), first);
    p.put("gen.c/p/a.c", &C.replace("ONE", "TWO"));
    assert_ne!(p.program(&["-O0"]).unwrap(), first);
    p.put("gen.c/p/a.c", C);
    p.put("gen.c/p/rt.h", "#define ONE 2\n");
    assert_ne!(p.program(&["-O0"]).unwrap(), first);
    p.put("gen.c/p/rt.h", "#define ONE 1\n");
    p.put("gen.c/p/b.h", "\n");
    assert_ne!(p.program(&["-O0"]).unwrap(), first);
    fs::remove_file(p.dir.join("gen.c/p/b.h")).unwrap();
    assert_eq!(p.program(&["-O0"]), Ok(first));
}

#[test]
fn what_is_not_known_is_refused() {
    let p = Plan::new("refused");
    for flags in [
        &["-I", "inc"][..],
        &["-include", "b.h"],
        &["-DX=a/b"],
        &["-lz"],
        &["-E"],
    ] {
        let e = p.program(flags).unwrap_err();
        assert!(e.contains("is not known"), "{flags:?}: {e}");
    }
    for include in ["\"other.h\"", "\"../a.h\"", "NAME", "<../a.h>"] {
        p.put("gen.c/p/a.c", &C.replace("\"rt.h\"", include));
        let e = p.program(&[]).unwrap_err();
        assert!(e.contains("is not known"), "{include}: {e}");
    }
    // C code that `zex` didn't generate, and an object from another compiler.
    p.put("a.c", C);
    assert!(!p.cc(&["-c", "a.c", "-o", "a.o"]).status.success());
    p.put("a.o", "something\n");
    assert!(!p.cc(&["a.o", "-o", "x"]).status.success());
}

#[test]
fn questions_are_answered_by_the_real_one() {
    let p = Plan::new("answers");
    let version = Command::new("/usr/bin/cc")
        .arg("--version")
        .output()
        .unwrap();
    assert_eq!(p.cc(&["--version"]).stdout, version.stdout);
    p.put("q.c", "int f(void) { return 7; }\n");
    for _ in 0..2 {
        let out = p.cc(&["-O0", "-S", "q.c", "-o", "q.s"]);
        assert!(out.status.success(), "{out:?}");
        assert!(fs::read_to_string(p.dir.join("q.s"))
            .unwrap()
            .contains("_f:"));
        fs::remove_file(p.dir.join("q.s")).unwrap();
        let kept = fs::read_dir(p.cc.with_file_name("answers"))
            .unwrap()
            .count();
        assert_eq!(kept, 1);
    }
    // A different question gets a different answer.
    p.put("q.c", "int g(void) { return 7; }\n");
    assert!(p.cc(&["-O0", "-S", "q.c", "-o", "q.s"]).status.success());
    assert!(fs::read_to_string(p.dir.join("q.s"))
        .unwrap()
        .contains("_g:"));
}

/// Two runs can share a folder. A second run with another C compiler must not
/// overwrite what the first one is using.
#[test]
fn another_c_compiler_has_a_folder_of_its_own() {
    let p = Plan::new("two");
    let all = |cc: &Path| {
        ["cc", "plan", "version"].map(|n| {
            let f = cc.with_file_name(n);
            let time = fs::metadata(&f).unwrap().modified().unwrap();
            (fs::read(&f).unwrap(), time)
        })
    };
    let before = all(&p.cc);
    let first = p.program(&["-O0"]).unwrap();
    // The same compiler under another path counts as a different one.
    let real = String::from_utf8(before[1].0.clone()).unwrap();
    let real = Path::new(real.lines().next().unwrap());
    let other = p.dir.join("other-cc");
    let says = format!("#!/bin/sh\nexec '{}' \"$@\"\n", real.display());
    fs::write(&other, says).unwrap();
    fs::set_permissions(&other, fs::Permissions::from_mode(0o755)).unwrap();
    let cc = plan(&p.dir, other.to_str());
    assert_ne!(cc, p.cc);
    assert!(all(&p.cc) == before);
    assert_eq!(p.program(&["-O0"]).as_ref(), Ok(&first));
    // The same compiler again gives the same folder, which isn't rewritten.
    assert_eq!(plan(&p.dir, None), p.cc);
    assert!(all(&p.cc) == before);
    let p = Plan { cc, ..p };
    assert_ne!(p.program(&["-O0"]).unwrap(), first);
}
