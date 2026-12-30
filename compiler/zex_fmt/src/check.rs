//! Checks whether two texts are the same program, so that the formatter can verify
//! its own output. They are if the only differences are the order of adjacent
//! imports, and commas and semicolons without a meaning.

use std::borrow::Cow;
use std::collections::HashMap;
use std::fmt::{self, Debug, Write};
use std::hash::{DefaultHasher, Hasher};

use zex_syntax::ast::{Item, ItemKind, NodeId};
use zex_syntax::extras::ExternBlock;
use zex_syntax::token::Tok;

use crate::one_line_end;
use crate::print::File;

/// The parts of a text that get compared. Each is a hash, or the sorted hashes
/// of a run of imports.
#[derive(PartialEq)]
pub struct Meaning {
    tree: Vec<Vec<u64>>,
    /// The words, except those the layout may add or drop. This covers parentheses and
    /// the spelling of literals.
    words: Vec<Vec<u64>>,
    comments: Vec<Vec<u64>>,
    /// For each `extern` block: its first item, the number of items, and how many
    /// annotations belong to the block.
    externs: Vec<(Option<usize>, usize, usize)>,
}

impl Meaning {
    pub fn of(f: &File) -> Meaning {
        let items = &f.module.items;
        let is_import = |i: &Item| matches!(i.kind, ItemKind::Import(_));
        let mut tree = Vec::new();
        let (mut words, mut comments) = (Vec::new(), Vec::new());
        let (mut toks, mut said) = (
            f.toks.iter().peekable(),
            f.extras.comments.iter().peekable(),
        );
        let mut rest = &items[..];
        let mut before = 0;
        while let Some(first) = rest.first() {
            let n = match is_import(first) {
                true => rest.iter().take_while(|i| is_import(i)).count(),
                false => 1,
            };
            let (row, after) = rest.split_at(n);
            let mut hashes: Vec<u64> = row.iter().map(tree_hash).collect();
            hashes.sort_unstable();
            tree.push(hashes);
            // The comments of a run go from the item before it to the
            // item after it.
            let end = match after.first() {
                Some(i) if is_import(first) => i.span.lo,
                _ => row.last().map_or(before, |i| i.span.hi),
            };
            let mut here = Vec::new();
            while let Some(c) =
                said.next_if(|c| c.span.lo < end || is_import(first) && after.is_empty())
            {
                here.push(hash(&text(f.src, c.span.lo, c.span.hi)));
            }
            if is_import(first) {
                here.sort_unstable();
            }
            comments.push(here);
            let mut each = Vec::new();
            for i in row {
                let mut h = DefaultHasher::new();
                while let Some(t) = toks.next_if(|t| t.span.lo < i.span.hi) {
                    let s = text(f.src, t.span.lo, t.span.hi);
                    match t.tok {
                        Tok::Newline | Tok::Comma | Tok::Semi | Tok::Eof => {}
                        // Could be the end of type arguments plus something else.
                        Tok::Shr | Tok::Ge | Tok::ShrEq => {
                            s.bytes().for_each(|b| h.write(&[b, 0xFF]));
                        }
                        _ => {
                            h.write(s.as_bytes());
                            h.write_u8(0xFF);
                        }
                    }
                }
                each.push(h.finish());
            }
            each.sort_unstable();
            words.push(each);
            before = end;
            rest = after;
        }
        comments.push(
            said.map(|c| hash(&text(f.src, c.span.lo, c.span.hi)))
                .collect(),
        );
        // The items of a block are contiguous, so their positions in the file are enough.
        // Reordering adjacent imports doesn't change those.
        let places: HashMap<NodeId, usize> =
            items.iter().enumerate().map(|(n, i)| (i.id, n)).collect();
        let shape = |b: &ExternBlock| {
            let first = b.items.first().and_then(|i| places.get(i)).copied();
            (first, b.items.len(), b.annotations)
        };
        Meaning {
            tree,
            words,
            comments,
            externs: f.extras.externs.iter().map(shape).collect(),
        }
    }

    /// Takes over the words of the same program with some types spelled differently.
    pub fn take_words(&mut self, other: &Meaning) {
        self.words.clone_from(&other.words);
    }

    /// What differs from the other one, if anything.
    pub fn differs(&self, other: &Meaning) -> Option<&'static str> {
        if self.tree != other.tree {
            Some("the tree is another one")
        } else if self.words != other.words {
            Some("the words are others")
        } else if self.comments != other.comments {
            Some("the comments are others")
        } else if self.externs != other.externs {
            Some("the `extern` blocks are others")
        } else {
            None
        }
    }
}

fn text(src: &str, lo: u32, hi: u32) -> Cow<'_, str> {
    one_line_end(src.get(lo as usize..hi as usize).unwrap_or(""))
}

fn hash(s: &str) -> u64 {
    let mut h = DefaultHasher::new();
    h.write(s.as_bytes());
    h.finish()
}

/// Hash of a node's `{:?}` output, without its id and span.
fn tree_hash<T: Debug>(x: &T) -> u64 {
    let mut s = Strip::new(DefaultHasher::new());
    // Writing to it can't fail.
    let _ = write!(s, "{x:?}");
    s.end().finish()
}

/// Passes everything on except spans (`12..34`) and node ids
/// (`NodeId(5)`) outside of quotes. If the tree gets a new field, it's
/// compared without any change here.
struct Strip {
    to: DefaultHasher,
    /// A run of letters, digits, `_` and `.`, which can continue in the next chunk.
    word: Vec<u8>,
    /// The last word was `NodeId`, and it was followed by `(`.
    id: bool,
    after_id: bool,
    /// Inside a string or character literal, and whether after a `\` in it.
    quote: Option<u8>,
    escaped: bool,
}

impl Strip {
    fn new(to: DefaultHasher) -> Strip {
        Strip {
            to,
            word: Vec::new(),
            id: false,
            after_id: false,
            quote: None,
            escaped: false,
        }
    }

    fn end_word(&mut self) {
        let digits = |s: &[u8]| !s.is_empty() && s.iter().all(u8::is_ascii_digit);
        let w = &self.word[..];
        let dots = w.windows(2).position(|x| x == b"..");
        let span = dots.is_some_and(|i| digits(&w[..i]) && digits(&w[i + 2..]));
        self.id = w == b"NodeId";
        if span || self.after_id && digits(w) {
            self.to.write_u8(b'#');
        } else {
            self.to.write(w);
        }
        self.word.clear();
    }

    fn end(mut self) -> DefaultHasher {
        self.end_word();
        self.to
    }
}

impl fmt::Write for Strip {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        let b = s.as_bytes();
        let mut i = 0;
        while let Some(&c) = b.get(i) {
            if let Some(q) = self.quote {
                // As far as we can go in one step.
                let n = b[i..].iter().take_while(|&&c| c != q && c != b'\\').count();
                if self.escaped || n == 0 {
                    if !self.escaped && c == q {
                        self.quote = None;
                    }
                    self.escaped = !self.escaped && c == b'\\';
                    self.to.write_u8(c);
                    i += 1;
                } else {
                    self.to.write(&b[i..i + n]);
                    i += n;
                }
                continue;
            }
            i += 1;
            if c.is_ascii_alphanumeric() || c == b'_' || c == b'.' {
                self.word.push(c);
                continue;
            }
            if !self.word.is_empty() {
                self.end_word();
                self.after_id = self.id && c == b'(';
            } else {
                self.after_id = false;
            }
            if c == b'"' || c == b'\'' {
                self.quote = Some(c);
            }
            self.to.write_u8(c);
        }
        Ok(())
    }
}
