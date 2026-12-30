//! Target machines, and finding a C compiler that can build for
//! each (spec §39.2).

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Mutex, OnceLock};

/// What `--target` accepts in this version. Others from spec §39.2 come later.
pub const NAMES: &[&str] = &["linux-x64", "linux-arm64", "macos-x64", "macos-arm64"];

/// In the language, but this version can't build for them.
const LATER: &[&str] = &[
    "windows-x64",
    "windows-arm64",
    "freebsd-x64",
    "wasm32",
    "cpanel",
];

/// The environment variables passed to the tools zex runs while building (the C compiler,
/// for compiling, linking and the `zex doctor` checks). Anything else could change what
/// the C code means behind the back of the E0805 allowlist: `CPATH`, `C_INCLUDE_PATH`,
/// `CCC_OVERRIDE_OPTIONS`, `COMPILER_PATH`, `GCC_EXEC_PREFIX`, `LIBRARY_PATH`. All `LC_*`
/// variables are passed too, and [`MAC_ENV`] on macOS (spec §39.2). A program started by
/// `zex run` gets the full environment.
pub const TOOL_ENV: &[&str] = &["PATH", "HOME", "TMPDIR", "LANG"];

/// Variables tools get in addition to [`TOOL_ENV`], on macOS only.
pub const MAC_ENV: &[&str] = &["SDKROOT", "DEVELOPER_DIR", "MACOSX_DEPLOYMENT_TARGET"];

/// A tool's environment: the variables in [`TOOL_ENV`], all that start with `LC_`,
/// and on macOS those in [`MAC_ENV`].
pub fn tool_env() -> Vec<(OsString, OsString)> {
    let mac: &[&str] = if cfg!(target_os = "macos") {
        MAC_ENV
    } else {
        &[]
    };
    let mut env = Vec::new();
    for (k, v) in std::env::vars_os() {
        let name = k.to_string_lossy();
        if TOOL_ENV.contains(&&*name) || mac.contains(&&*name) || name.starts_with("LC_") {
            // The C compiler puts its temporary files in `TMPDIR` and passes their paths to
            // the linker, where a relative one like `@t` would be taken for flags.
            let v = match name == "TMPDIR" {
                true => whole_path(Path::new(&v)).into(),
                false => v,
            };
            env.push((k, v));
        }
    }
    env
}

/// A command for the tool at `path`, with [`tool_env`] as its environment.
pub fn tool(path: impl AsRef<OsStr>) -> Command {
    let mut c = Command::new(path);
    c.env_clear().envs(tool_env());
    c
}

/// `TMPDIR` for a tool: made absolute, or prefixed with `./` if there's no working
/// directory, so that no path in it starts with `-` or `@` and gets taken for a flag
/// or a response file. Paths that zex itself passes as arguments (C files, objects,
/// `-o`, `-I`, files for the checks) go through [`zex_pkg::trust::path_arg`]
/// instead. It prefixes relative paths with `./` but doesn't make them absolute, so
/// that building in another directory gives the same result.
fn whole_path(p: &Path) -> PathBuf {
    if p.is_absolute() {
        return p.to_path_buf();
    }
    match std::env::current_dir() {
        Ok(d) if d.is_absolute() => d.join(p),
        _ => Path::new(".").join(p),
    }
}

/// Makes clang inline more. Profile-guided builds leave it
/// out (measured.rs).
pub const MORE_INLINE: [&str; 2] = ["-mllvm", "-inline-threshold=400"];

/// A C compiler, the arguments it always gets, and how it
/// identifies itself.
#[derive(Clone, Debug)]
pub struct Cc {
    pub path: String,
    pub args: Vec<String>,
    pub version: String,
    /// Its full version output, including its target and where it's installed.
    pub about: String,
    /// Extra arguments for linking.
    pub link: Vec<String>,
    /// macOS SDK, for a compiler we start without `xcrun`, which would have supplied it
    /// ([`resolved`]). The user's `SDKROOT` takes precedence.
    pub sdk: Option<String>,
}

