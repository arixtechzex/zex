//! Decides where lines break. The printer turns a file into a sequence of [`Op`]s:
//! pieces of text, possible line breaks, and groups of those. Then every group is
//! laid out flat or broken, from the outside in, with a single look at its width.
//! That makes it linear in the number of ops.

use crate::MAX_BYTES;

/// No line of code gets longer than this if there's a place to break it.
pub const WIDTH: u32 = 100;
const INDENT: u32 = 4;

#[derive(Clone, Copy, Debug)]
pub enum Op {
    /// A piece of the source.
    Text(u32, u32),
    /// A piece of the source that contains a line break.
    Lines(u32, u32),
    Lit(&'static str),
    Space,
    /// A line break if the group is broken; otherwise a space or nothing.
    Line(bool),
    /// In a broken group: a line break if everything up to the next possible break
    /// wouldn't fit, otherwise a space. Holds the index of that next break.
    Fill(u32),
    /// A line break, plus an empty line if `true`.
    Hard(bool),
    /// A comma if the group is broken.
    Comma,
    /// Indents one more step if the group is broken.
    Indent,
    Dedent,
    /// Before the `else` of `a else b`. In a broken group it's a line break, with this
    /// many extra steps of indentation up to `EndElse`. But after a closing bracket at
    /// the start of its line it stays there. Holds the next possible break, like `Fill`.
    Else(u32, u32),
    EndElse,
    Open(u32),
    Close(u32),
    /// A comment with nothing after it, so its width doesn't count. `true` if it's
    /// on a line of its own.
    Comment(u32, u32, bool),
    /// Adds an empty line if there's a line break here.
    Blank,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Between brackets: broken if one of the parts takes several lines.
    List,
    /// Operators and chains: a part that takes several lines doesn't break it.
    Soft,
    /// `{ ... }`: on one line only if all of it is.
    Block,
}

#[derive(Debug)]
pub struct Group {
    pub kind: Kind,
    /// Always broken, because of a comment inside or because the source has it that way.
    pub broken: bool,
    /// Start of the last part of a list and end of that part's first
    /// line, if the part may take several lines without breaking the
    /// list: `f(x, fc(y) {`.
    pub hug: Option<(u32, u32)>,
    /// A list with a single word. Only broken if the word then fits.
    pub one_word: bool,
    pub open: u32,
    pub close: u32,
}

/// What we know about the ops before laying out any of them.
struct Widths {
    /// Total width of all ops before this one, as if on one endless line.
    before: Vec<u32>,
    /// The next op, starting with this one, where a line always breaks. A block with a
    /// single statement doesn't count, even if the source has it on several lines. The
    /// layout around it can't depend on that, or formatting the output again would
    /// give a different result.
    hard: Vec<u32>,
    /// The same for places where a line may break.
    stop: Vec<u32>,
    /// Number of line breaks before this op, including those of single-statement blocks
    /// that take several lines in the source.
    ends: Vec<u32>,
}

impl Widths {
    fn new(src: &str, ops: &mut [Op], groups: &[Group]) -> Widths {
        let n = ops.len();
        let (mut before, mut ends) = (Vec::with_capacity(n + 1), Vec::with_capacity(n + 1));
        // Like `ends`, but without those blocks.
        let mut sure = Vec::with_capacity(n + 1);
        let (mut w, mut e, mut s) = (0u32, 0u32, 0u32);
        for op in ops.iter() {
            before.push(w);
            ends.push(e);
            sure.push(s);
            match *op {
                Op::Text(lo, hi) => w += columns(slice(src, lo, hi)),
                Op::Lines(lo, hi) => {
                    w += columns(first_line(slice(src, lo, hi)));
                    s += 1;
                    e += 1;
                }
                Op::Lit(t) => w += columns(t),
                Op::Space | Op::Line(true) | Op::Fill(_) | Op::Else(..) => w += 1,
                Op::Hard(_) | Op::Comment(..) => {
                    s += 1;
                    e += 1;
                }
                Op::Open(g) => e += u32::from(groups[g as usize].broken),
                Op::Line(false) | Op::Comma | Op::Indent | Op::Dedent | Op::Close(_) => {}
                Op::Blank | Op::EndElse => {}
            }
        }
        before.push(w);
        ends.push(e);
        sure.push(s);
        let must = |g: &Group| {
            let to = match (g.kind, g.hug) {
                (Kind::Soft, _) => g.open,
                (Kind::List, Some((start, _))) => start,
                _ => g.close,
            };
            g.kind != Kind::Block && g.broken || sure[to as usize] > sure[g.open as usize]
        };
        let (mut hard, mut stop) = (vec![n as u32; n + 1], vec![n as u32; n + 1]);
        // The open groups: whether each has to be broken, and its next
        // possible break.
        let mut open: Vec<(bool, u32)> = vec![(true, n as u32)];
        for i in (0..n).rev() {
            let at = i as u32;
            let (must_break, next) = open.last().copied().unwrap_or((true, n as u32));
            let (ends, may_end) = match &mut ops[i] {
                Op::Close(g) => {
                    open.push((must(&groups[*g as usize]), at));
                    (false, false)
                }
                Op::Open(_) => {
                    open.pop();
                    (false, false)
                }
                Op::Line(_) => {
                    set_next(&mut open, at);
                    (must_break, true)
                }
                Op::Fill(to) | Op::Else(to, _) => {
                    *to = next;
                    set_next(&mut open, at);
                    (false, true)
                }
                Op::Hard(_) | Op::Comment(..) | Op::Lines(..) => (true, true),
                Op::Text(..) | Op::Lit(_) | Op::Space | Op::Comma => (false, false),
                Op::Indent | Op::Dedent | Op::Blank | Op::EndElse => (false, false),
            };
            hard[i] = if ends { at } else { hard[i + 1] };
            stop[i] = if may_end { at } else { stop[i + 1] };
        }
        Widths {
            before,
            hard,
            stop,
            ends,
        }
    }

