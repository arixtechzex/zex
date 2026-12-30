//! Pages of a `std.ui.webview` app. `[ui]` in `zex.toml` names a directory, and the
//! build embeds its files in the program as a table of constants. At run time the
//! window serves that table and never reads the disk.
//!
//! We're strict about what goes in, because pages are served under the
//! app's own origin. The directory must be inside the package and not its
//! root. Any symlink is an error, even one pointing inside. Files and
//! directories whose name starts with `.` (`.env`, `.git`) are never
//! included. Every file needs an extension listed in [`MIME`], so
//! `zex.toml` and Zex source can't get in. The table is sorted by path, so
//! building twice gives the same bytes.

use std::fs;
use std::io::Read as _;
use std::path::{Component, Path};

use crate::Error;

/// Allowed page extensions and the type each is served as.
pub const MIME: &[(&str, &str)] = &[
    ("css", "text/css; charset=utf-8"),
    ("html", "text/html; charset=utf-8"),
    ("ico", "image/x-icon"),
    ("jpg", "image/jpeg"),
    ("js", "text/javascript; charset=utf-8"),
    ("json", "application/json"),
    ("mjs", "text/javascript; charset=utf-8"),
    ("png", "image/png"),
    ("svg", "image/svg+xml"),
    ("txt", "text/plain; charset=utf-8"),
    ("webp", "image/webp"),
    ("woff2", "font/woff2"),
];

/// Limits: number of files, bytes per file, bytes in total.
const MOST_FILES: usize = 4096;
const MOST_FILE: u64 = 16 << 20;
const MOST_ALL: u64 = 64 << 20;
/// Longest path in the table; the bridge reads it into a 1024-byte buffer.
const MOST_PATH: usize = 1000;

/// `[ui]` from `zex.toml`, with the files it names loaded.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct App {
    /// Sorted by path, no duplicates.
    pub assets: Vec<Asset>,
    /// `https://host[:port][/path]`: links the user clicks may open
    /// these in the browser.
    pub open: Vec<String>,
    /// `https://host[:port]`: additions to `connect-src` and `img-src`.
    pub connect: Vec<String>,
    pub img: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Asset {
    /// `index.html`, `js/app.js`.
    pub path: String,
    pub mime: &'static str,
    pub data: Vec<u8>,
}

fn err(code: &'static str, message: String) -> Error {
    Error::Ui { code, message }
}

/// Loads `[ui]` of the package in `pkg`; `dir` is as written in `zex.toml`.
pub fn read(
    pkg: &Path,
    dir: &str,
    open: &[String],
    connect: &[String],
    img: &[String],
) -> Result<App, Error> {
    let rel = Path::new(dir);
    let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
    if dir.is_empty() || !plain || dir.contains('\\') {
        return Err(err(
            "E1451",
            format!(
                "`[ui] dir = \"{dir}\"` of `zex.toml` must be a directory inside the package \
                 and not the package itself: a relative path with no `.` or `..`"
            ),
        ));
    }
    // Every directory on the way must be a real one, not a symlink.
    let mut at = pkg.to_path_buf();
    for c in rel.components() {
        let name = c.as_os_str().to_string_lossy();
        if name.starts_with('.') {
            return Err(err(
                "E1451",
                format!("`[ui] dir = \"{dir}\"`: a name that starts with `.` is never served"),
            ));
        }
        at.push(c);
        let m = fs::symlink_metadata(&at).map_err(|e| {
            err(
                "E1451",
                format!(
                    "`[ui] dir = \"{dir}\"`: cannot read `{}`: {e}",
                    at.display()
                ),
            )
        })?;
        if m.file_type().is_symlink() {
            return Err(symlink(&at));
        }
        if !m.is_dir() {
            return Err(err(
                "E1451",
                format!(
                    "`[ui] dir = \"{dir}\"`: `{}` is not a directory",
                    at.display()
                ),
            ));
        }
    }
    let mut assets = Vec::new();
    let mut total = 0;
    walk(&at, "", &mut assets, &mut total)?;
    assets.sort_by(|a: &Asset, b| a.path.as_bytes().cmp(b.path.as_bytes()));
    let check = |key: &str, list: &[String], path: bool| -> Result<Vec<String>, Error> {
        for u in list {
            if !https_address(u, path) {
                let form = if path {
                    "https://host[:port][/path]"
                } else {
                    "https://host[:port]"
                };
                return Err(err(
                    "E1454",
                    format!(
                        "`[ui] {key}` of `zex.toml`: `{u}` is not `{form}` (no `user@`, query, \
                         `%`, or other characters)"
                    ),
                ));
            }
        }
        Ok(list.to_vec())
    };
    Ok(App {
        assets,
        open: check("open", open, true)?,
        connect: check("connect", connect, false)?,
        img: check("img", img, false)?,
    })
}

