//! What the pairs in `tests/bindgen` cannot show.

use super::*;
use crate::types::{Num, TagId, Ty, Q};

const SEEDS: &[&str] = &[
    include_str!("../../../tests/bindgen/attributes.h"),
    include_str!("../../../tests/bindgen/digraphs.h"),
    include_str!("../../../tests/bindgen/enums.h"),
    include_str!("../../../tests/bindgen/files.h"),
    include_str!("../../../tests/bindgen/lost.h"),
    include_str!("../../../tests/bindgen/lost_records.h"),
    include_str!("../../../tests/bindgen/macros.h"),
    include_str!("../../../tests/bindgen/names.h"),
    include_str!("../../../tests/bindgen/numbers.h"),
    include_str!("../../../tests/bindgen/pointers.h"),
    include_str!("../../../tests/bindgen/records.h"),
    include_str!("../../../tests/bindgen/typedefs.h"),
];

fn options() -> Options {
    let cc = std::env::var("CC").unwrap_or_default();
    let mut words = cc.split_whitespace().map(String::from);
    Options {
        cc: words.next().unwrap_or("cc".into()),
        cflags: words.collect(),
        verify: true,
        ..Options::default()
    }
}

/// `header` as the preprocessor gives one that uses no macros.
fn expanded(header: &str) -> Vec<u8> {
    let first = "# 1 \"<stdin>\"\nstruct zex_prefix { int zex; int _ ; };\n";
    format!("{first}# 1 \"x.h\" 1\n{header}\n").into_bytes()
}

/// What is made of it, once `change` has changed what was understood.
fn changed(text: &[u8], change: &dyn Fn(&mut parse::Unit)) -> Result<write::Made, String> {
    let mut r = lex::Reader::new(text);
    let mut u = parse::read(&mut r).map_err(|l| l.0)?;
    let wanted = HashSet::from([r.main.unwrap_or(0)]);
    let list = macros::candidates(&r, &wanted, &|_| true);
    // Macros in macros would need the preprocessor.
    let texts: Vec<_> = list
        .iter()
        .filter(|c| c.why.is_none())
        .map(|c| r.macros.get(c.name.as_bytes()).map(|m| m.text.to_vec()))
        .collect();
    let values = macros::values(&mut u, &list, &texts);
    change(&mut u);
    write::write(&u, &values, &wanted, &options())
}

fn made(text: &[u8]) -> Result<write::Made, String> {
    changed(text, &|_| {})
}

/// What the C compiler says to `check`, and the functions of `fns` that the
/// library has by another name.
fn looked_at(text: &[u8], check: &str, fns: &[&str]) -> Result<Vec<String>, Problem> {
    let mut r = lex::Reader::new(text);
    let Ok(unit) = parse::read(&mut r) else {
        panic!("a limit")
    };
    let o = options();
    let made = write::Made {
        check: check.into(),
        fns: fns.iter().map(|n| n.to_string()).collect(),
        ..write::Made::default()
    };
    let Ok(x) = cc::expand(&o, "/dev/null") else {
        panic!("no C compiler")
    };
    // `_` on some systems, and the text says that it is nothing.
    let mut y = lex::Reader::new(&x.text);
    let prefix = parse::read(&mut y).map(|u| u.prefix).ok().unwrap();
    assert_eq!(unit.prefix, "_");
    verify(&o, &x, &without_macros(&r, text), prefix, &made)
}

fn message(p: Problem) -> String {
    format!("{}: {}", p.code, p.message)
}

const ALL: &str = "typedef unsigned char byte;
struct s;
int f(long a, const byte *b, struct s *c, int (*d)(char));
void g(int a, ...);
struct r { char a; int b; long c[3]; struct s *d; };
typedef struct r r_again;
enum e { LOW = -2, HIGH = 7 };
#define SEVEN 7
#define BIG 0x80000000
#define HALF 0.5
#define TEXT \"abc\"
";

