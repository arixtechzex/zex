//! `zex add`, `zex remove`, `zex update` and `zex vendor` (spec §38.3).

use std::path::Path;

use zex_pkg::{Add, Options, Problem};

use crate::{sort_diags, usage_error};

/// Options that take a value, per command.
fn valued(cmd: &str) -> &'static [&'static str] {
    match cmd {
        "add" => &[
            "--tag",
            "--rev",
            "--hash",
            "--features",
            "--allow",
            "--max-size",
        ],
        "update" | "remove" => &["--allow", "--max-size"],
        _ => &["--max-size"],
    }
}

pub fn run(cmd: &str, args: &[String]) -> u8 {
    let mut o = Options::from_env();
    let mut a = Add::default();
    let (mut verify, mut names) = (false, Vec::new());
    let mut it = args.iter();
    while let Some(x) = it.next() {
        if valued(cmd).contains(&x.as_str()) {
            let Some(v) = it.next().cloned() else {
                return usage_error(&format!("`{x}` takes a value"));
            };
            match x.as_str() {
                "--tag" => a.tag = Some(v),
                "--rev" => a.rev = Some(v),
                "--hash" if !zex_pkg::store::is_hash(&v) => {
                    return usage_error("`--hash` takes `sha256:` and 64 digits from `0` to `f`")
                }
                "--hash" => a.hash = Some(v),
                "--features" => {
                    let all = v.split(',').map(str::trim).filter(|f| !f.is_empty());
                    a.features.extend(all.map(String::from));
                }
                "--allow" => a.allow.push(v),
                _ => match size(&v) {
                    Some(n) => o.max_bytes = n,
                    None => return usage_error("`--max-size` takes a size such as `500mb`"),
                },
            }
            continue;
        }
        match (cmd, x.as_str()) {
            (_, "--offline") => o.offline = true,
            ("add", "--dev") => a.dev = true,
            ("add", "--path") => a.is_path = true,
            ("vendor", "--verify") => verify = true,
            (_, x) if x.starts_with('-') => {
                let x = zex_pkg::address::scrub(x);
                return usage_error(&format!("unknown option `{x}` of `zex {cmd}`"));
            }
            (_, x) => names.push(x.to_string()),
        }
    }
    if a.tag.is_some() && a.rev.is_some() {
        return usage_error("`zex add` takes `--tag` or `--rev`, not both");
    }
    if a.is_path && (a.tag.is_some() || a.rev.is_some() || a.hash.is_some()) {
        return usage_error("with `--path` there is no `--tag`, `--rev` or `--hash`");
    }
    if !Path::new("zex.toml").is_file() {
        eprintln!("error: there is no package here: no zex.toml");
        return 2;
    }
    let dir = Path::new(".");
    let out = &mut std::io::stdout();
    let r = match (cmd, &names[..]) {
        ("add", [from]) => {
            a.from = from.clone();
            zex_pkg::add(dir, &a, &o, out)
        }
        ("add", _) => {
            return usage_error("`zex add` takes the address of one package, or `--path <dir>`")
        }
        ("remove", [name]) => zex_pkg::remove(dir, name, &a.allow, &o, out),
        ("remove", _) => return usage_error("`zex remove` takes the name of one package"),
        ("update", [] | [_]) => {
            zex_pkg::update(dir, names.first().map(String::as_str), &a.allow, &o, out)
        }
        ("update", _) => return usage_error("`zex update` takes at most one name"),
        (_, []) => zex_pkg::vendor(dir, verify, &o, out),
        _ => return usage_error("`zex vendor` takes no names"),
    };
    match r {
        Ok(()) => 0,
        Err(p) => {
            eprint!("{}", said(p));
            2
        }
    }
}

/// Formats a problem for display.
pub fn said(p: Problem) -> String {
    match p {
        Problem::At(sm, mut diags) => {
            sort_diags(&mut diags);
            diags.list().iter().map(|d| d.render(&sm)).collect()
        }
        Problem::Plain {
            code,
            message,
            help,
        } => plain(code, &message, help.as_deref()),
    }
}

pub fn plain(code: &str, message: &str, help: Option<&str>) -> String {
    let title = zex_syntax::codes::title(code);
    let mut s = format!("error[{code}]: {title}\n   = note: {message}\n");
    if let Some(h) = help {
        s.push_str(&format!("   = help: {h}\n"));
    }
    s
}

/// Parses a size like `500mb` into bytes.
pub fn size(s: &str) -> Option<u64> {
    let digits = s.trim_end_matches(|c: char| c.is_ascii_alphabetic());
    let shift = match &s[digits.len()..] {
        "" | "b" => 0,
        "kb" => 10,
        "mb" => 20,
        "gb" => 30,
        _ => return None,
    };
    digits.parse::<u64>().ok()?.checked_mul(1 << shift)
}
