//! Tests `zex lsp` from the editor's side.
//!
//! `tests/lsp/<name>/session.txt` is a session, stored with the files it needs. They are copied
//! to a separate directory first. A line that starts with whitespace continues the previous one,
//! and `#` starts a comment. The commands:
//!
//! - `-> <id> <method> <params>`: a request, `-> <method> <params>` a notification.
//! - `<- <method> <params>`, `<- <id> <result>`, `<- <id> error <code>`: the
//!   server's next message, which must be exactly this. After the code there can
//!   be a part of the error text.
//! - `raw <text>`: raw bytes, using JSON escapes; `body <text>`: the
//!   same with a header in front.
//! - `ask <id> <method> <file> <params>`: a `textDocument/<method>` request for the file. The
//!   params are an object or just a position.
//! - `labels <id> <label> -<label> ...`: the answer is a list that contains the
//!   first label but not the second.
//! - `start`: `initialize` and `initialized`. `open <file>`: `didOpen` with the file's text,
//!   version 1. `stop`: `shutdown` and `exit`; there must be no more messages, and the exit
//!   code is 0. `quiet`: the server is silent for half a second. `calm`: silent for two, long
//!   enough to check the whole program.
//! - `deaf`: from here on, ignore diagnostics. For sessions that don't wait for them, because
//!   their timing depends on the machine.
//! - `write <file> <text>`, `remove <file>`: changes files on disk.
//! - `end <code>`: closes the input, and the server must exit with this code.
//!
//! `$ROOT` is the directory and `$VERSION` the version of `zex`. `"@3:4"` stands for the
//! position at line 3, character 4, and `"@3:4-5:6"` for a range that ends on line 5.

use std::collections::BTreeMap;
use std::io::{BufReader, Write};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use zex_lsp::json::{self, map, Value};
use zex_lsp::{rpc, uri};
use zex_syntax::token::{Kw, Tok};

mod common;

fn repo() -> PathBuf {
    let r = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    r.canonicalize().unwrap()
}

/// A fresh, empty directory for one test.
fn tmp(name: &str) -> PathBuf {
    let d = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("m5_lsp")
        .join(name);
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d.canonicalize().unwrap()
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let p = e.unwrap().path();
        let to = to.join(p.file_name().unwrap());
        match p.is_dir() {
            true => copy(&p, &to),
            false => drop(std::fs::copy(&p, &to).unwrap()),
        }
    }
}

/// Generous, since the machine may be busy.
const WAIT: Duration = Duration::from_secs(60);

struct Editor {
    server: Child,
    input: Option<ChildStdin>,
    from: Receiver<Value>,
    deaf: bool,
}

