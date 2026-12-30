//! The session with one editor: what it has open, what we've told it, and how to
//! handle each message. All of this runs in one thread that never checks anything.
//! It leaves that to two others (`work`), so it can always respond.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Sender};
use std::sync::Arc;
use std::time::Instant;

use crate::check::{now, real, Doc, Docs, Said, Target};
use crate::json::{map, Value};
use crate::rpc::*;
use crate::text::Text;
use crate::work::{nothing, pos, uri_of, work, Asked, Done, Job, Roots, Seen};
use crate::{ask, complete, uri, Env, PANICKED};

/// What we know about a program. Its state is a number that changes whenever
/// something it depends on changes.
#[derive(Default)]
struct Program {
    state: u64,
    /// The state after the last change that wasn't just the text of an open file.
    disk: u64,
    /// The state that `last` is for, if the whole program was checked for it.
    whole: Option<u64>,
    /// The state for which we checked only the edited functions, or found that
    /// this wasn't possible.
    quick: Option<u64>,
    /// What to do as soon as a thread is available.
    want_whole: bool,
    want_quick: bool,
    last: Option<Seen>,
    /// The `disk` of the base in the second thread.
    base: Option<u64>,
    /// Its last check produced no base.
    baseless: bool,
    /// The first thread has the tables for `last`.
    tables: bool,
    /// The state whose check took too long.
    endless: Option<u64>,
}

impl Program {
    /// `last` isn't about the current files.
    fn stale(&self) -> bool {
        self.whole != Some(self.state)
    }

    /// A check is going to happen.
    fn waits(&self) -> bool {
        self.stale() && self.endless != Some(self.state)
    }

    fn touch(&mut self, state: u64, disk: bool) {
        self.state = state;
        if disk {
            self.disk = state;
        }
    }
}

/// A completion that's waiting for the second thread.
struct Typing {
    id: Value,
    t: Target,
    path: PathBuf,
    asked: complete::Asked,
    call: bool,
    docs: Docs,
}

/// One of the two checking threads.
struct Hand {
    id: u64,
    jobs: Sender<Job>,
    /// What it's doing and since when.
    doing: Option<(Instant, Doing)>,
    /// It should have finished long ago.
    late: bool,
}

impl Hand {
    fn checks(&self, t: &Target, state: u64) -> bool {
        matches!(&self.doing, Some((_, Doing::Check(u, s))) if u == t && *s == state)
    }
}

/// A request stays here until nobody needs the answer any more.
enum Doing {
    Check(Target, u64),
    Quick(Target, u64),
    Names(Target, Option<(Value, PathBuf)>),
    Typing(Target, Option<Value>),
}

impl Doing {
    fn program(&self) -> &Target {
        match self {
            Doing::Check(t, _) | Doing::Quick(t, _) => t,
            Doing::Names(t, _) | Doing::Typing(t, _) => t,
        }
    }
}

/// Maximum number of threads stuck in an endless check that we leave behind.
const MAX_LOST: usize = 2;

/// Requests answered from the tables of a check.
const ABOUT_NAMES: [&str; 6] = [
    "textDocument/definition",
    "textDocument/hover",
    "textDocument/references",
    "textDocument/inlayHint",
    "textDocument/prepareRename",
    "textDocument/rename",
];

#[derive(PartialEq)]
enum Phase {
    New,
    Running,
    /// After `shutdown`.
    Over,
}

pub struct Server<W> {
    out: W,
    env: Arc<Env>,
    queue: Arc<Queue>,
    phase: Phase,
    docs: Docs,
    programs: BTreeMap<Target, Program>,
    /// The last number used for a state.
    state: u64,
    /// When to look at what was edited.
    soon: Option<Instant>,
    /// When to check whole programs.
    calm: Option<Instant>,
    /// Requests that wait for the whole program to be checked.
    waiting: Vec<Asked>,
    typing: Vec<Typing>,
    /// The thread for whole programs, and the quick one.
    hands: [Hand; 2],
    /// Threads left behind because they never finish.
    lost: BTreeSet<u64>,
    next_hand: u64,
    /// We've told the editor that a check doesn't end.
    told: bool,
    /// The diagnostics that the editor currently has.
    shown: BTreeMap<PathBuf, (Option<i64>, Vec<Value>)>,
    roots: Roots,
    /// The editor can tell us when files on disk change.
    can_watch: bool,
    /// The editor has stopped listening.
    gone: bool,
    panics: u32,
}

const WHOLE: usize = 0;
const QUICK: usize = 1;

impl<W: Write> Server<W> {
    pub fn new(out: W, env: Env, queue: Arc<Queue>) -> Self {
        let env = Arc::new(env);
        let hands = [0, 1].map(|id| hand(id, &queue, &env));
        Server {
            out,
            env,
            queue,
            phase: Phase::New,
            docs: Docs::new(),
            programs: BTreeMap::new(),
            state: 0,
            soon: None,
            calm: None,
            waiting: Vec::new(),
            typing: Vec::new(),
            hands,
            lost: BTreeSet::new(),
            next_hand: 2,
            told: false,
            shown: BTreeMap::new(),
            roots: Roots::default(),
            can_watch: false,
            gone: false,
            panics: 0,
        }
    }

