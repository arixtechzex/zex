//! Things the compiler provides itself, so they aren't declared anywhere in Zex.
//! The signatures are for display. A test compares them with those of the checker.

use zex_check::program::Program;
use zex_check::types::{Ty, TyId};

use crate::show;

/// `print`, `math.sqrt` and so on, with their usage.
pub const FNS: &[(&str, &str)] = &[
    ("print", "fc print(value)"),
    ("eprint", "fc eprint(value)"),
    ("panic", "fc panic(msg: str): never"),
    ("assert", "fc assert(cond: bool, msg: str)"),
    ("assert_eq", "fc assert_eq(a, b)"),
    ("Cell", "fc Cell<T>(own value: T): Cell<T>"),
    ("math.pi", "const pi: f64"),
    ("math.e", "const e: f64"),
    ("math.sqrt", "fc sqrt(x: f64): f64"),
    ("math.pow", "fc pow(x: f64, y: f64): f64"),
    ("math.sin", "fc sin(x: f64): f64"),
    ("math.cos", "fc cos(x: f64): f64"),
    ("math.tan", "fc tan(x: f64): f64"),
    ("math.ln", "fc ln(x: f64): f64"),
    ("math.log10", "fc log10(x: f64): f64"),
    ("math.exp", "fc exp(x: f64): f64"),
    ("time.now_ms", "fc now_ms(): int"),
    ("time.sleep", "fc sleep(d: Duration)"),
    ("test.expect_fail", "fc expect_fail<T, E>(r: T ! E): E"),
    ("test.fail", "fc fail(msg: str): never"),
    ("mem.swap", "fc swap<T>(mut a: T, mut b: T)"),
    ("mem.replace", "fc replace<T>(mut dst: T, own value: T): T"),
    ("mem.take", "fc take<T>(mut dst: T?): T?"),
    ("mem.drop", "fc drop<T>(own value: T)"),
];

/// Methods of every type that can have them.
const ALL: &[&str] = &[
    "fc clone(): Self",
    "fc to_str(): str",
    "fc eq(other: Self): bool",
];

const INT: &[&str] = &[
    "fc to_i8(): i8",
    "fc to_i16(): i16",
    "fc to_i32(): i32",
    "fc to_i64(): i64",
    "fc to_u8(): u8",
    "fc to_u16(): u16",
    "fc to_u32(): u32",
    "fc to_u64(): u64",
    "fc to_int(): int",
    "fc to_isize(): isize",
    "fc to_usize(): usize",
    "fc to_f32(): f32",
    "fc to_f64(): f64",
    "fc to_char(): char?",
    "fc abs(): Self",
    "fc min(other: Self): Self",
    "fc max(other: Self): Self",
    "fc pow(n: int): Self",
    "fc wrapping_add(other: Self): Self",
    "fc wrapping_sub(other: Self): Self",
    "fc wrapping_mul(other: Self): Self",
    "fc saturating_add(other: Self): Self",
    "fc saturating_sub(other: Self): Self",
    "fc saturating_mul(other: Self): Self",
    "fc checked_add(other: Self): Self?",
    "fc checked_sub(other: Self): Self?",
    "fc checked_mul(other: Self): Self?",
];

const FLOAT: &[&str] = &[
    "fc to_int(): int",
    "fc to_f32(): f32",
    "fc to_f64(): f64",
    "fc abs(): Self",
    "fc sqrt(): Self",
    "fc floor(): Self",
    "fc ceil(): Self",
    "fc round(): Self",
    "fc min(other: Self): Self",
    "fc max(other: Self): Self",
    "fc is_nan(): bool",
];

const SEQ: &[&str] = &[
    "fc map<U>(f: fc(T): U): Seq<U>",
    "fc filter(f: fc(T): bool): Seq<T>",
    "fc take_while(f: fc(T): bool): Seq<T>",
    "fc skip_while(f: fc(T): bool): Seq<T>",
    "fc take(n: int): Seq<T>",
    "fc skip(n: int): Seq<T>",
    "fc enumerate(): Seq<(int, T)>",
    "fc flat_map<U>(f: fc(T): [U]): Seq<U>",
    "fc chunks(n: int): Seq<[T]>",
    "fc to_list(): [T]",
    "fc to_set(): Set<T>",
    "fc to_map(): {K: V}",
    "fc fold<A>(own init: A, f: fc(A, T): A): A",
    "fc count(): int",
    "fc sum(): T",
    "fc min(): T?",
    "fc max(): T?",
    "fc first(): T?",
    "fc last(): T?",
    "fc find(f: fc(T): bool): T?",
    "fc any(f: fc(T): bool): bool",
    "fc all(f: fc(T): bool): bool",
    "fc join(sep: str): str",
    "fc each(f: fc(T))",
];