impl Cc {
    pub fn command(&self) -> Command {
        let mut c = tool(&self.path);
        c.args(&self.args);
        if let Some(sdk) = &self.sdk {
            if std::env::var_os("SDKROOT").is_none_or(|v| v.is_empty()) {
                c.env("SDKROOT", sdk);
            }
        }
        c
    }

    /// The macOS SDK it uses: the user's `SDKROOT`, the one it was found with, or
    /// whatever `xcrun` says.
    pub fn sdk_in_use(&self) -> Option<PathBuf> {
        let set = std::env::var_os("SDKROOT").filter(|v| !v.is_empty());
        match (&self.sdk, set) {
            (Some(sdk), None) => Some(PathBuf::from(sdk)),
            _ => sdk(),
        }
    }

    pub fn is_clang(&self) -> bool {
        self.path == "zig" || self.version.contains("clang")
    }

    /// Flags for debug builds. At `-O0`, clang selects arm64 instructions with
    /// GlobalISel, whose "Localizer" pass is quadratic in the length of a block: a list
    /// literal with 4,000 records took 5.8 s, versus 0.28 s with the older selector.
    /// Other targets use the older one anyway.
    pub fn debug_flags(&self) -> Vec<&'static str> {
        let mut f = vec!["-O0", "-g"];
        if self.is_clang() {
            f.extend(["-mllvm", "-global-isel=0"]);
        }
        f
    }

    /// Flags for release builds: the fastest across all of `bench/`. By itself LLVM
    /// fully unrolls a loop only if the result stays under 300 instructions, and
    /// inlines a function only if it's smaller than 250, and Zex's runtime checks
    /// count towards both.
    pub fn release_flags(&self) -> Vec<&'static str> {
        let mut f = vec!["-DZX_RELEASE", "-O3"];
        if self.is_clang() {
            f.extend(["-mllvm", "-unroll-threshold=400"]);
            f.extend(MORE_INLINE);
        }
        f
    }

    /// Identifies the program: its path and [`crate::file_id`]. `None` if that depends
    /// on the directory it's started from.
    pub fn id(&self) -> Option<String> {
        let path = Path::new(&self.path);
        let found = if path.components().count() > 1 {
            path.to_path_buf()
        } else {
            let all = std::env::var_os("PATH")?;
            let mut all = std::env::split_paths(&all).map(|d| d.join(path));
            all.find(|p| p.is_file())?
        };
        if !found.is_absolute() {
            return None;
        }
        let real = found.canonicalize().ok()?;
        Some(format!("{} {}", real.display(), crate::file_id(&real)?))
    }

    /// Identifies the program in the key of everything built with it: its
    /// [`Cc::id`] or, if that depends on the directory it's started from, that
    /// directory plus `PATH`. Two `cc`s with the same version output still
    /// count as different.
    pub fn which(&self) -> String {
        self.id().unwrap_or_else(|| {
            let here = std::env::current_dir().unwrap_or_default();
            let path = std::env::var_os("PATH").unwrap_or_default();
            format!("{} from {} with {path:?}", self.path, here.display())
        })
    }

    /// As you'd type it.
    pub fn shown(&self) -> String {
        let mut s = self.path.clone();
        for a in &self.args {
            s.push(' ');
            s.push_str(a);
        }
        s
    }

    /// The program's file, looked up on `PATH` like the system does, with symlinks
    /// resolved: `cc` is only a name, this says which program it is.
    pub fn resolved(&self) -> Option<PathBuf> {
        let p = Path::new(&self.path);
        if self.path.contains('/') {
            return p.canonicalize().ok();
        }
        let path = std::env::var_os("PATH")?;
        std::env::split_paths(&path)
            .map(|d| d.join(p))
            .find(|f| f.is_file())
            .and_then(|f| f.canonicalize().ok())
    }

    /// The toolchain behind this compiler, besides its name and version: the
    /// program's file and, on macOS, `SDKROOT` and `DEVELOPER_DIR`, which
    /// select the headers and the compiler behind `/usr/bin/cc`. We trust them
    /// the way we trust `CC` (spec §39.2), but if any of them changes, the
    /// stack probe check runs again.
    pub fn toolchain(&self) -> String {
        let var = |k: &str| std::env::var_os(k).map(|v| v.to_string_lossy().into_owned());
        let file = self.resolved().map(|p| p.display().to_string());
        let mut s = format!("cc file: {}\n", file.as_deref().unwrap_or("(not found)"));
        if cfg!(target_os = "macos") {
            for k in ["SDKROOT", "DEVELOPER_DIR"] {
                s.push_str(&format!(
                    "{k}: {}\n",
                    var(k).as_deref().unwrap_or("(not set)")
                ));
            }
        }
        s
    }
}

