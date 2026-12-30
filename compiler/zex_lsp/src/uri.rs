//! Conversion between `file:` URIs (RFC 8089) and paths.

use std::path::{Path, PathBuf};

/// The absolute path for a `file:` URI on this machine.
pub fn to_path(uri: &str) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_once("://")?;
    let (host, path) = rest.split_at(rest.find('/')?);
    let here = host.is_empty() || host.eq_ignore_ascii_case("localhost");
    if !scheme.eq_ignore_ascii_case("file") || !here || path.contains(['?', '#']) {
        return None;
    }
    let mut out = Vec::with_capacity(path.len());
    let mut b = path.bytes();
    while let Some(c) = b.next() {
        if c != b'%' {
            out.push(c);
            continue;
        }
        let mut digit = || char::from(b.next()?).to_digit(16);
        out.push((digit()? * 16 + digit()?) as u8);
    }
    let path = String::from_utf8(out).ok()?;
    (!path.contains('\0')).then(|| path.into())
}

pub fn of_path(path: &Path) -> String {
    let mut out = String::from("file://");
    for b in path.to_string_lossy().bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b.into());
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn there_and_back() {
        for (path, uri) in [
            ("/a/b-1.zex", "file:///a/b-1.zex"),
            (
                "/thư mục/a b%#?.zex",
                "file:///th%C6%B0%20m%E1%BB%A5c/a%20b%25%23%3F.zex",
            ),
        ] {
            assert_eq!(of_path(Path::new(path)), uri);
            assert_eq!(to_path(uri).unwrap(), Path::new(path));
        }
        assert_eq!(
            to_path("FILE://localhost/a%3ab").unwrap(),
            Path::new("/a:b")
        );
    }

    #[test]
    fn what_is_no_file_here() {
        for uri in [
            "untitled:Untitled-1",
            "git:/a.zex",
            "http://localhost/a.zex",
            "file://other/a.zex",
            "file://",
            "file:///a%",
            "file:///a%4",
            "file:///a%4x",
            "file:///a%é",
            "file:///a%00",
            "file:///a%ff",
            "file:///a?b",
            "",
        ] {
            assert_eq!(to_path(uri), None, "{uri}");
        }
    }
}