    /// Runs to the end and returns the exit code.
    pub fn run(mut self) -> u8 {
        while !self.gone {
            let late = |h: &Hand| Some(h.doing.as_ref().filter(|_| !h.late)?.0 + self.env.slow);
            let late = self.hands.iter().filter_map(late).min();
            let until = [self.soon, self.calm, late].into_iter().flatten().min();
            match self.queue.pop(until) {
                Next::Time => self.time(),
                Next::End => break,
                Next::Message(Message::Request { id, method, params }) => {
                    if let Some(r) = self.request(&id, &method, &params) {
                        self.send(answer(id, r));
                    }
                }
                Next::Message(Message::Note { method, .. }) if method == "exit" => break,
                Next::Message(Message::Note { method, params }) => self.note(&method, &params),
                Next::Message(Message::Answer) => {}
                Next::Message(Message::Bad(id, fault)) => self.send(answer(id, Err(fault))),
                Next::Done(hand, d) => self.done(hand, d),
            }
            self.give_work();
        }
        match self.phase {
            _ if self.panics > 0 => PANICKED,
            Phase::Over => 0,
            _ => 1,
        }
    }

    fn send(&mut self, v: Value) {
        self.gone |= write_frame(&mut self.out, &v).is_err();
    }

    /// Goes to wherever the editor keeps its servers' logs.
    fn log(&mut self, message: String) {
        let p = map([("type", 1.into()), ("message", message.into())]);
        self.send(note("window/logMessage", p));
    }

    /// Last line of defense against bugs. The session goes on, and the exit
    /// code tells about it.
    fn guard<T>(&mut self, f: impl FnOnce(&mut Self) -> T) -> Option<T> {
        let r = catch_unwind(AssertUnwindSafe(|| f(self)));
        self.panics += u32::from(r.is_err());
        r.ok()
    }

    /// Without a result, the answer comes later.
    fn request(
        &mut self,
        id: &Value,
        method: &str,
        params: &Value,
    ) -> Option<Result<Value, Fault>> {
        let bad = |what: &str| Some(Err((INVALID_REQUEST, what.to_string())));
        match (&self.phase, method) {
            (Phase::New, "initialize") => {
                if !matches!(params, Value::Map(_)) {
                    let what = "`initialize` takes an object";
                    return Some(Err((INVALID_PARAMS, what.into())));
                }
                let r = self.guard(|s| s.initialize(params));
                return Some(r.ok_or_else(bug));
            }
            (Phase::New, _) => {
                let what = "`initialize` comes first";
                return Some(Err((NOT_INITIALIZED, what.into())));
            }
            (Phase::Running, "initialize") => return bad("`initialize` comes only once"),
            (Phase::Over, _) => return bad("the server was shut down"),
            (Phase::Running, _) => {}
        }
        let cancel = |m: &Message| {
            matches!(m, Message::Note { method, params }
                if method == "$/cancelRequest" && params.get("id") == Some(id))
        };
        if self.queue.any(cancel) {
            return Some(Err(cancelled()));
        }
        if method == "shutdown" {
            self.phase = Phase::Over;
            self.programs.clear();
            (self.soon, self.calm) = (None, None);
            self.refuse(|_, _| true, cancelled);
            self.refuse_typing(|_| true, cancelled);
            return Some(Ok(Value::Null));
        }
        if ABOUT_NAMES.contains(&method) {
            let path = self.path_of(params);
            let known = |p: &PathBuf| self.docs.get(p).is_some_and(|d| d.text.is_some());
            let Some(path) = path.filter(known) else {
                return Some(Ok(Value::Null));
            };
            self.waiting.push(Asked {
                id: id.clone(),
                method: method.into(),
                params: params.clone(),
                path,
            });
            return None;
        }
        if method == "textDocument/completion" || method == "textDocument/signatureHelp" {
            let call = method == "textDocument/signatureHelp";
            let r = self.guard(|s| s.while_typing(id, params, call));
            return r.unwrap_or_else(|| Some(Err(bug())));
        }
        let r = self.guard(|s| match method {
            "textDocument/formatting" => Ok(s.formatting(params)),
            "textDocument/documentSymbol" => Ok(s.source(params).map_or(Value::Null, ask::symbols)),
            _ => Err((METHOD_NOT_FOUND, "there is no such request".into())),
        });
        Some(r.unwrap_or_else(|| Err(bug())))
    }

