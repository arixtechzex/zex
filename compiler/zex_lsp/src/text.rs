//! The text of a file with its lines, and positions as counted by the protocol: a
//! line and UTF-16 units within it. Lines end with `\n`, `\r\n` or `\r`.

use std::ops::Range;

/// The largest text we accept. A check takes a few hundred times as much memory, so
/// this keeps someone else's file from using all of it.
pub const MAX_TEXT: usize = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: u32,
    pub col: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Text {
    text: String,
    /// Where each line starts, except for the first.
    starts: Vec<u32>,
}

impl Text {
    /// `None` if it's too large.
    pub fn new(text: String) -> Option<Text> {
        let mut t = Text::default();
        t.replace(0..0, &text).then_some(t)
    }

    pub fn as_str(&self) -> &str {
        &self.text
    }

    /// Whether a line starts at `i`, which isn't 0.
    fn starts_line(&self, i: usize) -> bool {
        let b = self.text.as_bytes();
        match b.get(i - 1) {
            Some(b'\n') => true,
            Some(b'\r') => b.get(i) != Some(&b'\n'),
            _ => false,
        }
    }

    /// The bytes of a line, without the line end.
    fn line(&self, line: usize) -> Option<Range<usize>> {
        let start = |l: usize| match l {
            0 => Some(0),
            _ => self.starts.get(l - 1).map(|s| *s as usize),
        };
        let lo = start(line)?;
        let hi = start(line + 1).unwrap_or(self.text.len());
        let s = self.text.get(lo..hi)?;
        Some(lo..lo + s.trim_end_matches(['\n', '\r']).len())
    }

    /// The byte offset of a position. If it's beyond the end of the line, gives the
    /// line end; if it's after the last line, the end of the text; if it's inside a
    /// character, the start of that.
    pub fn offset(&self, p: Pos) -> usize {
        let Some(line) = self.line(p.line as usize) else {
            return self.text.len();
        };
        let mut units = 0;
        for (i, c) in self.text.get(line.clone()).unwrap_or("").char_indices() {
            units += c.len_utf16();
            if units > p.col as usize {
                return line.start + i;
            }
        }
        line.end
    }

    /// The position of a byte offset. Inside a character this is the start of the
    /// character, and inside a line end it's the end of the line.
    pub fn pos(&self, byte: usize) -> Pos {
        Ruler::new(self).pos(byte)
    }

    /// Replaces some bytes with `new`. An editor can send thousands of edits at once,
    /// so we never go through the whole text here. Returns `false` without changing
    /// anything if the text would get too large or the range is invalid.
    pub fn replace(&mut self, range: Range<usize>, new: &str) -> bool {
        let (lo, hi) = (range.start, range.end);
        if self.text.get(range.clone()).is_none()
            || self.text.len() - (hi - lo) + new.len() > MAX_TEXT
        {
            return false;
        }
        self.text.replace_range(range, new);
        // Line starts before and after the range stay as they are. Only the one at `lo`
        // can change, because of a `\r` before it.
        let first = self.starts.partition_point(|s| (*s as usize) < lo);
        let last = self.starts.partition_point(|s| *s as usize <= hi);
        let end = lo + new.len();
        for s in self.starts.iter_mut().skip(last) {
            *s = (*s as usize - hi + end) as u32;
        }
        let now: Vec<u32> = (lo.max(1)..=end)
            .filter(|i| self.starts_line(*i))
            .map(|i| i as u32)
            .collect();
        self.starts.splice(first..last, now);
        true
    }
}

/// Converts many byte offsets to positions. If they're in order, it doesn't go
/// through a long line from the start each time.
pub struct Ruler<'a> {
    text: &'a Text,
    last: (usize, Pos),
}