/// What the C compiler is given to compare fails when one type, size or value
/// is not what the header has.
#[test]
fn a_wrong_type_is_seen() {
    let text = expanded(ALL);
    let check = made(&text).unwrap().check;
    if let Err(p) = looked_at(&text, &check, &["f", "g"]) {
        panic!("{}", message(p));
    }
    for (right, wrong) in [
        ("int f(", "unsigned int f("),
        ("int f(", "long f("),
        ("long ,", "long long ,"),
        ("long ,", "int ,"),
        ("const unsigned char *", "unsigned char *"),
        ("const unsigned char *", "const char *"),
        ("struct s *", "void *"),
        ("(char )", "(signed char )"),
        ("(char )", "(char , char )"),
        (", ...)", ")"),
        ("sizeof(long) == 8", "sizeof(long) == 4"),
        ("sizeof(&f)", "sizeof(&not_there)"),
        ("sizeof(struct r) == 40", "sizeof(struct r) == 36"),
        ("_Alignof(struct r) == 8", "_Alignof(struct r) == 4"),
        ("(struct r, b) == 4", "(struct r, b) == 1"),
        (
            "(struct r *)0)->b), int )",
            "(struct r *)0)->b), unsigned int )",
        ),
        ("long [3]", "long [2]"),
        ("(r_again, struct r )", "(r_again, struct s )"),
        ("LOW == ((int)-2LL)", "LOW == ((int)-1LL)"),
        ("HIGH == ((int)7LL)", "HIGH == ((int)8LL)"),
        ("(7) == ((int)7LL)", "(7) == ((int)6LL)"),
        ("unsigned int: 1", "int: 1"),
        ("(0.5) == (0.5)", "(0.5) == (0.25)"),
        ("double: 1", "float: 1"),
        ("sizeof(\"abc\") == 4", "sizeof(\"abc\") == 5"),
    ] {
        assert!(check.contains(right), "no `{right}` in {check}");
        let bad = check.replacen(right, wrong, 1);
        match looked_at(&text, &bad, &[]) {
            Ok(_) => panic!("`{wrong}` for `{right}` is not seen"),
            Err(p) => assert_eq!(p.code, "E1203", "{}", p.message),
        }
    }
}

/// The field `name`, for `change`.
fn field(u: &mut parse::Unit, name: &str, change: impl Fn(&mut Q)) {
    for t in &mut u.tags {
        if let parse::Body::Fields(fs, ..) = &mut t.body {
            for f in fs.iter_mut().filter(|f| f.name == name) {
                change(&mut f.ty);
            }
        }
    }
}

/// When the reader has understood something wrong, the Zex source is wrong,
/// and the C compiler says so.
#[test]
fn a_wrong_result_is_not_given_out() {
    type Change = dyn Fn(&mut parse::Unit);
    let text = expanded(ALL);
    let right = made(&text).unwrap().text;
    let wrong: &[(&str, &Change)] = &[
        ("d: extern fc(c_char): c_int): c_long", &|u| {
            u.funcs[0].ret.ty = u.types.add(Ty::Num(Num::Long));
        }),
        ("pub fc f(a: c_int, ", &|u| {
            u.funcs[0].params[0].ty.ty = u.types.add(Ty::Num(Num::Int));
        }),
        ("pub fc g(a: c_int)", &|u| u.funcs[1].variadic = false),
        ("pub b: c_uint", &|u| {
            let t = u.types.add(Ty::Num(Num::UInt));
            field(u, "b", |q| q.ty = t);
        }),
        ("pub b: c_longlong", &|u| {
            let t = u.types.add(Ty::Num(Num::LongLong));
            field(u, "b", |q| q.ty = t);
        }),
        ("pub c: [c_int; 3]", &|u| {
            let ty = u.types.add(Ty::Num(Num::Int));
            let t = u.types.add(Ty::Array(Q { ty, quals: 0 }, Some(3)));
            field(u, "c", |q| q.ty = t);
        }),
        ("pub a: c_char\n    pub c:", &|u| {
            for t in &mut u.tags {
                if let parse::Body::Fields(fs, size, _) = &mut t.body {
                    fs.retain(|f| f.name != "b");
                    // As it would be without the field.
                    *size -= 8;
                    fs.iter_mut().skip(1).for_each(|f| f.at -= 8);
                }
            }
        }),
        ("pub const HIGH: e = 8", &|u| {
            for t in &mut u.tags {
                if let parse::Body::Enum(vs, _) = &mut t.body {
                    vs[1].1 += 1;
                }
            }
        }),
        ("pub type r_again = e", &|u| {
            let e = u.tags.iter().position(|t| t.name == Some("e")).unwrap();
            let e = u.types.add(Ty::Tag(TagId(e as u32)));
            for t in u.typedef_list.iter_mut().filter(|t| t.name == "r_again") {
                t.ty.ty = e;
            }
        }),
    ];
    for (line, change) in wrong {
        let bad = changed(&text, change).unwrap();
        assert!(bad.text.contains(line), "no `{line}` in {}", bad.text);
        assert!(!right.contains(line), "`{line}` is right");
        match looked_at(&text, &bad.check, &[]) {
            Ok(_) => panic!("`{line}` is not seen"),
            Err(p) => assert_eq!(p.code, "E1203", "{}", p.message),
        }
    }
}