fn symlink(p: &Path) -> Error {
    err(
        "E1452",
        format!(
            "`{}` is a symbolic link: the pages of `[ui]` are files and directories of the \
             package, and no link is followed",
            p.display()
        ),
    )
}

/// Adds the files under `dir`; their table paths start with `prefix`.
fn walk(dir: &Path, prefix: &str, out: &mut Vec<Asset>, total: &mut u64) -> Result<(), Error> {
    let cannot =
        |p: &Path, e: std::io::Error| err("E1451", format!("cannot read `{}`: {e}", p.display()));
    let mut entries = Vec::new();
    for e in fs::read_dir(dir).map_err(|e| cannot(dir, e))? {
        entries.push(e.map_err(|e| cannot(dir, e))?);
    }
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let raw = e.file_name();
        let Some(name) = raw.to_str() else {
            return Err(bad_name(&p));
        };
        if name.starts_with('.') {
            continue;
        }
        if name.is_empty() || !name.bytes().all(name_byte) {
            return Err(bad_name(&p));
        }
        let path = format!("{prefix}{name}");
        let m = fs::symlink_metadata(&p).map_err(|e| cannot(&p, e))?;
        if m.file_type().is_symlink() {
            return Err(symlink(&p));
        }
        if m.is_dir() {
            walk(&p, &format!("{path}/"), out, total)?;
            continue;
        }
        if !m.is_file() {
            return Err(err(
                "E1453",
                format!("`{}` is neither a file nor a directory", p.display()),
            ));
        }
        let ext = name.rsplit_once('.').map(|x| x.1).unwrap_or("");
        let Some(&(_, mime)) = MIME.iter().find(|m| m.0 == ext) else {
            let all: Vec<_> = MIME.iter().map(|m| m.0).collect();
            return Err(err(
                "E1453",
                format!(
                    "`{}`: a page of `[ui]` has one of these extensions: {}",
                    p.display(),
                    all.join(", ")
                ),
            ));
        };
        if path.len() > MOST_PATH || out.len() >= MOST_FILES {
            return Err(err(
                "E1455",
                format!(
                    "`{}`: more than {MOST_FILES} files, or a path of more than {MOST_PATH} bytes",
                    p.display()
                ),
            ));
        }
        // Check the open file itself: it may have changed since we looked at the path.
        let mut f = fs::File::open(&p).map_err(|e| cannot(&p, e))?;
        let fm = f.metadata().map_err(|e| cannot(&p, e))?;
        if more_names(&fm) {
            return Err(err(
                "E1452",
                format!(
                    "`{}` has more than one name (a hard link): the pages of `[ui]` are files of \
                     their own, so that no other file of the package can be served",
                    p.display()
                ),
            ));
        }
        if !fm.is_file() || fm.len() > MOST_FILE || *total + fm.len() > MOST_ALL {
            return Err(err(
                "E1455",
                format!(
                    "`{}`: a page has at most {} MiB, and all of them {} MiB",
                    p.display(),
                    MOST_FILE >> 20,
                    MOST_ALL >> 20
                ),
            ));
        }
        let mut data = Vec::new();
        (&mut f)
            .take(MOST_FILE + 1)
            .read_to_end(&mut data)
            .map_err(|e| cannot(&p, e))?;
        if data.len() as u64 != fm.len() {
            return Err(err(
                "E1455",
                format!("`{}` changed while it was read", p.display()),
            ));
        }
        *total += fm.len();
        out.push(Asset { path, mime, data });
    }
    Ok(())
}

