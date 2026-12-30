//! Sends broken messages and random sequences of edits and requests. The server must always
//! answer, with a protocol error where appropriate, and never report a bug in itself.
//! `ZEX_FUZZ=<steps>` runs longer, `ZEX_SEED=<n>` picks another sequence.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::time::Duration;

mod common;

use common::{End, Start};
use zex_lsp::json::{self, map, Value};
use zex_lsp::{rpc, serve, uri, Env};

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) as usize % n.max(1)
    }

    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const METHODS: [&str; 10] = [
    "definition",
    "hover",
    "references",
    "inlayHint",
    "prepareRename",
    "rename",
    "completion",
    "signatureHelp",
    "documentSymbol",
    "formatting",
];

/// Pieces that the lexer and the parser treat specially.
const PIECES: [&str; 32] = [
    "(",
    ")",
    "{",
    "}",
    "[",
    "]",
    "\"",
    "\"{",
    "}\"",
    ".",
    "?.",
    ",",
    ":",
    "<",
    ">",
    "|",
    "//",
    "/*",
    "\n",
    "😀",
    "ố",
    "import app.a\n",
    "fc f(",
    "type T {\n",
    "match x {\n",
    "fix ",
    "-> ",
    "fc(",
    "99999999999999",
    "@if(",
    "self",
    "= ",
];

const TOML: &str = "[package]\nname = \"demo\"\nversion = \"0.1.0\"\n";

struct Fuzz {
    r: Rng,
    texts: Vec<String>,
    dir: PathBuf,
    to: Start,
    from: Receiver<Value>,
    id: i64,
    /// The positions of the words in the last full text of each file.
    words: BTreeMap<PathBuf, Vec<[i64; 2]>>,
    /// Files with an invalid edit, or `zex.toml` after any edit. Nothing useful can come from
    /// them until the full text is sent again.
    lost: BTreeSet<PathBuf>,
    /// The number of answers with some content, by method.
    useful: BTreeMap<String, usize>,
    asked: BTreeMap<i64, String>,
    /// The most recent messages, printed when something goes wrong.
    last: VecDeque<String>,
}

impl Fuzz {
    fn file(&mut self) -> PathBuf {
        let all = ["src/main.zex", "src/a.zex", "zex.toml", "alone.zex"];
        // The first one has the most to find.
        let i = match self.r.below(40) {
            0 => 2,
            n => [0, 0, 1, 3][n % 4],
        };
        self.dir.join(all[i])
    }

    /// The start of a word that was in the file recently, or a position nearby.
    fn pos(&mut self, p: &Path) -> Value {
        let far = [1 << 31, 1 << 31];
        let near = match self.r.below(40) {
            0 => far,
            _ => *self.words.get(p).map_or(&far, |w| self.r.pick(w)),
        };
        let off = [0, 0, 0, 1, 2, 5][self.r.below(6)];
        map([
            ("line", near[0].into()),
            ("character", (near[1] + off).into()),
        ])
    }

    fn range(&mut self, p: &Path) -> Value {
        let start = self.pos(p);
        let mut end = start.clone();
        if let Value::Map(e) = &mut end {
            let at = |k: &str| start.get(k).and_then(Value::int).unwrap_or(0);
            let more = [self.r.below(20) as i64 / 19, self.r.below(9) as i64];
            e.insert("line".into(), (at("line") + more[0]).into());
            e.insert("character".into(), (at("character") + more[1]).into());
        }
        map([("start", start), ("end", end)])
    }

    /// Records the full text of a file.
    fn set(&mut self, p: &Path, text: &str) {
        let mut words = vec![[0, 0]];
        for (l, line) in text.lines().enumerate() {
            let mut before = ' ';
            let mut col = 0;
            for c in line.chars() {
                if c.is_alphanumeric() && !before.is_alphanumeric() {
                    words.push([l as i64, col]);
                }
                col += c.len_utf16() as i64;
                before = c;
            }
        }
        self.words.insert(p.into(), words);
    }

