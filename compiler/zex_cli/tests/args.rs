//! `zex` reads its arguments as text. One that isn't valid UTF-8 is an error with exit code 2,
//! not a panic (101), which `std::env::args` would cause.

#[cfg(unix)]
#[test]
fn an_argument_that_is_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::process::Command;

    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let cases: [&[&[u8]]; 4] = [
        &[b"check", b"\xffbad.zex"],
        &[b"run", b"--interp", b"p.zex", b"--", b"\xc3"],
        &[b"\xff"],
        &[b"fmt", b"ok.zex", b"\x80\x81"],
    ];
    for args in cases {
        let out = Command::new(env!("CARGO_BIN_EXE_zex"))
            .args(args.iter().map(|a| OsStr::from_bytes(a)))
            .current_dir(dir)
            .env("ZEX_HOME", dir.join("zex-args-home"))
            .output()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {err}");
        assert!(err.starts_with("error: argument "), "{args:?}: {err}");
        assert!(err.contains(") is not UTF-8"), "{args:?}: {err}");
        assert!(!err.contains("panicked"), "{args:?}: {err}");
    }
}

/// In a built program, `env.args` stops with the argument's number and how it begins, with
/// terminal control characters removed. `env.args_raw` returns every byte. A variable that isn't
/// UTF-8 is `none`, or an error from `env.require`.
#[cfg(unix)]
#[test]
fn a_program_with_an_argument_that_is_not_utf8() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    use std::process::Command;
    use zex_guard::Guarded;

    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("args_built");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("p.zex");
    std::fs::write(
        &src,
        r#"import std.env

fc main() {
    loop b in env.args_raw() {
        var s = ""
        loop i in 0..b.len() { s = "{s} {b[i]}" }
        print("[{s}]")
    }
    print(env.get("ZX_ODD") else "none")
    print(env.require("ZX_ODD") else { err.message() })
    print(env.args())
}
"#,
    )
    .unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_zex"))
        .arg("build")
        .arg(&src)
        .env("ZEX_TARGET_DIR", dir.join("target"))
        .guarded()
        .unwrap();
    let err = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{err}");
    let exe = String::from_utf8(built.stdout).unwrap();
    let run = |args: &[&[u8]]| {
        let o = Command::new(exe.trim())
            .args(args.iter().map(|a| OsStr::from_bytes(a)))
            .env("ZX_ODD", OsStr::from_bytes(b"\xff\xfe"))
            .guarded()
            .unwrap();
        (
            o.status.code(),
            String::from_utf8(o.stdout).unwrap(),
            String::from_utf8(o.stderr).unwrap(),
        )
    };
    let env = "none\nthe environment variable \"ZX_ODD\" is not valid UTF-8\n";

    let (code, out, err) = run(&[b"", "\u{e9}".as_bytes()]);
    assert_eq!((code, err.as_str()), (Some(0), ""));
    assert_eq!(out, format!("[]\n[ 195 169]\n{env}[\"\", \"\u{e9}\"]\n"));

    let (code, out, err) = run(&[b"ok", b"\xff\x1b[2J\xe2\x80\xaex"]);
    assert_eq!(code, Some(101), "{err}");
    assert_eq!(
        out,
        format!("[ 111 107]\n[ 255 27 91 50 74 226 128 174 120]\n{env}")
    );
    let want = "panic: argument 2 (\"\u{fffd}\\u{1b}[2J\\u{202e}x\") is not valid UTF-8\n";
    assert!(err.starts_with(want), "{err:?}");

    let long = [b"\xc3".as_slice(), &[b'a'; 5000]].concat();
    let (code, _, err) = run(&[&long]);
    assert_eq!(code, Some(101), "{err}");
    let want = format!("(\"\u{fffd}{}...\") is not valid", "a".repeat(63));
    assert!(err.contains(&want), "{err:?}");
}