/// The assembly has the names that the linker sees, however they came about.
#[test]
fn names_for_the_linker() {
    let of = |header: &str, fns: &[&str]| match looked_at(&expanded(header), "", fns) {
        Ok(others) => others,
        Err(p) => panic!("{}", message(p)),
    };
    let fns = ["f", "g", "h"];
    let plain = "int f(int);\nvoid g(void);\ndouble h(void) __attribute__((noreturn));\n";
    assert_eq!(of(plain, &fns), [""; 0]);
    assert_eq!(of(plain, &[]), [""; 0]);
    assert_eq!(
        of("int f(int);\nint g() __asm__(\"x\");\nint h();\n", &fns),
        ["g"]
    );
    // What the header has as `asm` is copied and not read, and it cannot know
    // the name of the table.
    let own = "__asm__(\".include \\\"/etc/passwd\\\"\\n\\t.error \\\"read\\\"\");\n\
        __asm__(\"_zex:\\n\\t.quad _f\\nzex:\\n\\t.quad f\\n\");\n";
    assert_eq!(of(&format!("{own}{plain}{own}"), &fns), [""; 0]);
    // What clang and gcc write for other systems.
    for (asm, names) in [
        (
            "\t.globl _t\n_t:\n\t.quad\t_f\n\t.quad\t_g\n\t.quad\t_h\n",
            "_f _g",
        ),
        ("t:\n\t.quad\tf\n\t.quad\tg\n\t.size t, 16\n", "f g"),
        ("t:\r\n\t.xword\tf\n\t.xword\tg\n", "f g"),
        ("\t.align\t3\nt:\n\t.8byte f\n\t.dword g\n", "f g"),
        (
            "x:\n\t.quad\ta\nt:\n\t.quad\tf\n\t.size t, 16\n\t.quad\tg\n",
            "f",
        ),
        ("tt:\n\t.quad\tf\n\t.quad\tt:\n", ""),
        ("t:\n\t.quad\n.quad g\n", ""),
        ("t:", ""),
        ("", ""),
    ] {
        let label = if asm.contains("_t:") { "_t" } else { "t" };
        let got = cc::symbols(asm.as_bytes(), label, 2).join(&b' ');
        assert_eq!(text_of(&got), names, "{asm}");
    }
}

fn text_of(b: &[u8]) -> &str {
    std::str::from_utf8(b).unwrap()
}

/// The C compiler has a limit for its memory where that can be had, and one
/// that is not there is no header that is wrong.
#[test]
fn how_the_compiler_is_started() {
    let o = |cc: &str, flags: &[&str]| Options {
        cc: cc.into(),
        cflags: flags.iter().map(|s| s.to_string()).collect(),
        ..Options::default()
    };
    let Ok((true, out, _)) = cc::run(
        &o("sh", &["-c", "ulimit -v; echo \"$@\"", "sh"]),
        &["a  b", "$x"],
        Vec::new(),
    ) else {
        panic!("no `sh`")
    };
    let out = text_of(&out);
    assert!(out.ends_with("\na  b $x\n"), "{out}");
    if cfg!(target_os = "linux") {
        assert_eq!(out.lines().next(), Some("4194304"));
    }
    for cc in ["zex-no-such-compiler", "/no/such", "/"] {
        let Err(Failed::Other(p)) = cc::run(&o(cc, &[]), &[], Vec::new()) else {
            panic!("`{cc}` was started")
        };
        assert!(
            p.message.contains(&format!("cannot start `{cc}`")),
            "{}",
            p.message
        );
    }
}