/// The methods the compiler provides for a type.
pub fn methods(t: &Ty) -> Vec<&'static str> {
    let own: &[&str] = match t {
        Ty::Int(_) => INT,
        Ty::F32 | Ty::F64 => FLOAT,
        Ty::Str => &[
            "fc chars(): Seq<char>",
            "fc cursor(): StrCursor",
            "fc ptr(): *u8",
        ],
        Ty::Bytes => &["fc view(): Slice<u8>", "fc ptr(): *u8"],
        Ty::Duration => &[
            "fc to_ns(): int",
            "fc to_us(): int",
            "fc to_ms(): int",
            "fc to_s(): int",
        ],
        Ty::Size => &["fc to_bytes(): int", "fc to_kb(): int", "fc to_mb(): int"],
        Ty::Range(_) => &[
            "fc contains(v: T): bool",
            "fc is_empty(): bool",
            "fc len(): int",
            "fc rev(): Seq<T>",
            "fc step(n: int): Seq<T>",
        ],
        Ty::List(_) => &[
            "fc view(): Slice<T>",
            "fc cursor(): Cursor<T>",
            "fc enumerate(): Seq<(int, T)>",
            "fc ptr(): *T",
        ],
        Ty::Array(..) => &[
            "fc len(): int",
            "fc contains(v: T): bool",
            "fc view(): Slice<T>",
            "fc ptr(): *T",
        ],
        Ty::Map(..) => &["fc keys(): Seq<K>", "fc values(): Seq<V>"],
        Ty::Seq(..) => SEQ,
        Ty::Shared(_) => &["fc weak(): weak T"],
        Ty::Weak(_) => &["fc get(): shared T?"],
        Ty::Cell(_) => &[
            "fc get(): T",
            "fc set(own value: T)",
            "fc read(): Lend<T>",
            "fc edit(): Lend<mut T>",
        ],
        _ => &[],
    };
    let all: &[&str] = match t {
        Ty::Error | Ty::Void | Ty::Never | Ty::Seq(..) | Ty::Raw(_) | Ty::CFn(..) | Ty::Fn(..) => {
            &[]
        }
        // They implement `Eq` and `Display` if they have such methods.
        Ty::Iface(..) | Ty::Param(_) | Ty::SelfTy => &ALL[..1],
        _ => ALL,
    };
    own.iter().chain(all).copied().collect()
}

/// What comes after `fc ` or `const ` and before the parameters or type.
pub fn name_of(sig: &str) -> &str {
    let s = sig.split_once(' ').map_or(sig, |x| x.1);
    s.split(['(', '<', ':']).next().unwrap_or(s)
}

/// The signature for a type, with the actual types filled in.
pub fn for_type(p: &Program, t: TyId, sig: &str) -> String {
    let show = |t: &TyId| show::ty(p, *t);
    let mut words = vec![("Self", show(&t))];
    match p.types.get(t) {
        Ty::Map(k, v) => words.extend([("K", show(k)), ("V", show(v))]),
        Ty::List(a)
        | Ty::Array(a, _)
        | Ty::Set(a)
        | Ty::Seq(a, _)
        | Ty::Range(a)
        | Ty::Shared(a)
        | Ty::Weak(a)
        | Ty::Cell(a) => words.push(("T", show(a))),
        _ => {}
    }
    let words: Vec<(&str, &str)> = words.iter().map(|w| (w.0, &*w.1)).collect();
    with(sig, &words)
}

