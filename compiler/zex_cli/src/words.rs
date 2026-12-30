//! Parses the command given to `zex build --pgo`, a program and its arguments in
//! one string. No shell is involved, so it means the same thing on every machine
//! and nothing in it gets expanded.

use std::process::Command;

use zex_build::measured::OTHER_PLACE;
use zex_build::Error;

pub const HELP: &str = "the command is a program and its arguments, with spaces between them and \
                        '...' or \"...\" around what has spaces; for more, name a script";

pub struct Words(Vec<String>);

impl Words {
    /// Rejects unquoted shell metacharacters: whoever wrote one expects it to do
    /// something, and here it wouldn't.
    pub fn of(text: &str) -> Result<Words, String> {
        let mut words = Vec::new();
        let mut word: Option<String> = None;
        let mut cs = text.chars();
        while let Some(c) = cs.next() {
            match c {
                ' ' | '\t' => words.extend(word.take()),
                '\'' | '"' => {
                    let w = word.get_or_insert_default();
                    loop {
                        match cs.next() {
                            Some(x) if x == c => break,
                            Some(x) => w.push(x),
                            None => {
                                return Err(format!("the command of `--pgo` has a {c} too many"))
                            }
                        }
                    }
                }
                '|' | '&' | ';' | '<' | '>' | '$' | '`' | '*' | '?' | '(' | ')' | '\n' | '\0' => {
                    let c = c.escape_default();
                    let e = format!("the command of `--pgo` has `{c}`, but no shell runs it");
                    return Err(e);
                }
                c => word.get_or_insert_default().push(c),
            }
        }
        words.extend(word);
        if words.first().is_none_or(String::is_empty) {
            return Err("the command of `--pgo` is empty".into());
        }
        Ok(Words(words))
    }

    /// Echoes the command, then runs it in the current directory. Only reached when the
    /// cache is `target/`; otherwise `--pgo` is refused (E1128).
    pub fn run(&self) -> Result<(), Error> {
        let shown: Vec<String> = self.0.iter().map(|w| shown(w)).collect();
        let shown = zex_syntax::diag::plain(&shown.join(" ")).replace('\n', "\u{fffd}");
        eprintln!("running {shown}");
        let mut cmd = Command::new(&self.0[0]);
        cmd.args(&self.0[1..]);
        for v in OTHER_PLACE {
            cmd.env_remove(v);
        }
        let ended = cmd
            .status()
            .map_err(|e| Error::Env(format!("cannot run `{shown}`: {e}")))?;
        if ended.success() {
            return Ok(());
        }
        Err(Error::Env(format!(
            "the command of `--pgo` failed ({ended}), so nothing was built"
        )))
    }
}

fn shown(w: &str) -> String {
    let safe = |c: char| c.is_alphanumeric() || "-_./=:,+@%".contains(c);
    if !w.is_empty() && w.chars().all(safe) {
        return w.to_string();
    }
    let q = if w.contains('\'') { '"' } else { '\'' };
    format!("{q}{w}{q}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(s: &str) -> Result<Vec<String>, String> {
        Words::of(s).map(|w| w.0)
    }

    #[test]
    fn a_command_is_words() {
        assert_eq!(words("a b").unwrap(), ["a", "b"]);
        assert_eq!(words("  a\t b  ").unwrap(), ["a", "b"]);
        let w = words("a 'b  c' \"it's $5 | *\" x'y'\"z\" ''").unwrap();
        assert_eq!(w, ["a", "b  c", "it's $5 | *", "xyz", ""]);
        // A backslash is literal, even inside quotes.
        assert_eq!(words(r#"a\b "c\" d"#).unwrap(), [r"a\b", r"c\", "d"]);
    }

    #[test]
    fn what_a_shell_would_do_is_refused() {
        for s in [
            "a | b", "a > b", "a && b", "a;b", "a $B", "a *", "a `b`", "a\nb", "(a)",
        ] {
            assert!(words(s).unwrap_err().contains("no shell"), "{s}");
        }
        assert!(words("a 'b").unwrap_err().contains("too many"));
        for s in ["", "  ", "''", "\"\" a"] {
            assert!(words(s).unwrap_err().contains("empty"), "{s}");
        }
    }

    #[test]
    fn it_is_shown_so_that_it_can_be_written_again() {
        for w in ["a", "", "a b", "it's", "$x", "a/b-c.d"] {
            assert_eq!(words(&format!("x {}", shown(w))).unwrap()[1], w);
        }
    }
}
