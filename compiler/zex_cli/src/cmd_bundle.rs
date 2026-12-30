//! `zex bundle`: turns a package with a `[bundle]` section into a macOS app.
//!
//! Builds the program in release mode with `-mmacosx-version-min=11.0`,
//! lays out `<name>.app` with its `Info.plist` and icon, signs it ad hoc
//! and, if asked, wraps it in a `.dmg`. System tools are always run by
//! absolute path, with an argument list rather than a shell and with a
//! minimal environment of our own, so nothing in the user's `PATH` can
//! stand in for one of them.
//!
//! Error codes: `E1400`–`E1449`.

use std::ffi::OsStr;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use zex_check::Mode;
use zex_pkg::trust::{make_dirs, random_hex};
use zex_syntax::build::BuildCfg;

use crate::{open, take_bin, target_path, usage_error};

const SIPS: &str = "/usr/bin/sips";
const ICONUTIL: &str = "/usr/bin/iconutil";
const CODESIGN: &str = "/usr/bin/codesign";
const HDIUTIL: &str = "/usr/bin/hdiutil";
const PLUTIL: &str = "/usr/bin/plutil";

/// Oldest macOS the app runs on. Enforced at compile time.
const MIN_MACOS: &str = "11.0";

/// An error code and its message.
struct Wrong(&'static str, String);

fn wrong<T>(code: &'static str, msg: impl Into<String>) -> Result<T, Wrong> {
    Err(Wrong(code, msg.into()))
}

pub fn run(rest: &[String], pkgs: &zex_pkg::Options) -> u8 {
    let mut rest = rest.to_vec();
    let bin = match take_bin(&mut rest) {
        Ok(x) => x,
        Err(code) => return code,
    };
    let mut machine = None;
    let mut dmg = true;
    let mut paths = Vec::new();
    let mut i = 0;
    while i < rest.len() {
        match rest[i].as_str() {
            "--target" => {
                i += 1;
                machine = rest.get(i).cloned();
                if machine.is_none() {
                    return usage_error("`--target` takes macos-arm64 or macos-x64");
                }
            }
            "--no-dmg" => dmg = false,
            a if a.starts_with('-') => {
                return usage_error(&format!("unknown option `{a}` of `zex bundle`"))
            }
            a => paths.push(a.to_string()),
        }
        i += 1;
    }
    if paths.len() > 1 {
        return usage_error("`zex bundle` takes at most one package directory");
    }
    match bundle(paths.first(), bin.as_deref(), machine, dmg, pkgs) {
        Ok(()) => 0,
        Err(Ok(Wrong(code, msg))) => {
            eprintln!("error[{code}]: {msg}");
            2
        }
        Err(Err(code)) => code,
    }
}

/// The validated strings from `[bundle]`.
struct Info {
    id: String,
    name: String,
    version: String,
    icon: Option<PathBuf>,
}

fn bundle(
    path: Option<&String>,
    bin: Option<&str>,
    machine: Option<String>,
    dmg: bool,
    pkgs: &zex_pkg::Options,
) -> Result<(), Result<Wrong, u8>> {
    let for_mac = match &machine {
        Some(m) => m == "macos-arm64" || m == "macos-x64",
        None => cfg!(target_os = "macos"),
    };
    if !cfg!(target_os = "macos") || !for_mac {
        return Err(Ok(Wrong(
            "E1400",
            "`zex bundle` makes apps of macOS, on macOS: `--target` is macos-arm64 or macos-x64"
                .into(),
        )));
    }
    let target = open(&target_path(path), Mode::Run, pkgs).map_err(Err)?;
    let Some(p) = &target.package else {
        return Err(Ok(Wrong(
            "E1400",
            "`zex bundle` needs a package with `[bundle]` in its `zex.toml`".into(),
        )));
    };
    let info = info(&p.dir, &p.manifest).map_err(Ok)?;
    let main = target.one(bin).map_err(Err)?;
    let cfg = BuildCfg {
        release: true,
        ..BuildCfg::default()
    };
    let min = format!("-mmacosx-version-min={MIN_MACOS}");
    let built = crate::native::build_with(&target, &main, Mode::Run, cfg, machine, None, &[&min])
        .map_err(Err)?;
    // Goes next to the program in the cache. That's `target/<profile>/`, or
    // the cache under `ZEX_HOME` when `target/` isn't safe to use: we read
    // back what we pack.
    let out = built
        .exe
        .path
        .parent()
        .map(|d| d.join("bundle"))
        .ok_or(Ok(Wrong("E1404", "no directory for the app".into())))?;
    let made = (|| {
        no_links(&p.dir, &out, &built.exe.cache)?;
        let app = make_app(&out, &info, &main.0, &built.exe)?;
        eprintln!("    app: {}", app.display());
        if dmg {
            let d = make_dmg(&out, &info, &app)?;
            eprintln!("    dmg: {}", d.display());
        }
        Ok(())
    })();
    // With a temporary cache this directory holds the only copy of the app, so
    // keep it from being swept and tell the user, like `zex build` does. If
    // bundling failed, delete it.
    if let Some(dir) = built.exe.temp_dir() {
        if made.is_ok() {
            built.exe.keep();
            eprintln!(
                "note: the app is only in the temporary directory `{}`, and zex does not \
                 remove that directory: remove it yourself once the app is not needed",
                crate::said::name(dir)
            );
        } else {
            built.exe.done();
        }
    }
    made.map_err(Ok)
}

/// Makes sure we only delete and write inside the package: nothing from
/// `target` down to `out`, `out` included, may be a symlink, since a package
/// could ship one. (`target` itself is checked by the build.) Stops at
/// `cache`: the build has already vetted the path above it and accepts links
/// made by the user or root, such as `/var` above `TMPDIR` on macOS, or a
/// `ZEX_HOME` that is itself a link.
fn no_links(pkg: &Path, out: &Path, cache: &Path) -> Result<(), Wrong> {
    let mut at = out;
    while at != pkg && at != cache && at.file_name().is_some_and(|n| n != "target") {
        not_link(at)?;
        match at.parent() {
            Some(p) => at = p,
            None => break,
        }
    }
    Ok(())
}

/// Refuses a symlink, so we never delete or write through one.
fn not_link(p: &Path) -> Result<(), Wrong> {
    if fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()) {
        return wrong(
            "E1404",
            format!(
                "`{}` is a symbolic link: the app is made only in the directory of the package",
                p.display()
            ),
        );
    }
    Ok(())
}