impl Ruler<'_> {
    pub fn new(text: &Text) -> Ruler<'_> {
        Ruler {
            text,
            last: (0, Pos { line: 0, col: 0 }),
        }
    }

    /// Same as `Text::pos`.
    pub fn pos(&mut self, byte: usize) -> Pos {
        let t = self.text;
        let mut byte = byte.min(t.text.len());
        while !t.text.is_char_boundary(byte) {
            byte -= 1;
        }
        let n = t.starts.partition_point(|s| *s as usize <= byte);
        let line = t.line(n).unwrap_or(0..0);
        let byte = byte.min(line.end);
        let (from, col) = match self.last {
            (b, p) if p.line as usize == n && b <= byte => (b, p.col),
            _ => (line.start, 0),
        };
        let more = t.text.get(from..byte).unwrap_or("").encode_utf16().count();
        let p = Pos {
            line: n as u32,
            col: col + more as u32,
        };
        self.last = (byte, p);
        p
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(line: u32, col: u32) -> Pos {
        Pos { line, col }
    }

    #[test]
    fn positions_count_units_of_utf16() {
        let t = Text::new("fix ô = \"😀é\"\r\nx\rđ\n".into()).unwrap();
        for (p, rest) in [
            (pos(0, 0), "fix"),
            (pos(0, 5), " ="),
            (pos(0, 9), "😀"),
            (pos(0, 11), "é"),
            (pos(0, 13), "\r\nx"),
            (pos(1, 0), "x\r"),
            (pos(1, 1), "\rđ"),
            (pos(2, 0), "đ"),
            (pos(2, 1), "\n"),
            (pos(3, 0), ""),
        ] {
            let i = t.offset(p);
            assert!(t.as_str()[i..].starts_with(rest), "{p:?} is {i}");
            assert_eq!(t.pos(i), p);
        }
    }

    #[test]
    fn positions_in_any_order_are_the_same() {
        let t = Text::new("a😀b\r\n\nđ\ré😀\n".into()).unwrap();
        let n = t.text.len() + 2;
        for (a, b) in (0..n * n).map(|i| (i / n, i % n)) {
            let mut p = Ruler::new(&t);
            assert_eq!((p.pos(a), p.pos(b)), (t.pos(a), t.pos(b)), "{a} {b}");
        }
    }

    #[test]
    fn positions_outside_of_the_text_are_moved_into_it() {
        let t = Text::new("a😀\r\nb".into()).unwrap();
        assert_eq!(t.offset(pos(0, 2)), 1);
        assert_eq!(t.offset(pos(0, 3)), 5);
        assert_eq!(t.offset(pos(0, 99)), 5);
        assert_eq!(t.offset(pos(1, u32::MAX)), 8);
        assert_eq!(t.offset(pos(u32::MAX, 0)), 8);
        assert_eq!(t.pos(3), pos(0, 1));
        assert_eq!(t.pos(6), pos(0, 3));
        assert_eq!(t.pos(99), pos(1, 1));
    }

    /// Pseudorandom numbers, always the same sequence.
    struct Rng(u64);

    impl Rng {
        fn below(&mut self, n: usize) -> usize {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            (self.0 % n as u64) as usize
        }
    }

    #[test]
    fn the_lines_after_edits_are_those_of_the_text() {
        let mut r = Rng(7);
        let parts = ["\r", "\n", "\r\n", "a", "đ", "😀", ""];
        for _ in 0..300 {
            let mut t = Text::default();
            for _ in 0..40 {
                let mut at = || {
                    let p = pos(r.below(6) as u32, r.below(6) as u32);
                    t.offset(p)
                };
                let (a, b) = (at(), at());
                let new: String = (0..r.below(5)).map(|_| parts[r.below(7)]).collect();
                assert!(t.replace(a.min(b)..a.max(b), &new));
                let mut want = vec![];
                for i in 1..=t.text.len() {
                    if t.starts_line(i) {
                        want.push(i as u32);
                    }
                }
                assert_eq!(t.starts, want, "{:?}", t.text);
            }
        }
    }

    #[test]
    fn a_text_has_a_limit() {
        assert!(Text::new("x".repeat(MAX_TEXT + 1)).is_none());
        let mut t = Text::new("x".repeat(MAX_TEXT)).unwrap();
        assert!(!t.replace(0..0, "y"));
        assert!(t.replace(0..1, "y"));
        assert!(!t.replace(0..MAX_TEXT + 1, ""));
    }
}
