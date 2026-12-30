//! Stands in for `cc` but compiles nothing: each output is a text listing everything the real one
//! would be made from. The tests build a program this way first. If a program with the same text
//! has passed before, the real one needn't be built or run (`zex_cli/tests/common/known.rs`).
//!
//! An object's text has the flags, the environment, and the SHA-256 of the C file
//! and of every header next to it. A program's text has its flags and everything
//! its objects list. The C compiler, linker and SDK are a single hash, taken at
//! `set-up`. Anything we don't recognize is refused, and that program then counts
//! as unknown: a flag, a file somewhere else, C that `zex` didn't write.
//!
//! `zex` also checks how the compiler probes the stack. Those answers come from the
//! real compiler, each cached under a hash of the question.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::store::{put_all, stat, Key, ARCHS};
use zex_pkg::sha256;

/// Next to the program, and only when it's this one.
pub const CONFIG: &str = "plan";
const OBJECT: &str = "cc-plan object 1\n";
/// Running it by mistake gives an exit code instead of a shell interpreting it.
const PROGRAM: &str = "#!/usr/bin/false\ncc-plan program 1\n";

pub struct Plan {
    dir: PathBuf,
    real: PathBuf,
    stat: String,
    sdk: String,
    tools: String,
}

/// A parsed command line in which we recognized everything.
#[derive(Default)]
struct Asked<'a> {
    /// Everything except the names of files it reads and writes.
    flags: Vec<&'a str>,
    files: Vec<&'a str>,
    out: Option<&'a str>,
    deps: Option<&'a str>,
    how: Option<&'a str>,
}

/// Flags that name no file. Any other flag, or one with a path in it, means "unknown".
fn flag(w: &str) -> bool {
    let start = ["-O", "-g", "-W", "-std=", "-D", "-f", "-m"];
    let whole = ["-MD", "-static", "-lm", "-pthread"];
    let file = [
        "-fplugin",
        "-fprofile",
        "-fuse-ld",
        "-fmodule",
        "-gcc-toolchain",
    ];
    // `-framework` takes its name from the next word.
    !w.contains(['/', ','])
        && w != "-framework"
        && !file.iter().any(|f| w.starts_with(f))
        && (whole.contains(&w) || start.iter().any(|s| w.starts_with(s)))
}