/// Name of the host machine.
pub fn host() -> String {
    let os = std::env::consts::OS;
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        a => a,
    };
    format!("{os}-{arch}")
}

/// `build.os` and `build.arch` (spec §25.3) for a target in [`NAMES`].
pub fn os_arch(target: &str) -> Option<(&'static str, &'static str)> {
    Some(match target {
        "linux-x64" => ("linux", "x86_64"),
        "linux-arm64" => ("linux", "aarch64"),
        "macos-x64" => ("macos", "x86_64"),
        "macos-arm64" => ("macos", "aarch64"),
        _ => return None,
    })
}

/// Whether `target` (`None` means the host) is macOS.
pub fn is_macos(target: Option<&str>) -> bool {
    match target {
        Some(t) => t.starts_with("macos"),
        None => cfg!(target_os = "macos"),
    }
}

/// The flag that makes the C compiler touch each page of a frame larger than a
/// page, from the top down, so that a frame bigger than the guard below the stack
/// faults in the guard instead of writing into other memory. The second flag turns
/// that off, which lets us check that the first one has any effect. Apple's clang
/// calls `___chkstk_darwin` with `-fstack-check` and has no
/// `-fstack-clash-protection`.
pub fn probe_flags(target: Option<&str>) -> [&'static str; 2] {
    if is_macos(target) {
        ["-fstack-check", "-fno-stack-check"]
    } else {
        ["-fstack-clash-protection", "-fno-stack-clash-protection"]
    }
}

/// The macOS SDK in use, found the way the C compiler does.
pub fn sdk() -> Option<PathBuf> {
    let out = tool("xcrun").arg("--show-sdk-path").output().ok()?;
    let p = PathBuf::from(String::from_utf8(out.stdout).ok()?.trim());
    (out.status.success() && p.is_absolute()).then_some(p)
}

/// `path` with `args` if it runs, otherwise what's wrong with it.
fn ask(path: &str, args: &[&str], link: &[&str]) -> Result<Cc, String> {
    let version_arg = if path == "zig" {
        "version"
    } else {
        "--version"
    };
    let out = tool(path).arg(version_arg).output();
    let out = out.map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("`{path} {version_arg}`: {}", out.status));
    }
    let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
    let about = String::from_utf8_lossy(&out.stdout).into_owned();
    Ok(Cc {
        path: path.to_string(),
        args: own(args),
        version: about.lines().next().unwrap_or("").to_string(),
        about,
        link: own(link),
        sdk: None,
    })
}

fn probe(path: &str, args: &[&str], link: &[&str]) -> Option<Cc> {
    ask(path, args, link).ok()
}

/// Shown when there's no C compiler at all; `zex` then says how to get one.
pub const NO_CC: &str = "no C compiler found (tried cc, clang, gcc)";

/// First line of a C compiler record in ZEX_HOME.
const KEPT: &str = "zex cc 1";