    /// Completion, or the signature of the call around the position. Doesn't wait for
    /// an upcoming check unless it's the first one.
    fn while_typing(
        &mut self,
        id: &Value,
        params: &Value,
        call: bool,
    ) -> Option<Result<Value, Fault>> {
        let Some(at) = pos(params.get("position")) else {
            return Some(Err((INVALID_PARAMS, "a bad position".into())));
        };
        let none = Some(Ok(nothing(call)));
        let path = self.path_of(params);
        let text = path.as_ref().and_then(|p| self.docs.get(p)?.text.as_ref());
        let (Some(path), Some(text)) = (&path, text) else {
            return none;
        };
        let at = text.offset(at);
        let asked = match call {
            true => complete::at_call(text.as_str(), at),
            false => complete::at_name(text.as_str(), at),
        };
        let (Some(asked), Some(t)) = (asked, self.program_of(path)) else {
            return none;
        };
        self.typing.push(Typing {
            id: id.clone(),
            t,
            path: path.clone(),
            asked,
            call,
            docs: self.docs.clone(),
        });
        None
    }

    /// The program that the file was last seen in.
    fn program_of(&self, path: &Path) -> Option<Target> {
        let t = Target::of(path)?;
        let alone = Target::alone(path);
        let has = |t: &Target| {
            let last = self.programs.get(t).and_then(|p| p.last.as_ref());
            last.is_some_and(|l| l.files.contains_key(path))
        };
        Some(if !has(&t) && has(&alone) { alone } else { t })
    }

    /// The file that a message is about.
    fn path_of(&self, params: &Value) -> Option<PathBuf> {
        let uri = params.at(&["textDocument", "uri"])?.str()?;
        uri::to_path(uri).map(|p| real(&p))
    }

    /// The text of the open Zex file that a message is about.
    fn source(&self, params: &Value) -> Option<&Text> {
        let path = self.path_of(params)?;
        let path = path
            .extension()
            .is_some_and(|e| e == "zex")
            .then_some(path)?;
        self.docs.get(&path)?.text.as_deref()
    }

    /// Answers pending requests about names with an error.
    fn refuse(&mut self, which: impl Fn(&Value, &Path) -> bool, why: fn() -> Fault) {
        let all = std::mem::take(&mut self.waiting);
        let (out, stay): (Vec<_>, _) = all.into_iter().partition(|a| which(&a.id, &a.path));
        self.waiting = stay;
        let mut out: Vec<Value> = out.into_iter().map(|a| a.id).collect();
        if let Some((_, Doing::Names(_, a))) = &mut self.hands[WHOLE].doing {
            out.extend(a.take_if(|a| which(&a.0, &a.1)).map(|a| a.0));
        }
        for id in out {
            self.send(answer(id, Err(why())));
        }
    }

    /// Same for requests during typing. They aren't affected by edits, since the editor
    /// takes whatever still fits from the answer.
    fn refuse_typing(&mut self, which: impl Fn(&Value) -> bool, why: fn() -> Fault) {
        let all = std::mem::take(&mut self.typing);
        let (out, stay): (Vec<_>, _) = all.into_iter().partition(|a| which(&a.id));
        self.typing = stay;
        let mut out: Vec<Value> = out.into_iter().map(|a| a.id).collect();
        if let Some((_, Doing::Typing(_, id))) = &mut self.hands[QUICK].doing {
            out.extend(id.take_if(|id| which(id)));
        }
        for id in out {
            self.send(answer(id, Err(why())));
        }
    }

    /// The program containing the file, if it was checked in its current state.
    fn fresh(&self, path: &Path) -> Option<Target> {
        let ready = |t: &Target| self.programs.get(t).is_some_and(|p| !p.stale());
        let t = Target::of(path)?;
        if !ready(&t) {
            return None;
        }
        let last = self.programs.get(&t)?.last.as_ref()?;
        if last.whole && !last.files.contains_key(path) {
            let alone = Target::alone(path);
            return ready(&alone).then_some(alone);
        }
        Some(t)
    }

    fn formatting(&mut self, params: &Value) -> Value {
        let Some(text) = self.source(params) else {
            return Value::Null;
        };
        match zex_fmt::format("", text.as_str()) {
            Ok(new) => ask::formatting(text, &new),
            Err(zex_fmt::Refused::Syntax(..)) => Value::Null,
            Err(zex_fmt::Refused::Internal(e)) => {
                self.log(format!("formatting: {e}; this is a bug in zex"));
                Value::Null
            }
        }
    }