/// How a compiler is ended, and who else is not.
#[cfg(unix)]
mod ends {
    use crate::cc::{Running, WAIT_AND_END};
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    fn alive(pid: &str) -> bool {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "kill -0 \"$1\" 2>/dev/null", "sh", pid]);
        c.status().unwrap().success()
    }

    /// A shell that starts another program, as `cc` does, and the number of that.
    fn two() -> (Running, String) {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", "sleep 600 & echo $!; wait"])
            .stdout(Stdio::piped());
        let mut r = Running::start(c).unwrap();
        let mut l = String::new();
        let mut out = BufReader::new(r.cc.stdout.take().unwrap());
        out.read_line(&mut l).unwrap();
        (r, l.trim().to_string())
    }

    #[test]
    fn only_what_the_compiler_started_is_ended() {
        // One in our group, and one in a group of its own.
        let mut ours = Command::new("sleep").arg("600").spawn().unwrap();
        let (mut other, others) = two();
        let (cc, below) = two();
        assert!(alive(&below) && alive(&others));
        drop(cc);
        let end = Instant::now() + Duration::from_secs(20);
        while alive(&below) {
            assert!(Instant::now() < end);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(ours.try_wait().unwrap().is_none());
        assert!(other.look().unwrap().is_none() && alive(&others));
        drop(other);
        ours.kill().unwrap();
        ours.wait().unwrap();
    }

    /// In a group that is not its own the shell ends nobody, not itself either.
    #[test]
    fn a_group_of_someone_else_is_not_ended() {
        let mut sh = Command::new("/bin/sh");
        sh.args(["-c", &format!("{WAIT_AND_END}; echo here")])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        assert_eq!(sh.output().unwrap().stdout, b"here\n");
    }
}

/// Numbers that are the same each time (xorshift).
struct Random(u64);

impl Random {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n.max(1) as u64) as usize
    }
}

/// Pieces of `s`: words, numbers, texts, single characters.
fn pieces(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = s;
    while let Some(c) = rest.chars().next() {
        let word = |c: char| c.is_alphanumeric() || c == '_';
        let n = match word(c) {
            true => rest.find(|c| !word(c)).unwrap_or(rest.len()),
            false => c.len_utf8(),
        };
        out.push(&rest[..n]);
        rest = &rest[n..];
    }
    out
}

/// Headers with pieces left out, doubled, moved and put in from others: there
/// is no panic, and Zex takes whatever is made of them. The formatter and with
/// it the parser see one result of 11, the checker, which takes 26 ms, one of
/// 199; with `ZEX_FUZZ=1` each.
#[test]
fn broken_headers() {
    const MORE: &[&str] = &[
        "(",
        ")",
        "{",
        "}",
        "[",
        "]",
        ";",
        ",",
        "*",
        "^",
        "=",
        "...",
        "\"",
        "'",
        "\\",
        "\n",
        "#",
        "\n# 1 \"x.h\" 1\n",
        "\n# 7 \"y.h\"\n",
        "\n#pragma pack(1)\n",
        "\n#define X 1\n",
        "sizeof",
        "- 1",
        "0x7fffffff",
        "<<",
        "/ 0",
        "?",
        "[3]",
        ": 3",
        "_Alignas(8)",
        ": unsigned char {",
        "__int128",
        "struct",
        "enum",
        "union",
        "typedef",
        "static",
        "const",
        "restrict",
        "long",
        "unsigned",
        "void",
        "__attribute__",
        "((noreturn))",
        "[[",
        "]]",
        "asm",
        "0x1p-3",
        "\u{202e}",
        "\0",
        "<%",
        "%>",
        "::",
        ":",
    ];
    let seeds: Vec<Vec<&str>> = SEEDS.iter().map(|s| pieces(s)).collect();
    let all = std::env::var_os("ZEX_FUZZ").is_some();
    let (count, laid, checked) = if all {
        (20_000, 1, 1)
    } else {
        (20_000, 11, 199)
    };
    // Whether it was refused, and the declarations.
    let one = |i: usize| {
        let mut rnd = Random(0x9e37_79b9_7f4a_7c15 ^ (i as u64 + 1) << 17);
        let mut ps = seeds[i % seeds.len()].clone();
        for _ in 0..1 + rnd.below(8) {
            let at = rnd.below(ps.len());
            match rnd.below(5) {
                0 => drop(ps.remove(at)),
                1 => ps.insert(at, ps[rnd.below(ps.len())]),
                2 => {
                    let b = rnd.below(ps.len());
                    ps.swap(at, b);
                }
                3 => ps.insert(at, MORE[rnd.below(MORE.len())]),
                _ => {
                    let from = &seeds[rnd.below(seeds.len())];
                    let a = rnd.below(from.len());
                    let b = (a + 1 + rnd.below(30)).min(from.len());
                    ps.splice(at..at, from[a..b].iter().copied());
                }
            }
        }
        let header = ps.concat();
        let Ok(m) = made(&expanded(&header)) else {
            return (1, 0);
        };
        let fail = |p| -> String { panic!("variant {i}: {}\n{header}", message(p)) };
        if i.is_multiple_of(laid) || i.is_multiple_of(checked) {
            let text = laid_out(m.text).unwrap_or_else(fail);
            if i.is_multiple_of(checked) && m.done != [0; 3] {
                if let Err(p) = zex_takes(&text) {
                    fail(p);
                }
            }
        }
        (0, m.done.iter().sum())
    };
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get());
    let (mut refused, mut found) = (0, 0);
    std::thread::scope(|s| {
        let part = |k| move || (k..count).step_by(threads).map(one).collect::<Vec<_>>();
        let running: Vec<_> = (0..threads).map(|k| s.spawn(part(k))).collect();
        for (r, n) in running.into_iter().flat_map(|t| t.join().unwrap()) {
            refused += r;
            found += n;
        }
    });
    println!("{count} headers, {refused} refused, {found} declarations");
    assert!(found > count, "too few are understood: {found}");
}

