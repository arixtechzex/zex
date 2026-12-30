//! Checks what a package says about where others come from. All of it could be
//! written by an attacker, and it ends up in arguments of `git` and in file names.

use zex_syntax::toml::secret;

/// Why `url` isn't a valid package address. The reason never quotes it.
pub fn check_url(url: &str) -> Result<(), String> {
    let no = |s: &str| Err(s.to_string());
    if url.len() > 1000 {
        return no("this address is too long");
    }
    let (user, host, path) = match url.split_once("://") {
        Some((scheme @ ("https" | "ssh"), rest)) => {
            let (who, path) = rest.split_once('/').unwrap_or((rest, ""));
            let (user, host) = match who.rsplit_once('@') {
                Some((u, h)) => (Some(u), h),
                None => (None, who),
            };
            if scheme == "https" && user.is_some() {
                return no("an address with `https` has no user and no password in it");
            }
            let (host, port) = host.split_once(':').unwrap_or((host, "1"));
            if !matches!(port.parse::<u16>(), Ok(1..)) || port.starts_with('+') {
                return no("the part before the first `/` is `host` or `host:port`");
            }
            (user, host, path)
        }
        Some(_) => return no("only `https://` and `ssh://` are accepted"),
        None => {
            let parts = url
                .split_once(':')
                .and_then(|(who, path)| who.rsplit_once('@').map(|(u, h)| (u, h, path)));
            let Some((user, host, path)) = parts else {
                return no("an address is `https://...` or `ssh://...`");
            };
            (Some(user), host, path.strip_prefix('/').unwrap_or(path))
        }
    };
    if user.is_some_and(|u| u.contains(':')) {
        return no("an address has no password in it");
    }
    // A leading `-` in any of them could be taken as an option by `ssh`.
    let word = |s: &str, more: &str| {
        let ok = |c: char| c.is_ascii_alphanumeric() || more.contains(c);
        !s.is_empty() && !s.starts_with('-') && s.chars().all(ok)
    };
    if user.is_some_and(|u| !word(u, "-._")) {
        return no("the user is made of letters, digits and `-._`");
    }
    if !word(host, "-.") || host.split('.').any(str::is_empty) {
        return no("the host is made of letters, digits and `-.`");
    }
    for p in path.split('/') {
        if p == "." || p == ".." || !word(p, "-._~+") {
            return no("the path has parts of letters, digits and `-._~+`, with one `/` between");
        }
    }
    Ok(())
}

/// Checks a tag before anything else is done with it.
pub fn check_tag(tag: &str) -> Result<(), String> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "-._+/".contains(c);
    if tag.is_empty() || tag.len() > 200 || tag.starts_with('-') || !tag.chars().all(ok) {
        return Err("a tag is made of letters, digits and `-._+/`, and starts with no `-`".into());
    }
    Ok(())
}

/// Requires a full commit id. A short one can become ambiguous later.
pub fn check_rev(rev: &str) -> Result<(), String> {
    if !is_hex(rev, 40) && !is_hex(rev, 64) {
        return Err("a commit is written in full: 40 or 64 digits from `0` to `f`".into());
    }
    Ok(())
}

/// Why `path` isn't valid in `path = "..."`.
pub fn check_path(path: &str) -> Result<(), String> {
    if path.is_empty() || path.len() > 1000 {
        return Err("a `path` is the name of a directory".into());
    }
    if path.starts_with('/') || path.contains([':', '\\']) || path.chars().any(char::is_control) {
        return Err("a `path` starts at this `zex.toml` and has `/` between its parts".into());
    }
    Ok(())
}