/// `sig` with some words replaced.
fn with(sig: &str, words: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for w in sig.split_inclusive(|c: char| !c.is_alphanumeric()) {
        let end = w.trim_end_matches(|c: char| !c.is_alphanumeric());
        let new = words.iter().find(|x| x.0 == end).map_or(end, |x| x.1);
        out += new;
        out += w.strip_prefix(end).unwrap_or_default();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    use zex_check::call::BSig;
    use zex_check::checker::{Checker, BUILTIN_FNS, STD_ITEMS};
    use zex_check::types::{self, IntK};
    use zex_check::{Files, Mode, Sources};
    use zex_syntax::{ast, build::BuildCfg};

    struct One;

    impl Files for One {
        fn read(&self, _: &Path) -> std::io::Result<String> {
            Ok("import std.io\nimport std.env\nfc main() {}\n".into())
        }
        fn exists(&self, _: &Path) -> bool {
            true
        }
    }

    fn written(c: &Checker, name: &str, s: &BSig) -> String {
        let ty = |t: TyId| zex_check::program::ty_name(&c.types, &c.defs, t);
        let gens = s
            .generics
            .iter()
            .map(|g| ty(c.types.clone().intern(Ty::Param(*g))));
        let gens: Vec<String> = gens.collect();
        let params = s.params.iter().map(|p| {
            let mode = match p.mode {
                ast::Mode::Mut => "mut ",
                ast::Mode::Own => "own ",
                _ => "",
            };
            format!("{mode}{}: {}", p.name, ty(p.ty))
        });
        let params: Vec<String> = params.collect();
        let gens = match &*gens {
            [] => String::new(),
            g => format!("<{}>", g.join(", ")),
        };
        let ret = match s.ret {
            types::VOID => String::new(),
            r => format!(": {}", ty(r)),
        };
        format!("fc {name}{gens}({}){ret}", params.join(", "))
    }

    #[test]
    fn signatures_are_those_of_the_checker() {
        let from = Sources {
            files: &One,
            ..Sources::default()
        };
        let path = Path::new("/x/main.zex");
        let (l, d) =
            zex_check::load_program(path, None, from, Mode::Check, BuildCfg::default()).unwrap();
        assert!(!d.has_errors());
        let mut c = Checker::new(&l.modules, &l.imports, &l.sm, l.roots.clone(), Vec::new());
        c.collect_defs();
        c.collect_imports();
        c.collect_ifaces();
        c.collect_types();
        c.run_deferred();
        c.collect_sigs();

        let (t, k, v) = (types::DURATION, types::CHAR, types::BOOL);
        let pair = c.types.tuple(vec![k, v]);
        let len = c.types.intern(Ty::Val(types::CV::Int(3)));
        let mut all = vec![types::STR, types::BYTES, t, types::SIZE, k, v];
        all.extend([types::F32, types::F64, pair]);
        all.extend([IntK::U8, IntK::Int, IntK::I64].map(|k| c.types.int(k)));
        all.extend(
            [
                Ty::List(t),
                Ty::Array(t, len),
                Ty::Map(k, v),
                Ty::Set(t),
                Ty::Seq(t, ast::Mode::Read),
                Ty::Range(t),
                Ty::Opt(t),
                Ty::Shared(t),
                Ty::Weak(t),
                Ty::Cell(t),
            ]
            .map(|t| c.types.intern(t)),
        );
        for a in all {
            let ty = c.types.get(a).clone();
            let name = zex_check::program::ty_name(&c.types, &c.defs, a);
            for m in methods(&ty) {
                let f = name_of(m);
                let lib = c.types.decl_of(a).and_then(|(d, _)| c.type_info.get(&d));
                if lib.is_some_and(|i| i.methods.contains_key(f)) {
                    continue;
                }
                let Some(s) = c.builtin_method(a, f) else {
                    // Not every type has these.
                    assert!(ALL.contains(&m), "{name} has no {m}");
                    continue;
                };
                let got = written(&c, f, &s);
                // A sequence of pairs has a different type than this one.
                if f == "to_map" {
                    continue;
                }
                let words = [
                    ("Self", &*name),
                    ("T", "Duration"),
                    ("K", "char"),
                    ("V", "bool"),
                ];
                assert_eq!(with(m, &words), got, "of {name}");
            }
        }
        for f in BUILTIN_FNS.iter().chain(STD_ITEMS) {
            let mine = FNS.iter().find(|x| x.0 == *f);
            let sig = match f.contains(['.']) {
                true => c.std_fn_sig(f),
                false => None,
            };
            match (mine, sig) {
                (Some(m), Some(s)) => {
                    assert_eq!(m.1, written(&c, name_of(m.1), &s));
                }
                (Some(_), None) => {}
                (None, _) => {
                    let (m, x) = f.split_once('.').unwrap();
                    let lib = format!("std.{m}");
                    let m = l.modules.iter().position(|i| i.name == lib);
                    let has = |d: &zex_check::program::Def| Some(d.module) == m && d.name == x;
                    assert!(c.defs.iter().any(has), "{f} is nowhere");
                }
            }
        }
    }
}