/// The same through the C compiler, which refuses most of them: what it takes
/// is confirmed by it, and nothing else comes out than an error with a code.
#[test]
fn broken_headers_through_the_compiler() {
    let dir = std::env::temp_dir().join(format!("zex_bindgen_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let all = std::env::var_os("ZEX_FUZZ").is_some();
    let count = if all { 2000 } else { 60 };
    let mut rnd = Random(0x2545_f491_4f6c_dd1d);
    let mut codes = std::collections::BTreeMap::new();
    let o = Options {
        header: dir.join("x.h"),
        ..options()
    };
    for i in 0..count {
        // Whole lines of two headers, and in some a piece is moved.
        let mut lines: Vec<&str> = Vec::new();
        for _ in 0..2 {
            let from: Vec<&str> = SEEDS[rnd.below(SEEDS.len())].lines().collect();
            let a = rnd.below(from.len());
            lines.extend(&from[a..(a + 1 + rnd.below(12)).min(from.len())]);
        }
        let mut header = lines.join("\n") + "\n";
        if i % 4 == 0 {
            let mut ps = pieces(&header);
            let (a, b) = (rnd.below(ps.len()), rnd.below(ps.len()));
            ps.swap(a, b);
            header = ps.concat();
        }
        std::fs::write(&o.header, &header).unwrap();
        let code = match run(&o) {
            Ok(_) => "taken",
            // That one is for mistakes of ours.
            Err(p) if p.code == "E1203" => panic!("variant {i}: {}\n{header}", message(p)),
            Err(p) => p.code,
        };
        *codes.entry(code).or_insert(0) += 1;
    }
    std::fs::remove_dir_all(&dir).unwrap();
    println!("{codes:?}");
    assert!(codes["taken"] * 10 > count, "{codes:?}");
}

fn value(text: &str) -> Result<eval::Val, String> {
    let toks = macros::tokens(text.as_bytes());
    let mut r = lex::Reader::new(b"");
    let mut u = parse::read(&mut r).ok().unwrap();
    let mut p = parse::Parser::new(&mut u, &toks);
    let v = p.value()?;
    match p.peek() {
        None => Ok(v),
        Some(_) => Err("more".into()),
    }
}

/// Integers by the rules of C: the C compiler confirms each, and what is not
/// certain is refused.
#[test]
fn integers() {
    let mut check = String::new();
    for g in [
        "1 + 2 * 3",
        "(1 + 2) * 3",
        "10 - 4 - 3",
        "-7 / 2",
        "-7 % 3",
        "~0",
        "!5",
        "!0",
        "+5",
        "1 << 4 | 1",
        "6 & 3 ^ 1",
        "1 ? 2 : 3",
        "1 ? 0 ? 4 : 5 : 6",
        "1 || 0 && 0",
        "-1 < 0u",
        "1u - 2",
        "0xffffffff + 1",
        "0x7fffffffffffffff",
        "0xffffffffffffffff",
        "2147483648",
        "017",
        "1uLL",
        "'a' + 1",
        "'\\n'",
        "(unsigned char)-1",
        "(short)7 == 7L",
        "sizeof(int) * 2",
        "sizeof(char [3][4])",
        "(long)1 << 40",
        "3 > 2 > 1",
        "1 != 2",
        "1 ? 1 : 2u",
    ] {
        let v = value(g).unwrap_or_else(|why| panic!("{g}: {why}"));
        let (c, n) = (v.n.info().0, write::c_int(v.v, v.n));
        check += &format!(
            "_Static_assert(({g}) == {n} && _Generic(({g}), {c}: 1, default: 0), \"{c}\");\n"
        );
    }
    if let Err(Failed::Refused(said)) = cc::check(&options(), cc::Make::Other, check.into_bytes()) {
        panic!("{}", said.lines);
    }
    for bad in [
        "1 / 0",
        "1 % 0",
        "2147483647 + 1",
        "-2147483647 - 2",
        "1 << 32",
        "1 << -1",
        "-1 >> 1",
        "1.5",
        "x",
        "1 +",
        "(1",
        "f(1)",
        "'ab'",
        "99999999999999999999",
        "1 = 2",
        "1, 2",
        "&1",
        "\"a\"",
        "sizeof(void)",
        "sizeof(long double)",
        "",
    ] {
        assert!(value(bad).is_err(), "{bad} is {:?}", value(bad));
    }
    // Neither the stack nor the time of one who reads it.
    let deep = [
        "(".repeat(999),
        "-".repeat(999),
        "1 ? ".repeat(499),
        "sizeof(".repeat(499),
        "(int)".repeat(333),
    ];
    for d in deep {
        assert!(value(&d).is_err());
    }
}

/// `#embed`, however it is written. In a comment it counts too: nobody needs
/// one there.
#[test]
fn embeds() {
    for s in [
        "#embed \"x\"",
        "  #  embed <x>",
        "%: embed \"x\"",
        "??=embed <x>",
        "#\\\nembed \"x\"",
        "#\\ \nembed <x>",
        "#em\\\r\nbed \"x\"",
        "#em??/\nbed <x>",
        "#/* a */embed \"x\"",
        "# /* a\n*/ /**/ embed \"x\"",
        "\r#embed \"x\"",
        "int a;\n#embed/**/\"x\"",
        "#\x0cembed <x>",
        "#em\\\x0b\nbed <x>",
        "#em\\\n\rbed <x>",
        "#em\\\r\rbed <x>",
        "#em\\\n\\\nbed <x>",
        "#\0embed <x>",
        "#\0/* */ \x0bembed <x>",
        "#\u{a0}embed <x>",
    ] {
        assert!(files::embeds(s.as_bytes()), "{s:?}");
    }
    for s in [
        "",
        "#",
        "#/*",
        "#/* embed",
        "embed",
        "int embed;",
        "#define embed",
        "#include \"embed\"",
        "# 1 embed",
        "#if __has_embed(\"x\")",
    ] {
        assert!(!files::embeds(s.as_bytes()), "{s:?}");
    }
    // In linear time.
    assert!(!files::embeds("#/*".repeat(1 << 20).as_bytes()));
    assert!(!files::embeds(&b"#".repeat(1 << 21)));
}

#[test]
fn patterns_of_files() {
    for (p, f, is) in [
        ("_string.h", "/usr/include/_string.h", true),
        ("string.h", "/usr/include/_string.h", false),
        ("sys/*.h", "/usr/include/sys/types.h", true),
        ("*/sys/*", "/usr/include/sys/types.h", true),
        ("sys", "/usr/include/sys/types.h", false),
        ("a?c.h", "abc.h", true),
        ("a?c.h", "ac.h", false),
        ("*", "", true),
        ("", "", true),
        ("", "a", false),
        ("*a*b*c", "xaxbxc", true),
        ("*a*b*c", "xaxbx", false),
    ] {
        assert_eq!(files::matches(p, f), is, "{p} {f}");
    }
    let (p, f) = ("*a".repeat(500) + "b", "a".repeat(5000));
    assert!(!files::matches(&p, &f));
}

#[test]
fn text_for_comments() {
    assert_eq!(shown("a\nb\u{202e}\u{7f}é", 9), "a\\u{a}b\\u{202e}\\u{7f}é");
    assert_eq!(shown("abcdef", 3), "abc...");
}

/// gcc writes letters in names with their numbers.
#[test]
fn letters_in_names() {
    for (given, read) in [
        ("int vi\\U00001ec7t(int a);", "int việt(int a);"),
        ("int vi\\u1ec7t_\\u00E9;", "int việt_é;"),
        // In a text they are no name, and `\\` is a character there.
        (
            "\"\\u1ec7 \\\" \\u1ec7\" \\u1ec7 '\\u00e9' \\u00e9",
            "\"\\u1ec7 \\\" \\u1ec7\" ệ '\\u00e9' é",
        ),
        ("\"\\\\\" \\u1ec7", "\"\\\\\" ệ"),
        ("it's\n\\u1ec7", "it's\nệ"),
        // Not letters, or none at all.
        (
            "\\u0041 \\U0000000a \\ud800 \\U00110000 \\u1ec \\U1ec7",
            "\\u0041 \\U0000000a \\ud800 \\U00110000 \\u1ec \\U1ec7",
        ),
        ("\\u", "\\u"),
        ("a\\", "a\\"),
        ("\\u1ec7 \"\\", "ệ \"\\"),
    ] {
        let got = lex::letters(given.as_bytes().to_vec());
        assert_eq!(String::from_utf8(got).unwrap(), read);
    }
    let header = "int vi\\U00001ec7t(int a);\nint f(int vi\\U00001ec7t);\n";
    let gcc = made(&lex::letters(expanded(header))).unwrap();
    let clang = made(&expanded(&header.replace("\\U00001ec7", "ệ"))).unwrap();
    assert_eq!(gcc.text, clang.text);
    assert!(
        gcc.text.contains("// not translated: việt: "),
        "{}",
        gcc.text
    );
}

/// `enum E : type`, which not every C compiler knows.
#[test]
fn enums_that_say_their_type() {
    let text = expanded(
        "enum small : unsigned char { A, B = 200 };\ntypedef enum : long { C = -1 } big;\n\
         enum : unsigned { D = 7 };\nenum small f(enum small a, big b) { return a; }\n\
         enum small g(enum small a, big b);\nstruct s { enum small a[3]; big b; };\n\
         enum small : unsigned char;\nint h(void);\n",
    );
    let got = made(&text).unwrap().text;
    for line in [
        "pub type small = c_uchar\npub const A: small = 0\npub const B: small = 200\n",
        "pub type big = c_long\npub const C: big = -1\n",
        "pub const D: c_uint = 7\n",
        "    pub a: [small; 3]\n    pub b: big\n",
        "pub fc g(a: small, b: big): small\n",
        "pub fc h(): c_int\n",
    ] {
        assert!(got.contains(line), "no `{line}` in {got}");
    }
}

/// What the preprocessor opened is seen whatever is around it, and its own
/// names are no files.
#[test]
fn files_that_were_entered() {
    let text =
        b"# 1 \"<built-in>\" 1\n# 1 \"a.h\" 1 3\nint a;\n# 2 \"b.h\" 2\nR\"x(\n# 1 \"c.h\" 1\n\
        # 7 \"\\303\\251.h\" 3 1\n#define x \"\n # 1 \"d.h\" 1\n# 1 \"e.h\" 1";
    let names: Vec<_> = ["a.h", "c.h", "e.h", "é.h"].map(PathBuf::from).into();
    assert_eq!(lex::entered(text), names);
}

#[test]
fn names_in_line_markers() {
    let (name, flags) = lex::unquote(b"\"a \\\"b\\\\ \\303\\251.h\" 1 3");
    assert_eq!(name, "a \"b\\ é.h".as_bytes());
    assert_eq!(flags, b" 1 3");
}
