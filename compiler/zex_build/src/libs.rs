//! Locates the C libraries a program names (spec §39.2). We find each file
//! ourselves and pass the linker its absolute path, never `-l<name>`. The C
//! compiler glues the two together for the linker, and some names then turn into
//! linker options: `d_classic` becomes ld64's `-ld_classic`, and `azy_framework`
//! becomes `-lazy_framework`, which swallows the next word.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};

pub use zex_syntax::manifest::lib_name;

use crate::target::{self, Cc};

/// A library we found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lib {
    pub name: String,
    /// Always absolute.
    pub path: PathBuf,
    /// Hash of the file's contents. If it changes we relink, even if name, size and
    /// mtime are the same.
    pub hash: String,
    /// The file's stat ([`crate::stat_of`]). While it's unchanged we
    /// don't reread the file.
    pub stat: String,
}

/// The directories in `ZEX_LIB_DIRS`, split like `PATH`. An empty variable counts
/// as unset. Each directory must be absolute.
pub fn dirs() -> Result<Vec<PathBuf>, String> {
    split(&std::env::var_os("ZEX_LIB_DIRS").unwrap_or_default())
}

fn split(v: &OsStr) -> Result<Vec<PathBuf>, String> {
    if v.is_empty() {
        return Ok(Vec::new());
    }
    let dirs: Vec<PathBuf> = std::env::split_paths(v).collect();
    match dirs.iter().find(|d| !d.is_absolute()) {
        None => Ok(dirs),
        Some(d) => Err(format!(
            "`ZEX_LIB_DIRS` has `{}`: each directory is an absolute path",
            d.display()
        )),
    }
}

/// File names to try for `name` in each directory, in order. Shared
/// libraries come first (on macOS the `.tbd`, as in ld64); the macOS
/// SDK has some libraries only as `.a`. A static program can only take
/// a static library.
fn files(name: &str, mac: bool, fixed: bool) -> Vec<String> {
    let kinds: &[&str] = match (mac, fixed) {
        (true, _) => &["tbd", "dylib", "a"],
        (false, true) => &["a"],
        (false, false) => &["so", "a"],
    };
    kinds.iter().map(|k| format!("lib{name}.{k}")).collect()
}

/// Finds the libraries `names` for a program linked with `cc`, looking in
/// `ZEX_LIB_DIRS` first and then in the toolchain's own directories. Fails on the
/// first one that's missing, listing where we looked.
pub fn find(names: &[String], cc: &Cc, target: Option<&str>) -> Result<Vec<Lib>, String> {
    let dirs = dirs()?;
    let mut out: Vec<Lib> = Vec::new();
    for name in names {
        if out.iter().any(|l| l.name == *name) {
            continue;
        }
        // `None` for the math library, which zex links by itself (`Cc::link`).
        let Some(path) = one(name, &dirs, cc, target)? else {
            continue;
        };
        let (hash, stat) = crate::read_hash(&path)
            .ok_or_else(|| format!("the C library `{}` cannot be read", path.display()))?;
        out.push(Lib {
            name: name.clone(),
            path,
            hash,
            stat,
        });
    }
    Ok(out)
}

/// Whether the libraries we linked are still the same files with the same contents.
/// Looks each one up again, because a new file may have appeared in a directory
/// that's searched earlier.
pub fn same(libs: &[Lib], cc: &Cc, target: Option<&str>) -> bool {
    let Ok(dirs) = dirs() else {
        return libs.is_empty();
    };
    libs.iter().all(|l| {
        one(&l.name, &dirs, cc, target).is_ok_and(|p| p.as_ref() == Some(&l.path))
            && crate::same_text(&l.path, &l.hash, &l.stat)
    })
}

fn one(
    name: &str,
    dirs: &[PathBuf],
    cc: &Cc,
    target: Option<&str>,
) -> Result<Option<PathBuf>, String> {
    if !lib_name(name) {
        return Err(format!("`{name}` is not the name of a C library"));
    }
    let mac = target::is_macos(target);
    let files = files(name, mac, cc.link.iter().any(|l| l == "-static"));
    let in_dir = |d: &Path| files.iter().map(|f| d.join(f)).find(|p| p.is_file());
    if let Some(p) = dirs.iter().find_map(|d| in_dir(d)) {
        return Ok(Some(p));
    }
    let mut seen: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
    let found = if mac {
        let lib = cc.sdk_in_use().map(|s| s.join("usr/lib"));
        seen.push(match &lib {
            Some(d) => d.display().to_string(),
            None => "no SDK (`xcrun --show-sdk-path` names none)".into(),
        });
        lib.and_then(|d| in_dir(&d))
    } else {
        seen.push(format!("the directories of `{}`", cc.shown()));
        files.iter().find_map(|f| printed(cc, f))
    };
    if found.is_some() || cc.link.contains(&format!("-l{name}")) {
        return Ok(found);
    }
    Err(format!(
        "the C library `{name}` was not found: looked for {} in {}",
        files.join(", "),
        seen.join(", ")
    ))
}

/// Asks the C compiler for the file `f` in its own directories. If it can't find
/// it, it echoes the name back, which isn't an absolute path.
fn printed(cc: &Cc, f: &str) -> Option<PathBuf> {
    let out = cc
        .command()
        .arg(format!("-print-file-name={f}"))
        .output()
        .ok()?;
    let said = String::from_utf8(out.stdout).ok()?;
    let p = PathBuf::from(said.trim_end_matches('\n'));
    (out.status.success() && p.is_absolute() && p.is_file()).then_some(p)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lib_dirs_are_absolute() {
        let ok = |v: &str| split(OsStr::new(v));
        assert_eq!(ok(""), Ok(vec![]));
        assert_eq!(ok("/a:/b c"), Ok(vec!["/a".into(), "/b c".into()]));
        for bad in ["a", "./a", "/a:", ":/a", "/a::/b", "@t", "-L/a", "/a:b"] {
            assert!(ok(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn lib_files_by_target() {
        assert_eq!(
            files("z", true, false),
            ["libz.tbd", "libz.dylib", "libz.a"]
        );
        assert_eq!(files("z", false, false), ["libz.so", "libz.a"]);
        assert_eq!(files("z", false, true), ["libz.a"]);
    }

    /// No name reaches the toolchain as an option. Names that would form a linker
    /// option after `-l` are treated like any other library: not found.
    #[test]
    fn lib_names_that_are_options_are_not_found() {
        let cc = target::cc_for(None, false).unwrap();
        for name in ["d_classic", "azy_framework", "to_library", "ibrary-path"] {
            let e = find(&[name.into()], &cc, None).unwrap_err();
            assert!(e.contains("was not found"), "{e}");
        }
        for name in ["", "-x", "@x", ":libx.a", "a b", "a,b", "../x"] {
            let e = find(&[name.into()], &cc, None).unwrap_err();
            assert!(e.contains("is not the name"), "{e}");
        }
    }
}