/// Apple's `cc`, `clang` and `gcc` in `/usr/bin` launch the developer tools'
/// compiler through `xcrun`, which costs about 10 ms per file and per query.
/// On macOS we launch that compiler directly. Its path and version output
/// are cached in ZEX_HOME so that we don't have to ask again. We do ask
/// `name` again if there's no record, or if the launcher, `PATH`, the
/// variables in [`crate::shared::env`], the `xcode-select` choice or the
/// compiler itself has changed. Only Apple's own `/usr/bin/<name>` is
/// bypassed: another `cc` earlier in `PATH` could be `ccache`, which needs
/// its name. No effect on other systems.
fn resolved(name: &str, link: &[&str]) -> Option<Cc> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let path = std::env::var("PATH").ok()?;
    let shim = std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())?
        .canonicalize()
        .ok()?;
    // Apple's only. The user's own `cc` (ccache, or a wrapper that adds flags or logs
    // what it does) runs the way they set it up.
    if shim != Path::new("/usr/bin").join(name) {
        return None;
    }
    // The answer depends on which tools `xcrun` picks and on what affects their
    // output, so both are part of the key.
    let chosen = fs::read_link(SELECTED).unwrap_or_default();
    let env = format!("{}{}", crate::shared::env(), chosen.display());
    let head = format!(
        "{KEPT}\n{} {}\nPATH {:016x} {:016x}\n",
        shim.display(),
        crate::file_id(&shim)?,
        crate::fnv(&path),
        crate::fnv(&env)
    );
    let home = zex_pkg::Options::from_env().home;
    let file = crate::shared::kept_dir(&home, "cc").map(|d| d.join(format!("cc-{name}.txt")));
    let kept = file
        .as_ref()
        .and_then(|f| zex_pkg::trust::read_trusted(f).ok());
    let kept = kept.and_then(|b| String::from_utf8(b).ok());
    if let Some(rest) = kept.as_deref().and_then(|t| t.strip_prefix(&head)) {
        let mut lines = rest.splitn(4, '\n');
        let all = (lines.next(), lines.next(), lines.next(), lines.next());
        if let (Some(real), Some(id), Some(sdk), Some(about)) = all {
            let p = Path::new(real);
            let sdk = sdk
                .strip_prefix("SDKROOT ")
                .filter(|s| Path::new(s).is_dir());
            let same = crate::file_id(p).as_deref() == Some(id);
            if p.is_absolute() && same && sdk.is_some() && may_run(p) {
                let own = |v: &[&str]| v.iter().map(|s| s.to_string()).collect();
                return Some(Cc {
                    path: real.to_string(),
                    args: Vec::new(),
                    version: about.lines().next().unwrap_or("").to_string(),
                    about: about.to_string(),
                    link: own(link),
                    sdk: sdk.map(String::from),
                });
            }
        }
    }
    let asked = ask(name, &[], link).ok()?;
    // The compiler it launches must report the same version.
    let mut real = started_by(&asked)
        .and_then(|p| ask(p.to_str()?, &[], link).ok())
        .filter(|c| c.version == asked.version && c.is_clang())?;
    // Where `xcrun` would find headers and libraries. Ask without the user's
    // `SDKROOT`, which takes precedence when it's set.
    let out = tool("/usr/bin/xcrun")
        .arg("--show-sdk-path")
        .env_remove("SDKROOT")
        .output()
        .ok()?;
    let sdk = String::from_utf8(out.stdout).ok()?.trim().to_string();
    if !out.status.success() || !Path::new(&sdk).is_absolute() || !Path::new(&sdk).is_dir() {
        return None;
    }
    // Objects built with one SDK don't count for another.
    real.about.push_str(&format!("SDKROOT: {sdk}\n"));
    real.sdk = Some(sdk);
    if let (Some(f), Some(id), Some(sdk)) = (file, crate::file_id(Path::new(&real.path)), &real.sdk)
    {
        let text = format!("{head}{}\n{id}\nSDKROOT {sdk}\n{}", real.path, real.about);
        let _ = crate::shared::put(&f, text.as_bytes());
    }
    Some(real)
}

/// Whether we may run the compiler named in a cached record without
/// asking `cc` again. It must be a file that only root or the current
/// user could have put there or changed, inside the developer tools
/// `xcrun` would use.
fn may_run(p: &Path) -> bool {
    let Ok(real) = p.canonicalize() else {
        return false;
    };
    let Ok(m) = fs::symlink_metadata(&real) else {
        return false;
    };
    let mine = |u| u == 0 || is_me(u);
    zex_pkg::trust::judge(&m, false, mine).is_ok()
        && developer_dirs().iter().any(|d| real.starts_with(d))
}

