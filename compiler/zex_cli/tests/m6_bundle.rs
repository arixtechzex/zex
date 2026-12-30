//! `zex bundle`: the macOS app with its `Info.plist`, signature
//! and minimum macOS version, the `.dmg`, and that no tool is
//! ever looked up in `PATH`.
#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const ZEX: &str = env!("CARGO_BIN_EXE_zex");

fn dir(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("m6_bundle/{name}"));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn write(p: impl AsRef<Path>, data: &[u8]) {
    fs::create_dir_all(p.as_ref().parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn zex(d: &Path, args: &[&str]) -> Command {
    let mut c = Command::new(ZEX);
    c.args(args).current_dir(d);
    for v in ["ZEX_TARGET_DIR", "ZEX_CFLAGS", "ZEX_LDFLAGS"] {
        c.env_remove(v);
    }
    c.env("ZEX_HOME", d.parent().unwrap().join("home"));
    c
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

#[track_caller]
fn ok(c: &mut Command) -> Output {
    let o = c.output().unwrap();
    assert!(o.status.success(), "{c:?}: {}", text(&o.stderr));
    o
}

#[track_caller]
fn fails(c: &mut Command, said: &[&str]) {
    let o = c.output().unwrap();
    let t = text(&o.stderr);
    assert_eq!(o.status.code(), Some(2), "{t}");
    for s in said {
        assert!(t.contains(s), "no `{s}` in:\n{t}");
    }
}

/// Generates a PNG of 64 by 64 pixels.
fn png() -> Vec<u8> {
    fn crc(b: &[u8]) -> u32 {
        let mut c = 0xffff_ffffu32;
        for &x in b {
            c ^= x as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xedb8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
        }
        !c
    }
    fn chunk(out: &mut Vec<u8>, t: &[u8], d: &[u8]) {
        out.extend((d.len() as u32).to_be_bytes());
        let mut td = t.to_vec();
        td.extend(d);
        out.extend(&td);
        out.extend(crc(&td).to_be_bytes());
    }
    // Stored deflate blocks, without compression.
    let (w, h) = (64u32, 64u32);
    let mut raw = Vec::new();
    for y in 0..h {
        raw.push(0);
        for x in 0..w {
            raw.extend([(x * 4) as u8, (y * 4) as u8, 128, 255]);
        }
    }
    let mut z = vec![0x78, 0x01];
    for (i, part) in raw.chunks(65535).enumerate() {
        let last = (i + 1) * 65535 >= raw.len();
        z.push(last as u8);
        z.extend((part.len() as u16).to_le_bytes());
        z.extend((!(part.len() as u16)).to_le_bytes());
        z.extend(part);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    z.extend(((b << 16) | a).to_be_bytes());
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    let mut ihdr = Vec::new();
    ihdr.extend(w.to_be_bytes());
    ihdr.extend(h.to_be_bytes());
    ihdr.extend([8, 6, 0, 0, 0]);
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &z);
    chunk(&mut out, b"IEND", &[]);
    out
}

fn package(d: &Path, bundle: &str) {
    write(
        d.join("zex.toml"),
        format!("[package]\nname = \"hello\"\nversion = \"0.2.0\"\n\n{bundle}").as_bytes(),
    );
    write(
        d.join("src/main.zex"),
        b"fc main() {\n    print(\"hi\")\n}\n",
    );
    write(d.join("icon.png"), &png());
}

fn tool(path: &str, args: &[&str]) -> String {
    let o = Command::new(path).args(args).output().unwrap();
    assert!(o.status.success(), "{path} {args:?}: {}", text(&o.stderr));
    text(&o.stdout) + &text(&o.stderr)
}

#[test]
fn an_app_and_its_disk_image() {
    let d = dir("app");
    package(
        &d,
        "[bundle]\nid = \"com.example.hello\"\nname = \"Hello <Zex> & co\"\nicon = \"icon.png\"\n",
    );
    ok(&mut zex(&d, &["bundle"]));
    let out = d.join("target/release/bundle");
    let app = out.join("Hello <Zex> & co.app");
    let plist = app.join("Contents/Info.plist");
    let p = plist.to_str().unwrap();
    tool("/usr/bin/plutil", &["-lint", p]);
    let get = |k: &str| {
        tool("/usr/bin/plutil", &["-extract", k, "raw", p])
            .trim()
            .to_string()
    };
    assert_eq!(get("CFBundleIdentifier"), "com.example.hello");
    assert_eq!(get("CFBundleName"), "Hello <Zex> & co");
    assert_eq!(get("CFBundleExecutable"), "hello");
    assert_eq!(get("CFBundleShortVersionString"), "0.2.0");
    assert_eq!(get("LSMinimumSystemVersion"), "11.0");
    assert_eq!(get("CFBundleIconFile"), "AppIcon");
    assert!(app.join("Contents/Resources/AppIcon.icns").is_file());
    // Ad hoc signature with the hardened runtime, and it verifies.
    let a = app.to_str().unwrap();
    tool("/usr/bin/codesign", &["--verify", "--deep", "--strict", a]);
    let shown = tool("/usr/bin/codesign", &["-dv", a]);
    assert!(shown.contains("Signature=adhoc"), "{shown}");
    assert!(shown.contains("runtime"), "{shown}");
    // The executable declares macOS 11 as its minimum version.
    let exe = app.join("Contents/MacOS/hello");
    let l = tool("/usr/bin/otool", &["-l", exe.to_str().unwrap()]);
    assert!(l.contains("minos 11.0"), "{l}");
    let o = Command::new(&exe).output().unwrap();
    assert_eq!(text(&o.stdout), "hi\n");
    let dmg = out.join("Hello <Zex> & co.dmg");
    let info = tool("/usr/bin/hdiutil", &["imageinfo", dmg.to_str().unwrap()]);
    assert!(info.contains("UDZO"), "{info}");
    tool("/usr/bin/hdiutil", &["verify", dmg.to_str().unwrap()]);
    // Without a Developer ID, Gatekeeper rejects the app, as expected.
    let o = Command::new("/usr/sbin/spctl")
        .args(["--assess", "--type", "execute", a])
        .output()
        .unwrap();
    assert!(!o.status.success());
    // Bundling again replaces the app and leaves nothing else next to it.
    ok(&mut zex(&d, &["bundle", "--no-dmg"]));
    let mut names: Vec<_> = fs::read_dir(&out)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    names.sort();
    assert_eq!(names, ["Hello <Zex> & co.app", "Hello <Zex> & co.dmg"]);
}

/// Tools of the same names placed first in `PATH` are never run.
#[test]
fn no_tool_comes_from_path() {
    let d = dir("path");
    package(
        &d,
        "[bundle]\nid = \"com.example.hello\"\nicon = \"icon.png\"\n",
    );
    let fake = d.join("fake");
    let mark = d.join("ran");
    for t in [
        "sips", "iconutil", "codesign", "hdiutil", "plutil", "ditto", "xcrun",
    ] {
        let s = fake.join(t);
        write(
            &s,
            format!("#!/bin/sh\necho {t} >> '{}'\nexit 0\n", mark.display()).as_bytes(),
        );
        fs::set_permissions(&s, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let path = format!(
        "{}:{}",
        fake.display(),
        std::env::var("PATH").unwrap_or_default()
    );
    ok(zex(&d, &["bundle"]).env("PATH", path));
    assert!(
        !mark.exists(),
        "{}",
        fs::read_to_string(&mark).unwrap_or_default()
    );
    let app = d.join("target/release/bundle/hello.app");
    tool(
        "/usr/bin/codesign",
        &["--verify", "--strict", app.to_str().unwrap()],
    );
}

#[test]
fn what_is_wrong() {
    let d = dir("wrong");
    for (bundle, code) in [
        ("", "E1400"),
        ("[bundle]\nname = \"x\"\n", "E1401"),
        ("[bundle]\nid = \"hello\"\n", "E1401"),
        ("[bundle]\nid = \"com.example.a b\"\n", "E1401"),
        ("[bundle]\nid = \"com..example\"\n", "E1401"),
        (
            "[bundle]\nid = \"com.example.x\"\nname = \"a/b\"\n",
            "E1402",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nname = \".hidden\"\n",
            "E1402",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nversion = \"1.x\"\n",
            "E1402",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nicon = \"../icon.png\"\n",
            "E1403",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nicon = \"/etc/hosts\"\n",
            "E1403",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nicon = \"src/main.zex\"\n",
            "E1403",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nicon = \"nowhere.png\"\n",
            "E1403",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nfile_types = [\"txt\"]\n",
            "E1406",
        ),
        (
            "[bundle]\nid = \"com.example.x\"\nurl_schemes = [\"hello\"]\n",
            "E1406",
        ),
    ] {
        package(&d, bundle);
        fails(&mut zex(&d, &["bundle"]), &[code]);
    }
    package(
        &d,
        "[bundle]\nid = \"com.example.x\"\nicon = \"link.png\"\n",
    );
    symlink(d.join("icon.png"), d.join("link.png")).unwrap();
    fails(&mut zex(&d, &["bundle"]), &["E1403", "symbolic link"]);
    fails(
        &mut zex(&d, &["bundle", "--target", "linux-x64"]),
        &["E1400"],
    );
    // Names that a tool would read as an option, or that display in reverse.
    for name in ["-verbose", "-help", "a\u{202e}gpj.app"] {
        package(
            &d,
            &format!("[bundle]\nid = \"com.example.x\"\nname = \"{name}\"\n"),
        );
        fails(&mut zex(&d, &["bundle"]), &["E1402"]);
    }
    // An icon that isn't a regular file is never opened (a FIFO would hang).
    package(
        &d,
        "[bundle]\nid = \"com.example.x\"\nicon = \"pipe.png\"\n",
    );
    let pipe = d.join("pipe.png");
    let _ = fs::remove_file(&pipe);
    tool("/usr/bin/mkfifo", &[pipe.to_str().unwrap()]);
    fails(&mut zex(&d, &["bundle"]), &["E1403", "not a file"]);
}

/// If something can't be made, it leaves nothing behind: neither the directory that was to
/// become the app nor the disk image. Other files there stay.
#[test]
fn what_fails_leaves_nothing() {
    let d = dir("left");
    package(
        &d,
        "[bundle]\nid = \"com.example.hello\"\nicon = \"icon.png\"\n",
    );
    let out = d.join("target/release/bundle");
    let names = || {
        let all = fs::read_dir(&out).unwrap().flatten();
        let mut v: Vec<_> = all
            .map(|e| text(e.file_name().as_encoded_bytes()))
            .collect();
        v.sort();
        v
    };
    write(out.join(".other.app.0.tmp/keep.txt"), b"keep");
    // It starts like a PNG file but isn't one, so `sips` fails.
    write(d.join("icon.png"), b"\x89PNG\r\n\x1a\nno picture");
    fails(&mut zex(&d, &["bundle"]), &["E1404"]);
    assert_eq!(names(), [".other.app.0.tmp"]);
    // The app is made, but something else is in the place of its disk image.
    write(d.join("icon.png"), &png());
    write(out.join("hello.dmg/keep.txt"), b"keep");
    fails(&mut zex(&d, &["bundle"]), &["E1404"]);
    assert_eq!(names(), [".other.app.0.tmp", "hello.app", "hello.dmg"]);
    for kept in [".other.app.0.tmp", "hello.dmg"] {
        assert_eq!(fs::read(out.join(kept).join("keep.txt")).unwrap(), b"keep");
    }
}

/// A link in `target` never redirects the app or the disk image.
#[test]
fn no_link_in_target_is_followed() {
    let d = dir("links");
    package(&d, "[bundle]\nid = \"com.example.hello\"\n");
    let victim = d.join("victim");
    write(victim.join("precious.txt"), b"keep");
    fs::create_dir_all(d.join("target/release")).unwrap();
    symlink(&victim, d.join("target/release/bundle")).unwrap();
    fails(&mut zex(&d, &["bundle"]), &["E1404", "symbolic link"]);
    assert_eq!(fs::read(victim.join("precious.txt")).unwrap(), b"keep");
    let mut left: Vec<_> = fs::read_dir(&victim)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["precious.txt"]);
    // The app itself is a link.
    fs::remove_file(d.join("target/release/bundle")).unwrap();
    fs::create_dir_all(d.join("target/release/bundle")).unwrap();
    symlink(&victim, d.join("target/release/bundle/hello.app")).unwrap();
    fails(&mut zex(&d, &["bundle"]), &["E1404", "symbolic link"]);
    assert_eq!(fs::read(victim.join("precious.txt")).unwrap(), b"keep");
    assert!(!victim.join("Contents").exists());
}
