//! The checking threads. There are two of the same kind: one checks whole programs
//! and answers the requests that need them, the other handles what can't wait for
//! that. A check can't be interrupted, so the session itself runs in neither of them.

use std::collections::{BTreeMap, BTreeSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;
use std::sync::Arc;

use zex_syntax::{FileId, Span};

use crate::ask::{self, Places, View};
use crate::check::{check, look, Asked as Read, Checked, Docs, Said, Target, Tried};
use crate::json::{map, Value};
use crate::quick::{Base, Bases};
use crate::rpc::*;
use crate::text::{Pos, Ruler};
use crate::{complete, rename, uri, Env};

/// The open directories, with links resolved and as the editor writes them.
pub type Roots = Arc<Vec<(PathBuf, PathBuf)>>;

/// A request that needs to know what the names mean in the current text.
pub struct Asked {
    pub id: Value,
    pub method: String,
    pub params: Value,
    pub path: PathBuf,
}

pub enum Job {
    /// Check the whole program.
    Check { t: Target, docs: Docs, epoch: u64 },
    /// Answer a question about names from a finished check.
    Names {
        t: Target,
        asked: Asked,
        docs: Docs,
        roots: Roots,
    },
    /// Check what an edit changed, if a base is enough for that.
    Quick { t: Target, docs: Docs, epoch: u64 },
    /// Completion, or the signature of a call.
    Typing {
        t: Target,
        path: PathBuf,
        asked: complete::Asked,
        call: bool,
        docs: Docs,
    },
    /// There's no message when these two are done.
    Base(Target, Box<Base>),
    /// The existing programs. Forget all others.
    Keep(BTreeSet<Target>),
}

pub enum Done {
    Checked(Box<Seen>),
    Base(Target, Box<Base>, u64),
    Quick(Option<Files>),
    Answer(Result<Value, Fault>),
    /// A job is done.
    Over {
        panicked: bool,
    },
}

pub type Files = BTreeMap<PathBuf, Said>;

/// What the session needs to know about a program.
pub struct Seen {
    pub files: Files,
    pub asked: Read,
    pub whole: bool,
}

pub fn work(id: u64, jobs: &Receiver<Job>, queue: &Queue, env: &Env) {
    let mut w = Worker {
        env,
        checked: BTreeMap::new(),
        bases: BTreeMap::new(),
    };
    let tell = |d| queue.done(id, d);
    while let Ok(job) = jobs.recv() {
        match job {
            Job::Base(t, b) => w.bases.entry(t).or_default().add(*b),
            Job::Keep(all) => {
                w.checked.retain(|t, _| all.contains(t));
                w.bases.retain(|t, _| all.contains(t));
            }
            job => {
                // Last line of defense against bugs. The session goes on, and the exit
                // code tells about it.
                let r = catch_unwind(AssertUnwindSafe(|| w.run(job, &tell)));
                tell(Done::Over {
                    panicked: r.is_err(),
                });
            }
        }
    }
}

struct Worker<'a> {
    env: &'a Env,
    checked: BTreeMap<Target, Checked>,
    bases: BTreeMap<Target, Bases>,
}