    /// Width up to the end of the line that ends at op `i`.
    fn end_at(&self, ops: &[Op], i: u32) -> u32 {
        let i = i as usize;
        match ops.get(i) {
            Some(Op::Lines(..)) => self.before[i + 1],
            _ => self.before[i],
        }
    }

    /// Width starting at op `i` of what can't be separated if nothing is broken before
    /// op `to`, where a group closes or a line may break.
    fn flat(&self, ops: &[Op], i: u32, to: u32) -> u32 {
        let hard = self.hard[i as usize];
        let end = if hard < to {
            hard
        } else if let Some(Op::Close(_)) = ops.get(to as usize) {
            self.stop[to as usize]
        } else {
            to
        };
        self.end_at(ops, end) - self.before[i as usize]
    }

    /// Whether to break a group that starts in column `col` of a line
    /// indented by `indent`.
    fn breaks(&self, ops: &[Op], g: &Group, col: u32, indent: u32) -> bool {
        let wide = || col + self.flat(ops, g.open, g.close) > WIDTH;
        if g.one_word && !g.broken {
            // The brackets drop out, a comma is added.
            let all = self.before[g.close as usize] - self.before[g.open as usize];
            return wide() && indent + INDENT + all - 1 <= WIDTH;
        }
        let ends = |to: u32| self.ends[to as usize] > self.ends[g.open as usize + 1];
        match (g.kind, g.hug) {
            (Kind::Soft, _) => g.broken || wide(),
            (Kind::Block, _) | (Kind::List, None) => g.broken || ends(g.close) || wide(),
            (Kind::List, Some((start, first))) => {
                let head = self.end_at(ops, first) - self.before[g.open as usize];
                g.broken || ends(start) || col + head > WIDTH
            }
        }
    }
}

fn set_next(open: &mut [(bool, u32)], at: u32) {
    if let Some(g) = open.last_mut() {
        g.1 = at;
    }
}

pub fn slice(src: &str, lo: u32, hi: u32) -> &str {
    src.get(lo as usize..hi as usize).unwrap_or("")
}

fn first_line(s: &str) -> &str {
    s.split('\n').next().unwrap_or("")
}

fn columns(s: &str) -> u32 {
    match s.is_ascii() {
        true => s.len() as u32,
        false => s.chars().count() as u32,
    }
}

/// The output so far, and what goes between it and the next text.
struct Out {
    text: String,
    /// Where the first text of the last line starts.
    first: usize,
    col: u32,
    indent: u32,
    /// Line breaks before the next text.
    lines: u8,
    /// The line only breaks because of a comment, in the middle of something.
    inside: bool,
    space: bool,
}

impl Out {
    /// Column of the next text.
    fn at(&self) -> u32 {
        match (self.lines, self.space) {
            (0, space) => self.col + u32::from(space),
            _ => self.start(),
        }
    }