/// Whether `s` is `n` lowercase hex digits.
pub fn is_hex(s: &str, n: usize) -> bool {
    s.len() == n && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// The address without the user part, for messages.
pub fn shown(url: &str) -> String {
    match secret(url) {
        Some((a, b)) => format!("{}{}", &url[..a], &url[b + 1..]),
        None => url.to_string(),
    }
}

/// Removes the part before the `@` from each address in the text, because it may be
/// a password, and everything that could affect the terminal.
pub fn scrub(text: &str) -> String {
    let lines = text.lines().map(|l| {
        let l: String = l.chars().filter(|c| !c.is_control()).collect();
        shown(&l)
    });
    lines.collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;
    use zex_syntax::toml::stars;

    #[test]
    fn addresses() {
        for s in [
            "https://example.com/zex/markdown",
            "https://example.com:8443/~me/a.git",
            "ssh://git@example.com/a/b",
            "ssh://example.com:22/a",
            "git@example.com:a/b.git",
            "git@example.com:/srv/a",
        ] {
            assert_eq!(check_url(s), Ok(()), "{s}");
        }
        for s in [
            "",
            "a",
            "/srv/a",
            "../a",
            "example.com:a",
            "http://example.com/a",
            "git://example.com/a",
            "file:///srv/a",
            "HTTPS://example.com/a",
            "ext::sh -c touch% /tmp/x",
            "ext::https://example.com/a",
            "fd::17/a",
            "--upload-pack=touch /tmp/x",
            "-u@example.com:a",
            "ssh://-oProxyCommand=x/a",
            "ssh://git@-oProxyCommand=x/a",
            "git@-oProxyCommand=x:a",
            "git@example.com:-a",
            "git@example.com:",
            "https://example.com",
            "https://example.com/",
            "https://example.com/a/",
            "https://example.com//a",
            "https://example.com/../a",
            "https://example.com/a b",
            "https://example.com/a\n",
            "https://example.com/a\0",
            "https://example.com/%2e%2e",
            "https://example.com/a?token=1",
            "https://example.com/a#b",
            "https://example.com:0/a",
            "https://example.com:+1/a",
            "https://example.com:99999/a",
            "https://exa..mple/a",
            "https://user@example.com/a",
            "https://user:s3cret@example.com/a",
            "https://user:s3/cret@example.com/a",
            "ssh://user:s3cret@example.com/a",
            "user:s3cret@example.com:a",
            "https://éxample.com/a",
        ] {
            let why = check_url(s).expect_err(s);
            assert!(!why.contains("s3") && !why.contains("cret"), "{why}");
        }
        assert!(check_url(&format!("https://example.com/{}", "a".repeat(2000))).is_err());
    }

    #[test]
    fn tags_commits_paths() {
        assert_eq!(check_tag("v1.4.0"), Ok(()));
        for s in [
            "", "-f", "a b", "a~1", "a^", "a:b", "a*", "@{u}", "a\n", "é",
        ] {
            assert!(check_tag(s).is_err(), "{s}");
        }
        assert_eq!(check_rev(&"0a".repeat(20)), Ok(()));
        assert_eq!(check_rev(&"0a".repeat(32)), Ok(()));
        for s in ["", "0a0a0a0", &"0A".repeat(20), &"0g".repeat(20), "HEAD"] {
            assert!(check_rev(s).is_err(), "{s}");
        }
        assert_eq!(check_path("../a/b"), Ok(()));
        for s in ["", "/a", "c:/a", "a\\b", "a\0b"] {
            assert!(check_path(s).is_err(), "{s}");
        }
    }

    #[test]
    fn who_uses_an_address_is_not_shown() {
        for (s, want) in [
            ("https://u:p@h/a", "https://h/a"),
            ("https://u:p/@w@h/a", "https://h/a"),
            ("git@h:a", "h:a"),
            ("fatal: no 'https://u:p@h/a'", "fatal: no 'https://h/a'"),
            ("cannot reach git@h now", "cannot reach h now"),
            ("\u{1b}[31mred\u{7}", "[31mred"),
            ("plain\nlines", "plain\nlines"),
        ] {
            assert_eq!(scrub(s), want, "{s}");
        }
        assert_eq!(
            stars("# é\na = { git = \"https://u:p w@h/a\" }\nb = \"g@h:a\"\n"),
            "# é\na = { git = \"https://*****@h/a\" }\nb = \"*@h:a\"\n"
        );
    }
}