    fn initialize(&mut self, params: &Value) -> Value {
        self.phase = Phase::Running;
        let folders = params.get("workspaceFolders").and_then(Value::list);
        let mut uris: Vec<&Value> = folders.into_iter().flatten().collect();
        uris.retain(|f| f.get("uri").is_some());
        let mut uris: Vec<&Value> = uris.iter().filter_map(|f| f.get("uri")).collect();
        if uris.is_empty() {
            uris.extend(params.get("rootUri"));
        }
        let paths = uris.iter().filter_map(|u| uri::to_path(u.str()?));
        self.roots = Arc::new(paths.map(|p| (real(&p), p)).collect());
        let watch = [
            "capabilities",
            "workspace",
            "didChangeWatchedFiles",
            "dynamicRegistration",
        ];
        self.can_watch = params.at(&watch) == Some(&true.into());
        let sync = map([
            ("openClose", true.into()),
            // Incremental.
            ("change", 2.into()),
            ("save", true.into()),
        ]);
        map([
            (
                "capabilities",
                map([
                    ("positionEncoding", "utf-16".into()),
                    ("textDocumentSync", sync),
                    ("documentFormattingProvider", true.into()),
                    ("definitionProvider", true.into()),
                    ("hoverProvider", true.into()),
                    ("documentSymbolProvider", true.into()),
                    ("referencesProvider", true.into()),
                    ("inlayHintProvider", true.into()),
                    (
                        "completionProvider",
                        map([("triggerCharacters", triggers(&["."]))]),
                    ),
                    (
                        "signatureHelpProvider",
                        map([("triggerCharacters", triggers(&["(", ","]))]),
                    ),
                    ("renameProvider", map([("prepareProvider", true.into())])),
                ]),
            ),
            (
                "serverInfo",
                map([
                    ("name", "zex".into()),
                    ("version", self.env.version.as_str().into()),
                ]),
            ),
        ])
    }

    fn note(&mut self, method: &str, params: &Value) {
        if self.phase != Phase::Running {
            return;
        }
        let r = self.guard(|s| match method {
            "$/cancelRequest" => {
                s.refuse(|id, _| Some(id) == params.get("id"), cancelled);
                s.refuse_typing(|id| Some(id) == params.get("id"), cancelled);
                Ok(())
            }
            "initialized" => {
                s.watch();
                Ok(())
            }
            "textDocument/didOpen" => s.did_open(params),
            "textDocument/didChange" => s.did_change(params),
            "textDocument/didClose" => s.did_close(params),
            "textDocument/didSave" => {
                // Without a watcher, this is when the disk may have changed.
                if !s.can_watch {
                    s.all_stale();
                }
                if s.programs.values().any(Program::waits) {
                    s.calm = Some(Instant::now());
                }
                Ok(())
            }
            "workspace/didChangeWatchedFiles" => {
                s.files_changed(params);
                Ok(())
            }
            _ => Ok(()),
        });
        match r {
            Some(Ok(())) => {}
            Some(Err(what)) => self.log(format!("{method}: {what}")),
            None => self.log(format!("{method}: {}", bug().1)),
        }
    }

    /// Asks to be told about changes on disk.
    fn watch(&mut self) {
        if !self.can_watch {
            return;
        }
        let kinds = ["**/*.zex", "**/zex.toml", "**/zex.lock"];
        let watchers = kinds.map(|k| map([("globPattern", k.into())])).to_vec();
        let one = map([
            ("id", "files".into()),
            ("method", "workspace/didChangeWatchedFiles".into()),
            ("registerOptions", map([("watchers", watchers.into())])),
        ]);
        let mut m = note(
            "client/registerCapability",
            map([("registrations", vec![one].into())]),
        );
        if let Value::Map(m) = &mut m {
            m.insert("id".into(), "watch".into());
        }
        self.send(m);
    }

    /// Opens or closes a file. Programs go stale if that gives them a different text
    /// than the one they read.
    fn edit(&mut self, path: &Path, f: impl FnOnce(&mut Docs)) {
        f(&mut self.docs);
        let now = now(path, &self.docs);
        let doc = self.docs.get(path).filter(|d| d.text.is_some());
        let version = doc.map(|d| d.version);
        self.state += 1;
        for p in self.programs.values_mut() {
            let stale = p.stale();
            let Some(last) = &mut p.last else { continue };
            if last.asked.get(path).is_some_and(|h| *h != now) {
                p.touch(self.state, true);
            } else if let Some(s) = last.files.get_mut(path).filter(|_| !stale) {
                // The diagnostics hold for this version too.
                s.version = version;
            }
        }
        self.plan();
        self.publish();
        if self.programs.values().any(Program::waits) {
            self.soon.get_or_insert_with(Instant::now);
        }
    }

    fn did_open(&mut self, params: &Value) -> Result<(), String> {
        let d = params.get("textDocument");
        let uri = d.and_then(|d| d.get("uri")?.str());
        let version = d.and_then(|d| d.get("version")?.int());
        let text = d.and_then(|d| d.get("text")?.str());
        let (Some(uri), Some(version), Some(text)) = (uri, version, text) else {
            return Err("the document has no `uri`, `version` or `text`".into());
        };
        let Some(path) = uri::to_path(uri).map(|p| real(&p)) else {
            return Ok(());
        };
        if Target::of(&path).is_none() {
            return Ok(());
        }
        let text = Text::new(text.into());
        let doc = Doc {
            uri: uri.into(),
            version,
            large: text.is_none(),
            text: text.map(Arc::new),
        };
        self.edit(&path, |docs| {
            docs.insert(path.clone(), doc);
        });
        Ok(())
    }

