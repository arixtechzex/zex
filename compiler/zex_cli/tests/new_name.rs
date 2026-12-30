//! When `zex new` rejects a package name, it states the whole rule, including the maximum
//! length. A name of 65 letters breaks only that part.

#[test]
fn a_name_too_long_is_refused_with_the_rule() {
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("zex-new-name");
    std::fs::create_dir_all(&dir).unwrap();
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["new", &"a".repeat(65)])
        .current_dir(&dir)
        .env("ZEX_HOME", dir.join("home"))
        .output()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(2), "{err}");
    assert!(err.contains("use 1 to 64 small letters"), "{err}");
    assert!(
        err.contains("app, std, core, build, alloc are taken"),
        "{err}"
    );
    assert!(!dir.join("a".repeat(65)).exists());
}

/// With `umask 002`, the directories of a new package still aren't group-writable, because zex
/// doesn't build in a `target/` that others can write. A stricter umask is respected, and an
/// existing directory isn't touched.
#[cfg(unix)]
#[test]
fn a_new_package_is_not_open_to_the_group() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("zex-new-modes");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mode = |n: &str| dir.join(n).metadata().unwrap().permissions().mode() & 0o777;
    let new = |umask: &str, name: &str| {
        let line = format!("umask {umask}; exec \"$0\" new {name}");
        std::process::Command::new("/bin/sh")
            .args(["-c", &line, env!("CARGO_BIN_EXE_zex")])
            .current_dir(&dir)
            .env("ZEX_HOME", dir.join("home"))
            .output()
            .unwrap()
            .status
            .code()
    };
    for (umask, name, want) in [
        ("002", "two", 0o755),
        ("000", "none", 0o755),
        ("077", "own", 0o700),
    ] {
        assert_eq!(new(umask, name), Some(0));
        assert_eq!(mode(name), want, "{name}");
        assert_eq!(mode(&format!("{name}/src")), want, "{name}/src");
        assert!(dir.join(name).join("src/main.zex").is_file());
    }
    let there = dir.join("there");
    std::fs::create_dir(&there).unwrap();
    std::fs::set_permissions(&there, std::fs::Permissions::from_mode(0o775)).unwrap();
    assert_eq!(new("002", "there"), Some(2));
    assert_eq!(mode("there"), 0o775);
    assert_eq!(std::fs::read_dir(&there).unwrap().count(), 0);
}
