//! Turns someone else's `///` into Markdown that only displays text. Editors may
//! load images, interpret HTML, and have links that run commands.
//!
//! Editors don't agree on every detail of Markdown, so we don't try to parse it.
//! Anything that isn't clearly code isn't treated as code.

/// Longer than anyone would read next to the code.
const MAX: usize = 16 << 10;

/// No images, no HTML, and only `http` and `https` links.
pub fn tame(text: &str) -> String {
    if text.len() > MAX {
        let end = (0..=MAX).rev().find(|i| text.is_char_boundary(*i));
        let start = text.get(..end.unwrap_or(0)).unwrap_or_default();
        return tame(start.rsplit_once('\n').map_or("", |s| s.0)) + "\n\n...";
    }
    let mut out = String::new();
    // What ends the code block that the line is in.
    let mut fence: Option<String> = None;
    // A lone `\r` ends a line too.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    for l in text.split('\n') {
        if let Some(f) = &fence {
            out.push_str(l);
            if closes(l, f) {
                fence = None;
            }
        } else if let Some(f) = opens(l) {
            out.push_str(&f);
            // The name of a language.
            let word = |c: &char| c.is_ascii_alphanumeric() || *c == '_';
            out.extend(
                l.trim_start_matches(['`', '~'])
                    .trim()
                    .chars()
                    .take_while(word),
            );
            fence = Some(f);
        } else {
            line(l, &mut out);
        }
        out.push('\n');
    }
    if let Some(f) = fence {
        out.push_str(&f);
    }
    out.trim_end().into()
}

/// Only recognizes fences at the start of a line. In a list or quote, the code
/// block ends where that does.
fn opens(l: &str) -> Option<String> {
    let c = l.chars().next().filter(|c| "`~".contains(*c))?;
    let rest = l.trim_start_matches(c);
    let n = l.len() - rest.len();
    (n >= 3 && !(c == '`' && rest.contains('`'))).then(|| c.to_string().repeat(n))
}

fn closes(l: &str, fence: &str) -> bool {
    let s = l.trim_start_matches(' ');
    let c = fence.chars().next().unwrap_or('`');
    let rest = s.trim_start_matches(c);
    l.len() - s.len() <= 3 && s.len() - rest.len() >= fence.len() && rest.trim().is_empty()
}

fn line(l: &str, out: &mut String) {
    // An editor would treat such a fence as code, but we don't.
    if l.contains("~~~") {
        return line(&l.replace("~~~", "~"), out);
    }
    let mut rest = l;
    while let Some(c) = rest.chars().next() {
        let mut n = c.len_utf8();
        if c == '`' {
            n = rest.len() - rest.trim_start_matches('`').len();
            match code(rest, n) {
                Some(end) => {
                    n = end;
                    out.push_str(rest.get(..n).unwrap_or_default());
                }
                // It would be paired up with one on another line.
                None => out.push_str(&"\\`".repeat(n)),
            }
        } else if c == '\\' {
            let after = rest.get(n..).unwrap_or_default();
            // For some editors, the rest of them can still start code.
            let quotes = after.len() - after.trim_start_matches('`').len();
            if quotes > 0 {
                out.push_str(&"\\`".repeat(quotes));
                n += quotes;
            } else {
                out.push(c);
                let next = after.chars().next().filter(char::is_ascii_punctuation);
                out.extend(next);
                n += usize::from(next.is_some());
            }
        } else {
            let after = rest.get(n..).unwrap_or_default();
            let is_link = |s: &str| {
                let start = |p: &str| s.get(..p.len()).is_some_and(|x| x.eq_ignore_ascii_case(p));
                start("http://") || start("https://")
            };
            match c {
                '<' => out.push_str("\\<"),
                '!' if after.starts_with('[') => out.push_str("\\!"),
                ']' if after.starts_with('(') && !is_link(&after[1..]) => {
                    out.push_str("]\\(");
                    n += 1;
                }
                // This is where the target of a named link goes.
                ']' if after.starts_with(':') && !is_link(after[1..].trim_start()) => {
                    out.push_str("]\\:");
                    n += 1;
                }
                _ => out.push(c),
            }
        }
        rest = rest.get(n..).unwrap_or_default();
    }
}