fn info(dir: &Path, m: &zex_syntax::manifest::Manifest) -> Result<Info, Wrong> {
    if m.bundle.is_empty() {
        return wrong(
            "E1400",
            "`zex bundle` needs `[bundle]` with an `id` in `zex.toml`",
        );
    }
    let get = |k: &str| m.bundle.iter().find(|b| b.0 == k).map(|b| b.1.clone());
    for k in ["file_types", "url_schemes"] {
        if get(k).is_some() {
            return wrong(
                "E1406",
                format!("`[bundle] {k}` is not made into the app in this version"),
            );
        }
    }
    let Some(id) = get("id") else {
        return wrong(
            "E1401",
            "`[bundle]` needs an `id`, such as `com.example.notes`",
        );
    };
    let part_ok =
        |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if id.len() > 155 || id.split('.').count() < 2 || !id.split('.').all(part_ok) {
        return wrong(
            "E1401",
            format!("`[bundle] id = \"{id}\"`: an id is two or more parts of `A-Z a-z 0-9 -` joined by `.`, such as `com.example.notes`"),
        );
    }
    let name = get("name").unwrap_or_else(|| m.name.clone());
    let name_ok = !name.is_empty()
        && name.chars().count() <= 64
        && !name.starts_with('.')
        && !name.starts_with('-')
        && !name
            .chars()
            .any(|c| c.is_control() || bidi(c) || c == '/' || c == ':' || c == '\\');
    if !name_ok {
        return wrong(
            "E1402",
            format!("`[bundle] name = {name:?}`: a name has 1 to 64 characters, does not start with `.` or `-`, and has no `/`, `:`, `\\`, control character or mark of writing direction"),
        );
    }
    let version = get("version").unwrap_or_else(|| m.version.to_string());
    let nums: Vec<_> = version.split('.').collect();
    let version_ok = (1..=3).contains(&nums.len())
        && nums
            .iter()
            .all(|n| !n.is_empty() && n.len() <= 9 && n.bytes().all(|b| b.is_ascii_digit()));
    if !version_ok {
        return wrong(
            "E1402",
            format!("`[bundle] version = \"{version}\"`: a version is one to three numbers joined by `.`"),
        );
    }
    let icon = match get("icon") {
        None => None,
        Some(i) => Some(icon_file(dir, &i)?),
    };
    Ok(Info {
        id,
        name,
        version,
        icon,
    })
}