    /// A piece of some program.
    fn piece(&mut self) -> String {
        if self.r.below(2) == 0 {
            return (*self.r.pick(&PIECES)).into();
        }
        let i = self.r.below(self.texts.len());
        let t: Vec<char> = self.texts[i].chars().collect();
        let at = self.r.below(t.len());
        let n = self.r.below(60);
        t[at..].iter().take(n).collect()
    }

    fn doc(&mut self) -> (Value, PathBuf) {
        let p = self.file();
        (map([("uri", uri::of_path(&p).into())]), p)
    }

    fn change(&mut self) -> Value {
        let (doc, file) = self.doc();
        let lost = self.lost.remove(&file);
        let one = match self.r.below(3) {
            n if n == 0 || lost => {
                let i = self.r.below(self.texts.len());
                let text = match file.ends_with("zex.toml") {
                    true => TOML.into(),
                    false => self.texts[i].clone(),
                };
                self.set(&file, &text);
                map([("text", text.into())])
            }
            _ => map([("range", self.range(&file)), ("text", self.piece().into())]),
        };
        let p = map([("textDocument", doc), ("contentChanges", vec![one].into())]);
        rpc::note("textDocument/didChange", p)
    }

    fn question(&mut self) -> Value {
        let (doc, file) = self.doc();
        let mut m = *self.r.pick(&METHODS);
        // It checks the whole program like `rename` does, but succeeds more often.
        if m == "references" && self.r.below(3) > 0 {
            m = "inlayHint";
        }
        let new = match self.r.below(4) {
            0 => self.piece(),
            _ => "zz9".into(),
        };
        let mut range = self.range(&file);
        if self.r.below(2) == 0 {
            let at = |l: i64| map([("line", l.into()), ("character", 0.into())]);
            range = map([("start", at(0)), ("end", at(1000))]);
        }
        let p = map([
            ("textDocument", doc),
            ("position", self.pos(&file)),
            ("range", range),
            ("newName", new.into()),
            ("context", map([("includeDeclaration", true.into())])),
        ]);
        let name = m.to_string();
        let mut m = rpc::note(&format!("textDocument/{m}"), p);
        self.id += 1;
        if let Value::Map(m) = &mut m {
            m.insert("id".into(), self.id.into());
        }
        self.asked.insert(self.id, name);
        m
    }

    /// Replaces a value with a different one.
    fn broken(&mut self, v: &mut Value) {
        let other = match self.r.below(7) {
            0 => Value::Null,
            1 => (-1).into(),
            2 => i64::MAX.into(),
            3 => "x".into(),
            4 => Vec::new().into(),
            5 => map([]),
            _ => Value::Float(1e300),
        };
        let inside = self.r.below(4) > 0;
        match v {
            Value::Map(m) if inside && !m.is_empty() => {
                let i = self.r.below(m.len());
                if let Some(v) = m.values_mut().nth(i) {
                    self.broken(v);
                }
            }
            Value::List(l) if inside && !l.is_empty() => {
                let i = self.r.below(l.len());
                self.broken(&mut l[i]);
            }
            v => *v = other,
        }
    }

    fn send(&mut self, body: Vec<u8>) {
        self.last
            .push_back(String::from_utf8_lossy(&body).into_owned());
        if self.last.len() > 400 {
            self.last.pop_front();
        }
        let head = format!("Content-Length: {}\r\n\r\n", body.len());
        self.to.write_all(head.as_bytes()).unwrap();
        self.to.write_all(&body).unwrap();
    }

    /// Reads messages until the answer arrives.
    fn wait(&mut self, id: i64) {
        loop {
            let m = match self.from.recv_timeout(Duration::from_secs(120)) {
                Ok(m) => m,
                Err(e) => self.fail(&format!("no answer to {id}: {e}")),
            };
            let code = m.at(&["error", "code"]).and_then(Value::int);
            let text = m.at(&["params", "message"]).and_then(Value::str);
            let bug = text.is_some_and(|t| t.contains("a bug in zex"));
            if code == Some(rpc::INTERNAL_ERROR) || bug {
                self.fail(&m.to_string());
            }
            let answer = m.get("id").and_then(Value::int);
            if let Some(method) = answer.and_then(|i| self.asked.remove(&i)) {
                let none = [Value::Null, Vec::new().into()];
                if m.get("result").is_some_and(|r| !none.contains(r)) {
                    *self.useful.entry(method).or_default() += 1;
                }
            }
            if m.get("method").is_none() && m.get("id") == Some(&id.into()) {
                return;
            }
        }
    }

