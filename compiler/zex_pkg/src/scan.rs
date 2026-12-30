//! Finds out what the code of a package can do beyond safe Zex (spec §38.3). Looks
//! at the tokens only, so a file counts whether or not it's built.

use std::fs;
use std::path::Path;

use zex_syntax::lexer::lex;
use zex_syntax::manifest::Manifest;
use zex_syntax::token::{Kw, StrPiece, Tok, Token};
use zex_syntax::{Diags, FileId};

use crate::Can;

/// No source file is longer than this. Its tokens take a few hundred times as much
/// memory, and a package has many files.
const MAX_FILE: u64 = 1 << 20;

/// Anything we can't read counts as being able to do everything.
pub fn scan(dir: &Path, m: &Manifest) -> Can {
    let mut can = crate::resolve::from_toml(m);
    let mut dirs = vec![dir.to_path_buf()];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(kind) = e.file_type() else { continue };
            let p = e.path();
            // Build output, and other people's packages.
            let skip =
                d == dir && matches!(p.file_name(), Some(n) if n == "target" || n == "vendor");
            if kind.is_dir() && !skip {
                dirs.push(p);
            } else if !kind.is_dir() && is_zex(&p) {
                file(&p, &mut can);
            }
        }
    }
    can
}

/// On case-insensitive file systems, `a.ZEX` is the file of
/// the module `a`.
fn is_zex(p: &Path) -> bool {
    p.extension().is_some_and(|x| x.eq_ignore_ascii_case("zex"))
}

fn file(p: &Path, can: &mut Can) {
    let small = fs::metadata(p).is_ok_and(|m| m.is_file() && m.len() <= MAX_FILE);
    let text = small.then(|| fs::read_to_string(p).ok()).flatten();
    let mut d = Diags::default();
    let tokens = text.map(|t| lex(&t, FileId(0), &mut d));
    match tokens {
        Some(ts) if !d.has_errors() => words(&ts, can),
        _ => {
            (can.unsafe_code, can.extern_fns, can.c_code) = (true, true, true);
        }
    }
}

fn words(ts: &[Token], can: &mut Can) {
    for (i, t) in ts.iter().enumerate() {
        match &t.tok {
            Tok::Kw(Kw::Unsafe) => can.unsafe_code = true,
            Tok::Kw(Kw::Extern) => can.extern_fns = true,
            Tok::At => {
                let next = ts.get(i + 1).map(|t| &t.tok);
                can.c_code |= matches!(next, Some(Tok::Ident(n)) if n == "link");
            }
            Tok::Str(pieces) => {
                for p in pieces {
                    if let StrPiece::Interp { tokens, .. } = p {
                        words(tokens, can);
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn of(text: &str) -> [bool; 3] {
        let mut can = Can::default();
        let mut d = Diags::default();
        words(&lex(text, FileId(0), &mut d), &mut can);
        assert!(!d.has_errors(), "{text}");
        [can.unsafe_code, can.extern_fns, can.c_code]
    }

    #[test]
    fn all_files_count() {
        let d = std::env::temp_dir().join(format!("zex-scan-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(d.join("src")).unwrap();
        let all = |c: Can| (c.unsafe_code, c.extern_fns, c.c_code);
        let of = |name: &str, text: &str| {
            let f = d.join("src").join(name);
            fs::write(&f, text).unwrap();
            let can = scan(&d, &Manifest::default());
            fs::remove_file(&f).unwrap();
            all(can)
        };
        let text = "fc f() { unsafe { g() } }\n";
        assert_eq!(of("a.zex", text), (true, false, false));
        assert_eq!(of("a.ZEX", text), (true, false, false));
        assert_eq!(of("a.c", text), (false, false, false));
        // A file that's too long to check, or isn't text, can do everything.
        let long = "\n".repeat(1 << 20);
        assert_eq!(of("a.zex", &long), (false, false, false));
        assert_eq!(of("a.zex", &(long + "\n")), (true, true, true));
        assert_eq!(of("a.zex", "\""), (true, true, true));
        fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn words_count_and_texts_do_not() {
        assert_eq!(
            of("// unsafe\nfix a = \"unsafe extern @link\"\n"),
            [false; 3]
        );
        assert_eq!(of("fix unsafely = 1\n"), [false; 3]);
        assert_eq!(of("fc f() { unsafe { g() } }\n"), [true, false, false]);
        assert_eq!(of("fix a = \"x {unsafe { g() }}\"\n"), [true, false, false]);
        assert_eq!(of("extern \"C\" fc f()\n"), [false, true, false]);
        assert_eq!(of("@link(\"m\")\nextern \"C\" {}\n"), [false, true, true]);
    }
}