#[cfg(unix)]
fn is_me(u: u32) -> bool {
    zex_pkg::trust::uid() == Some(u)
}

#[cfg(not(unix))]
fn is_me(_: u32) -> bool {
    false
}

/// Where `xcrun` looks for developer tools: `DEVELOPER_DIR`, the `xcode-select`
/// choice, or the default locations if nothing was chosen.
fn developer_dirs() -> Vec<PathBuf> {
    let set = std::env::var_os("DEVELOPER_DIR").filter(|d| !d.is_empty());
    let chosen = set
        .map(PathBuf::from)
        .or_else(|| fs::read_link(SELECTED).ok());
    let all = match chosen {
        Some(d) => vec![d],
        None => [
            "/Applications/Xcode.app/Contents/Developer",
            "/Library/Developer/CommandLineTools",
        ]
        .map(PathBuf::from)
        .to_vec(),
    };
    all.into_iter()
        .filter_map(|d| d.canonicalize().ok())
        .collect()
}

/// Where `xcode-select -s` stores its choice.
const SELECTED: &str = "/var/db/xcode_select_link";

/// The compiler Apple's `cc` launches, going by where it says it's installed.
fn started_by(cc: &Cc) -> Option<PathBuf> {
    let dir = cc
        .about
        .lines()
        .find_map(|l| l.strip_prefix("InstalledDir: "))?;
    let p = Path::new(dir.trim()).join("clang");
    (p.is_absolute() && p.is_file()).then_some(p)
}

/// C compiler for this machine: `$CC`, or the first of `cc`, `clang`, `gcc`.
/// Release builds prefer clang over another `cc` because it produces faster
/// programs. If the one in `$CC` doesn't run that's an error, since someone who
/// asked for a compiler doesn't want a different one.
pub fn find_cc(release: bool) -> Result<Cc, String> {
    // Outside macOS the math functions are in a separate library.
    let link: &[&str] = if cfg!(target_os = "macos") {
        &[]
    } else {
        &["-lm"]
    };
    // `CC` is one program with no arguments (E0805). The whole value is its path; we
    // never split it into words.
    let cc = std::env::var_os("CC").unwrap_or_default();
    let cc = cc.to_str().ok_or("the variable `CC` is not UTF-8")?;
    if !cc.is_empty() {
        return ask(cc, &[], link).map_err(|e| {
            format!("the C compiler in the variable `CC`, `{cc}`, does not run: {e}")
        });
    }
    let cc = ["cc", "clang", "gcc"]
        .iter()
        .find_map(|p| resolved(p, link).or_else(|| probe(p, &[], link)))
        .ok_or(NO_CC)?;
    if !release || cc.is_clang() {
        return Ok(cc);
    }
    Ok(resolved("clang", link)
        .or_else(|| probe("clang", &[], link))
        .unwrap_or(cc))
}

/// C compiler for `target` (`None` means the host), or what's
/// missing. Each is asked only once: on macOS that takes as long as
/// compiling a small file.
pub fn cc_for(target: Option<&str>, release: bool) -> Result<Cc, String> {
    type Known = HashMap<(Option<String>, bool), Result<Cc, String>>;
    static KNOWN: OnceLock<Mutex<Known>> = OnceLock::new();
    let known = KNOWN.get_or_init(Mutex::default);
    let key = (target.map(String::from), release);
    let mut known = known.lock().unwrap_or_else(|e| e.into_inner());
    let found = known
        .entry(key)
        .or_insert_with(|| look_for(target, release));
    found.clone()
}