    fn fail(&self, what: &str) -> ! {
        let all: Vec<&str> = self.last.iter().map(|s| &**s).collect();
        let to = self.dir.join("messages.txt");
        std::fs::write(&to, all.join("\n")).unwrap();
        panic!("{what}; the last messages are in {}", to.display());
    }

    fn step(&mut self) {
        let mut m = match self.r.below(3) {
            0 => self.change(),
            _ => self.question(),
        };
        let mut body = match self.r.below(6) {
            0 => {
                self.lost.extend(self.words.keys().cloned());
                self.broken(&mut m);
                m.to_string().into_bytes()
            }
            _ => m.to_string().into_bytes(),
        };
        if self.r.below(12) == 0 {
            self.lost.extend(self.words.keys().cloned());
            for _ in 0..=self.r.below(3) {
                if body.is_empty() {
                    break;
                }
                let i = self.r.below(body.len());
                match self.r.below(3) {
                    0 => drop(body.remove(i)),
                    1 => body.insert(i, self.r.below(256) as u8),
                    _ => body.truncate(i.max(1)),
                }
            }
        }
        self.send(body);
        let toml = self.dir.join("zex.toml");
        if self.r.below(4) == 0 && self.lost.contains(&toml) {
            let doc = map([("uri", uri::of_path(&toml).into())]);
            let all = vec![map([("text", TOML.into())])];
            let p = map([("textDocument", doc), ("contentChanges", all.into())]);
            let m = rpc::note("textDocument/didChange", p);
            self.send(m.to_string().into_bytes());
            self.lost.remove(&toml);
        }
        // Sometimes waits for a check to finish before sending more.
        let method = match self.r.below(3) {
            0 => "textDocument/hover",
            _ => "$/nothing",
        };
        let file = map([("uri", uri::of_path(&self.dir.join("src/main.zex")).into())]);
        let mut ask = rpc::note(method, map([("textDocument", file)]));
        self.id += 1;
        if let Value::Map(m) = &mut ask {
            m.insert("id".into(), self.id.into());
        }
        self.send(ask.to_string().into_bytes());
        self.wait(self.id);
    }
}

fn texts() -> Vec<String> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests");
    let mut all = Vec::new();
    for d in ["run", "fail", "zir_borrow"] {
        let files = std::fs::read_dir(dir.join(d)).unwrap();
        let mut files: Vec<PathBuf> = files.map(|e| e.unwrap().path()).collect();
        files.sort();
        let zex = files
            .iter()
            .filter(|p| p.extension().is_some_and(|e| e == "zex"));
        all.extend(zex.filter_map(|p| std::fs::read_to_string(p).ok()));
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir.join("attack"))
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    files.sort();
    for p in files {
        // These files contain many programs each.
        let text = std::fs::read_to_string(p).unwrap();
        let parts = text.split("//# ").skip(1);
        all.extend(parts.map(|p| p.split_once('\n').unwrap().1.to_string()));
    }
    all.retain(|t| t.len() < 6000 && !t.is_empty());
    all
}