    fn did_change(&mut self, params: &Value) -> Result<(), String> {
        let uri = params.at(&["textDocument", "uri"]).and_then(Value::str);
        let path = uri::to_path(uri.ok_or("no `uri`")?).map(|p| real(&p));
        let Some((path, doc)) = path.and_then(|p| Some((p.clone(), self.docs.get_mut(&p)?))) else {
            return Ok(());
        };
        let version = params.at(&["textDocument", "version"]);
        if let Some(v) = version.and_then(Value::int) {
            doc.version = v;
        }
        let changes = params.get("contentChanges").and_then(Value::list);
        let old = doc.text.take();
        // If there's no text we use the file on disk.
        let mut disk = old.is_none();
        let r = change(old.map(Arc::unwrap_or_clone), changes);
        let error = r.as_ref().err().copied();
        // Without the text we can't tell when it gets smaller again.
        let large = error == Some(TOO_LARGE) || doc.large && error == Some(NO_TEXT);
        let before = std::mem::replace(&mut doc.large, large);
        doc.text = r.ok().map(Arc::new);
        if before && large {
            return Ok(());
        }
        disk |= doc.text.is_none();
        self.state += 1;
        for (t, p) in &mut self.programs {
            let asked = p.last.as_ref().map(|l| &l.asked);
            // Before the first check, we don't know what it needs.
            if asked.map_or_else(|| t.may_need(&path), |a| a.contains_key(&path)) {
                p.touch(self.state, disk);
            }
        }
        // Their positions refer to the old text.
        let changed = || (CONTENT_MODIFIED, "the text is different now".into());
        self.refuse(|_, p| p == path, changed);
        self.edited();
        match error {
            // This is reported as a diagnostic.
            _ if large => Ok(()),
            None => Ok(()),
            Some(e) => Err(format!("{e}; close the file and open it again")),
        }
    }

    fn did_close(&mut self, params: &Value) -> Result<(), String> {
        let uri = params.at(&["textDocument", "uri"]).and_then(Value::str);
        let path = uri::to_path(uri.ok_or("no `uri`")?).map(|p| real(&p));
        let Some(path) = path.filter(|p| self.docs.contains_key(p)) else {
            return Ok(());
        };
        self.edit(&path, |docs| {
            docs.remove(&path);
        });
        self.refuse(|_, p| p == path, cancelled);
        Ok(())
    }

    fn files_changed(&mut self, params: &Value) {
        let list = params.get("changes").and_then(Value::list);
        // For an open file, it doesn't matter what's on disk.
        let matters = |c: &Value| {
            let path = c.get("uri").and_then(|u| uri::to_path(u.str()?));
            path.is_some_and(|p| !self.docs.contains_key(&real(&p)))
        };
        if list.unwrap_or_default().iter().any(matters) {
            self.all_stale();
        }
    }

    fn all_stale(&mut self) {
        // There may be a new `zex.toml` too.
        self.plan();
        self.state += 1;
        for p in self.programs.values_mut() {
            p.touch(self.state, true);
        }
        self.edited();
    }

    /// Sets the times for the next checks.
    fn edited(&mut self) {
        let now = Instant::now();
        let any = self.programs.values().any(Program::waits);
        self.soon = any.then(|| now + self.env.quiet);
        self.calm = any.then(|| now + self.env.calm);
    }

    /// Makes sure we have exactly the programs that the open files belong to.
    fn plan(&mut self) {
        let mut need = BTreeSet::new();
        for path in self.docs.keys() {
            let Some(t) = Target::of(path) else { continue };
            // No program of the package imports the file yet.
            let last = self.programs.get(&t).and_then(|p| p.last.as_ref());
            let left_out = |l: &Seen| l.whole && !l.files.contains_key(path);
            let is_zex = path.extension().is_some_and(|e| e == "zex");
            if !t.is_file && is_zex && last.is_some_and(left_out) {
                need.insert(Target::alone(path));
            }
            need.insert(t);
        }
        let before = self.programs.len();
        self.programs.retain(|t, _| need.contains(t));
        if self.programs.len() < before {
            for h in &self.hands {
                let _ = h.jobs.send(Job::Keep(need.clone()));
            }
        }
        for t in need {
            self.programs.entry(t).or_insert_with(|| {
                self.state += 1;
                Program {
                    state: self.state,
                    ..Program::default()
                }
            });
        }
    }

