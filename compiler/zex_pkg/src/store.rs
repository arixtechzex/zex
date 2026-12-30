//! The cache of fetched packages. Each has a directory named after the hash of its
//! content, plus a note of where it came from.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};

use zex_syntax::manifest::{self, Manifest, Version};
use zex_syntax::{Diags, FileId};

use crate::address::{is_hex, shown};
use crate::{git, scan, sha256, tree, Can, Fail, Options};

/// Nobody writes a longer `zex.toml` by hand.
pub const MAX_TOML: u64 = 64 << 10;

/// Which files we accept and how we check them can change. Anything written with
/// another format counts as missing.
pub const FORMAT: &str = "3";

pub struct Store<'a> {
    pub o: &'a Options,
    /// Bytes fetched by this command, packed and unpacked.
    came: Cell<u64>,
    /// Things the user should know that aren't errors.
    pub notes: RefCell<Vec<String>>,
}

/// A package in the cache.
#[derive(Clone, Debug)]
pub struct Got {
    pub dir: PathBuf,
    /// `sha256:...`
    pub hash: String,
    pub can: Can,
}

impl<'a> Store<'a> {
    pub fn new(o: &'a Options) -> Store<'a> {
        Store {
            o,
            came: Cell::new(0),
            notes: RefCell::default(),
        }
    }

    /// Where the package with this hash is or would be. The caller has checked
    /// that it's a valid hash.
    pub fn place(&self, hash: &str) -> Result<PathBuf, Fail> {
        let hex = hash.strip_prefix("sha256:").unwrap_or(hash);
        Ok(self.o.store("pkg")?.join(hex))
    }

    /// The package at a commit of `url`, from the cache or fetched. With `want`,
    /// it must have that hash. With `tag`, leaves a note if the tag now points to
    /// a different commit.
    ///
    /// A cached package only counts for the address and commit it came from. If the
    /// hash were enough, someone could send you a `zex.lock` that refers to any
    /// package you ever fetched.
    ///
    /// If it's larger than this command allows it's refused, as it would be when
    /// fetching it. An earlier command may have had `--max-size`, but that
    /// doesn't apply to this one.
    pub fn get(
        &self,
        url: &str,
        commit: &str,
        want: Option<&str>,
        tag: Option<&str>,
    ) -> Result<Got, Fail> {
        let note = self
            .o
            .store("from")?
            .join(sha256::hex(format!("{url}\n{commit}").as_bytes()));
        if let Some((got, bytes)) = self.noted(&note)? {
            return match want {
                Some(w) if w != got.hash => Err(other(w, &got.hash, commit)),
                _ if bytes > self.o.max_bytes => Err(too_large_here(bytes, self.o.max_bytes)),
                _ => Ok(got),
            };
        }
        self.no_network("it is not in the cache")?;
        if self.full() {
            return Err(too_much());
        }
        let repo = git::open(self.o, url, commit)?;
        if !repo.has(commit)? {
            repo.fetch(commit, self.o, &self.came)?;
            if let Some(t) = tag {
                self.look_at_tag(url, t, commit);
            }
        }
        let at = self.o.store("pkg")?;
        let files = tree::unpack(&repo, commit, &at, self.o)?;
        self.came.set(self.came.get().saturating_add(files.bytes));
        if self.full() {
            return Err(too_much());
        }
        if let Some(w) = want.filter(|w| *w != files.hash) {
            return Err(other(w, &files.hash, commit));
        }
        let can = scan::scan(files.dir(), &manifest_in(files.dir()));
        let (hash, bytes) = (files.hash.clone(), files.bytes);
        let dir = self.place(&hash)?;
        files.keep(&dir)?;
        // Write this last, so that whoever reads it will find the directory.
        let text = format!("{FORMAT}\n{hash}\n{}\n{bytes}\n", words(&can));
        tree::write_whole(&note, &text).map_err(|e| {
            let msg = format!("cannot write {}: {e}", note.display());
            Fail::new("E1110", msg)
        })?;
        Ok(Got {
            dir: real(&dir)?,
            hash,
            can,
        })
    }

    /// The note about a commit that was fetched before, and the size of the package, if
    /// we still have the package.
    fn noted(&self, note: &Path) -> Result<Option<(Got, u64)>, Fail> {
        let Ok(text) =
            crate::trust::read_trusted(note).map(|b| String::from_utf8_lossy(&b).into_owned())
        else {
            return Ok(None);
        };
        let mut lines = text.lines();
        if lines.next() != Some(FORMAT) {
            return Ok(None);
        }
        let hash = lines.next().unwrap_or_default().to_string();
        let can = can_of(lines.next().unwrap_or_default());
        let bytes = lines.next().and_then(|n| n.parse().ok());
        let (Some(can), Some(bytes), true) = (can, bytes, is_hash(&hash)) else {
            return Ok(None);
        };
        let dir = self.place(&hash)?;
        if !dir.is_dir() {
            return Ok(None);
        }
        let dir = real(&dir)?;
        Ok(Some((Got { dir, hash, can }, bytes)))
    }

    /// Whether this command has fetched more than ten packages' worth of data.
    /// Otherwise a package that requests many others could fill up the disk.
    pub fn full(&self) -> bool {
        self.came.get() > self.o.max_bytes.saturating_mul(10)
    }

    pub fn no_network(&self, why: &str) -> Result<(), Fail> {
        if !self.o.offline {
            return Ok(());
        }
        let mut f = Fail::new("E1111", why);
        f.help = Some("without `--offline` it is fetched".into());
        Err(f)
    }

    /// We use the commit, not the tag. But a tag that has moved is a sign that
    /// someone took over the repository, or that `zex.lock` was changed to a commit
    /// that was never released.
    fn look_at_tag(&self, url: &str, tag: &str, commit: &str) {
        let now = match git::commit_of_tag(self.o, url, tag) {
            Ok(c) if c == commit => return,
            Ok(c) => format!("the tag is now for commit {c}"),
            Err(f) if f.code == "E1117" => "there is no such tag now".into(),
            Err(_) => return,
        };
        let url = shown(url);
        let note = format!("`zex.lock` has commit {commit} for tag `{tag}` of {url}, but {now}");
        self.notes.borrow_mut().push(note);
    }
}

/// For a package that's in the cache.
fn too_large_here(bytes: u64, most: u64) -> Fail {
    let msg = format!(
        "it is in the cache, but its files have {bytes} bytes, and a package may have {most}"
    );
    let mut f = Fail::new("E1109", msg);
    // Rounded up, so that the suggested size is enough.
    let mb = bytes.div_ceil(1 << 20);
    f.help = Some(format!("`--max-size {mb}mb` allows it for this command"));
    f
}

fn too_much() -> Fail {
    let mut f = Fail::new("E1109", "all that came is more than ten packages may have");
    f.help = git::too_large("").help;
    f
}

/// The release tags at `url` with their commits.
pub fn releases(o: &Options, url: &str) -> Result<Vec<(Version, String)>, Fail> {
    let mut out: Vec<(Version, String)> = Vec::new();
    for (id, name) in git::remote(o, url, &["refs/tags/v*"])? {
        let Some(tag) = name.strip_prefix("refs/tags/v") else {
            continue;
        };
        let (tag, peeled) = match tag.strip_suffix("^{}") {
            Some(t) => (t, true),
            None => (tag, false),
        };
        let Some(v) = Version::parse(tag) else {
            continue;
        };
        match out.iter_mut().find(|r| r.0 == v) {
            // The commit of an annotated tag.
            Some(r) if peeled => r.1 = id,
            Some(_) => {}
            None => out.push((v, id)),
        }
    }
    out.sort();
    Ok(out)
}

fn other(want: &str, is: &str, commit: &str) -> Fail {
    let mut f = tree::changed(want, is);
    f.notes
        .push(format!("the files are those of commit {commit}"));
    f
}

fn real(dir: &Path) -> Result<PathBuf, Fail> {
    dir.canonicalize().map_err(|e| {
        let msg = format!("cannot open {}: {e}", dir.display());
        Fail::new("E1111", msg)
    })
}

/// The `zex.toml` of a tree, to see what it links. Errors in it are reported by
/// whoever uses the package.
pub fn manifest_in(dir: &Path) -> Manifest {
    match read_small(&dir.join("zex.toml"), MAX_TOML) {
        Ok(Some(t)) => manifest::read(&t, FileId(0), &mut Diags::default()),
        _ => Manifest::default(),
    }
}

pub fn is_hash(s: &str) -> bool {
    s.strip_prefix("sha256:").is_some_and(|h| is_hex(h, 64))
}

fn words(c: &Can) -> String {
    [c.unsafe_code, c.extern_fns, c.c_code]
        .map(|b| if b { "1" } else { "0" })
        .concat()
}

fn can_of(s: &str) -> Option<Can> {
    let b: Vec<bool> = s.chars().map(|c| c == '1').collect();
    match b[..] {
        [unsafe_code, extern_fns, c_code] => Some(Can {
            unsafe_code,
            extern_fns,
            c_code,
        }),
        _ => None,
    }
}

/// The text of a file with at most `most` bytes, if the file exists. Otherwise
/// what's wrong with it.
pub fn read_small(p: &Path, most: u64) -> Result<Option<String>, String> {
    let Ok(m) = std::fs::metadata(p) else {
        return Ok(None);
    };
    // A pipe would never end.
    if !m.is_file() {
        return Err("is not a file".into());
    }
    if m.len() > most {
        return Err(format!("is longer than {most} bytes"));
    }
    match std::fs::read_to_string(p) {
        Ok(t) => Ok(Some(t)),
        Err(e) if e.kind() == std::io::ErrorKind::InvalidData => Err("is not UTF-8".into()),
        Err(e) => Err(format!("cannot be read: {e}")),
    }
}