/// Bidirectional control characters. They can make a name display
/// as something else.
fn bidi(c: char) -> bool {
    matches!(
        c,
        '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// Path of the icon, a PNG inside the package. Symlinks are refused.
fn icon_file(dir: &Path, rel: &str) -> Result<PathBuf, Wrong> {
    let r = Path::new(rel);
    if rel.is_empty() || !r.components().all(|c| matches!(c, Component::Normal(_))) {
        return wrong(
            "E1403",
            format!("`[bundle] icon = \"{rel}\"` must be a file in the package: a relative path with no `.` or `..`"),
        );
    }
    let mut at = dir.to_path_buf();
    for c in r.components() {
        at.push(c);
        let m = fs::symlink_metadata(&at).or_else(|e| {
            wrong(
                "E1403",
                format!("`[bundle] icon`: cannot read `{}`: {e}", at.display()),
            )
        })?;
        if m.file_type().is_symlink() {
            return wrong(
                "E1403",
                format!("`[bundle] icon`: `{}` is a symbolic link", at.display()),
            );
        }
    }
    if !fs::symlink_metadata(&at).is_ok_and(|m| m.is_file()) {
        return wrong(
            "E1403",
            format!("`[bundle] icon`: `{}` is not a file", at.display()),
        );
    }
    let b = fs::read(&at)
        .or_else(|e| wrong("E1403", format!("cannot read `{}`: {e}", at.display())))?;
    if !b.starts_with(b"\x89PNG\r\n\x1a\n") || b.len() > 16 << 20 {
        return wrong(
            "E1403",
            format!(
                "`[bundle] icon`: `{}` is not a PNG file of at most 16 MiB",
                at.display()
            ),
        );
    }
    Ok(at)
}

/// Runs a system tool by absolute path, without a shell. Its environment is just a
/// fixed `PATH`, `HOME` and `TMPDIR`.
fn tool(path: &str, args: &[&OsStr], what: &str) -> Result<String, Wrong> {
    let mut c = Command::new(path);
    c.args(args).env_clear();
    c.env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin");
    for v in ["HOME", "TMPDIR"] {
        if let Some(x) = std::env::var_os(v) {
            c.env(v, x);
        }
    }
    let o = c
        .output()
        .or_else(|e| wrong("E1404", format!("cannot run `{path}` to {what}: {e}")))?;
    if !o.status.success() {
        let err = String::from_utf8_lossy(&o.stderr);
        let out = String::from_utf8_lossy(&o.stdout);
        return wrong(
            "E1404",
            format!(
                "`{path}` failed to {what}: {}",
                format!("{err}{out}").trim()
            ),
        );
    }
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

fn io<T>(what: &str, p: &Path, r: std::io::Result<T>) -> Result<T, Wrong> {
    r.or_else(|e| wrong("E1404", format!("cannot {what} `{}`: {e}", p.display())))
}

fn os(p: &Path) -> std::borrow::Cow<'_, OsStr> {
    zex_pkg::trust::path_arg(p)
}

/// Escapes text for XML.
fn xml(s: &str) -> String {
    let mut o = String::new();
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c => o.push(c),
        }
    }
    o
}

fn plist(info: &Info, exe: &str) -> String {
    let mut keys = vec![
        ("CFBundleDevelopmentRegion", "en".to_string()),
        ("CFBundleExecutable", exe.to_string()),
        ("CFBundleIdentifier", info.id.clone()),
        ("CFBundleInfoDictionaryVersion", "6.0".into()),
        ("CFBundleName", info.name.clone()),
        ("CFBundleDisplayName", info.name.clone()),
        ("CFBundlePackageType", "APPL".into()),
        ("CFBundleShortVersionString", info.version.clone()),
        ("CFBundleVersion", info.version.clone()),
        ("LSMinimumSystemVersion", MIN_MACOS.into()),
    ];
    if info.icon.is_some() {
        keys.push(("CFBundleIconFile", "AppIcon".into()));
    }
    let mut s = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n<dict>\n",
    );
    for (k, v) in keys {
        s.push_str(&format!(
            "\t<key>{k}</key>\n\t<string>{}</string>\n",
            xml(&v)
        ));
    }
    s.push_str("\t<key>NSHighResolutionCapable</key>\n\t<true/>\n");
    s.push_str("</dict>\n</plist>\n");
    s
}

/// Builds `<out>/<name>.app`. An existing app is replaced only once the new one is
/// complete and signed; on failure the staging directory is removed.
fn make_app(
    out: &Path,
    info: &Info,
    exe_name: &str,
    exe: &zex_build::Exe,
) -> Result<PathBuf, Wrong> {
    io("create", out, make_dirs(out, 0o755))?;
    let app = out.join(format!("{}.app", info.name));
    // Unguessable, freshly created names, so we never reuse something that was already there.
    let tmp = out.join(format!(".{}.app.{}.tmp", info.name, random_hex(12)));
    let mut b = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o755);
    io("create", &tmp, b.create(&tmp))?;
    let r = fill_app(&tmp, &app, out, info, exe_name, exe);
    if r.is_err() {
        // We just created this directory under a unique name, so it holds nothing else.
        // `remove_dir_all` deletes symlinks without following them.
        let _ = fs::remove_dir_all(&tmp);
    }
    r.map(|()| app)
}

