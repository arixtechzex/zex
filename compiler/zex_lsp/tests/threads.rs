//! A check can't be interrupted. If one never ends, the user is told, and only
//! what depends on it is held up.

mod common;

use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::thread::JoinHandle;
use std::time::Duration;

use common::{End, Start};
use zex_lsp::json::{self, map, Value};
use zex_lsp::{rpc, serve, uri, Env};

struct Session {
    to: Option<Start>,
    from: Receiver<Value>,
    server: JoinHandle<u8>,
    dir: PathBuf,
    id: i64,
}

impl Session {
    fn start(name: &str, slow: Duration) -> Session {
        let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (to, input) = channel();
        let (output, from) = channel();
        let env = Env {
            version: "1".into(),
            packages: zex_pkg::Options {
                offline: true,
                ..zex_pkg::Options::from_env()
            },
            stack: 512 << 20,
            quiet: Duration::from_millis(10),
            // Check the whole program only when a request needs it.
            calm: Duration::from_secs(1 << 20),
            slow,
            times: false,
            stuck: Some(stuck),
        };
        let server = std::thread::spawn(move || {
            let input = BufReader::new(End::new(input));
            serve(input, Start(output), env)
        });
        let (said, answers) = channel();
        std::thread::spawn(move || {
            let mut r = BufReader::new(End::new(from));
            while let Ok(Some(b)) = rpc::read_frame(&mut r) {
                let _ = said.send(json::parse(&b).unwrap());
            }
        });
        let mut s = Session {
            to: Some(Start(to)),
            from: answers,
            server,
            dir: dir.canonicalize().unwrap(),
            id: 0,
        };
        s.ask("initialize", map([]));
        s.next();
        s.tell("initialized", map([]));
        s
    }

    fn send(&mut self, m: &Value) {
        let mut b = Vec::new();
        rpc::write_frame(&mut b, m).unwrap();
        self.to.as_mut().unwrap().write_all(&b).unwrap();
    }

    fn tell(&mut self, method: &str, p: Value) {
        self.send(&rpc::note(method, p));
    }

    fn ask(&mut self, method: &str, p: Value) -> i64 {
        self.id += 1;
        let mut m = rpc::note(method, p);
        if let Value::Map(m) = &mut m {
            m.insert("id".into(), self.id.into());
        }
        self.send(&m);
        self.id
    }

    fn next(&mut self) -> Value {
        let m = self.from.recv_timeout(Duration::from_secs(120));
        m.expect("the server says nothing")
    }

    fn doc(&self, file: &str, version: i64) -> Value {
        let uri = uri::of_path(&self.dir.join(file));
        map([("uri", uri.into()), ("version", version.into())])
    }

    fn open(&mut self, file: &str, text: &str) {
        let mut doc = self.doc(file, 1);
        if let Value::Map(d) = &mut doc {
            d.insert("text".into(), text.into());
        }
        self.tell("textDocument/didOpen", map([("textDocument", doc)]));
    }

    fn change(&mut self, file: &str, version: i64, text: &str) {
        let all = vec![map([("text", text.into())])];
        let p = [
            ("textDocument", self.doc(file, version)),
            ("contentChanges", all.into()),
        ];
        self.tell("textDocument/didChange", map(p));
    }

    fn about(&mut self, method: &str, file: &str, line: i64, column: i64) -> i64 {
        let at = map([("line", line.into()), ("character", column.into())]);
        let p = map([("textDocument", self.doc(file, 1)), ("position", at)]);
        self.ask(&format!("textDocument/{method}"), p)
    }

    /// The next message must be the diagnostics for this version, with these codes.
    fn said(&mut self, file: &str, version: i64, codes: &[&str]) {
        let m = self.next();
        let p = m.get("params").unwrap_or(&m);
        let uri = uri::of_path(&self.dir.join(file));
        assert_eq!(p.get("uri").and_then(Value::str), Some(&*uri), "{m}");
        assert_eq!(p.get("version"), Some(&version.into()), "{m}");
        let list = p.get("diagnostics").and_then(Value::list).unwrap();
        let got: Vec<_> = list.iter().filter_map(|d| d.get("code")?.str()).collect();
        assert_eq!(got, codes, "{m}");
    }

    fn answer(&mut self, id: i64) -> Value {
        let m = self.next();
        assert_eq!(m.get("id"), Some(&id.into()), "{m}");
        m
    }

    fn stop(mut self) {
        let id = self.ask("shutdown", Value::Null);
        self.answer(id);
        self.tell("exit", Value::Null);
        self.to = None;
        assert_eq!(self.server.join().unwrap(), 0);
    }
}

