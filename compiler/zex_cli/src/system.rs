//! Which Linux packages provide the header and library of a C library, used in "not
//! found" messages. Only covers libraries this project knows; for anything else the
//! package name would be a guess.

/// (library, header, install hint)
const KNOWN: [(&str, &str, &str); 1] = [(
    "sqlite3",
    "sqlite3.h",
    "install the development package of SQLite (apt: `libsqlite3-dev`, dnf: `sqlite-devel`, \
     pacman: `sqlite`)",
)];

/// Whether installing a package could help: only on Linux, and only when building
/// for this machine. (macOS ships SQLite in its SDK.)
pub fn here(target: Option<&str>) -> bool {
    cfg!(target_os = "linux") && target.is_none()
}

/// Install hint for a "library not found" message (E1102).
pub fn for_library(message: &str) -> Option<&'static str> {
    let missing = |lib: &str| message.starts_with(&format!("the C library `{lib}` was not found"));
    KNOWN.iter().find(|k| missing(k.0)).map(|k| k.2)
}

/// Install hint for a "header not found" message (E1201), in gcc's or clang's
/// wording. The missing header may be the one requested or one that it includes.
pub fn for_header(message: &str) -> Option<&'static str> {
    let missing = |h: &str| {
        message.contains(&format!("/{h}`: No such file"))
            || message.contains(&format!("cannot read `{h}`: No such file"))
            || message.contains(&format!("fatal error: {h}: No such file"))
            || message.contains(&format!("fatal error: '{h}' file not found"))
    };
    KNOWN.iter().find(|k| missing(k.1)).map(|k| k.2)
}

/// Prepends the install hint, if any, to `help`.
pub fn with(install: Option<&str>, help: Option<&str>) -> Option<String> {
    match (install, help) {
        (Some(i), Some(h)) => Some(format!("{i}; {h}")),
        (one, other) => one.or(other).map(String::from),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SQLITE: &str = "install the development package of SQLite (apt: `libsqlite3-dev`, \
                          dnf: `sqlite-devel`, pacman: `sqlite`)";

    #[test]
    fn only_a_library_that_is_known_has_a_package() {
        let said = |lib: &str| {
            format!("the C library `{lib}` was not found: looked for lib{lib}.so in the directories of `cc`")
        };
        assert_eq!(for_library(&said("sqlite3")), Some(SQLITE));
        for other in ["sqlite", "sqlite3x", "z", "own_sqlite3"] {
            assert_eq!(for_library(&said(other)), None, "{other}");
        }
        assert_eq!(
            for_library("`ZEX_LIB_DIRS` has `sqlite3`: each directory is an absolute path"),
            None
        );
    }

    #[test]
    fn only_a_header_that_is_known_and_missing_has_a_package() {
        for said in [
            "cannot read `/usr/include/sqlite3.h`: No such file or directory (os error 2)",
            "cannot read `sqlite3.h`: No such file or directory (os error 2)",
            "`cc` says:\na.h:1:10: fatal error: sqlite3.h: No such file or directory",
            "`cc` says:\na.h:1:10: fatal error: 'sqlite3.h' file not found",
        ] {
            assert_eq!(for_header(said), Some(SQLITE), "{said}");
        }
        for said in [
            "cannot read `/usr/include/zlib.h`: No such file or directory (os error 2)",
            "cannot read `/x/my_sqlite3.h`: No such file or directory (os error 2)",
            "cannot read `/x/sqlite3.h`: Permission denied (os error 13)",
            "`cc` says:\nsqlite3.h:1:10: fatal error: other.h: No such file or directory",
        ] {
            assert_eq!(for_header(said), None, "{said}");
        }
    }

    #[test]
    fn what_to_install_comes_first() {
        assert_eq!(with(Some("a"), Some("b")).as_deref(), Some("a; b"));
        assert_eq!(with(Some("a"), None).as_deref(), Some("a"));
        assert_eq!(with(None, Some("b")).as_deref(), Some("b"));
        assert_eq!(with(None, None), None);
    }
}