/// Fills in `tmp`, signs it and renames it to `app`.
fn fill_app(
    tmp: &Path,
    app: &Path,
    out: &Path,
    info: &Info,
    exe_name: &str,
    exe: &zex_build::Exe,
) -> Result<(), Wrong> {
    let contents = tmp.join("Contents");
    let macos = contents.join("MacOS");
    let res = contents.join("Resources");
    for d in [&macos, &res] {
        io("create", d, make_dirs(d, 0o755))?;
    }
    let to = macos.join(exe_name);
    io("copy the program to", &to, exe.with(|p| fs::copy(p, &to)))?;
    let plist_path = contents.join("Info.plist");
    io(
        "write",
        &plist_path,
        fs::write(&plist_path, plist(info, exe_name)),
    )?;
    io(
        "write",
        &contents.join("PkgInfo"),
        fs::write(contents.join("PkgInfo"), "APPL????"),
    )?;
    tool(
        PLUTIL,
        &[OsStr::new("-lint"), &os(&plist_path)],
        "check Info.plist",
    )
    .map_err(|Wrong(_, m)| Wrong("E1405", m))?;
    if let Some(icon) = &info.icon {
        icns(icon, &res.join("AppIcon.icns"), out)?;
    }
    tool(
        CODESIGN,
        &[
            OsStr::new("--force"),
            OsStr::new("--sign"),
            OsStr::new("-"),
            OsStr::new("--options"),
            OsStr::new("runtime"),
            OsStr::new("--timestamp=none"),
            &os(tmp),
        ],
        "sign the app",
    )?;
    tool(
        CODESIGN,
        &[OsStr::new("--verify"), OsStr::new("--strict"), &os(tmp)],
        "check the signature",
    )?;
    not_link(app)?;
    if app.exists() {
        io("remove", app, fs::remove_dir_all(app))?;
    }
    io("move", app, fs::rename(tmp, app))
}

/// Generates `AppIcon.icns` from the PNG, in every size macOS wants.
fn icns(png: &Path, to: &Path, out: &Path) -> Result<(), Wrong> {
    let set = out.join(format!(".AppIcon.{}.iconset", random_hex(12)));
    io("create", &set, fs::create_dir(&set))?;
    let r = (|| {
        for (n, scale) in [
            (16, 1),
            (16, 2),
            (32, 1),
            (32, 2),
            (128, 1),
            (128, 2),
            (256, 1),
            (256, 2),
            (512, 1),
            (512, 2),
        ] {
            let px = (n * scale).to_string();
            let name = if scale == 1 {
                format!("icon_{n}x{n}.png")
            } else {
                format!("icon_{n}x{n}@2x.png")
            };
            let f = set.join(name);
            tool(
                SIPS,
                &[
                    OsStr::new("-s"),
                    OsStr::new("format"),
                    OsStr::new("png"),
                    OsStr::new("-z"),
                    OsStr::new(&px),
                    OsStr::new(&px),
                    &os(png),
                    OsStr::new("--out"),
                    &os(&f),
                ],
                "size the icon",
            )?;
        }
        tool(
            ICONUTIL,
            &[
                OsStr::new("-c"),
                OsStr::new("icns"),
                &os(&set),
                OsStr::new("-o"),
                &os(to),
            ],
            "make the icon",
        )
        .map(|_| ())
    })();
    let _ = fs::remove_dir_all(&set);
    r
}

/// Builds `<out>/<name>.dmg`: the app plus a link to `/Applications`.
fn make_dmg(out: &Path, info: &Info, app: &Path) -> Result<PathBuf, Wrong> {
    let stage = out.join(format!(".dmg.{}", random_hex(12)));
    let tmp = out.join(format!(".{}.{}.tmp.dmg", info.name, random_hex(12)));
    io("create", &stage, fs::create_dir(&stage))?;
    let r = (|| {
        let inside = stage.join(format!("{}.app", info.name));
        // `ditto` preserves the signature; it's the standard way to copy an app.
        tool("/usr/bin/ditto", &[&os(app), &os(&inside)], "copy the app")?;
        let link = stage.join("Applications");
        io(
            "link",
            &link,
            std::os::unix::fs::symlink("/Applications", &link),
        )?;
        let dmg = out.join(format!("{}.dmg", info.name));
        tool(
            HDIUTIL,
            &[
                OsStr::new("create"),
                OsStr::new("-quiet"),
                OsStr::new("-volname"),
                OsStr::new(&info.name),
                OsStr::new("-srcfolder"),
                &os(&stage),
                OsStr::new("-fs"),
                OsStr::new("HFS+"),
                OsStr::new("-format"),
                OsStr::new("UDZO"),
                &os(&tmp),
            ],
            "make the disk image",
        )?;
        not_link(&dmg)?;
        io("move", &dmg, fs::rename(&tmp, &dmg))?;
        Ok(dmg)
    })();
    let _ = fs::remove_dir_all(&stage);
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_in_xml() {
        assert_eq!(xml("a<b>&\"c'"), "a&lt;b&gt;&amp;&quot;c&apos;");
    }
}