/// The check of this text never ends (see `stuck`).
const ENDLESS: &str = "fc main() {\n    fix endless = 1\n}\n";

/// No program can cause an endless check, since everything has a limit. A bug
/// in the checker could, though.
fn stuck(text: &str) {
    if text == ENDLESS {
        loop {
            std::thread::park();
        }
    }
}

/// Accepts the first bytes and then blocks.
struct Stuck(Option<std::sync::mpsc::Sender<()>>);

impl Write for Stuck {
    fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
        drop(self.0.take());
        loop {
            std::thread::park();
        }
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Even if the session's own thread is busy at that moment.
#[test]
fn the_session_ends_when_nobody_reads() {
    for (last, code) in [(None, 1), (Some("shutdown"), 0), (Some("exit"), 0)] {
        let (to, input) = channel();
        let (stuck, waits) = channel();
        let env = Env {
            version: "1".into(),
            packages: zex_pkg::Options::from_env(),
            stack: 8 << 20,
            quiet: zex_lsp::QUIET,
            calm: zex_lsp::CALM,
            slow: zex_lsp::SLOW,
            times: false,
            stuck: None,
        };
        let server = std::thread::spawn(move || {
            let input = BufReader::new(End::new(input));
            serve(input, Stuck(Some(stuck)), env)
        });
        let mut to = Start(to);
        let mut send = |method: &str, id: Option<i64>| {
            let mut m = rpc::note(method, map([]));
            if let (Value::Map(m), Some(id)) = (&mut m, id) {
                m.insert("id".into(), id.into());
            }
            rpc::write_frame(&mut to, &m).unwrap();
        };
        send("initialize", Some(1));
        assert!(waits.recv().is_err());
        if last.is_some() {
            send("shutdown", Some(2));
        }
        if last == Some("exit") {
            send("exit", None);
            // The input stays open.
            assert_eq!(server.join().unwrap(), code);
            continue;
        }
        drop(to);
        assert_eq!(server.join().unwrap(), code, "{last:?}");
    }
}

const GOOD: &str = "fc give(): int { 1 }\n\nfc main() { print(give()) }\n";

#[test]
fn a_check_that_does_not_end_stops_nothing_else() {
    // Long enough that nothing before the hover is answered because of it.
    let mut s = Session::start("endless", Duration::from_secs(40));
    s.open("a.zex", GOOD);
    s.said("a.zex", 1, &[]);
    // Once this is answered, the server has the base for `a.zex`.
    let id = s.about("completion", "a.zex", 2, 13);
    s.answer(id);
    s.open("b.zex", ENDLESS);

    // Edits inside a function don't need the thread that is stuck.
    s.change("a.zex", 2, &GOOD.replace("{ 1 }", "{ \"1\" }"));
    s.said("a.zex", 2, &["E0401"]);
    s.change("a.zex", 3, GOOD);
    s.said("a.zex", 3, &[]);
    let id = s.about("completion", "a.zex", 2, 13);
    let m = s.answer(id);
    assert!(m.to_string().contains("give"), "{m}");
    for method in ["documentSymbol", "formatting"] {
        let id = s.about(method, "b.zex", 0, 0);
        assert!(s.answer(id).get("result").is_some());
    }

    // Requests that need the check wait until it is considered stuck.
    let id = s.about("hover", "b.zex", 1, 9);
    let m = s.next();
    let method = m.get("method").and_then(Value::str);
    assert_eq!(method, Some("window/showMessage"), "{m}");
    let m = s.answer(id);
    let code = m.at(&["error", "code"]).and_then(Value::int);
    assert_eq!(code, Some(rpc::REQUEST_FAILED), "{m}");

    // A new text gets things going again.
    s.change("b.zex", 2, GOOD);
    s.said("b.zex", 2, &[]);
    for file in ["a.zex", "b.zex"] {
        let id = s.about("hover", file, 0, 4);
        let m = s.answer(id);
        assert!(m.to_string().contains("fc give(): int"), "{m}");
        let id = s.about("completion", file, 2, 13);
        let m = s.answer(id);
        assert!(m.to_string().contains("give"), "{m}");
    }
    s.stop();
}

#[test]
fn the_session_ends_while_a_check_does_not() {
    let mut s = Session::start("ends", Duration::from_millis(300));
    // Three threads are stuck or waiting, and no more are started after that.
    for i in 0..5 {
        let file = format!("{i}.zex");
        s.open(&file, ENDLESS);
        std::thread::sleep(Duration::from_millis(400));
    }
    let id = s.about("hover", "0.zex", 1, 9);
    loop {
        let m = s.next();
        if m.get("id") == Some(&id.into()) {
            assert!(m.get("error").is_some(), "{m}");
            break;
        }
    }
    s.stop();
}