    /// One of the deadlines has passed.
    fn time(&mut self) {
        let now = Instant::now();
        let calm = self.calm.take_if(|t| *t <= now).is_some();
        let soon = self.soon.take_if(|t| *t <= now).is_some();
        let doing = &self.hands[WHOLE];
        for (t, p) in self.programs.iter_mut().filter(|(_, p)| p.waits()) {
            if doing.checks(t, p.state) {
                continue;
            }
            let quick = p.base == Some(p.disk) && p.quick != Some(p.state);
            p.want_quick |= soon && quick;
            p.want_whole |= calm || soon && !quick;
        }
        for h in &mut self.hands {
            let long = |d: &&mut (Instant, Doing)| d.0 + self.env.slow <= now;
            let Some((_, doing)) = h.doing.as_mut().filter(|_| !h.late).filter(long) else {
                continue;
            };
            h.late = true;
            let t = doing.program().clone();
            if let (Doing::Check(_, state), Some(p)) = (&doing, self.programs.get_mut(&t)) {
                p.endless = Some(*state);
            }
            if std::mem::replace(&mut self.told, true) {
                continue;
            }
            let text = format!(
                "zex: the check of `{}` has taken {} seconds and does not end; what is said about it can be old",
                t.path.display(),
                self.env.slow.as_secs()
            );
            let p = map([("type", 2.into()), ("message", text.into())]);
            self.gone |= write_frame(&mut self.out, &note("window/showMessage", p)).is_err();
        }
        let late = |h: &Hand| h.late;
        if late(&self.hands[WHOLE]) {
            self.refuse_doing(WHOLE);
        }
        if late(&self.hands[QUICK]) {
            self.refuse_doing(QUICK);
        }
    }

    /// Handles a message from one of the threads.
    fn done(&mut self, id: u64, d: Done) {
        let Some(i) = self.hands.iter().position(|h| h.id == id) else {
            if let Done::Over { .. } = d {
                self.lost.remove(&id);
            }
            return;
        };
        match d {
            Done::Checked(seen) => {
                if let Some((_, Doing::Check(t, state))) = &self.hands[i].doing {
                    let (t, state) = (t.clone(), *state);
                    self.checked(&t, state, Some(*seen));
                }
            }
            Done::Base(t, b, disk) => {
                if let Some(p) = self.programs.get_mut(&t) {
                    p.base = Some(disk);
                    p.baseless = false;
                    let _ = self.hands[QUICK].jobs.send(Job::Base(t, b));
                }
            }
            Done::Quick(files) => {
                let Some((_, Doing::Quick(t, state))) = &self.hands[i].doing else {
                    return;
                };
                let p = self.programs.get_mut(t);
                // There's been another edit, or the full check was faster.
                let Some(p) = p.filter(|p| p.state == *state && p.stale()) else {
                    return;
                };
                match (files, &mut p.last) {
                    (Some(files), Some(last)) => {
                        last.files = files;
                        set_versions(&mut last.files, &self.docs);
                        self.publish();
                    }
                    _ => p.want_whole = true,
                }
            }
            Done::Answer(r) => {
                let id = match &mut self.hands[i].doing {
                    Some((_, Doing::Names(_, a))) => a.take().map(|a| a.0),
                    Some((_, Doing::Typing(_, id))) => id.take(),
                    _ => None,
                };
                if let Some(id) = id {
                    self.send(answer(id, r));
                }
            }
            Done::Over { panicked } => {
                let doing = self.hands[i].doing.take().map(|d| d.1);
                self.hands[i].late = false;
                if !panicked {
                    return;
                }
                self.panics += 1;
                match doing {
                    Some(Doing::Check(t, state)) => {
                        self.log(format!("checking: {}", bug().1));
                        self.checked(&t, state, None);
                    }
                    Some(Doing::Quick(t, state)) => {
                        self.log(format!("checking an edit: {}", bug().1));
                        let p = self.programs.get_mut(&t);
                        if let Some(p) = p.filter(|p| p.state == state && p.stale()) {
                            p.want_whole = true;
                        }
                    }
                    Some(Doing::Names(_, Some((id, _))) | Doing::Typing(_, Some(id))) => {
                        self.send(answer(id, Err(bug())));
                    }
                    _ => {}
                }
            }
        }
    }

    /// A whole program was checked. If there was an edit in the meantime,
    /// nobody needs the result.
    fn checked(&mut self, t: &Target, state: u64, seen: Option<Seen>) {
        let p = self.programs.get_mut(t);
        let Some(p) = p.filter(|p| p.state == state) else {
            return;
        };
        p.whole = Some(state);
        p.tables = true;
        p.baseless = true;
        p.last = seen;
        if let Some(l) = &mut p.last {
            set_versions(&mut l.files, &self.docs);
        }
        self.plan();
        self.publish();
        // A file that's in no program gets a new one.
        if self
            .programs
            .values()
            .any(|p| p.last.is_none() && p.waits())
        {
            self.soon.get_or_insert_with(Instant::now);
        }
    }

