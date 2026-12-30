//! Diagnostics and how they're rendered (spec §39.4).

use crate::codes;
use crate::limits;
use crate::span::{SourceMap, Span};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Clone, Debug)]
pub struct Diagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub span: Span,
    /// Text shown next to the `^^^` marker.
    pub label: String,
    pub help: Option<String>,
    /// Extra `= note:` lines.
    pub notes: Vec<String>,
}

impl Diagnostic {
    pub fn error(code: &'static str, span: Span, label: impl Into<String>) -> Diagnostic {
        Diagnostic {
            code,
            severity: Severity::Error,
            span,
            label: label.into(),
            help: None,
            notes: Vec::new(),
        }
    }
    pub fn warning(code: &'static str, span: Span, label: impl Into<String>) -> Diagnostic {
        Diagnostic {
            code,
            severity: Severity::Warning,
            span,
            label: label.into(),
            help: None,
            notes: Vec::new(),
        }
    }
    pub fn with_help(mut self, help: impl Into<String>) -> Diagnostic {
        self.help = Some(help.into());
        self
    }
    pub fn with_note(mut self, note: impl Into<String>) -> Diagnostic {
        self.notes.push(note.into());
        self
    }
    pub fn is_error(&self) -> bool {
        self.severity == Severity::Error
    }

    /// Renders in the format of spec §39.4. For a very long source line, only the part
    /// around the error is shown.
    pub fn render(&self, sm: &SourceMap) -> String {
        let kind = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        let title = codes::title(self.code);
        let file = sm.file(self.span.file);
        let (line, col) = file.line_col(self.span.lo);
        let num = line.to_string();
        let pad = " ".repeat(num.len());
        let mut out = format!("{kind}[{}]: {title}\n", self.code);
        let name = plain(&file.name).replace('\n', "\u{fffd}");
        out.push_str(&format!("{pad}--> {name}:{line}:{col}\n"));
        out.push_str(&format!("{pad} |\n"));
        let text = file.line_text(line);
        // Cut a long line down to a window around the error.
        let n = file.line_chars(line);
        let long = n > limits::SHOWN_LINE;
        let from = match long {
            true => (col - 1).saturating_sub(limits::SHOWN_LINE / 2),
            false => 0,
        };
        let shown: String = match long {
            true => {
                let at = (self.span.lo as usize).saturating_sub(file.line_start(line));
                let before = text.get(..at).unwrap_or(text);
                let back = before.char_indices().rev().take(limits::SHOWN_LINE / 2);
                let start = back.last().map_or(before.len(), |(i, _)| i);
                text[start..].chars().take(limits::SHOWN_LINE).collect()
            }
            false => text.into(),
        };
        out.push_str(&format!("{num} | {}\n", plain(&shown)));
        // Marker width: the number of characters the span covers on this line, at least 1.
        let (end_line, end_col) = file.line_col(self.span.hi);
        let width = if end_line == line {
            end_col.saturating_sub(col).max(1)
        } else {
            (n + 1).saturating_sub(col).max(1)
        };
        let width = match long {
            true => width.min((from + limits::SHOWN_LINE + 1).saturating_sub(col).max(1)),
            false => width,
        };
        let marker = format!("{}{}", " ".repeat(col - 1 - from), "^".repeat(width));
        if self.label.is_empty() {
            out.push_str(&format!("{pad} | {marker}\n"));
        } else {
            out.push_str(&format!(
                "{pad} | {marker} {}
",
                plain(&clip(&self.label))
            ));
        }
        for n in &self.notes {
            out.push_str(&format!(
                "{pad} = note: {}
",
                plain(&clip(n))
            ));
        }
        if let Some(h) = &self.help {
            out.push_str(&format!(
                "{pad} = help: {}
",
                plain(&clip(h))
            ));
        }
        out
    }
}

/// Truncates an overlong message.
fn clip(s: &str) -> std::borrow::Cow<'_, str> {
    match s.char_indices().nth(limits::SHOWN_TEXT) {
        Some((i, _)) => format!("{}...", &s[..i]).into(),
        None => s.into(),
    }
}

/// Replaces control and bidi characters with U+FFFD, so that text from an untrusted
/// package can't move the cursor, change terminal state or reorder our messages.
/// Tabs become spaces, newlines are kept.
pub fn plain(s: &str) -> String {
    let turns = |c| matches!(c, '\u{61c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
    s.chars()
        .map(|c| match c {
            '\t' => ' ',
            '\n' => c,
            c if c.is_control() || turns(c) => '\u{fffd}',
            c => c,
        })
        .collect()
}

/// Collects one phase's diagnostics, up to `limits::DIAGNOSTICS` of them.
#[derive(Default)]
pub struct Diags {
    /// Private because [`Diags::has_errors`] relies on the counter below, which would
    /// go stale if the list were modified directly.
    list: Vec<Diagnostic>,
    /// Number of errors in `list`.
    errors: usize,
    /// Errors dropped because `list` was full.
    pub more: usize,
}

impl Diags {
    pub fn list(&self) -> &[Diagnostic] {
        &self.list
    }
    pub fn push(&mut self, d: Diagnostic) {
        let error = d.is_error();
        let same = match error {
            true => self.errors,
            false => self.list.len() - self.errors,
        };
        if same >= limits::DIAGNOSTICS {
            self.more += usize::from(error);
            return;
        }
        self.errors += usize::from(error);
        self.list.push(d);
    }
    pub fn error(&mut self, code: &'static str, span: Span, label: impl Into<String>) {
        self.push(Diagnostic::error(code, span, label));
    }
    pub fn warning(&mut self, code: &'static str, span: Span, label: impl Into<String>) {
        self.push(Diagnostic::warning(code, span, label));
    }
    /// Keeps only the diagnostics for which `f` returns true.
    pub fn retain(&mut self, f: impl FnMut(&Diagnostic) -> bool) {
        self.list.retain(f);
        self.errors = self.list.iter().filter(|d| d.is_error()).count();
    }
    /// Edits every diagnostic after the first `n`.
    pub fn change(&mut self, n: usize, f: impl FnMut(&mut Diagnostic)) {
        self.list.iter_mut().skip(n).for_each(f);
        self.errors = self.list.iter().filter(|d| d.is_error()).count();
    }
    pub fn sort_by_key<K: Ord>(&mut self, key: impl FnMut(&Diagnostic) -> K) {
        self.list.sort_by_key(key);
    }
    /// Drops everything after the first `n`.
    pub fn truncate(&mut self, n: usize) {
        let gone = self.list.iter().skip(n).filter(|d| d.is_error()).count();
        self.errors -= gone;
        self.list.truncate(n);
    }
    pub fn has_errors(&self) -> bool {
        self.errors > 0
    }
    /// Appends another phase's diagnostics.
    pub fn extend(&mut self, o: Diags) {
        o.list.into_iter().for_each(|d| self.push(d));
        self.more += o.more;
    }
}