impl<'a> Asked<'a> {
    fn read(words: &[&'a str]) -> Result<Asked<'a>, String> {
        let mut a = Asked::default();
        let mut words = words.iter().copied();
        while let Some(w) = words.next() {
            let mut next = || words.next().ok_or(format!("nothing after `{w}`"));
            match w {
                "-o" => a.out = Some(next()?),
                "-MF" => a.deps = Some(next()?),
                "-c" | "-S" => a.how = Some(w),
                "-arch" | "-MT" | "-mllvm" | "-Xlinker" => {
                    let v = next()?;
                    let good = match w {
                        "-arch" => ARCHS.contains(&v),
                        "-MT" => v == "o",
                        "-mllvm" => v.starts_with('-') && !v.contains(['/', ',']),
                        // Only the name the program gets signed with, in the next two words.
                        _ => v == "-final_output",
                    };
                    if !good || v.contains('/') {
                        return Err(format!("`{w} {v}` is not known"));
                    }
                    a.flags.extend([w, v]);
                    if v == "-final_output" {
                        let (again, name) = (next()?, next()?);
                        if again != "-Xlinker" || name.contains('/') || name.starts_with('@') {
                            return Err(format!("`{again} {name}` is not known"));
                        }
                        a.flags.extend([again, name]);
                    }
                }
                _ if w.starts_with('-') => match flag(w) {
                    true => a.flags.push(w),
                    false => return Err(format!("`{w}` is not known")),
                },
                _ if w.ends_with(".c") || w.ends_with(".o") => a.files.push(w),
                _ => return Err(format!("`{w}` is not known")),
            }
        }
        Ok(a)
    }
}

impl Plan {
    pub fn read(bin: &Path) -> Option<Plan> {
        let text = fs::read_to_string(bin.join(CONFIG)).ok()?;
        let l: Vec<&str> = text.lines().collect();
        let [real, stat, sdk, tools] = l[..] else {
            return None;
        };
        Some(Plan {
            dir: bin.into(),
            real: real.into(),
            stat: stat.into(),
            sdk: sdk.into(),
            tools: tools.into(),
        })
    }

    pub fn cc(&self, args: &[OsString]) -> i32 {
        match self.make(args) {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("cc-plan: {e}");
                1
            }
        }
    }

    fn make(&self, args: &[OsString]) -> Result<(), String> {
        if stat(&self.real).as_ref() != Some(&self.stat) {
            return Err("the C compiler is another one than at `set-up`".into());
        }
        let words: Option<Vec<&str>> = args.iter().map(|a| a.to_str()).collect();
        let words = words.ok_or("an argument is not UTF-8")?;
        if words == ["--version"] {
            let text = fs::read(self.dir.join("version")).map_err(|e| e.to_string())?;
            return io::stdout().write_all(&text).map_err(|e| e.to_string());
        }
        let a = Asked::read(&words)?;
        let out = Path::new(a.out.ok_or("no `-o`")?);
        let text = match a.how {
            Some("-S") => return self.answer(&a, args, out),
            Some(_) => self.object(&a)?,
            None => self.program(&a)?,
        };
        if let Some(d) = a.deps {
            let c = a.files.first().copied().unwrap_or_default();
            fs::write(d, format!("o: {c}\n")).map_err(|e| format!("{d}: {e}"))?;
        }
        fs::write(out, text).map_err(|e| format!("{}: {e}", out.display()))?;
        if a.how.is_none() {
            let mode = fs::Permissions::from_mode(0o755);
            fs::set_permissions(out, mode).map_err(|e| e.to_string())?;
        }
        Ok(())
    }

    /// Environment and flags, one per line; `{:?}` keeps each value on one line.
    fn head(&self, a: &Asked) -> String {
        let mut env: Vec<_> = std::env::vars_os()
            .filter(|(k, _)| !["TMPDIR", "HOME"].iter().any(|n| k == n))
            .filter(|(k, v)| !(k == "SDKROOT" && v == self.sdk.as_str()))
            .collect();
        env.sort();
        let mut s = String::new();
        for (k, v) in env {
            s += &format!("variable {k:?} {v:?}\n");
        }
        for f in &a.flags {
            s += &format!("flag {f:?}\n");
        }
        s
    }

    fn object(&self, a: &Asked) -> Result<String, String> {
        let [c] = a.files[..] else {
            return Err("not one file to compile".into());
        };
        let c = Path::new(c);
        let dir = c.parent().ok_or("a file without a folder")?;
        // `zex` writes a program's C to `gen.c/<program>/`, next to everything it includes.
        let above = dir.parent().and_then(Path::file_name);
        if c.extension().is_none_or(|e| e != "c") || above.is_none_or(|n| n != "gen.c") {
            return Err(format!("{}: not C that zex wrote", c.display()));
        }
        let mut beside: Vec<PathBuf> = fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|e| Some(e.ok()?.path()))
            .filter(|p| p.extension().is_some_and(|e| e == "h"))
            .collect();
        beside.sort();
        let mut s = OBJECT.to_string() + &self.head(a);
        for p in [c.to_path_buf()].iter().chain(&beside) {
            let b = fs::read(p).map_err(|e| format!("{}: {e}", p.display()))?;
            for l in b
                .split(|x| *x == b'\n')
                .filter_map(|l| std::str::from_utf8(l).ok())
            {
                let of = l.trim_start().strip_prefix('#').map(str::trim_start);
                let Some(of) = of.and_then(|l| l.strip_prefix("include")) else {
                    continue;
                };
                let of = of.trim();
                let here = of.strip_prefix('"').and_then(|o| o.split_once('"'));
                let known = match here {
                    Some((name, _)) => beside.iter().any(|b| b.file_name() == Some(name.as_ref())),
                    // From the SDK, which the tools hash covers.
                    None => of.starts_with('<') && !of.contains(".."),
                };
                if !known {
                    return Err(format!("{}: `#include {of}` is not known", p.display()));
                }
            }
            let name = p.file_name().unwrap_or_default();
            s += &format!("file {name:?} {} {}\n", b.len(), sha256::hex(&b));
        }
        Ok(s)
    }