    /// Gives idle threads something to do.
    fn give_work(&mut self) {
        if self.phase != Phase::Running {
            return;
        }
        // These need the whole program or its base.
        let missing = |s: &Self, t: &Target| s.programs.get(t).is_some_and(|p| p.base.is_none());
        let names = self.waiting.iter().any(|a| self.fresh(&a.path).is_none());
        let typing = self.typing.iter().any(|a| missing(self, &a.t));
        let coming = self.programs.values().any(Program::waits);
        let doing = &self.hands[WHOLE];
        let starts = |(t, p): (&Target, &Program)| p.want_whole || doing.checks(t, p.state);
        let mut all = self.programs.iter().filter(|(_, p)| p.waits());
        if (names || typing) && all.any(|p| !starts(p)) {
            let when = self.soon.unwrap_or_else(Instant::now);
            self.calm = Some(self.calm.map_or(when, |c| c.min(when)));
        } else if names && !coming {
            let all = self.waiting.iter().map(|a| a.path.clone());
            let all: Vec<PathBuf> = all.filter(|p| self.fresh(p).is_none()).collect();
            let why = || (REQUEST_FAILED, "the file cannot be checked".into());
            self.refuse(|_, p| all.iter().any(|q| p == q), why);
        }
        for i in [WHOLE, QUICK] {
            if self.hands[i].late && !self.replace(i) {
                continue;
            }
            if self.hands[i].doing.is_some() {
                continue;
            }
            let next = match i {
                WHOLE => self.next_whole(),
                _ => self.next_quick(),
            };
            if let Some((doing, job)) = next {
                self.hands[i].doing = Some((Instant::now(), doing));
                let _ = self.hands[i].jobs.send(job);
            }
        }
    }

    /// Replaces a thread that never finishes, if there's something to
    /// do for the new one.
    fn replace(&mut self, i: usize) -> bool {
        let wanted = match i {
            WHOLE => !self.waiting.is_empty() || self.programs.values().any(|p| p.want_whole),
            _ => !self.typing.is_empty() || self.programs.values().any(|p| p.want_quick),
        };
        if !wanted {
            return false;
        }
        if self.lost.len() >= MAX_LOST {
            let why = || (REQUEST_FAILED, "a check does not end".into());
            match i {
                WHOLE => self.refuse(|_, _| true, why),
                _ => self.refuse_typing(|_| true, why),
            }
            return false;
        }
        self.lost.insert(self.hands[i].id);
        self.hands[i] = hand(self.next_hand, &self.queue, &self.env);
        self.next_hand += 1;
        // The new one knows nothing.
        for p in self.programs.values_mut() {
            match i {
                WHOLE => p.tables = false,
                _ => p.base = None,
            }
        }
        true
    }

    /// Gives up on the request a thread is working on.
    fn refuse_doing(&mut self, i: usize) {
        let id = match self.hands[i].doing.as_mut().map(|d| &mut d.1) {
            Some(Doing::Names(_, a)) => a.take().map(|a| a.0),
            Some(Doing::Typing(_, id)) => id.take(),
            _ => None,
        };
        if let Some(id) = id {
            let why = (REQUEST_FAILED, "this takes too long".into());
            self.send(answer(id, Err(why)));
        }
    }

    fn next_whole(&mut self) -> Option<(Doing, Job)> {
        for i in 0..self.waiting.len() {
            let Some(t) = self.fresh(&self.waiting[i].path) else {
                continue;
            };
            let p = self.programs.get_mut(&t)?;
            if !p.tables {
                p.want_whole = true;
                continue;
            }
            let asked = self.waiting.remove(i);
            let who = (asked.id.clone(), asked.path.clone());
            let job = Job::Names {
                t: t.clone(),
                asked,
                docs: self.docs.clone(),
                roots: self.roots.clone(),
            };
            return Some((Doing::Names(t, Some(who)), job));
        }
        let (t, p) = self.programs.iter_mut().find(|(_, p)| p.want_whole)?;
        p.want_whole = false;
        let job = Job::Check {
            t: t.clone(),
            docs: self.docs.clone(),
            epoch: p.disk,
        };
        Some((Doing::Check(t.clone(), p.state), job))
    }

    fn next_quick(&mut self) -> Option<(Doing, Job)> {
        let mut i = 0;
        while let Some(a) = self.typing.get(i) {
            let p = self.programs.get_mut(&a.t);
            let checking = match &self.hands[WHOLE].doing {
                Some((_, Doing::Check(t, _))) => *t == a.t,
                _ => false,
            };
            match p {
                Some(p) if p.base.is_some() => {
                    let a = self.typing.remove(i);
                    let doing = Doing::Typing(a.t.clone(), Some(a.id));
                    let job = Job::Typing {
                        t: a.t,
                        path: a.path,
                        asked: a.asked,
                        call: a.call,
                        docs: a.docs,
                    };
                    return Some((doing, job));
                }
                Some(p) if checking || p.waits() || p.want_whole => i += 1,
                // The thread that had the base is gone.
                Some(p) if !p.baseless && p.endless != Some(p.state) => {
                    p.want_whole = true;
                    i += 1;
                }
                _ => {
                    let a = self.typing.remove(i);
                    self.send(answer(a.id, Ok(nothing(a.call))));
                }
            }
        }
        let (t, p) = self.programs.iter_mut().find(|(_, p)| p.want_quick)?;
        p.want_quick = false;
        p.quick = Some(p.state);
        let job = Job::Quick {
            t: t.clone(),
            docs: self.docs.clone(),
            epoch: p.disk,
        };
        Some((Doing::Quick(t.clone(), p.state), job))
    }