fn look_for(target: Option<&str>, release: bool) -> Result<Cc, String> {
    let Some(t) = target else {
        let mut cc = find_cc(release)?;
        // Apple's compiler targets the architecture of the process that launched it. This
        // applies to `cc` itself and to one we found and launch directly.
        let cc_env = std::env::var("CC").unwrap_or_default();
        let found = cc_env.is_empty() || cc.path == "cc";
        if cfg!(target_os = "macos") && found && cc.args.is_empty() {
            let arch = match std::env::consts::ARCH {
                "aarch64" => "arm64",
                a => a,
            };
            cc.args.extend(["-arch".to_string(), arch.to_string()]);
        }
        return Ok(cc);
    };
    if LATER.contains(&t) {
        return Err(format!("this version of zex cannot build for `{t}` yet"));
    }
    if !NAMES.contains(&t) {
        return Err(format!(
            "unknown target `{t}`; this version builds for {}",
            NAMES.join(", ")
        ));
    }
    let (os, arch) = t.split_once('-').unwrap_or((t, ""));
    let arch = if arch == "x64" { "x86_64" } else { "aarch64" };
    if os == "macos" {
        if !cfg!(target_os = "macos") {
            return Err(format!("`{t}` can only be built on macOS"));
        }
        let mut cc = find_cc(release)?;
        let arch = if arch == "aarch64" { "arm64" } else { arch };
        cc.args.extend(["-arch".to_string(), arch.to_string()]);
        return Ok(cc);
    }
    // Linux programs are static, so they need a C library built for that. If there's
    // no other, use this machine's own.
    let triple = format!("{arch}-linux-musl");
    let gcc = format!("{triple}-gcc");
    let link = ["-static", "-lm"];
    let found = probe(&gcc, &[], &link)
        .or_else(|| {
            (host() == t)
                .then(|| probe("musl-gcc", &[], &link))
                .flatten()
        })
        .or_else(|| probe("zig", &["cc", "-target", &triple], &link));
    match found {
        Some(cc) => Ok(cc),
        None if host() == t => own_static(release),
        None => Err(format!("`{t}` needs `zig` or `{gcc}` on the PATH")),
    }
}

/// The C compiler of a Linux machine building for itself. Links statically if
/// the machine has the libraries for it, as most do. If not, we warn that the
/// program needs the C library of whatever machine it runs on. Same if a
/// signal kills the compiler; otherwise a linker that crashes on `-static`
/// would break every build.
fn own_static(release: bool) -> Result<Cc, String> {
    static FOUND: [OnceLock<Result<Cc, String>>; 2] = [OnceLock::new(), OnceLock::new()];
    let find = || {
        let (cc, warning) = static_or_not(find_cc(release)?);
        if let Some(w) = warning {
            eprintln!("{w}");
        }
        Ok(cc)
    };
    FOUND[usize::from(release)].get_or_init(find).clone()
}

/// `cc` with `-static`, or unchanged along with a warning.
fn static_or_not(cc: Cc) -> (Cc, Option<String>) {
    let mut fixed = cc.clone();
    fixed.link.insert(0, "-static".to_string());
    let Err(why) = crate::doctor::try_cc(&fixed, true) else {
        return (fixed, None);
    };
    let warning = format!(
        "warning: `{}` does not build a static program here ({why}); this one needs the C \
         library of the machine it runs on",
        cc.shown()
    );
    (cc, Some(warning))
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    /// Whatever stops the C compiler from making a static program, even a signal, we
    /// build without `-static` and warn with the reason.
    #[test]
    fn a_static_program_that_cannot_be_made_is_a_warning() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("zex-static-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sh = dir.join("cc");
        let ld = "echo 'collect2: fatal error: ld terminated with signal 11 [Segmentation \
                  fault], core dumped' >&2; exit 1";
        for (how, says) in [
            ("kill -KILL $$", "was stopped by SIGKILL"),
            (ld, "`ld`, which `"),
            ("echo 'ld: cannot find -lc' >&2; exit 1", "cannot find -lc"),
        ] {
            std::fs::write(&sh, format!("#!/bin/sh\n{how}\n")).unwrap();
            std::fs::set_permissions(&sh, std::fs::Permissions::from_mode(0o755)).unwrap();
            let cc = Cc {
                path: sh.display().to_string(),
                args: Vec::new(),
                version: String::new(),
                about: String::new(),
                link: vec!["-lm".into()],
                sdk: None,
            };
            let (got, warning) = static_or_not(cc);
            let w = warning.unwrap_or_default();
            assert_eq!(got.link, ["-lm"], "{how}");
            assert!(w.starts_with("warning: ") && w.contains(says), "{how}: {w}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