    fn program(&self, a: &Asked) -> Result<String, String> {
        let mut s = format!("{PROGRAM}tools {}\n", self.tools) + &self.head(a);
        for o in &a.files {
            let text = fs::read_to_string(o).map_err(|e| format!("{o}: {e}"))?;
            if !text.starts_with(OBJECT) {
                return Err(format!("{o}: not an object of cc-plan"));
            }
            s += &text;
        }
        match a.files.len() {
            0 => Err("no objects".into()),
            _ => Ok(s),
        }
    }

    /// The real compiler's answer to a question about itself (`-S`).
    fn answer(&self, a: &Asked, args: &[OsString], out: &Path) -> Result<(), String> {
        let [c] = a.files[..] else {
            return Err("not one file to look at".into());
        };
        let text = fs::read(c).map_err(|e| format!("{c}: {e}"))?;
        let mut key = Key::default();
        for part in [self.tools.as_bytes(), self.head(a).as_bytes(), &text] {
            key.add(part);
        }
        let kept = self.dir.join("answers").join(key.done());
        if let Ok(b) = fs::read(&kept) {
            return fs::write(out, b).map_err(|e| format!("{}: {e}", out.display()));
        }
        let mut cc = Command::new(&self.real);
        cc.args(args);
        if std::env::var_os("SDKROOT").is_none_or(|v| v.is_empty()) {
            cc.env("SDKROOT", &self.sdk);
        }
        let done = cc.output().map_err(|e| e.to_string())?;
        let _ = io::stderr().write_all(&done.stderr);
        if !done.status.success() {
            return Err(format!("{}: {}", self.real.display(), done.status));
        }
        if done.stderr.is_empty() {
            let b = fs::read(out).map_err(|e| format!("{}: {e}", out.display()))?;
            let _ = put_all(&kept, &b);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flag_that_could_name_a_file_is_not_known() {
        for good in [
            "-O3",
            "-g0",
            "-Wall",
            "-Werror",
            "-std=c11",
            "-DZX_RELEASE",
            "-fexceptions",
            "-ffp-contract=off",
            "-fstack-check",
            "-mmacosx-version-min=11.0",
            "-MD",
            "-lm",
        ] {
            assert!(flag(good), "{good}");
        }
        for bad in [
            "-I",
            "-Iinc",
            "-L.",
            "-lz",
            "-include",
            "-isystem",
            "-fplugin=a.so",
            "-B.",
            "-x",
            "-fprofile-use=a",
            "-DX=\"a/b\"",
            "-Wl,-rpath,x",
            "-Wp,-include,a.h",
            "-fuse-ld=lld",
            "-specs=a",
            "-framework",
            "-E",
            "-v",
        ] {
            assert!(!flag(bad), "{bad}");
        }
    }

    #[test]
    fn a_word_that_is_not_known_ends_it() {
        for bad in [
            &["a.c", "-include", "b.h"][..],
            &["-arch", "mips"],
            &["-Xlinker", "-dead_strip"],
            &["-Xlinker", "-final_output", "-Xlinker", "a/b"],
            &["-mllvm", "-load=a/b"],
            &["@args"],
            &["a.a"],
            &["-o"],
        ] {
            assert!(Asked::read(bad).is_err(), "{bad:?}");
        }
        let words = [
            "-arch",
            "arm64",
            "a.o",
            "-o",
            "x",
            "-Xlinker",
            "-final_output",
            "-Xlinker",
            "x",
        ];
        let a = Asked::read(&words).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!((a.files, a.out), (vec!["a.o"], Some("x")));
        assert_eq!(a.flags.len(), 6);
    }
}