fn one(seed: u64, steps: usize) -> BTreeMap<String, usize> {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("fuzz{seed}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    let dir = dir.canonicalize().unwrap();
    std::fs::write(dir.join("zex.toml"), TOML).unwrap();
    let main = "import app.a\n\nfc main() { print(a.one()) }\n";
    std::fs::write(dir.join("src/main.zex"), main).unwrap();
    std::fs::write(dir.join("src/a.zex"), "pub fc one(): int { 1 }\n").unwrap();

    let (to, input) = channel();
    let (output, from) = channel();
    let env = Env {
        version: "1".into(),
        packages: zex_pkg::Options {
            offline: true,
            ..zex_pkg::Options::from_env()
        },
        stack: 512 << 20,
        quiet: Duration::ZERO,
        calm: Duration::from_millis(20),
        slow: Duration::from_secs(60),
        times: false,
        stuck: None,
    };
    let server = std::thread::spawn(move || {
        let input = BufReader::new(End::new(input));
        serve(input, Start(output), env)
    });
    let (said, answers) = channel();
    std::thread::spawn(move || {
        let mut r = BufReader::new(End::new(from));
        while let Ok(Some(b)) = rpc::read_frame(&mut r) {
            if said.send(json::parse(&b).unwrap()).is_err() {
                break;
            }
        }
    });
    let mut f = Fuzz {
        r: Rng(seed * 2 + 1),
        texts: texts(),
        dir,
        to: Start(to),
        from: answers,
        id: 1,
        words: BTreeMap::new(),
        lost: BTreeSet::new(),
        useful: BTreeMap::new(),
        asked: BTreeMap::new(),
        last: VecDeque::new(),
    };
    let caps = map([("capabilities", map([]))]);
    let mut init = rpc::note("initialize", caps);
    if let Value::Map(m) = &mut init {
        m.insert("id".into(), 1.into());
    }
    f.send(init.to_string().into_bytes());
    f.wait(1);
    for (i, p) in ["src/main.zex", "src/a.zex", "zex.toml", "alone.zex"]
        .iter()
        .enumerate()
    {
        let p = f.dir.join(p);
        let text = std::fs::read_to_string(&p).unwrap_or_else(|_| f.texts[i].clone());
        f.set(&p, &text);
        let doc = map([
            ("uri", uri::of_path(&p).into()),
            ("version", 1.into()),
            ("text", text.into()),
        ]);
        let open = rpc::note("textDocument/didOpen", map([("textDocument", doc)]));
        f.send(open.to_string().into_bytes());
    }
    for _ in 0..steps {
        f.step();
    }
    let mut bye = rpc::note("shutdown", Value::Null);
    if let Value::Map(m) = &mut bye {
        m.insert("id".into(), (-7).into());
    }
    f.send(bye.to_string().into_bytes());
    f.wait(-7);
    f.send(rpc::note("exit", Value::Null).to_string().into_bytes());
    assert_eq!(server.join().unwrap(), 0);
    f.useful
}

#[test]
fn no_message_and_no_edit_finds_a_bug() {
    let number = |k: &str, or: u64| {
        let v = std::env::var(k).ok();
        v.map_or(or, |v| v.parse().unwrap())
    };
    let steps = number("ZEX_FUZZ", 20_000) as usize;
    let seed = number("ZEX_SEED", 1);
    let threads = 8;
    let all: Vec<_> = (0..threads)
        .map(|t| std::thread::spawn(move || one(seed + t, steps / threads as usize)))
        .collect();
    let all: Vec<_> = all.into_iter().map(|t| t.join()).collect();
    let mut useful = BTreeMap::<String, usize>::new();
    for r in all {
        for (m, n) in r.expect("see above") {
            *useful.entry(m).or_default() += n;
        }
    }
    println!("answers with something in them: {useful:?}");
    // Every method needs some real answers, or the steps test nothing.
    let enough = |m: &&str| useful.get(*m).is_some_and(|n| *n >= steps / 400);
    assert!(METHODS.iter().all(enough));
}

/// Headers and bodies, cut off or changed at any position.
#[test]
fn any_bytes_end_or_give_a_message() {
    let mut r = Rng(3);
    let good =
        b"Content-Length: 35\r\nContent-Type: x\r\n\r\n{\"jsonrpc\":\"2.0\",\"method\":\"abcdef\"}";
    for _ in 0..200_000 {
        let mut b = good.repeat(2);
        for _ in 0..=r.below(4) {
            let i = r.below(b.len());
            match r.below(3) {
                0 => drop(b.remove(i)),
                1 => b.insert(i, r.below(256) as u8),
                _ => b[i] = r.below(256) as u8,
            }
        }
        let mut s = &b[..];
        while let Ok(Some(m)) = rpc::read_frame(&mut s) {
            rpc::read_message(&m);
        }
    }
}