/// The end of the code that starts with `n` backticks.
fn code(s: &str, n: usize) -> Option<usize> {
    let mut at = n;
    loop {
        at += s.get(at..)?.find('`')?;
        let rest = s.get(at..)?;
        let m = rest.len() - rest.trim_start_matches('`').len();
        if m == n {
            break;
        }
        at += m;
    }
    // In a table, `|` ends the cell and any code in it.
    let inside = s.get(n..at)?;
    let risky = ["<", "![", "](", "]:"].iter().any(|x| inside.contains(x));
    (!(inside.contains('|') && risky)).then_some(at + n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn images_html_and_other_links_are_only_text() {
        for (from, to) in [
            ("![x](https://a.b/c.png)", "\\![x](https://a.b/c.png)"),
            (
                "[![x](https://a.b)](https://c.d)",
                "[\\![x](https://a.b)](https://c.d)",
            ),
            ("a <img src=x> b", "a \\<img src=x> b"),
            ("<command:run>", "\\<command:run>"),
            ("[x](command:run)", "[x]\\(command:run)"),
            ("[x](&#99;ommand:run)", "[x]\\(&#99;ommand:run)"),
            ("[x]( javascript:1)", "[x]\\( javascript:1)"),
            ("[x](<file:///a>)", "[x]\\(\\<file:///a>)"),
            ("[x](\ncommand:run)", "[x]\\(\ncommand:run)"),
            ("[x]: command:run", "[x]\\: command:run"),
            ("[x]:\n  command:run", "[x]\\:\n  command:run"),
            (
                "[x](HTTPS://a.b) [y](http://c)",
                "[x](HTTPS://a.b) [y](http://c)",
            ),
            ("[x]: https://a.b", "[x]: https://a.b"),
            ("xs[0], *a* **b** 1 > 2", "xs[0], *a* **b** 1 > 2"),
            (
                "\\![x](http://a) \\\\![y](http://b)",
                "\\![x](http://a) \\\\\\![y](http://b)",
            ),
            ("\\<a> \\é \\", "\\<a> \\é \\"),
        ] {
            assert_eq!(tame(from), to, "{from}");
        }
    }

    #[test]
    fn a_text_has_a_limit() {
        let t = tame(&format!("```\n{}", "<a>\n".repeat(MAX)));
        assert!(t.len() < MAX + 20 && t.ends_with("<a>\n```\n\n..."));
        assert_eq!(tame(&"é`".repeat(MAX)), "\n\n...");
    }

    #[test]
    fn code_stays() {
        for s in [
            "a `List<int>` and ``x ` ![a](b)`` b",
            "`a | b`",
            "```zex\nfix a: [int] = xs\n![a](b)\n    ```\n```\nb",
            "~~~\n<a>\n```\n<b>\n~~~",
            "````\n```\n<a>\n````",
        ] {
            assert_eq!(tame(s), s);
        }
    }

    #[test]
    fn what_is_code_only_for_some_is_not() {
        for (from, to) in [
            // Inline code can span lines, but not paragraphs.
            ("a `\n<b> ` <c> `", "a \\`\n\\<b> ` <c> `"),
            ("# `\n<a> `", "# \\`\n\\<a> \\`"),
            // The `\` only applies to the first one.
            ("\\`` <a> `", "\\`\\` \\<a> \\`"),
            ("| ` | <a> | ` |", "| \\` | \\<a> | \\` |"),
            // The list or quote ends before the fence does.
            ("- ```\n<a>\n", "- \\`\\`\\`\n\\<a>"),
            ("> ~~~\n<a>\n", "> ~\n\\<a>"),
            (" ~~~\n```\n ~~~\n<a>", " ~\n```\n ~~~\n<a>\n```"),
            // One that doesn't end, and one with more than a language name.
            ("```\n<a>", "```\n<a>\n```"),
            ("```a <b>\nc\n```", "```a\nc\n```"),
            // For some editors a lone `\r` is a line end.
            ("```\ra\r```\r<b>", "```\na\n```\n\\<b>"),
            ("```\n<a>\n  ``` \n<b>", "```\n<a>\n  ``` \n\\<b>"),
        ] {
            assert_eq!(tame(from), to, "{from}");
        }
    }
}
