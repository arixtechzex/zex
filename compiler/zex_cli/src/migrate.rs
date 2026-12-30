//! `zex fmt --migrate`: converts `.zex` and `.zexs` files, and ```` ```zex ````
//! blocks in `.md` files, to the current syntax. This module only handles the
//! files; the rewriting is in `zex_syntax::migrate`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use zex_syntax::diag::plain;
use zex_syntax::migrate::{migrate_file, Edit, FileKind};

use crate::said::name;
use zex_syntax::span::SourceFile;

/// `zex fmt --migrate [--check] [--edits <file>] [path...]`. Exits with 1 if a file
/// was rejected (or, with `--check`, would change) and 2 on a usage error.
pub fn run(args: &[String], usage_error: fn(&str) -> u8) -> u8 {
    let mut check = false;
    let mut edits_to: Option<PathBuf> = None;
    let mut paths = Vec::new();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--migrate" => {}
            "--check" => check = true,
            "--edits" => {
                i += 1;
                match args.get(i) {
                    Some(f) if !f.starts_with('-') => edits_to = Some(PathBuf::from(f)),
                    _ => return usage_error("`--edits` takes the name of a file"),
                }
            }
            o if o.starts_with('-') => {
                return usage_error(&format!("unknown option `{o}` of `zex fmt`"))
            }
            p => paths.push(PathBuf::from(p)),
        }
        i += 1;
    }
    if paths.is_empty() {
        paths.push(PathBuf::from("."));
    }
    let mut edits_file = match &edits_to {
        None => None,
        Some(p) => match fs::OpenOptions::new().create(true).append(true).open(p) {
            Ok(f) => Some(f),
            Err(e) => {
                eprintln!("error: cannot open {}: {e}", name(p));
                return 1;
            }
        },
    };
    let mut files = Vec::new();
    let mut failed = false;
    for p in &paths {
        if let Err(e) = collect(p, &mut files) {
            eprintln!("error: {}", plain(&e));
            failed = true;
        }
    }
    let (mut changed, mut refused) = (0usize, 0usize);
    for (path, kind) in &files {
        match one(path, *kind, check, edits_file.as_mut()) {
            Ok(true) => changed += 1,
            Ok(false) => {}
            Err(e) => {
                eprintln!("error: {}", plain(&e));
                refused += 1;
            }
        }
    }
    let verb = if check { "would change" } else { "changed" };
    eprintln!(
        "zex fmt --migrate: {} of {} files {verb}{}",
        changed,
        files.len(),
        match refused {
            0 => String::new(),
            n => format!(", {n} refused"),
        }
    );
    if failed || refused > 0 || (check && changed > 0) {
        1
    } else {
        0
    }
}

fn kind_of(p: &Path) -> Option<FileKind> {
    match p.extension()?.to_str()? {
        "zex" => Some(FileKind::Zex),
        "zexs" => Some(FileKind::Zexs),
        "md" => Some(FileKind::Markdown),
        _ => None,
    }
}

/// Collects the files under `p`, sorted. Skips `target`, `.git` and hidden
/// directories, and doesn't follow symlinks.
fn collect(p: &Path, out: &mut Vec<(PathBuf, FileKind)>) -> Result<(), String> {
    // Drop any trailing `/`: it makes `symlink_metadata` follow the link.
    let p: PathBuf = p.components().collect();
    let p = p.as_path();
    let meta = fs::symlink_metadata(p).map_err(|e| format!("{}: {e}", name(p)))?;
    if meta.file_type().is_symlink() {
        return Err(format!("{}: is a symbolic link", name(p)));
    }
    if meta.is_file() {
        return match kind_of(p) {
            Some(k) => {
                out.push((p.to_path_buf(), k));
                Ok(())
            }
            None => Err(format!("{}: not a .zex, .zexs or .md file", name(p))),
        };
    }
    // Explicit stack, so a deep tree can't overflow ours. Sorted at the end.
    let first = out.len();
    let mut stack = vec![p.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = fs::read_dir(&dir).map_err(|e| format!("{}: {e}", name(&dir)))?;
        let mut entries: Vec<(PathBuf, fs::FileType)> = Vec::new();
        for e in rd {
            let e = e.map_err(|e| format!("{}: {e}", name(&dir)))?;
            let ft = e
                .file_type()
                .map_err(|err| format!("{}: {err}", name(&dir)))?;
            entries.push((e.path(), ft));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        let mut dirs = Vec::new();
        for (path, ft) in entries {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
            let name = name.unwrap_or_default();
            if ft.is_symlink() || name.starts_with('.') {
                continue;
            }
            if ft.is_dir() {
                if name != "target" {
                    dirs.push(path);
                }
            } else if ft.is_file() {
                if let Some(k) = kind_of(&path) {
                    out.push((path, k));
                }
            }
        }
        stack.extend(dirs);
    }
    out[first..].sort_by(|a, b| a.0.cmp(&b.0));
    Ok(())
}

/// Migrates one file. Returns `Ok(true)` if it changed, or would have under `check`.
fn one(
    path: &Path,
    kind: FileKind,
    check: bool,
    edits: Option<&mut fs::File>,
) -> Result<bool, String> {
    let shown = name(path);
    let bytes = fs::read(path).map_err(|e| format!("{shown}: {e}"))?;
    if bytes.len() as u64 > zex_syntax::limits::FILE_BYTES {
        return Err(format!("{shown}: the file is larger than 4 MB"));
    }
    let src = String::from_utf8(bytes).map_err(|_| format!("{shown}: the file is not UTF-8"))?;
    let m = migrate_file(&src, kind).map_err(|e| format!("{shown}:{e}"))?;
    let sf = SourceFile::new(shown.clone(), src.clone());
    for (at, old) in &m.renames {
        let (l, c) = sf.line_col(*at);
        eprintln!("{shown}:{l}:{c}: renamed {old} to {old}_");
    }
    for (at, what) in &m.notes {
        let (l, _) = sf.line_col(*at);
        eprintln!("{shown}:{l}: note: {what}");
    }
    if m.text == src {
        return Ok(false);
    }
    if let Some(f) = edits {
        let lines = edit_lines(&shown, &sf, &src, &m.edits);
        f.write_all(lines.as_bytes())
            .map_err(|e| format!("cannot write the edits of {shown}: {e}"))?;
    }
    if check {
        println!("{shown}");
        return Ok(true);
    }
    write_over(path, &m.text).map_err(|e| format!("{shown}: cannot write: {e}"))?;
    Ok(true)
}

/// One `<path>\t<line>\t<old col>\t<old len>\t<new len>` line per edit. Lines and
/// columns are counted as in diagnostics: columns are characters, starting at 1.
fn edit_lines(shown: &str, sf: &SourceFile, src: &str, edits: &[Edit]) -> String {
    let mut out = String::new();
    for e in edits {
        let (l, c) = sf.line_col(e.lo);
        let old = src.get(e.lo as usize..e.hi as usize).unwrap_or("");
        let (o, n) = (old.chars().count(), e.text.chars().count());
        out.push_str(&format!("{shown}\t{l}\t{c}\t{o}\t{n}\n"));
    }
    out
}

/// Writes to a temp file next to `path` and renames it into place, so a file is
/// never left half written.
fn write_over(path: &Path, text: &str) -> std::io::Result<()> {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned());
    let tmp = path.with_file_name(format!(
        ".{}.migrate-{}.tmp",
        name.unwrap_or_default(),
        std::process::id()
    ));
    let perms = fs::metadata(path)?.permissions();
    let r = (|| {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::set_permissions(&tmp, perms)?;
        fs::rename(&tmp, path)
    })();
    if r.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    r
}