    fn start(&self) -> u32 {
        self.indent + if self.inside { INDENT } else { 0 }
    }

    fn end_line(&mut self, blank: bool, inside: bool) {
        self.inside = inside && (self.lines == 0 || self.inside);
        self.lines = self.lines.max(1 + u8::from(blank));
    }

    fn put(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if self.lines > 0 {
            let start = self.start();
            if !self.text.is_empty() {
                self.text.extend((0..self.lines).map(|_| '\n'));
            }
            self.text.extend((0..start).map(|_| ' '));
            self.col = start;
            self.first = self.text.len();
        } else if self.space {
            self.text.push(' ');
            self.col += 1;
        }
        (self.lines, self.inside, self.space) = (0, false, false);
        self.text.push_str(s);
        self.col = match s.rfind('\n') {
            Some(i) => columns(&s[i + 1..]),
            None => self.col + columns(s),
        };
    }
}

pub fn lay_out(src: &str, mut ops: Vec<Op>, groups: &[Group]) -> String {
    let widths = Widths::new(src, &mut ops, groups);
    let mut out = Out {
        text: String::with_capacity(src.len() + src.len() / 8),
        first: 0,
        col: 0,
        indent: 0,
        lines: 1,
        inside: false,
        space: false,
    };
    // Indentation of each open `else`.
    let mut elses = Vec::new();
    // Whether each open group is broken.
    let mut open = vec![true];
    for (i, op) in ops.iter().enumerate() {
        if out.text.len() > MAX_BYTES {
            // `format` will reject it.
            break;
        }
        let broken = open.last().copied().unwrap_or(true);
        match *op {
            Op::Text(lo, hi) | Op::Lines(lo, hi) => out.put(slice(src, lo, hi)),
            Op::Lit(s) => out.put(s),
            Op::Space => out.space = true,
            Op::Line(_) if broken => out.end_line(false, false),
            Op::Line(space) => out.space |= space,
            Op::Fill(next) => {
                let w = widths.flat(&ops, i as u32, next);
                if out.lines > 0 || broken && out.at() + w > WIDTH {
                    out.end_line(false, false);
                } else {
                    out.space = true;
                }
            }
            Op::Else(next, steps) => {
                let line = &out.text[out.first..];
                let only = line.trim_start_matches(['}', ')', ']']).is_empty();
                let fits = || out.at() + 1 + widths.flat(&ops, i as u32 + 1, next) <= WIDTH;
                let stays = out.lines == 0 && line.starts_with(['}', ')', ']']) && (only || fits());
                let by = if broken && !stays { steps * INDENT } else { 0 };
                match by {
                    0 => out.space = true,
                    _ => out.end_line(false, false),
                }
                out.indent += by;
                elses.push(by);
            }
            Op::EndElse => out.indent -= elses.pop().unwrap_or(0),
            Op::Hard(blank) => out.end_line(blank, false),
            Op::Comma if broken => out.put(","),
            Op::Comma => {}
            Op::Indent if broken => out.indent += INDENT,
            Op::Dedent if broken => out.indent = out.indent.saturating_sub(INDENT),
            Op::Indent | Op::Dedent => {}
            Op::Open(g) => {
                open.push(widths.breaks(&ops, &groups[g as usize], out.at(), out.indent))
            }
            Op::Close(_) => {
                open.pop();
            }
            Op::Comment(lo, hi, alone) => {
                match alone {
                    true => out.end_line(false, true),
                    false => out.space = true,
                }
                // What's below a comment lines up with the comment.
                let inside = !alone || out.inside;
                out.put(slice(src, lo, hi));
                out.end_line(false, inside);
            }
            Op::Blank if out.lines > 0 => out.lines = 2,
            Op::Blank => {}
        }
    }
    if !out.text.is_empty() {
        out.text.push('\n');
    }
    out.text
}