    /// Sends the editor all diagnostics that are new. For an open file, also if
    /// they're for a newer text.
    fn publish(&mut self) {
        let mut now: BTreeMap<PathBuf, (Option<i64>, Vec<Value>)> = BTreeMap::new();
        for p in self.programs.values() {
            // A file in a package is shown the way the package sees it.
            for (path, s) in p.last.iter().flat_map(|l| &l.files) {
                now.entry(path.clone())
                    .or_insert_with(|| (s.version, s.list.clone()));
            }
        }
        for path in self.shown.keys() {
            now.entry(path.clone()).or_default();
        }
        for (path, (version, list)) in now {
            let old = self.shown.get(&path);
            let none = Vec::new();
            let old_list = old.map_or(&none, |o| &o.1);
            let newer = version.is_some() && old.and_then(|o| o.0) != version;
            if *old_list == list && !newer {
                if list.is_empty() && version.is_none() {
                    self.shown.remove(&path);
                }
                continue;
            }
            let mut p = map([
                ("uri", uri_of(&path, &self.docs, &self.roots).into()),
                ("diagnostics", list.clone().into()),
            ]);
            if let (Value::Map(m), Some(v)) = (&mut p, version) {
                m.insert("version".into(), v.into());
            }
            self.send(note("textDocument/publishDiagnostics", p));
            if list.is_empty() && version.is_none() {
                self.shown.remove(&path);
            } else {
                self.shown.insert(path, (version, list));
            }
        }
    }
}

/// Marks the diagnostics as being about the texts that are open now.
fn set_versions(files: &mut BTreeMap<PathBuf, Said>, docs: &Docs) {
    for (p, s) in files {
        let doc = docs.get(p).filter(|d| d.text.is_some());
        s.version = doc.map(|d| d.version);
    }
}

fn hand(id: u64, queue: &Arc<Queue>, env: &Arc<Env>) -> Hand {
    let (jobs, get) = channel();
    let (queue, env) = (queue.clone(), env.clone());
    let t = std::thread::Builder::new()
        .stack_size(env.stack)
        .spawn(move || work(id, &get, &queue, &env));
    if t.is_err() {
        eprintln!("error: `zex lsp` cannot start a thread");
    }
    Hand {
        id,
        jobs,
        doing: None,
        late: false,
    }
}

fn triggers(all: &[&str]) -> Value {
    all.iter()
        .map(|t| Value::from(*t))
        .collect::<Vec<_>>()
        .into()
}

fn cancelled() -> Fault {
    (CANCELLED, "cancelled".into())
}

fn bug() -> Fault {
    let text = "internal error; this is a bug in zex";
    (INTERNAL_ERROR, text.into())
}

const TOO_LARGE: &str = "the text is too large";
const NO_TEXT: &str = "the text before the change is not known";

/// Applies `contentChanges`, each to the result of the previous one.
fn change(text: Option<Text>, changes: Option<&[Value]>) -> Result<Text, &'static str> {
    let mut text = text;
    for c in changes.ok_or("no `contentChanges`")? {
        let new = c.get("text").and_then(Value::str);
        let new = new.ok_or("a change has no `text`")?;
        let Some(range) = c.get("range") else {
            text = Some(Text::new(new.into()).ok_or(TOO_LARGE)?);
            continue;
        };
        let t = text.as_mut().ok_or(NO_TEXT)?;
        let (a, b) = (pos(range.get("start")), pos(range.get("end")));
        let (Some(a), Some(b)) = (a, b) else {
            return Err("a change has a bad `range`");
        };
        if a > b {
            return Err("a `range` ends before its start");
        }
        if !t.replace(t.offset(a)..t.offset(b), new) {
            return Err(TOO_LARGE);
        }
    }
    text.ok_or(NO_TEXT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_panic_does_not_end_the_session_but_shows_in_the_exit_code() {
        let env = Env {
            version: "1".into(),
            packages: zex_pkg::Options::from_env(),
            stack: 0,
            quiet: crate::QUIET,
            calm: crate::CALM,
            slow: crate::SLOW,
            times: false,
            stuck: None,
        };
        let mut s = Server::new(Vec::new(), env, Arc::default());
        assert_eq!(s.guard(|_| 1), Some(1));
        assert_eq!(s.guard(|_| -> i32 { panic!("a bug") }), None);
        let params = Value::Null;
        let (id, method) = (1.into(), "shutdown".into());
        s.queue.push(Message::Request { id, method, params }, 0);
        s.queue.close();
        assert_eq!(s.run(), PANICKED);
    }
}