/// Whether the file has another name somewhere, i.e. a hard link.
#[cfg(unix)]
fn more_names(m: &fs::Metadata) -> bool {
    std::os::unix::fs::MetadataExt::nlink(m) > 1
}

#[cfg(not(unix))]
fn more_names(_: &fs::Metadata) -> bool {
    false
}

fn name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-')
}

fn bad_name(p: &Path) -> Error {
    err(
        "E1453",
        format!(
            "`{}`: names of pages are made of `A-Z a-z 0-9 . _ -`",
            p.display()
        ),
    )
}

/// Accepts `https://host[:port][/path]`, or no path at all if `path` is false. This
/// is stricter than the bridge, so whatever passes here passes there.
pub fn https_address(u: &str, path: bool) -> bool {
    let Some(rest) = u.strip_prefix("https://") else {
        return false;
    };
    let (auth, p) = match rest.find('/') {
        Some(i) => rest.split_at(i),
        None => (rest, ""),
    };
    let (host, port) = match auth.split_once(':') {
        Some((h, p)) => (h, Some(p)),
        None => (auth, None),
    };
    let host_ok = !host.is_empty()
        && host.len() <= 253
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-');
    let port_ok = port.is_none_or(|p| {
        !p.is_empty()
            && p.len() <= 5
            && !p.starts_with('0')
            && p.bytes().all(|b| b.is_ascii_digit())
            && p.parse::<u32>().is_ok_and(|n| (1..=65535).contains(&n))
    });
    let path_ok = p.is_empty()
        || (path
            && p.len() <= 1024
            && p.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-')));
    host_ok && port_ok && path_ok
}

/// Generates the app's C file: the table, the lists and the window flags. `debug`
/// enables the Web Inspector, which release builds never have.
pub fn c_file(app: &App, debug: bool) -> String {
    let mut s = String::from(
        "/* Made by zex from `[ui]` of zex.toml. */\n\
         #include <stdint.h>\n#include <stdlib.h>\n#include <string.h>\n#include \"zex_wv.h\"\n\n",
    );
    // Emit the bytes as one string, which the C compiler stores as is; a list of
    // numbers costs it about 120 bytes of memory per byte. The array has no room
    // for the trailing zero.
    for (i, a) in app.assets.iter().enumerate() {
        if a.data.is_empty() {
            s.push_str(&format!("static const uint8_t zx_wv_d{i}[1] = {{0}};\n"));
            continue;
        }
        s.push_str(&format!(
            "static const uint8_t zx_wv_d{i}[{}] =",
            a.data.len()
        ));
        for (j, &b) in a.data.iter().enumerate() {
            if j % 64 == 0 {
                s.push_str(if j == 0 { "\n    \"" } else { "\"\n    \"" });
            }
            match b {
                b'"' | b'\\' | b'?' => s.push_str(&format!("\\{:03o}", b)),
                0x20..=0x7e => s.push(b as char),
                _ => s.push_str(&format!("\\{:03o}", b)),
            }
        }
        s.push_str("\";\n");
    }
    // Paths, types and addresses are printable ASCII without `"` or `\`.
    let quoted = |t: &str| format!("\"{t}\"");
    s.push_str("\nstatic const zx_wv_asset zx_wv_table[] = {\n");
    for (i, a) in app.assets.iter().enumerate() {
        s.push_str(&format!(
            "    {{{}, {}, zx_wv_d{i}, {}}},\n",
            quoted(&a.path),
            quoted(a.mime),
            a.data.len()
        ));
    }
    if app.assets.is_empty() {
        s.push_str("    {0, 0, 0, 0},\n");
    }
    s.push_str("};\n");
    let list = |s: &mut String, name: &str, l: &[String]| {
        s.push_str(&format!("static const char *const {name}[] = {{"));
        for u in l {
            s.push_str(&quoted(u));
            s.push_str(", ");
        }
        s.push_str("0};\n");
    };
    list(&mut s, "zx_wv_open", &app.open);
    list(&mut s, "zx_wv_connect", &app.connect);
    list(&mut s, "zx_wv_img", &app.img);
    s.push_str(&format!(
        "\n\
/* Gives the window its pages and lists: 0, or -1. */\n\
int32_t zx_wv_app_setup(zx_wv *w) {{\n\
    if (zx_wv_assets(w, zx_wv_table, {n}) != 0) {{\n\
        return -1;\n\
    }}\n\
    for (int i = 0; zx_wv_open[i] != 0; i++) {{\n\
        const char *u = zx_wv_open[i];\n\
        if (zx_wv_allow_open(w, (const uint8_t *)u, (int64_t)strlen(u)) != 0) {{\n\
            return -1;\n\
        }}\n\
    }}\n\
    for (int i = 0; zx_wv_connect[i] != 0; i++) {{\n\
        const char *u = zx_wv_connect[i];\n\
        if (zx_wv_allow_connect(w, (const uint8_t *)u, (int64_t)strlen(u)) != 0) {{\n\
            return -1;\n\
        }}\n\
    }}\n\
    for (int i = 0; zx_wv_img[i] != 0; i++) {{\n\
        const char *u = zx_wv_img[i];\n\
        if (zx_wv_allow_img(w, (const uint8_t *)u, (int64_t)strlen(u)) != 0) {{\n\
            return -1;\n\
        }}\n\
    }}\n\
    return 0;\n\
}}\n\
\n\
/* The flags of `zx_wv_new`. `ZEX_WV_HIDDEN=1` keeps the window off the screen,\n\
 * for tests: it gives nothing that the program could not do itself. */\n\
int32_t zx_wv_app_flags(void) {{\n\
    int32_t f = {inspect};\n\
    const char *h = getenv(\"ZEX_WV_HIDDEN\");\n\
    if (h != NULL && strcmp(h, \"1\") == 0) {{\n\
        f |= ZX_WV_HIDDEN;\n\
    }}\n\
    return f;\n\
}}\n",
        n = app.assets.len(),
        inspect = if debug { "ZX_WV_INSPECTABLE" } else { "0" },
    ));
    s
}

/// What the build cache needs to know about the app: everything that
/// goes into the C file.
pub fn key(app: &App) -> String {
    let mut s = format!(
        "ui {} {} {}",
        app.open.join(" "),
        app.connect.join(" "),
        app.img.join(" ")
    );
    for a in &app.assets {
        s.push_str(&format!(
            "\n{} {} {:016x}{:016x}",
            a.path,
            a.mime,
            crate::fnv(&a.data),
            crate::fnv(&[b".", &a.data[..]].concat())
        ));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_table() {
        let pkg = std::env::temp_dir().join(format!("zex_ui_table_{}", std::process::id()));
        let _ = fs::remove_dir_all(&pkg);
        for (p, t) in [
            ("ui/index.html", "<p>"),
            ("ui/a-c.js", "1"),
            ("ui/a/b.js", "2"),
            ("ui/.env", "SECRET"),
            ("ui/.git/x.js", "3"),
            ("ui/img/i.png", ""),
            ("zex.toml", "[package]"),
        ] {
            let f = pkg.join(p);
            fs::create_dir_all(f.parent().unwrap()).unwrap();
            fs::write(&f, t).unwrap();
        }
        let app = read(&pkg, "ui", &[], &[], &[]).unwrap();
        let paths: Vec<_> = app.assets.iter().map(|a| a.path.as_str()).collect();
        // `-` sorts before `/`: byte order, as the bridge expects.
        assert_eq!(paths, ["a-c.js", "a/b.js", "img/i.png", "index.html"]);
        assert_eq!(app.assets[3].mime, "text/html; charset=utf-8");
        assert_eq!(app.assets[3].data, b"<p>");
        let c = c_file(&app, false);
        assert!(c.contains("{\"a-c.js\", \"text/javascript; charset=utf-8\", zx_wv_d0, 1}"));
        assert!(c.contains("int32_t f = 0;"));
        assert!(c_file(&app, true).contains("int32_t f = ZX_WV_INSPECTABLE;"));
        assert!(!c.contains("SECRET"));
        // Reading twice gives the same result.
        assert_eq!(read(&pkg, "ui", &[], &[], &[]).unwrap(), app);
        let _ = fs::remove_dir_all(&pkg);
    }

    #[test]
    fn what_is_refused() {
        let pkg = std::env::temp_dir().join(format!("zex_ui_refused_{}", std::process::id()));
        let fresh = |files: &[(&str, &str)]| {
            let _ = fs::remove_dir_all(&pkg);
            for (p, t) in files {
                let f = pkg.join(p);
                fs::create_dir_all(f.parent().unwrap()).unwrap();
                fs::write(&f, t).unwrap();
            }
        };
        let code = |dir: &str, open: &[&str]| {
            let open: Vec<String> = open.iter().map(|s| s.to_string()).collect();
            match read(&pkg, dir, &open, &[], &[]) {
                Ok(_) => "ok",
                Err(Error::Ui { code, .. }) => code,
                Err(e) => panic!("{e:?}"),
            }
        };
        let base = [
            ("zex.toml", "[package]"),
            ("src/main.zex", "x"),
            ("ui/index.html", "<p>"),
            (".git/c.js", "x"),
        ];
        fresh(&base);
        for d in [
            ".",
            "",
            "../ui",
            "ui/../ui",
            "/tmp",
            "nowhere",
            ".git",
            "src/main.zex",
        ] {
            assert_eq!(code(d, &[]), "E1451", "{d}");
        }
        assert_eq!(code("ui", &[]), "ok");
        for name in [
            "zex.toml",
            "main.zex",
            "a.exe",
            "noext",
            "a b.html",
            "a%2e.html",
        ] {
            fresh(&base);
            fs::write(pkg.join("ui").join(name), "x").unwrap();
            assert_eq!(code("ui", &[]), "E1453", "{name}");
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            fresh(&base);
            symlink(pkg.join("ui/index.html"), pkg.join("ui/copy.html")).unwrap();
            assert_eq!(code("ui", &[]), "E1452");
            fresh(&base);
            symlink(pkg.join("src"), pkg.join("ui/src")).unwrap();
            assert_eq!(code("ui", &[]), "E1452");
            fresh(&base);
            symlink(pkg.join("ui"), pkg.join("pages")).unwrap();
            assert_eq!(code("pages", &[]), "E1452");
            // A hard link to a file outside the pages.
            fresh(&base);
            fs::hard_link(pkg.join("zex.toml"), pkg.join("ui/z.txt")).unwrap();
            assert_eq!(code("ui", &[]), "E1452");
        }
        fresh(&base);
        for bad in [
            "http://example.com",
            "https://example.com@evil.test",
            "https://*.example.com",
        ] {
            assert_eq!(code("ui", &[bad]), "E1454", "{bad}");
        }
        let _ = fs::remove_dir_all(&pkg);
    }

    #[test]
    fn the_bytes_in_c() {
        let app = App {
            assets: vec![Asset {
                path: "a.txt".into(),
                mime: "text/plain; charset=utf-8",
                data: b"\"\\?\n\0\xff*/ok".to_vec(),
            }],
            ..App::default()
        };
        let c = c_file(&app, false);
        assert!(
            c.contains("zx_wv_d0[10] =\n    \"\\042\\134\\077\\012\\000\\377*/ok\";"),
            "{c}"
        );
    }

    #[test]
    fn addresses() {
        for u in [
            "https://example.com",
            "https://example.com:8443",
            "https://example.com/docs/",
            "https://a-b.example.com/x_y.z",
        ] {
            assert!(https_address(u, true), "{u}");
        }
        for u in [
            "http://example.com",
            "https://",
            "https://example.com@evil.test",
            "https://user@example.com",
            "https://example.com:0",
            "https://example.com:65536",
            "https://example.com:08",
            "https://example.com:",
            "https://example.com/?q",
            "https://example.com/#f",
            "https://example.com/%2e",
            "https://[::1]",
            "HTTPS://example.com",
            "https://exa mple.com",
            "https://example.com\\@evil.test",
        ] {
            assert!(!https_address(u, true), "{u}");
        }
        assert!(!https_address("https://example.com/x", false));
        assert!(https_address("https://example.com", false));
    }
}