impl Worker<'_> {
    fn run(&mut self, job: Job, tell: &dyn Fn(Done)) {
        match job {
            Job::Check { t, docs, epoch } => {
                let last = self.checked.remove(&t);
                let mut c = check(&t, &docs, last, self.env);
                tell(Done::Checked(Box::new(Seen {
                    files: std::mem::take(&mut c.files),
                    asked: std::mem::take(&mut c.asked),
                    whole: c.whole,
                })));
                let base = Base::of(&mut c, epoch);
                self.checked.insert(t.clone(), c);
                if let Some(b) = base {
                    tell(Done::Base(t, Box::new(b), epoch));
                }
            }
            Job::Quick { t, docs, epoch } => {
                let start = std::time::Instant::now();
                let r = self.bases.get(&t);
                let r = r.and_then(|b| b.check(&t, &docs, epoch));
                if self.env.times {
                    let what = if r.is_some() { "quick" } else { "not quick" };
                    eprintln!("{what} {:.1?}", start.elapsed());
                }
                tell(Done::Quick(r.map(|c| c.files)));
            }
            Job::Typing {
                t,
                path,
                asked: a,
                call,
                docs,
            } => {
                let start = std::time::Instant::now();
                let r = self.bases.get(&t).and_then(|b| {
                    b.look(&t, (&path, &a.text, a.at), &docs, |tables, m| match call {
                        true => complete::signature(tables, m, &a),
                        false => complete::items(tables, m, &a.name, &path),
                    })
                });
                if self.env.times {
                    eprintln!("while typing {:.1?}", start.elapsed());
                }
                tell(Done::Answer(Ok(r.unwrap_or_else(|| nothing(call)))));
            }
            Job::Names {
                t,
                asked,
                docs,
                roots,
            } => tell(Done::Answer(self.names(&t, &asked, &docs, &roots))),
            Job::Base(..) | Job::Keep(_) => {}
        }
    }

    fn names(&mut self, t: &Target, a: &Asked, docs: &Docs, roots: &Roots) -> Answer {
        let Some(last) = self.checked.get_mut(t) else {
            return Ok(Value::Null);
        };
        let (paths, theirs) = (last.paths.clone(), last.theirs.clone());
        let Some(tables) = last.tables(t.mode()) else {
            return Ok(Value::Null);
        };
        let Some(v) = View::new(tables, &paths, &a.path) else {
            return Ok(Value::Null);
        };
        let uri: ask::Uri = &|p| uri_of(p, docs, roots);
        let file = v.names.p.modules.get(v.module).map(|m| m.ast.file);
        let text = v.text(file.unwrap_or_default());
        let at = |p: Option<&Value>| match pos(p) {
            Some(p) => Ok(text.offset(p) as u32),
            None => Err((INVALID_PARAMS, "a bad position".to_string())),
        };
        if a.method == "textDocument/inlayHint" {
            let r = |k| at(a.params.at(&["range", k]));
            return Ok(ask::hints(&v, r("start")?, r("end")?));
        }
        let at = at(a.params.get("position"))?;
        match &*a.method {
            "textDocument/definition" => Ok(ask::definition(&v, at, uri)),
            "textDocument/hover" => Ok(ask::hover(&v, at)),
            "textDocument/references" => {
                let (Some(u), _) = v.names.at(v.module, at) else {
                    return Ok(Value::Null);
                };
                let mut all = Places::new();
                ask::references(&v, &u.sym, &mut all);
                if let Some(key) = ask::key(&v, &u.sym) {
                    for t in others(t, &a.path) {
                        let Some(l) = look(&t, docs, &Tried::new(), self.env) else {
                            continue;
                        };
                        let Some(v) = View::new(&l.tables, &l.paths, &key.path) else {
                            continue;
                        };
                        if let Some(s) = ask::of_key(&v, &key) {
                            ask::references(&v, &s, &mut all);
                        }
                    }
                }
                let with = ["context", "includeDeclaration"];
                let with = a.params.at(&with) == Some(&true.into());
                Ok(ask::locations(&all, with, uri))
            }
            "textDocument/prepareRename" | "textDocument/rename" => {
                let failed = |why| (REQUEST_FAILED, why);
                let (u, key, old) = rename::prepare(&v, &theirs, at).map_err(failed)?;
                if a.method == "textDocument/prepareRename" {
                    let range = ask::range(&text, u.span);
                    return Ok(map([("range", range), ("placeholder", old.into())]));
                }
                let new = a.params.get("newName").and_then(Value::str);
                let new = new.ok_or((INVALID_PARAMS, "no `newName`".to_string()))?;
                let mut builds = others(t, &a.path);
                builds.insert(0, t.clone());
                let r = rename::rename(&builds, docs, self.env, (&key, &old), new);
                let mut changes = BTreeMap::new();
                for (p, (text, spans)) in r.map_err(failed)? {
                    let mut t = Ruler::new(&text);
                    let one = |(lo, hi)| {
                        let s = Span::new(FileId(0), lo, hi);
                        map([("range", ask::range_of(&mut t, s)), ("newText", new.into())])
                    };
                    let edits: Vec<Value> = spans.into_iter().map(one).collect();
                    changes.insert(uri(&p), edits.into());
                }
                Ok(map([("changes", Value::Map(changes))]))
            }
            _ => Ok(Value::Null),
        }
    }
}

type Answer = Result<Value, Fault>;

/// The answer to a request during typing if we know nothing.
pub fn nothing(call: bool) -> Value {
    match call {
        true => Value::Null,
        false => Vec::new().into(),
    }
}

/// The other builds that may use what's in the file, since a package is also
/// built for its tests.
fn others(t: &Target, path: &Path) -> Vec<Target> {
    let dir = path.ancestors().find(|d| d.join("zex.toml").is_file());
    let Some(dir) = dir.filter(|d| d.join("src").is_dir()) else {
        return Vec::new();
    };
    let one = |tests| Target {
        is_file: false,
        tests,
        path: dir.into(),
    };
    let mut all = vec![one(false), one(true)];
    all.retain(|x| x != t);
    all
}

/// As the editor writes it, so that it recognizes the file.
pub fn uri_of(path: &Path, docs: &Docs, roots: &Roots) -> String {
    if let Some(d) = docs.get(path) {
        return d.uri.clone();
    }
    let given = roots.iter().find_map(|(real, given)| {
        let rest = path.strip_prefix(real).ok()?;
        Some(given.join(rest))
    });
    uri::of_path(&given.unwrap_or_else(|| path.to_path_buf()))
}

/// A position in the protocol's format.
pub fn pos(v: Option<&Value>) -> Option<Pos> {
    let n = |k| u32::try_from(v?.get(k)?.int()?).ok();
    Some(Pos {
        line: n("line")?,
        col: n("character")?,
    })
}
