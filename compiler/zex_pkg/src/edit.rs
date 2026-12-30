//! Edits `zex.toml` for a command: adds or removes one entry and leaves every other
//! byte as the user wrote it.

use zex_syntax::toml::{self, Table, Val, Value};
use zex_syntax::FileId;

use crate::Fail;

fn table(dev: bool) -> &'static str {
    match dev {
        false => "dependencies",
        true => "dev-dependencies",
    }
}

fn cannot(msg: impl Into<String>, help: impl Into<String>) -> Fail {
    let mut f = Fail::new("E1120", msg);
    f.help = Some(help.into());
    f
}

fn parse(text: &str) -> Result<Vec<Table>, Fail> {
    // The file has been parsed before, so nobody gets to see this.
    toml::parse(text, FileId(0)).map_err(|(_, why)| Fail::new("E1120", why))
}

fn named(t: &Table, path: &[&str]) -> bool {
    t.path.len() == path.len() && t.path.iter().zip(path).all(|(k, n)| k.text == **n)
}

/// The text with `name = <value>` added to one of the two tables.
pub fn insert(text: &str, dev: bool, name: &str, value: &str) -> Result<String, Fail> {
    let before = parse(text)?;
    let list = table(dev);
    let own = before.iter().any(|t| named(t, &[list, name]));
    let at = before.iter().find(|t| named(t, &[list]));
    if own || at.is_some_and(|t| t.entries.iter().any(|e| e.0.text == name)) {
        return Err(cannot(
            format!("`{name}` is in `[{list}]` already"),
            format!("`zex update {name}` takes a newer one; `zex remove {name}` takes it out"),
        ));
    }
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let line = format!("{name} = {value}{nl}");
    let mut out = text.to_string();
    match at {
        Some(t) => {
            // After the last entry, or after the header if there are none.
            let last = t.entries.last().map_or(t.span, |e| e.1.span);
            let end = end_of_line(text, last.hi as usize);
            match out[..end].ends_with('\n') {
                true => out.insert_str(end, &line),
                false => out.insert_str(end, &format!("{nl}{line}")),
            }
        }
        None => {
            if !out.ends_with('\n') {
                out.push_str(nl);
            }
            out.push_str(&format!("{nl}[{list}]{nl}{line}"));
        }
    }
    let mut want = flat(&before);
    let e = (vec![list.to_string()], name.to_string());
    let v =
        toml::parse(&format!("v = {value}"), FileId(0)).map_err(|(_, w)| Fail::new("E1120", w))?;
    let v = v.first().and_then(|t| t.entries.first());
    want.push((e, v.map(|e| plain(&e.1)).unwrap_or_default()));
    check(&out, want)
}

/// The text without the entry, whichever table it's in.
pub fn remove(text: &str, name: &str) -> Result<String, Fail> {
    let before = parse(text)?;
    let mut out = text.to_string();
    let mut gone = Vec::new();
    for dev in [false, true] {
        let list = table(dev);
        if before.iter().any(|t| named(t, &[list, name])) {
            return Err(cannot(
                format!("`{name}` is a table of its own, `[{list}.{name}]`"),
                "remove the table from `zex.toml`, then run `zex update`",
            ));
        }
        let entries = before
            .iter()
            .filter(|t| named(t, &[list]))
            .flat_map(|t| &t.entries);
        for (k, v) in entries.filter(|e| e.0.text == name) {
            gone.push((list, k.span.lo as usize, v.span.hi as usize));
        }
    }
    if gone.is_empty() {
        let msg = format!("there is no `{name}` in `[dependencies]` or `[dev-dependencies]`");
        let has: Vec<&str> = before
            .iter()
            .filter(|t| named(t, &["dependencies"]) || named(t, &["dev-dependencies"]))
            .flat_map(|t| t.entries.iter().map(|e| e.0.text.as_str()))
            .take(20)
            .collect();
        let help = match &has[..] {
            [] => "there are no packages to remove".into(),
            h => format!("there is `{}`", h.join("`, `")),
        };
        return Err(cannot(msg, help));
    }
    let mut want = flat(&before);
    want.retain(|((t, k), _)| k != name || !gone.iter().any(|g| *t == [g.0]));
    // Last one first, so that the other positions stay valid.
    gone.sort_by_key(|g| std::cmp::Reverse(g.1));
    for (_, lo, hi) in gone {
        let from = text[..lo].rfind('\n').map_or(0, |i| i + 1);
        out.replace_range(from..end_of_line(text, hi), "");
    }
    check(&out, want)
}

/// Position after the end of the line containing `at`.
fn end_of_line(text: &str, at: usize) -> usize {
    text[at..].find('\n').map_or(text.len(), |i| at + i + 1)
}

