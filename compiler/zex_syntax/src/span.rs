//! Source files and byte spans.

use std::fmt;

/// Index of a file in a [`SourceMap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct FileId(pub u32);

/// A byte range `[lo, hi)` in one source file.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Span {
    pub file: FileId,
    pub lo: u32,
    pub hi: u32,
}

impl Span {
    pub fn new(file: FileId, lo: u32, hi: u32) -> Span {
        Span { file, lo, hi }
    }
    /// Smallest span covering both. They must be in the same file.
    pub fn to(self, other: Span) -> Span {
        Span {
            file: self.file,
            lo: self.lo.min(other.lo),
            hi: self.hi.max(other.hi),
        }
    }
    pub fn empty_at_end(self) -> Span {
        Span {
            file: self.file,
            lo: self.hi,
            hi: self.hi,
        }
    }
}

impl fmt::Debug for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}..{}", self.lo, self.hi)
    }
}

/// A loaded source file.
pub struct SourceFile {
    /// Path as shown in diagnostics
    pub name: String,
    pub text: String,
    /// This is a library module from the compiler's embedded table. Only the loader may
    /// set it; never infer it from the file name.
    pub lib: bool,
    /// Its size for the work budgets (`lexer::code_bytes`). Stays 0 until the loader
    /// has parsed it as part of the program.
    pub code: u64,
    line_starts: Vec<u32>,
    /// Number of characters before every `STEP`-th byte.
    chars: Vec<u32>,
}

const STEP: usize = 256;

impl SourceFile {
    pub fn new(name: String, text: String) -> SourceFile {
        let mut line_starts = vec![0];
        let (mut chars, mut n) = (Vec::new(), 0);
        for (i, b) in text.bytes().enumerate() {
            if i % STEP == 0 {
                chars.push(n);
            }
            n += u32::from((b as i8) >= -0x40);
            if b == b'\n' {
                line_starts.push(i as u32 + 1);
            }
        }
        if text.len().is_multiple_of(STEP) {
            chars.push(n);
        }
        SourceFile {
            name,
            text,
            lib: false,
            code: 0,
            line_starts,
            chars,
        }
    }

    /// Number of characters that start before byte `pos`.
    fn chars_before(&self, pos: usize) -> usize {
        let rest = &self.text.as_bytes()[pos / STEP * STEP..pos];
        self.chars[pos / STEP] as usize + rest.iter().filter(|b| (**b as i8) >= -0x40).count()
    }

    /// Line and column, both 1-based. Columns count Unicode characters.
    pub fn line_col(&self, pos: u32) -> (usize, usize) {
        let pos = (pos as usize).min(self.text.len());
        let line = match self.line_starts.binary_search(&(pos as u32)) {
            Ok(i) => i,
            Err(i) => i - 1,
        };
        let start = self.line_starts[line] as usize;
        let mut p = pos;
        while p > start && !self.text.is_char_boundary(p) {
            p -= 1;
        }
        let col = self.chars_before(p) - self.chars_before(start) + 1;
        (line + 1, col)
    }

    /// Byte offset where a 1-based line starts.
    pub fn line_start(&self, line: usize) -> usize {
        self.line_starts[line - 1] as usize
    }

    /// Length of a 1-based line, in characters.
    pub fn line_chars(&self, line: usize) -> usize {
        let start = self.line_start(line);
        self.chars_before(start + self.line_text(line).len()) - self.chars_before(start)
    }

    /// Text of a 1-based line, without its newline.
    pub fn line_text(&self, line: usize) -> &str {
        let start = self.line_starts[line - 1] as usize;
        let end = self
            .line_starts
            .get(line)
            .map(|&e| e as usize)
            .unwrap_or(self.text.len());
        self.text[start..end].trim_end_matches(['\n', '\r'])
    }

    pub fn line_count(&self) -> usize {
        self.line_starts.len()
    }
}

/// All the files in a compilation.
#[derive(Default)]
pub struct SourceMap {
    files: Vec<SourceFile>,
}

impl SourceMap {
    pub fn new() -> SourceMap {
        SourceMap::default()
    }
    pub fn add(&mut self, name: String, text: String) -> FileId {
        self.files.push(SourceFile::new(name, text));
        FileId(self.files.len() as u32 - 1)
    }
    /// Adds a library module. Only the loader should call this.
    pub fn add_lib(&mut self, name: String, text: String) -> FileId {
        let id = self.add(name, text);
        self.files[id.0 as usize].lib = true;
        id
    }
    pub fn file(&self, id: FileId) -> &SourceFile {
        &self.files[id.0 as usize]
    }
    /// Whether the file is a library module.
    pub fn is_lib(&self, id: FileId) -> bool {
        self.file(id).lib
    }
    /// Display names that belong to library files only. A location given as
    /// `name:line:col` is in the library if its name is in this set. A program can name
    /// one of its files like a library module, hence the exclusion.
    pub fn lib_names(&self) -> std::collections::HashSet<&str> {
        let theirs: std::collections::HashSet<&str> = self
            .files
            .iter()
            .filter(|f| !f.lib)
            .map(|f| f.name.as_str())
            .collect();
        let lib = self.files.iter().filter(|f| f.lib);
        lib.map(|f| f.name.as_str())
            .filter(|n| !theirs.contains(n))
            .collect()
    }
    /// Total token size of the program's own modules, library excluded, for the
    /// per-phase budgets. Comments and whitespace cost no work and earn no steps
    /// (`lexer::code_bytes`).
    pub fn bytes(&self) -> u64 {
        let own = self.files.iter().filter(|f| !f.lib);
        own.map(|f| f.code).sum()
    }
    /// Sets a file's size for the budgets.
    pub fn set_code(&mut self, id: FileId, code: u64) {
        self.files[id.0 as usize].code = code;
    }

    pub fn snippet(&self, span: Span) -> &str {
        let f = self.file(span.file);
        let lo = (span.lo as usize).min(f.text.len());
        let hi = (span.hi as usize).clamp(lo, f.text.len());
        crate::limits::work((hi - lo) / 256, &crate::limits::CODE);
        f.text.get(lo..hi).unwrap_or("")
    }
    /// Start of a span as `file:line:col`.
    pub fn location(&self, span: Span) -> String {
        let f = self.file(span.file);
        let (l, c) = f.line_col(span.lo);
        format!("{}:{}:{}", f.name, l, c)
    }
}