impl Editor {
    fn start(dir: &Path) -> Editor {
        let mut server = Command::new(env!("CARGO_BIN_EXE_zex"))
            .args(["lsp", "--stdio"])
            .current_dir(dir)
            .env("ZEX_HOME", dir.join("home"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut out = BufReader::new(server.stdout.take().unwrap());
        let (to, from) = channel();
        std::thread::spawn(move || {
            while let Ok(Some(b)) = rpc::read_frame(&mut out) {
                if to.send(json::parse(&b).unwrap()).is_err() {
                    break;
                }
            }
        });
        Editor {
            input: server.stdin.take(),
            server,
            from,
            deaf: false,
        }
    }

    fn raw(&mut self, b: &[u8]) {
        let i = self.input.as_mut().unwrap();
        // The server may have exited already; the script notices that later.
        let _ = i.write_all(b).and_then(|_| i.flush());
    }

    fn send(&mut self, m: Value) {
        let mut b = Vec::new();
        rpc::write_frame(&mut b, &m).unwrap();
        self.raw(&b);
    }

    fn note(&mut self, method: &str, params: Value) {
        self.send(rpc::note(method, params));
    }

    fn request(&mut self, id: Value, method: &str, params: Value) {
        let mut m = rpc::note(method, params);
        if let Value::Map(m) = &mut m {
            m.insert("id".into(), id);
        }
        self.send(m);
    }

    fn open(&mut self, path: &Path) {
        let text = std::fs::read_to_string(path).unwrap();
        let doc = map([
            ("uri", uri::of_path(path).into()),
            ("languageId", "zex".into()),
            ("version", 1.into()),
            ("text", text.into()),
        ]);
        self.note("textDocument/didOpen", map([("textDocument", doc)]));
    }

    fn next(&self) -> Result<Value, String> {
        let until = Instant::now() + WAIT;
        loop {
            let left = until.saturating_duration_since(Instant::now());
            let m = self.from.recv_timeout(left);
            let m = m.map_err(|e| format!("no message: {e}"))?;
            let method = m.get("method").and_then(Value::str);
            if !self.deaf || method != Some("textDocument/publishDiagnostics") {
                return Ok(m);
            }
        }
    }

    fn quiet(&self, time: Duration) -> Result<(), String> {
        match self.from.recv_timeout(time) {
            Err(RecvTimeoutError::Timeout) => Ok(()),
            Ok(m) => Err(format!("not quiet: {m}")),
            Err(e) => Err(e.to_string()),
        }
    }

    /// The exit code after closing the input. No further messages are allowed.
    fn end(&mut self) -> Result<i32, String> {
        self.input = None;
        if let Ok(m) = self.from.recv_timeout(WAIT) {
            return Err(format!("one more message: {m}"));
        }
        let code = self.server.wait().unwrap().code();
        code.ok_or_else(|| "killed by a signal".into())
    }

    fn initialize(&mut self, root: &Path) -> Value {
        let p = map([
            ("processId", Value::Null),
            ("rootUri", uri::of_path(root).into()),
            ("capabilities", map([])),
        ]);
        self.request(0.into(), "initialize", p);
        let r = self.next().unwrap();
        self.note("initialized", map([]));
        r
    }

    fn stop(&mut self) -> Result<(), String> {
        self.request((-1).into(), "shutdown", Value::Null);
        let m = self.next()?;
        if m != rpc::answer((-1).into(), Ok(Value::Null)) {
            return Err(format!("to `shutdown`: {m}"));
        }
        self.note("exit", Value::Null);
        match self.end()? {
            0 => Ok(()),
            n => Err(format!("exit code {n}")),
        }
    }
}

impl Drop for Editor {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

/// Replaces `"@3:4"` and `"@3:4-5:6"` with positions and ranges.
fn places(v: Value) -> Value {
    let pos = |t: &str| {
        let (l, c) = t.split_once(':')?;
        let (l, c): (i64, i64) = (l.parse().ok()?, c.parse().ok()?);
        Some(map([("line", l.into()), ("character", c.into())]))
    };
    let place = |t: &str| {
        let t = t.strip_prefix('@')?;
        match t.split_once('-') {
            None => pos(t),
            Some((a, b)) => Some(map([("start", pos(a)?), ("end", pos(b)?)])),
        }
    };
    match v {
        Value::Str(s) => place(&s).unwrap_or(Value::Str(s)),
        Value::List(l) => Value::List(l.into_iter().map(places).collect()),
        Value::Map(m) => Value::Map(m.into_iter().map(|(k, v)| (k, places(v))).collect()),
        v => v,
    }
}

/// Runs a session script. An error names the script line.
fn session(dir: &Path) -> Result<(), String> {
    let script = std::fs::read_to_string(dir.join("session.txt")).unwrap();
    let mut steps: Vec<(usize, String)> = Vec::new();
    for (i, l) in script.lines().enumerate() {
        match steps.last_mut().filter(|_| l.starts_with([' ', '\t'])) {
            Some(s) => s.1.push_str(l.trim_start()),
            None if l.is_empty() || l.starts_with('#') => {}
            None => steps.push((i + 1, l.to_string())),
        }
    }
    let mut e = Editor::start(dir);
    for (n, s) in steps {
        let s = s
            .replace("$ROOT", dir.to_str().unwrap())
            .replace("$VERSION", env!("CARGO_PKG_VERSION"));
        step(&mut e, dir, &s).map_err(|m| format!("session.txt:{n}: {m}"))?;
    }
    Ok(())
}

fn step(e: &mut Editor, dir: &Path, s: &str) -> Result<(), String> {
    let (word, rest) = s.split_once(' ').unwrap_or((s, ""));
    let value = |t: &str| match t {
        "" => Ok(Value::Null),
        _ => json::parse(t.as_bytes())
            .map(places)
            .map_err(|e| format!("in the script: {e}")),
    };
    let text = |t: &str| match json::parse(format!("\"{t}\"").as_bytes()) {
        Ok(Value::Str(t)) => Ok(t),
        e => Err(format!("in the script: {e:?}")),
    };
    // `<id> <rest>`, if there is an id: a number or `null`.
    let id = |t: &str| {
        let (a, b) = t.split_once(' ').unwrap_or((t, ""));
        let id = json::parse(a.as_bytes()).ok()?;
        Some((id, b.to_string()))
    };
    match word {
        "->" => {
            let numbered = id(rest);
            let call = numbered.as_ref().map_or(rest, |x| &x.1);
            let (method, params) = call.split_once(' ').unwrap_or((call, ""));
            let params = value(params)?;
            match &numbered {
                Some((n, _)) => e.request(n.clone(), method, params),
                None => e.note(method, params),
            }
            Ok(())
        }
        "<-" => {
            let mut got = e.next()?;
            let want = match id(rest) {
                Some((n, r)) if r.starts_with("error ") => {
                    let r = &r["error ".len()..];
                    let (code, part) = r.split_once(' ').unwrap_or((r, ""));
                    let code = value(code)?.int().unwrap_or(0);
                    let message = got.at(&["error", "message"]).and_then(Value::str);
                    let message = message.filter(|m| m.contains(part)).unwrap_or(part);
                    rpc::answer(n, Err((code, message.into())))
                }
                Some((n, r)) => rpc::answer(n, Ok(value(&r)?)),
                None => {
                    // Requests from the server carry ids of their own.
                    if let Value::Map(m) = &mut got {
                        if m.contains_key("method") {
                            m.remove("id");
                        }
                    }
                    let (method, params) = rest.split_once(' ').unwrap_or((rest, ""));
                    rpc::note(method, value(params)?)
                }
            };
            match want == got {
                true => Ok(()),
                false => Err(format!("\n  want {want}\n   got {got}")),
            }
        }
        "labels" => {
            let mut words = rest.split(' ');
            let id = value(words.next().unwrap_or_default())?;
            let got = e.next()?;
            let list = got.get("result").and_then(Value::list);
            let list = list.filter(|_| got.get("id") == Some(&id));
            let list = list.ok_or_else(|| format!("got {got}"))?;
            let labels = list.iter().filter_map(|i| i.get("label")?.str());
            let labels: Vec<&str> = labels.map(str::trim_end).collect();
            for w in words {
                let (want, label) = match w.strip_prefix('-') {
                    Some(l) => (false, l),
                    None => (true, w),
                };
                if labels.contains(&label) != want {
                    return Err(format!("`{w}`: got {}", labels.join(" ")));
                }
            }
            Ok(())
        }
        "raw" => {
            e.raw(text(rest)?.as_bytes());
            Ok(())
        }
        "body" => {
            let b = text(rest)?;
            e.raw(format!("Content-Length: {}\r\n\r\n{b}", b.len()).as_bytes());
            Ok(())
        }
        "ask" => {
            let mut w = rest.splitn(4, ' ');
            let mut word = || w.next().unwrap_or_default();
            let (id, method, file, params) = (value(word())?, word(), word(), word());
            let doc = map([("uri", uri::of_path(&dir.join(file)).into())]);
            let mut p = match params {
                "" => map([]),
                p if p.starts_with('@') => map([("position", places(p.into()))]),
                p => value(p)?,
            };
            if let Value::Map(p) = &mut p {
                p.insert("textDocument".into(), doc);
            }
            e.request(id, &format!("textDocument/{method}"), p);
            Ok(())
        }
        "start" => {
            let r = e.initialize(dir);
            match r.at(&["result", "capabilities"]) {
                Some(_) => Ok(()),
                None => Err(format!("got {r}")),
            }
        }
        "open" => {
            e.open(&dir.join(rest));
            Ok(())
        }
        "write" => {
            let (f, t) = rest.split_once(' ').unwrap_or((rest, ""));
            let t = text(t)?;
            let f = dir.join(f);
            std::fs::create_dir_all(f.parent().unwrap()).unwrap();
            std::fs::write(f, t).map_err(|e| e.to_string())
        }
        "remove" => std::fs::remove_file(dir.join(rest)).map_err(|e| e.to_string()),
        "deaf" => {
            e.deaf = true;
            Ok(())
        }
        "quiet" => e.quiet(Duration::from_millis(500)),
        // Long enough for the check of the whole program that follows.
        "calm" => e.quiet(zex_lsp::CALM * 2),
        "stop" => e.stop(),
        "end" => match e.end()? {
            n if n.to_string() == rest => Ok(()),
            n => Err(format!("exit code {n}")),
        },
        _ => Err(format!("in the script: unknown word `{word}`")),
    }
}

#[test]
fn sessions() {
    let filter = std::env::var("ZEX_TEST_FILTER").unwrap_or_default();
    let mut bad = Vec::new();
    let mut count = 0;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(repo().join("tests/lsp"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    dirs.sort();
    for d in dirs.iter().filter(|d| d.is_dir()) {
        let name = d.file_name().unwrap().to_str().unwrap();
        if !name.contains(&filter) {
            continue;
        }
        let to = tmp(name);
        copy(d, &to);
        count += 1;
        if let Err(e) = session(&to) {
            bad.push(format!("tests/lsp/{name}/{e}"));
        }
    }
    assert!(count > 0);
    assert!(
        bad.is_empty(),
        "{} of {count}:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// The diagnostics of each file: the output of `zex check` for one, without the source line.
/// Sorted, because the order differs: the server sorts by position, while `zex check` reports
/// those of its last phase function by function.
type Found = BTreeMap<PathBuf, Vec<String>>;

/// Parses the output of `zex check` or `zex test`. Diagnostics without a position, or with one
/// in the library, are filed under `none`.
fn printed(stderr: &str, dir: &Path, none: &Path) -> Found {
    let mut out = Found::new();
    let mut lines = stderr.lines().peekable();
    while let Some(head) = lines.next() {
        if head.starts_with("error: could not compile") {
            continue;
        }
        let Some(at) = lines
            .peek()
            .and_then(|l| l.trim_start().strip_prefix("--> "))
        else {
            let m = head.strip_prefix("error: ").expect(stderr);
            out.entry(none.into())
                .or_default()
                .push(format!("error: {m}"));
            continue;
        };
        let (at, col) = at.rsplit_once(':').unwrap();
        let (file, line) = at.rsplit_once(':').unwrap();
        lines.next();
        let (_, _, mark) = (lines.next(), lines.next(), lines.next().unwrap());
        let label = mark.trim_start_matches([' ', '|']).trim_start_matches('^');
        let (kind, title) = head.split_once("]: ").unwrap();
        // The server doesn't repeat itself.
        let label = label.trim_start();
        let what = match label {
            "" => title.to_string(),
            l if l.starts_with(title) => l.to_string(),
            l => format!("{title}: {l}"),
        };
        let lib = file.trim_start_matches('/').starts_with('<');
        let mut text = match lib {
            true => format!("{kind}] 1:1 {what}"),
            false => format!("{kind}] {line}:{col} {what}"),
        };
        // A note or help text can span several lines.
        let mut more = false;
        while let Some(l) = lines.peek() {
            let l = l.trim_start();
            if let Some(n) = l.strip_prefix("= ") {
                text.push_str(&format!("\n{n}"));
                more = true;
            } else if more && !l.starts_with("error") && !l.starts_with("warning[") {
                text.push_str(&format!("\n{l}"));
            } else {
                break;
            }
            lines.next();
        }
        if lib {
            text.push_str(&format!(
                "\nnote: the place is in the library, {file}:{line}:{col}"
            ));
        }
        let at = if lib { none.into() } else { dir.join(file) };
        out.entry(at).or_default().push(text);
    }
    out.values_mut().for_each(|l| l.sort());
    out
}

/// The same, taken from a `publishDiagnostics` message.
fn published(m: &Value) -> (PathBuf, Vec<String>) {
    let file = uri::to_path(m.at(&["params", "uri"]).unwrap().str().unwrap()).unwrap();
    let text = std::fs::read_to_string(&file).unwrap();
    let list = m.at(&["params", "diagnostics"]).unwrap().list().unwrap();
    let one = |d: &Value| {
        let get = |k: &str| d.at(&["range", "start", k]).unwrap().int().unwrap() as usize;
        assert_eq!(d.get("source"), Some(&"zex".into()));
        // Counts lines the way the server does: some test files contain a lone `\r`.
        let (line, units) = (get("line"), get("character"));
        let mut left = units;
        let l = text.split('\n').nth(line).unwrap();
        let col = l.chars().take_while(|c| {
            let n = c.len_utf16();
            let take = left >= n;
            left -= if take { n } else { 0 };
            take
        });
        let col = col.count() + 1;
        let kind = match d.get("severity").unwrap().int() {
            Some(1) => "error",
            _ => "warning",
        };
        let message = d.get("message").unwrap().str().unwrap();
        let message: Vec<&str> = message.lines().map(str::trim_start).collect();
        let message = message.join("\n");
        match d.get("code") {
            Some(c) => format!("{kind}[{}] {}:{col} {message}", c.str().unwrap(), line + 1),
            None => format!("{kind}: {message}"),
        }
    };
    let mut all: Vec<String> = list.iter().map(one).collect();
    all.sort();
    (file, all)
}

/// Opens one file and waits until the diagnostics of all files match the
/// output of `zex <command>`.
fn same_as(e: &mut Editor, command: &str, target: &Path, file: &Path) -> Result<(), String> {
    let out = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args([Path::new(command), target])
        .current_dir("/")
        .output()
        .unwrap();
    let none = match target.is_dir() {
        true => target.join("zex.toml"),
        false => target.into(),
    };
    let want = printed(
        &String::from_utf8(out.stderr).unwrap(),
        Path::new("/"),
        &none,
    );
    e.open(file);
    let mut got = Found::new();
    let mut acked = false;
    let until = Instant::now() + Duration::from_secs(20);
    // If a package can't be loaded, no message comes for the file.
    while got != want || (want.is_empty() && !acked) {
        let left = until.saturating_duration_since(Instant::now());
        let Ok(m) = e.from.recv_timeout(left) else {
            return Err(format!(
                "{}:\n  want {want:#?}\n   got {got:#?}",
                target.display()
            ));
        };
        let (f, list) = published(&m);
        acked |= f == file;
        got.insert(f, list);
        got.retain(|_, l| !l.is_empty());
    }
    let doc = map([("uri", uri::of_path(file).into())]);
    e.note("textDocument/didClose", map([("textDocument", doc)]));
    // After closing, no diagnostics may remain.
    while !got.is_empty() {
        let (f, list) = published(&e.next()?);
        if list.is_empty() {
            got.remove(&f);
        }
    }
    Ok(())
}

/// A hover and an error message write the type of a variable identically. Two modules each have
/// a type `Point`, and both are shown simply as `Point`, except in an error that mentions the
/// two together, which names their modules.
#[test]
fn a_hover_and_an_error_write_a_type_alike() {
    let types = [
        ("ints", "[1, 2]", "[int]"),
        ("rows", "[[1], [2]]", "[[int]]"),
        ("ages", "{\"a\": 1}", "{str: int}"),
        ("here", "{\"a\": [Point(y: 1)]}", "{str: [Point]}"),
        ("far", "geo.all()", "[Point]"),
        ("held", "Box(one: [1])", "Box<[int]>"),
        ("may", "ints.get(0)", "int?"),
        ("first", "rows.first()", "[int]?"),
        ("call", "count", "fc([int], mut {str: int}): {str: int}"),
        ("many", "Map<int, fc(): [int]>()", "{int: fc(): [int]}"),
    ];
    let mut main = String::from(
        "import app.geo\n\ntype Point {\n    y: int\n}\n\ntype Box<T> {\n    one: T\n}\n\n\
         fc count(a: [int], mut b: {str: int}): {str: int} {\n    b.clone()\n}\n\nfc main() {\n",
    );
    for (name, value, _) in types {
        main += &format!("    fix {name} = {value}\n");
    }
    let first = main.lines().count();
    for (name, ..) in types {
        main += &format!("    fix not_{name}: bool = {name}\n");
    }
    main += "    fix other: Point = geo.one()\n    fix lists: {str: [Point]} = geo.all()\n}\n";
    let geo = "pub type Point {\n    pub x: int\n}\n\npub fc all(): [Point] {\n    []\n}\n\n\
               pub fc one(): Point {\n    Point(x: 1)\n}\n";
    let dir = tmp("alike");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let package = "[package]\nname = \"alike\"\nversion = \"0.1.0\"\n";
    for (f, text) in [
        ("zex.toml", package),
        ("src/geo.zex", geo),
        ("src/main.zex", &main),
    ] {
        std::fs::write(dir.join(f), text).unwrap();
    }
    let file = dir.join("src/main.zex");
    let mut e = Editor::start(&dir);
    e.initialize(&dir);
    e.open(&file);
    let mut errors = Vec::new();
    while errors.is_empty() {
        let (f, list) = published(&e.next().unwrap());
        if f == file {
            errors = list.into_iter().filter(|m| m.contains("E0401")).collect();
        }
    }
    for want in [
        "expected app.main.Point, found app.geo.Point",
        "expected {str: [app.main.Point]}, found [app.geo.Point]",
    ] {
        let said = |m: &String| m.lines().next().is_some_and(|l| l.ends_with(want));
        assert!(errors.iter().any(said), "{want}: {errors:#?}");
    }
    let doc = map([("uri", uri::of_path(&file).into())]);
    for (i, (name, _, want)) in types.iter().enumerate() {
        let line = first + i;
        let found = format!("{}:", line + 1);
        let error = errors.iter().find(|m| m.contains(&format!("] {found}")));
        let error = error.unwrap_or_else(|| panic!("no error in line {found} {errors:#?}"));
        let (_, in_error) = error.split_once("expected bool, found ").expect(error);
        // Hover at the declaration; at a wrong use, it shows the type expected there.
        let line = (line - types.len()) as i64;
        let at = map([("line", line.into()), ("character", 8.into())]);
        e.request(
            (i as i64).into(),
            "textDocument/hover",
            map([("textDocument", doc.clone()), ("position", at)]),
        );
        let hover = loop {
            let m = e.next().unwrap();
            if m.get("id") == Some(&(i as i64).into()) {
                break m;
            }
        };
        let text = hover
            .at(&["result", "contents", "value"])
            .and_then(Value::str);
        let text = text.unwrap_or_else(|| panic!("{name}: {hover}"));
        let in_hover = text
            .strip_prefix(&format!("```zex\n{name}: "))
            .and_then(|t| t.split("\n```").next())
            .unwrap_or_else(|| panic!("{name}: {text}"));
        assert_eq!(in_error.lines().next(), Some(in_hover), "{name}");
        assert_eq!(in_hover, *want, "{name}");
    }
    e.stop().unwrap();
}

/// The programs and packages in `tests/fail` and `tests/run`.
#[test]
fn diagnostics_are_those_of_zex_check() {
    let mut e = Editor::start(Path::new("/"));
    e.initialize(&repo());
    let mut bad = Vec::new();
    let mut count = 0;
    let filter = std::env::var("ZEX_TEST_FILTER").unwrap_or_default();
    for d in ["tests/fail", "tests/run"] {
        let mut all: Vec<PathBuf> = std::fs::read_dir(repo().join(d))
            .unwrap()
            .map(|e| e.unwrap().path())
            .collect();
        all.sort();
        for p in all {
            if !p.to_string_lossy().contains(&filter) {
                continue;
            }
            let file = match p.is_dir() {
                false if p.extension().is_some_and(|e| e == "zex") => p.clone(),
                true => {
                    let in_src = |f: &str| p.join("src").join(f);
                    match [in_src("main.zex"), in_src("lib.zex")]
                        .into_iter()
                        .find(|f| f.is_file())
                    {
                        Some(f) => f,
                        None => continue,
                    }
                }
                _ => continue,
            };
            count += 1;
            if let Err(m) = same_as(&mut e, "check", &p, &file) {
                bad.push(m);
                break; // What it got may be of this program or of the next.
            }
        }
    }
    println!("{count} programs");
    assert!(bad.is_empty(), "{}", bad.join("\n"));
    assert!(count > 400 || !filter.is_empty(), "only {count} programs");
    e.stop().unwrap();
}

/// The programs in `tests/attack`, which has many per file, and in `tests/zir_borrow`.
#[test]
fn diagnostics_of_attacks() {
    let dir = tmp("attacks");
    let files = |d: &str| {
        let all = std::fs::read_dir(repo().join("tests").join(d)).unwrap();
        all.map(|e| e.unwrap().path())
    };
    let mut all: Vec<PathBuf> = files("zir_borrow")
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .collect();
    for p in files("attack") {
        let text = std::fs::read_to_string(&p).unwrap();
        for part in text.split("//# ").skip(1) {
            let (name, text) = part.split_once('\n').unwrap();
            let group = p.file_stem().unwrap().to_str().unwrap();
            let p = dir.join(format!("{group}.{name}.zex"));
            std::fs::write(&p, text).unwrap();
            all.push(p);
        }
    }
    assert!(all.len() > 1200, "{} programs", all.len());
    let next = AtomicUsize::new(0);
    let one = || {
        let mut e = Editor::start(Path::new("/"));
        e.initialize(&repo());
        while let Some(p) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
            same_as(&mut e, "check", p, p)?;
        }
        e.stop()
    };
    std::thread::scope(|s| {
        let all: Vec<_> = (0..4).map(|_| s.spawn(one)).collect();
        for t in all {
            t.join().unwrap().unwrap();
        }
    });
}

/// The deepest nesting that the parser accepts, and more errors than anyone would read.
#[test]
fn deep_and_many() {
    let dir = tmp("deep");
    let deep = dir.join("deep.zex");
    let sum = format!(
        "fc main() {{\n    fix a = 1{}\n    print(a)\n}}\n",
        " + 1".repeat(9_900)
    );
    std::fs::write(&deep, &sum).unwrap();
    let many = dir.join("many.zex");
    // Each on its own line, then all on a single line.
    let more = "    print(q)\n".repeat(3_000);
    let one = format!("[{}]", vec!["q"; 3_000].join(", "));
    std::fs::write(
        &many,
        format!("fc main() {{ print(q) }}\nfc f() {{\n{more}    print({one})\n}}\n"),
    )
    .unwrap();
    let mut e = Editor::start(&dir);
    e.initialize(&dir);
    e.open(&deep);
    let (_, said) = published(&e.next().unwrap());
    assert_eq!(said, Vec::<String>::new());
    let doc = map([("uri", uri::of_path(&deep).into())]);
    let at = |l: i64, c: i64| map([("line", l.into()), ("character", c.into())]);
    let mut id = 1;
    for m in [
        "hover",
        "definition",
        "references",
        "inlayHint",
        "documentSymbol",
        "formatting",
        "signatureHelp",
        "completion",
        "rename",
    ] {
        let p = map([
            ("textDocument", doc.clone()),
            ("position", at(2, 10)),
            ("range", map([("start", at(0, 0)), ("end", at(9, 0))])),
            ("newName", "b".into()),
        ]);
        id += 1;
        e.request(id.into(), &format!("textDocument/{m}"), p);
        let m = e.next().unwrap();
        assert!(m.get("result").is_some(), "{m}");
    }
    // Many positions on one long line.
    let wide = dir.join("wide.zex");
    let more = "; if x == 1 {}".repeat(90_000);
    std::fs::write(
        &wide,
        format!("fc main() {{\n    fix x = 1\n    if x == 1 {{}}{more}\n}}\n"),
    )
    .unwrap();
    e.open(&wide);
    e.next().unwrap();
    let p = map([
        ("textDocument", map([("uri", uri::of_path(&wide).into())])),
        ("position", at(1, 8)),
    ]);
    e.request(0.into(), "textDocument/references", p);
    let m = e.next().unwrap();
    let list = m.get("result").and_then(Value::list);
    assert_eq!(list.map(<[Value]>::len), Some(90_001));

    e.open(&many);
    let m = e.next().unwrap();
    let list = m
        .at(&["params", "diagnostics"])
        .and_then(Value::list)
        .unwrap();
    assert_eq!(list.len(), 1000);
    let last = list.last().unwrap().get("message").and_then(Value::str);
    assert!(
        last.unwrap().ends_with("\nand 5001 more in this file"),
        "{last:?}"
    );
    e.stop().unwrap();
}

/// A check can't be interrupted, but the process still exits when the editor asks.
#[test]
fn the_process_ends_while_a_check_does_not() {
    let dir = tmp("endless");
    let file = dir.join("a.zex");
    // Everything about a program is limited in size, but this one takes long enough to check.
    let one = |i| format!("fc g{i}(a: int): int {{\n    fix b = a + {i}\n    b * 2\n}}\n");
    let many: String = (0..60_000).map(one).collect();
    std::fs::write(&file, format!("{many}fc main() {{ print(g1(1)) }}\n")).unwrap();
    for polite in [true, false] {
        let mut e = Editor::start(&dir);
        e.initialize(&dir);
        e.open(&file);
        e.quiet(Duration::from_secs(1)).unwrap();
        match polite {
            true => e.stop().unwrap(),
            // As if the editor had crashed.
            false => assert_eq!(e.end(), Ok(1)),
        }
    }
}

/// A file of the maximum size still fits in a message. For a larger one, the server only reports
/// that, in the file itself, no matter which file imports it.
#[test]
fn a_file_has_a_limit() {
    let dir = tmp("large");
    let write = |file: &str, text: &str| {
        std::fs::create_dir_all(dir.join(file).parent().unwrap()).unwrap();
        std::fs::write(dir.join(file), text).unwrap();
    };
    write("zex.toml", "[package]\nname = \"a\"\nversion = \"0.1.0\"\n");
    write("src/main.zex", "import app.big\n\nfc main() { big.f() }\n");
    let max = 4 << 20;
    // Each takes six bytes in the message.
    let fits = format!("pub fc f() {{}}\n//{}\n", "\u{1}".repeat(max - 17));
    assert_eq!(fits.len(), max);
    let big = format!("{fits}\n");
    write("src/big.zex", &big);
    let said = |e: &Editor, file: &str| {
        let m = e.next().unwrap();
        let uri = m.at(&["params", "uri"]).and_then(Value::str);
        assert_eq!(uri, Some(&*uri::of_path(&dir.join(file))));
        let list = m.at(&["params", "diagnostics"]).and_then(Value::list);
        let text = |d: &Value| d.get("message").and_then(Value::str).unwrap().to_string();
        list.unwrap().iter().map(text).collect::<Vec<_>>()
    };
    let path = dir.join("src/big.zex");
    let change = |e: &mut Editor, version: i64, change: Value| {
        let doc = map([
            ("uri", uri::of_path(&path).into()),
            ("version", version.into()),
        ]);
        let p = map([
            ("textDocument", doc),
            ("contentChanges", vec![change].into()),
        ]);
        e.note("textDocument/didChange", p);
    };
    let mut e = Editor::start(&dir);
    e.initialize(&dir);
    // On disk, while other files are open.
    e.open(&dir.join("src/main.zex"));
    // The E0215 error from `zex check`.
    let of_disk = said(&e, "src/big.zex");
    let is = |m: &String| m.starts_with("source file too large: ");
    assert!(of_disk.len() == 1 && of_disk.iter().all(is), "{of_disk:?}");
    assert_eq!(said(&e, "src/main.zex"), [""; 0]);
    let one = "the file is larger than 4 MiB, so `zex lsp` checks nothing that needs it";
    // Opening it unchanged gives nothing new.
    e.open(&path);
    e.quiet(Duration::from_millis(500)).unwrap();
    // An edit to a text that the server didn't keep.
    let start = map([("line", 0.into()), ("character", 0.into())]);
    let start = map([("start", start.clone()), ("end", start)]);
    let x = map([("range", start.clone()), ("text", "\n".into())]);
    change(&mut e, 2, x.clone());
    e.quiet(Duration::from_millis(500)).unwrap();
    change(&mut e, 3, map([("text", fits.into())]));
    assert_eq!(said(&e, "src/big.zex"), [""; 0]);
    change(&mut e, 4, x);
    assert_eq!(said(&e, "src/big.zex"), [one]);
    e.stop().unwrap();
}

/// A file that is in the package only through a link belongs to something else.
#[cfg(unix)]
#[test]
fn a_rename_stays_in_the_package() {
    let dir = tmp("links");
    let (inside, outside) = (dir.join("in"), dir.join("out"));
    std::fs::create_dir_all(inside.join("src")).unwrap();
    std::fs::create_dir_all(&outside).unwrap();
    let write = |p: PathBuf, text: &str| std::fs::write(p, text).unwrap();
    let load = "pub fc load(): int { 1 }\n";
    write(outside.join("c.zex"), load);
    write(inside.join("src/real.zex"), load);
    let toml = "[package]\nname = \"a\"\nversion = \"0.1.0\"\n";
    write(inside.join("zex.toml"), toml);
    let main = "import app.c\nimport app.d\n\nfc main() { print(c.load() + d.load()) }\n";
    write(inside.join("src/main.zex"), main);
    let link = std::os::unix::fs::symlink::<PathBuf, PathBuf>;
    link(outside.join("c.zex"), inside.join("src/c.zex")).unwrap();
    link(inside.join("src/real.zex"), inside.join("src/d.zex")).unwrap();
    let mut e = Editor::start(&inside);
    e.initialize(&inside);
    let main = inside.join("src/main.zex");
    e.open(&main);
    assert_eq!(published(&e.next().unwrap()).1, Vec::<String>::new());
    let mut rename = |id: i64, column: i64| {
        let at = map([("line", 3.into()), ("character", column.into())]);
        let p = map([
            ("textDocument", map([("uri", uri::of_path(&main).into())])),
            ("position", at),
            ("newName", "read".into()),
        ]);
        e.request(id.into(), "textDocument/rename", p);
        e.next().unwrap()
    };
    let m = rename(1, 20);
    let why = m.at(&["error", "message"]).and_then(Value::str);
    let why = why.unwrap_or_else(|| panic!("{m}"));
    assert!(why.contains("`c.zex` of another directory"), "{why}");
    let m = rename(2, 31);
    let changes = m.at(&["result", "changes"]);
    let Some(Value::Map(changes)) = changes else {
        panic!("{m}")
    };
    let real = uri::of_path(&inside.join("src/real.zex"));
    assert!(changes.len() == 2 && changes.contains_key(&real), "{m}");
    assert_eq!(
        std::fs::read_to_string(outside.join("c.zex")).unwrap(),
        load
    );
    e.stop().unwrap();
}

/// The words that VS Code highlights must be exactly the language's keywords.
#[test]
fn the_grammar_has_the_keywords() {
    let path = repo().join("editors/vscode/syntaxes/zex.tmLanguage.json");
    let g = json::parse(&std::fs::read(path).unwrap()).unwrap();
    let words = g.at(&["repository", "keywords", "patterns"]);
    let words = words.and_then(Value::list).unwrap();
    let words = words.iter().filter_map(|w| w.get("match")?.str());
    let words = words.flat_map(|w| {
        let w = w.strip_prefix("\\b").unwrap().strip_suffix("\\b").unwrap();
        let all = w.strip_prefix("(?:").and_then(|w| w.strip_suffix(')'));
        all.unwrap_or(w).split('|')
    });
    // Names with a special meaning everywhere that aren't keywords.
    let words: Vec<&str> = words
        .filter(|w| !["Self", "err", "it"].contains(w))
        .collect();
    for w in &words {
        assert!(Kw::from_word(w).is_some(), "{w} is no keyword");
    }
    for e in std::fs::read_dir(repo().join("tests/run")).unwrap() {
        let p = e.unwrap().path();
        if p.extension().is_none_or(|e| e != "zex") {
            continue;
        }
        let text = std::fs::read_to_string(p).unwrap();
        for t in zex_syntax::lexer::lex(&text, Default::default(), &mut Default::default()) {
            if let Tok::Kw(_) = t.tok {
                let w = &text[t.span.lo as usize..t.span.hi as usize];
                assert!(words.contains(&w), "{w} is missing");
            }
        }
    }
}

/// Applies the edits of a rename to the one file they affect.
fn renamed(text: &str, answer: &Value) -> String {
    let Some(Value::Map(changes)) = answer.at(&["result", "changes"]) else {
        panic!("{answer}");
    };
    let units: Vec<Vec<u16>> = text
        .split_inclusive('\n')
        .map(|l| l.encode_utf16().collect())
        .collect();
    let mut lines = units.clone();
    for e in changes.values().flat_map(|l| l.list().unwrap()).rev() {
        let at = |p: &str, k: &str| e.at(&["range", p, k]).unwrap().int().unwrap() as usize;
        assert_eq!(at("start", "line"), at("end", "line"));
        let cols = at("start", "character")..at("end", "character");
        let new = e.get("newText").unwrap().str().unwrap().encode_utf16();
        lines[at("start", "line")].splice(cols, new);
    }
    String::from_utf16(&lines.concat()).unwrap()
}

/// Renaming doesn't change what a program prints. Names are picked at random and
/// renamed to a new name, or to one the program already uses, which must be
/// rejected or change nothing.
#[test]
fn renamed_programs_do_the_same() {
    let dir = tmp("renamed");
    let filter = std::env::var("ZEX_TEST_FILTER").unwrap_or_default();
    let mut files: Vec<PathBuf> = std::fs::read_dir(repo().join("tests/run"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "zex"))
        .filter(|p| p.with_extension("out").is_file() && !p.with_extension("exit").is_file())
        .filter(|p| p.to_string_lossy().contains(&filter))
        .collect();
    files.sort();
    let next = AtomicUsize::new(0);
    let found = Mutex::new(Renames::default());
    std::thread::scope(|s| {
        for n in 0..common::jobs().min(8) {
            let dir = dir.join(n.to_string());
            std::fs::create_dir(&dir).unwrap();
            let (next, found, files) = (&next, &found, &files);
            s.spawn(move || {
                let mut e = Editor::start(&dir);
                e.initialize(&dir);
                e.deaf = true;
                while let Some(f) = files.get(next.fetch_add(1, Ordering::Relaxed)) {
                    rename_in(&mut e, &dir, f, found);
                }
                e.stop().unwrap();
            });
        }
    });
    let r = found.into_inner().unwrap();
    println!("{} renamed, refused: {:#?}", r.done, r.refused);
    common::note(&format!(
        "m5_lsp: {} renamed and run in the interpreter, the C of {} read by the C compiler, {} built and run",
        r.done, r.c, r.native
    ));
    assert!(r.bad.is_empty(), "{}", r.bad.join("\n"));
    assert!(r.done > 200 || !filter.is_empty(), "only {}", r.done);
}

#[derive(Default)]
struct Renames {
    done: usize,
    c: usize,
    native: usize,
    refused: BTreeMap<String, usize>,
    bad: Vec<String>,
}

/// Checks that the C compiler accepts the C for the program `p` without warnings, using the
/// flags of a debug build that affect the meaning of C. No output is written.
fn c_is_read(dir: &Path, p: &Path) -> Result<(), String> {
    let mut zex = Command::new(env!("CARGO_BIN_EXE_zex"));
    let out = zex.args(["build", "--emit", "c"]).arg(p).current_dir(dir);
    let out = out.output().unwrap();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    let c = dir.join("c");
    let _ = std::fs::remove_dir_all(&c);
    std::fs::create_dir(&c).unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let mut files = Vec::new();
    for file in text.strip_prefix("// file ").unwrap().split("\n// file ") {
        let (name, text) = file.split_once('\n').unwrap();
        std::fs::write(c.join(name), format!("{text}\n")).unwrap();
        files.extend(name.ends_with(".c").then_some(name));
    }
    assert!(!files.is_empty(), "{text}");
    let cc = std::env::var_os("CC").filter(|c| !c.is_empty());
    let mut cc = Command::new(cc.unwrap_or_else(|| "cc".into()));
    cc.args([
        "-std=c11",
        "-fexceptions",
        "-fno-strict-aliasing",
        "-ffp-contract=off",
    ]);
    cc.args(["-fsyntax-only", "-Werror", "-I"])
        .arg(repo().join("runtime"));
    let out = cc.args(&files).current_dir(&c).output().unwrap();
    let said = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(())
    } else {
        Err(said)
    }
}

/// Tries some renames in one program.
fn rename_in(e: &mut Editor, dir: &Path, f: &Path, found: &Mutex<Renames>) {
    let text = std::fs::read_to_string(f).unwrap();
    let file = dir.join(f.file_name().unwrap());
    std::fs::write(&file, &text).unwrap();
    let run = |how: &[&str], p: &Path| {
        let mut zex = Command::new(env!("CARGO_BIN_EXE_zex"));
        // Its build output goes to `target` there, which no other thread uses.
        let out = zex.arg("run").args(how).arg(p).current_dir(dir);
        let out = out.output().unwrap();
        let said = String::from_utf8_lossy(&out.stderr).into_owned();
        (out.status.success(), out.stdout, said)
    };
    // Some programs need files or arguments that only the `tests/run` test provides.
    let want = std::fs::read(f.with_extension("out")).unwrap();
    let (good, before, _) = run(&["--interp"], &file);
    if !good || before != want {
        return;
    }
    // Seeded with the file name alone. Using the full path would pick
    // different names in every checkout.
    let name = f.file_name().unwrap().to_string_lossy();
    let mut seed = name
        .bytes()
        .fold(9u64, |h, b| h.wrapping_mul(0x100_0000_01b3) ^ u64::from(b));
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 11) as usize % n
    };
    let tokens = zex_syntax::lexer::lex(&text, Default::default(), &mut Default::default());
    let names: Vec<Range<usize>> = tokens
        .iter()
        .map(|t| t.span.lo as usize..t.span.hi as usize)
        .filter(|r| {
            let w = &text[r.clone()];
            w.starts_with(char::is_alphabetic) && Kw::from_word(w).is_none()
        })
        .collect();
    e.open(&file);
    let uri = || map([("uri", uri::of_path(&file).into())]);
    for n in 0..4 {
        let at = names[random(names.len())].clone();
        let old = &text[at.clone()];
        let new = match n % 2 {
            0 => "zz9",
            _ => &text[names[random(names.len())].clone()],
        };
        if new == old {
            continue;
        }
        let line = text[..at.start].matches('\n').count();
        let start = text[..at.start].rfind('\n').map_or(0, |n| n + 1);
        let column = text[start..at.start].encode_utf16().count();
        let pos = [("line", line as i64), ("character", column as i64)];
        let p = map([
            ("textDocument", uri()),
            ("position", map(pos.map(|(k, v)| (k, v.into())))),
            ("newName", new.into()),
        ]);
        e.request(n.into(), "textDocument/rename", p);
        let m = e.next().unwrap();
        assert_eq!(m.get("id"), Some(&n.into()));
        if let Some(why) = m.at(&["error", "message"]).and_then(Value::str) {
            let why = why
                .replace(&format!("`{old}`"), "_")
                .replace(&format!("`{new}`"), "_");
            *found.lock().unwrap().refused.entry(why).or_default() += 1;
            continue;
        }
        let to = dir.join("after.zex");
        std::fs::write(&to, renamed(&text, &m)).unwrap();
        let (good, after, err) = run(&["--interp"], &to);
        // A new name may be a C keyword, clash with the runtime, or equal another name once both
        // are C names. So the C compiler reads the C every time. One case in ten, always the
        // same ones, is also built and run; with `ZEX_TEST_FULL=1` all are.
        let case = format!(
            "{} {} {old} {new}",
            file.file_name().unwrap().display(),
            at.start
        );
        let c = if good { c_is_read(dir, &to) } else { Ok(()) };
        let hash = case.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
            (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3)
        });
        let native = good && (common::full() || (hash >> 32) % 10 == 0);
        let built = native.then(|| run(&[], &to));
        // Printing a value shows the names of its type and fields.
        let shown = String::from_utf8_lossy(&want).contains(old);
        let mut found = found.lock().unwrap();
        found.done += 1;
        found.c += usize::from(good);
        found.native += usize::from(native);
        if let Err(why) = c {
            let at = format!("{}:{}", f.display(), line + 1);
            found
                .bad
                .push(format!("{at}: {old} to {new}: the C: {why}"));
        }
        if let Some((ok, out, err)) = built.filter(|b| !b.0 || b.1 != after) {
            let at = format!("{}:{}", f.display(), line + 1);
            let out = String::from_utf8_lossy(&out).into_owned();
            found
                .bad
                .push(format!("{at}: {old} to {new}: built: {ok} {out:?} {err}"));
        }
        if !good || (after != want && !shown) {
            let at = format!("{}:{}", f.display(), line + 1);
            found.bad.push(format!("{at}: {old} to {new}: {err}"));
        }
    }
    e.note("textDocument/didClose", map([("textDocument", uri())]));
}

/// CPU time the server has used so far, in seconds.
fn cpu(e: &Editor) -> f64 {
    let pid = e.server.id().to_string();
    let out = Command::new("ps")
        .args(["-o", "time=", "-p", &pid])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let part = |p: &str| p.parse::<f64>().unwrap();
    text.split(':').fold(0.0, |all, p| all * 60.0 + part(p))
}

fn print_times(what: &str, mut times: Vec<Duration>, cpu: f64) {
    times.sort();
    let at = |p: usize| times[(times.len() * p).div_ceil(100) - 1];
    println!(
        "{what}: {} times, min {:.0?}, p50 {:.0?}, p95 {:.0?}, max {:.0?}, {:.0} ms of CPU each",
        times.len(),
        times[0],
        at(50),
        at(95),
        at(100),
        cpu * 1000.0 / times.len() as f64
    );
}

fn print_memory(e: &Editor, when: &str) {
    let pid = e.server.id().to_string();
    let rss = Command::new("ps")
        .args(["-o", "rss=", "-p", &pid])
        .output()
        .unwrap();
    let rss = String::from_utf8_lossy(&rss.stdout).trim().to_string();
    println!("memory {when}: {} MB", rss.parse::<u64>().unwrap() / 1024);
}

/// `ZEX_BIG=<package> cargo test --release -p zex_cli --test m5_lsp measure
/// -- --ignored --nocapture` measures the time from an edit to the
/// diagnostics, without the server's wait for further edits, and to the
/// answers of some requests. `ZEX_LSP_TIMES=1` adds the parts of each check.
/// The package needs a `src/m50.zex` that imports no other module of it and a
/// `src/main.zex` that imports all of them.
#[test]
#[ignore = "a measurement"]
fn measure() {
    let dir = PathBuf::from(std::env::var_os("ZEX_BIG").expect("ZEX_BIG"));
    let dir = dir.canonicalize().unwrap();
    measure_in(&dir, "src/m50.zex", "var s = Store0()", 12, "s");
    measure_in(&dir, "src/main.zex", "print(t)", 10, "t");
}

/// Edits go before and after the line that contains `near`, which has a name at `column`.
/// `local` is a name in scope there.
fn measure_in(dir: &Path, file: &str, near: &str, column: i64, local: &str) {
    println!("== {file}");
    let file = dir.join(file);
    let text = std::fs::read_to_string(&file).unwrap();
    let line = text.lines().position(|l| l.trim() == near);
    let line = line.expect("no such line") as i64;
    let mut e = Editor::start(dir);
    e.initialize(dir);
    let t = Instant::now();
    e.open(&file);
    e.next().unwrap();
    println!("open: {:.0?}", t.elapsed());
    print_memory(&e, "after opening");
    let pos = |l: i64, c: i64| map([("line", l.into()), ("character", c.into())]);
    let doc = |version: i64| {
        map([
            ("uri", uri::of_path(&file).into()),
            ("version", version.into()),
        ])
    };
    let edit = |version: i64, range: (Value, Value), new: &str| {
        let range = map([("start", range.0), ("end", range.1)]);
        let change = map([("range", range), ("text", new.into())]);
        map([
            ("textDocument", doc(version)),
            ("contentChanges", vec![change].into()),
        ])
    };
    let end = text.lines().count() as i64;
    let mut version = 1;
    // Before the whole program is checked again, during that check, and a request that needs it.
    let calm = zex_lsp::CALM;
    for (what, at, typed, wait, count) in [
        (
            "a warning in a function",
            line,
            "fix unused = 1\n",
            Duration::ZERO,
            60,
        ),
        (
            "an error in a function",
            line,
            "fix n: int = \"\"\n",
            Duration::ZERO,
            60,
        ),
        (
            "the same while all is checked",
            line,
            "fix n: int = \"\"\n",
            calm,
            40,
        ),
        (
            "a new function",
            end,
            "fc new_one() { fix n = 1 }\n",
            Duration::ZERO,
            40,
        ),
    ] {
        std::thread::sleep(calm * 3);
        let mut times = Vec::new();
        let start = cpu(&e);
        for i in 0..count {
            // The server counts from the edit, 150 ms before the answer.
            std::thread::sleep(wait);
            let (to, new) = match i % 2 {
                0 => (pos(at, 0), typed),
                _ => (pos(at + 1, 0), ""),
            };
            version += 1;
            let t = Instant::now();
            let p = edit(version, (pos(at, 0), to), new);
            e.note("textDocument/didChange", p);
            let m = e.next().unwrap();
            times.push(t.elapsed().saturating_sub(zex_lsp::QUIET));
            assert_eq!(m.at(&["params", "version"]), Some(&version.into()));
            let list = m.at(&["params", "diagnostics"]).and_then(Value::list);
            assert_eq!(list.unwrap().is_empty(), i % 2 == 1);
        }
        print_times(what, times, cpu(&e) - start);
    }
    print_memory(&e, "after the edits");
    // A different text each time, as if someone were typing.
    e.deaf = true;
    let mut id = 100;
    for (what, method, typed) in [
        ("completion after `.`", "completion", format!("{local}.")),
        (
            "completion of a name",
            "completion",
            format!("fix q = {local}"),
        ),
        (
            "the signature of a call",
            "signatureHelp",
            "assert_eq(1, ".into(),
        ),
    ] {
        let mut times = Vec::new();
        let start = cpu(&e);
        for _ in 0..60 {
            version += 2;
            let new = format!("{typed}\n");
            let p = edit(version, (pos(line + 1, 0), pos(line + 1, 0)), &new);
            e.note("textDocument/didChange", p);
            id += 1;
            let t = Instant::now();
            let p = map([
                ("textDocument", doc(version)),
                ("position", pos(line + 1, typed.len() as i64)),
            ]);
            e.request(id.into(), &format!("textDocument/{method}"), p);
            let m = e.next().unwrap();
            times.push(t.elapsed());
            assert_eq!(m.get("id"), Some(&id.into()));
            assert!(
                m.get("result").is_some_and(|r| r.to_string().len() > 100),
                "{m}"
            );
            let p = edit(version + 1, (pos(line + 1, 0), pos(line + 2, 0)), "");
            e.note("textDocument/didChange", p);
        }
        print_times(what, times, cpu(&e) - start);
    }
    for method in ["hover", "references", "rename"] {
        let mut times = Vec::new();
        let start = cpu(&e);
        for _ in 0..10 {
            id += 1;
            let t = Instant::now();
            let p = map([
                ("textDocument", doc(version)),
                ("position", pos(line, column)),
                ("newName", "zz9".into()),
            ]);
            e.request(id.into(), &format!("textDocument/{method}"), p);
            let m = e.next().unwrap();
            assert!(m.get("result").is_some(), "{m}");
            times.push(t.elapsed());
        }
        print_times(method, times, cpu(&e) - start);
    }
    print_memory(&e, "at the end");
    e.stop().unwrap();
}