type Flat = Vec<((Vec<String>, String), String)>;

/// What a file says, ignoring positions and order.
fn flat(tables: &[Table]) -> Flat {
    let mut out = Flat::new();
    for t in tables {
        let path: Vec<String> = t.path.iter().map(|k| k.text.clone()).collect();
        for (k, v) in &t.entries {
            out.push(((path.clone(), k.text.clone()), plain(v)));
        }
    }
    out
}

fn plain(v: &Value) -> String {
    match &v.val {
        Val::Str(s) => toml::quote(s),
        Val::Int(n) => n.to_string(),
        Val::Bool(b) => b.to_string(),
        Val::Array(xs) => {
            let xs: Vec<String> = xs.iter().map(plain).collect();
            format!("[{}]", xs.join(","))
        }
        Val::Table(es) => {
            let es: Vec<String> = es
                .iter()
                .map(|(k, v)| format!("{}={}", toml::quote(&k.text), plain(v)))
                .collect();
            format!("{{{}}}", es.join(","))
        }
    }
}

/// Parses the result. It must say what was intended and nothing else.
fn check(text: &str, mut want: Flat) -> Result<String, Fail> {
    let mut is = flat(&parse(text)?);
    is.sort();
    want.sort();
    match is == want {
        true => Ok(text.to_string()),
        false => Err(cannot(
            "the file is written in a way that this command does not know",
            "change the entry in `zex.toml`, then run `zex update`",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const V: &str = "{ path = \"../b\" }";

    #[test]
    fn an_entry_comes() {
        for (text, want) in [
            (
                "[package]\nname = \"a\"\n",
                "[package]\nname = \"a\"\n\n[dependencies]\nb = V\n",
            ),
            ("[package]", "[package]\n\n[dependencies]\nb = V\n"),
            (
                "[dependencies]\n# none yet\n\n[link]\n",
                "[dependencies]\nb = V\n# none yet\n\n[link]\n",
            ),
            ("[dependencies]", "[dependencies]\nb = V\n"),
            (
                "# top\n[dependencies] # they\na = { path = \"a\" }   # why\n\n# the rest\n[link]\n",
                "# top\n[dependencies] # they\na = { path = \"a\" }   # why\nb = V\n\n# the rest\n[link]\n",
            ),
            (
                "[dependencies]\nz = { path = \"z\", features = [\n  \"x\",\n] }\n",
                "[dependencies]\nz = { path = \"z\", features = [\n  \"x\",\n] }\nb = V\n",
            ),
            (
                "[dependencies.a]\npath = \"a\"",
                "[dependencies.a]\npath = \"a\"\n\n[dependencies]\nb = V\n",
            ),
            (
                "[dependencies]\r\na = { path = \"a\" }\r\n",
                "[dependencies]\r\na = { path = \"a\" }\r\nb = V\r\n",
            ),
        ] {
            let got = insert(text, false, "b", V).unwrap();
            assert_eq!(got, want.replace('V', V), "{text}");
            if text.ends_with('\n') && text.contains("[dependencies]") {
                assert_eq!(remove(&got, "b").unwrap(), text);
            }
        }
        for text in ["[dependencies]\nb = { git = 1 }", "[dependencies.b]\n"] {
            assert_eq!(insert(text, false, "b", V).unwrap_err().code, "E1120");
            assert!(insert(text, true, "b", V).is_ok());
        }
    }

    #[test]
    fn an_entry_goes() {
        for (text, want) in [
            (
                "[dependencies]\n# b is good\nb = { path = \"b\" } # yes\nc = 1\n",
                "[dependencies]\n# b is good\nc = 1\n",
            ),
            (
                "[dependencies]\n  \"b\" = [\n 1,\n]\n[dev-dependencies]\nb = 2\nbb = 3",
                "[dependencies]\n[dev-dependencies]\nbb = 3",
            ),
            ("[dependencies]\na = 1\nb = 2", "[dependencies]\na = 1\n"),
            (
                "[x]\nb = 1\n[dependencies]\nb = 2",
                "[x]\nb = 1\n[dependencies]\n",
            ),
        ] {
            assert_eq!(remove(text, "b").unwrap(), want, "{text}");
        }
        for (text, has) in [
            ("[dependencies]\na = 1\n", "there is `a`"),
            ("[x]\nb = 1\n", "no packages"),
            ("[dependencies.b]\npath = \"b\"\n", "then run"),
        ] {
            let f = remove(text, "b").unwrap_err();
            assert!(f.code == "E1120" && f.help.unwrap().contains(has), "{text}");
        }
    }
}
