//! The order of declarations has no meaning in Zex: a program is accepted, or
//! rejected for the same reasons, whatever order they are in. Every program in the
//! test suite is checked as written, backwards, and in two other orders. So are
//! generated programs whose declarations refer to each other at random, and the
//! programs in the directory `ZEX_ORDER_DIR`.
//!
//! Likewise, writing type arguments explicitly doesn't change a call: whatever holds for
//! `a.m(x)` holds for `a.m<int>(x)`.
//!
//! The order in a list of interfaces (`type X: A, B`, `interface C: A, B`)
//! may change which error comes first, but never whether a program is
//! accepted or what it does when it runs.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;
use zex_guard::Guarded;

mod common;
use common::{filter, of_shard, some_checked};

use zex_syntax::ast::{ItemKind, Member, TypeBody};
use zex_syntax::{Diags, SourceMap};

fn root() -> PathBuf {
    common::gate_env();
    let here = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    here.canonicalize().unwrap()
}

/// The parser recurses on nested code, and some programs here are 130 levels deep. `zex`
/// therefore runs it on a thread with a large stack (`main.rs`), and so do we. The threads in
/// `in_parallel` have a stack of the same size.
fn on_big_stack(f: fn()) {
    let t = std::thread::Builder::new().stack_size(256 << 20);
    if let Err(e) = t.spawn(f).unwrap().join() {
        std::panic::resume_unwind(e);
    }
}

fn parse(src: &str) -> Option<zex_syntax::ast::Module> {
    let (m, good) = parsed(src);
    good.then_some(m)
}

/// What could be parsed of a module, and whether that is all of it.
fn parsed(src: &str) -> (zex_syntax::ast::Module, bool) {
    let mut sm = SourceMap::default();
    let file = sm.add("a.zex".into(), src.to_string());
    let (mut next, mut diags) = (0, Diags::default());
    let m = zex_syntax::parser::parse_module(src, file, &mut next, &mut diags);
    (m, !diags.has_errors())
}

/// The source of each declaration, including the comments above it.
fn items(src: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    let mut at = 0;
    for i in &parse(src)?.items {
        let part = src.get(at..i.span.hi as usize)?;
        // One `extern` block gives several items at the same position.
        if parse(part).is_some() {
            out.push(part.trim().to_string());
            at = i.span.hi as usize;
        }
    }
    out.push(src[at..].trim().to_string());
    Some(out)
}

/// The numbers below `n` in the order `way`: 0 ascending, 1 descending, otherwise shuffled.
fn order(n: usize, way: usize) -> Vec<usize> {
    let mut v: Vec<usize> = (0..n).collect();
    match way {
        0 => {}
        1 => v.reverse(),
        _ => {
            let mut x = 0x9e37_79b9_u64.wrapping_mul(way as u64 + n as u64);
            for i in (1..n).rev() {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                v.swap(i, (x % (i as u64 + 1)) as usize);
            }
        }
    }
    v
}

/// How often `zex check` reports each error.
fn errors(at: &Path) -> BTreeMap<String, usize> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zex"));
    let out = cmd.arg("check").arg(at).guarded().unwrap();
    let text = String::from_utf8_lossy(&out.stderr);
    let mut found = BTreeMap::new();
    for l in text.lines().filter(|l| l.starts_with("error[")) {
        *found.entry(l[6..11].to_string()).or_default() += 1;
    }
    if found.is_empty() && !out.status.success() {
        let first = text.lines().next().unwrap_or("no message");
        found.insert(without_place(first), 1);
    }
    found
}

/// Errors without a code, from the checks on ZIR, start with their position
/// (`error: dir/a.zex:3:40: ...`). The position depends on the order, the message doesn't.
fn without_place(l: &str) -> String {
    let Some(at) = l.find(".zex:") else {
        return l.to_string();
    };
    let rest = &l[at + 5..];
    let mut parts = rest.splitn(3, ':');
    let (line, col) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match (number(line) && number(col), parts.next()) {
        (true, Some(msg)) => format!("error:{msg}"),
        _ => l.to_string(),
    }
}

/// The programs of the suite: a name, and the path and source of each file.
type Program = (String, Vec<(String, String)>);

fn programs() -> Vec<Program> {
    let mut out: Vec<Program> = Vec::new();
    for dir in ["run", "native", "fail"] {
        for e in fs::read_dir(root().join("tests").join(dir)).unwrap() {
            let p = e.unwrap().path();
            let name = format!("{dir}_{}", p.file_stem().unwrap().to_string_lossy());
            if p.is_dir() {
                let mut files = Vec::new();
                package(&p, &p, &mut files);
                out.push((name, files));
            } else if p.extension().is_some_and(|e| e == "zex") {
                let src = fs::read_to_string(&p).unwrap_or_default();
                out.push((name, vec![("a.zex".into(), src)]));
            }
        }
    }
    for e in fs::read_dir(root().join("tests/attack")).unwrap() {
        let p = e.unwrap().path();
        let group = p.file_stem().unwrap().to_string_lossy().to_string();
        let text = fs::read_to_string(&p).unwrap();
        for part in text.split("//# ").skip(1) {
            let (name, src) = part.split_once('\n').unwrap_or((part, ""));
            let name = format!("{group}_{name}");
            out.push((name, vec![("a.zex".into(), src.to_string())]));
        }
    }
    out.sort();
    out
}

fn package(top: &Path, dir: &Path, out: &mut Vec<(String, String)>) {
    for e in fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n != "target") {
                package(top, &p, out);
            }
        } else if p.extension().is_some_and(|e| e == "zex" || e == "toml") {
            let name = p.strip_prefix(top).unwrap().to_string_lossy().to_string();
            out.push((name, fs::read_to_string(&p).unwrap_or_default()));
        }
    }
}

/// Generates declarations that refer to each other, sometimes where that isn't allowed. With
/// `true` such mistakes are rare, so that about half of the programs are accepted.
struct Made(u64, bool);

impl Made {
    fn num(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 20) % n
    }

    fn of(&mut self, xs: &[&str]) -> String {
        xs[self.num(xs.len() as u64) as usize].to_string()
    }

    /// A type. `param` is a type parameter in scope, or empty.
    fn ty(&mut self, param: &str, deep: u64) -> String {
        if deep == 0 {
            let base = ["int", "str", "bool", "u8", "R0", "R1", "A0"];
            return match self.num(9) {
                0 | 1 if !param.is_empty() => param.to_string(),
                0..=6 => self.of(&base),
                7 => "P".into(),
                _ => "K".into(),
            };
        }
        match self.num(9) {
            0 => format!("G0<{}>", self.ty(param, deep - 1)),
            1 => format!("G1<{}>", self.ty(param, deep - 1)),
            2 => format!("G2<{}>", self.ty(param, deep - 1)),
            3 => format!("List<{}>", self.ty(param, deep - 1)),
            4 => format!("B0<{}>", self.of(&["3", "C0", "C1", "300", "C2"])),
            5 => format!("[{}; {}]", self.ty(param, 0), self.of(&["2", "C0", "C2"])),
            6 => format!("I1<{}>", self.ty(param, deep - 1)),
            7 => format!("{}?", self.ty(param, 0)),
            _ => self.ty(param, 0),
        }
    }

    fn bound(&mut self) -> String {
        let n = if self.1 { 40 } else { 8 };
        match self.num(n) {
            0 => ": Copy".into(),
            1 => ": I0".into(),
            2 => format!(": I1<{}>", self.ty("", 0)),
            3 => ": Eq".into(),
            4 => ": Copy + I0".into(),
            5 => ": Clone".into(),
            _ => String::new(),
        }
    }

    fn program(&mut self) -> String {
        let mut s: Vec<String> = Vec::new();
        let tame = self.1;
        let supers = self.of(&["", "", "", ": I2", ": Eq"]);
        let supers = if tame { String::new() } else { supers };
        s.push(format!("interface I0{supers} {{ fc m0(self): int }}"));
        let (b, r) = (self.bound(), self.of(&["T", "T", "T", "int", "R0"]));
        s.push(format!(
            "interface I1<T{b}> {{ fc m1(self): {r}; fc d1(self): {r} {{ self.m1() }} }}"
        ));
        let supers = self.of(&["", "", "", "", ": I0"]);
        s.push(format!("interface I2{supers} {{ fc m2(self) }}"));
        for (c, by) in [("C0", ["2", "C1", "C2 - 1"]), ("C1", ["4", "C2", "1 + 2"])] {
            s.push(format!("const {c}: int = {}", self.of(&by)));
        }
        s.push(format!(
            "const C2: int = {}",
            self.of(&["3", "3", "3", "3", "3", "3", "C0 + 1", "R1(3)"])
        ));
        s.push(format!(
            "type R0 = int where it < {}",
            self.of(&["9", "C0", "C2"])
        ));
        s.push(format!(
            "type R1 = {} where it != 8",
            self.of(&["int", "int", "R0"])
        ));
        s.push(format!(
            "type B0<const N: {}> {{ b: [int; N] }}",
            self.of(&["usize", "u8"])
        ));
        s.push(format!(
            "type A0 {{ a: {}; n: {} }}",
            self.ty("", 1),
            self.ty("", 2)
        ));
        for g in ["G0", "G1", "G2"] {
            let b = self.bound();
            let (d, e) = (self.num(3), self.num(2));
            let (x, y) = (self.ty("T", d), self.ty("T", e));
            let c = self.of(&["", "", ": Copy", ": Clone", ": Eq"]);
            let c = if tame { String::new() } else { c };
            s.push(format!("type {g}<T{b}>{c} {{ x: {x}; y: {y} }}"));
        }
        let t = self.ty("", 0);
        let of = match tame {
            true => ["I0", "I0, I1<int>", "I1<int>", "I2, I0"],
            false => ["I0", "I1<int>", "I1<str>", "I2"],
        };
        let of = self.of(&of);
        s.push(format!(
            "type P: {of} {{ p: {t}; fc m0(self): int {{ 1 }}; fc m1(self): int {{ 2 }}; fc m2(self) {{ }} }}"
        ));
        s.push(format!("type K {{ | X | Y(v: {}) }}", self.ty("", 1)));
        let (b, d) = (self.bound(), self.num(3));
        let y = if tame { "T".into() } else { self.ty("T", d) };
        s.push(format!("fc f<T{b}>(x: T, y: {y}): int {{ 1 }}"));
        let t = self.ty("", 1);
        s.push(format!("fc g(x: {t}, y: {t}): int {{ f(x, y) + C1 }}"));
        s.push("fc main() { print(C0) }".into());
        s.join("\n") + "\n"
    }
}

/// How many programs to generate. `ZEX_ORDER_SEED` sets the seed of the first.
const MADE: u64 = 400;

#[test]
fn declaration_order() {
    on_big_stack(declaration_order_here);
}

fn declaration_order_here() {
    let filt = filter().unwrap_or_default();
    let mut all = programs();
    if let Ok(d) = std::env::var("ZEX_ORDER_DIR") {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            let name = format!("more_{}", p.file_stem().unwrap().to_string_lossy());
            if let Ok(src) = fs::read_to_string(&p) {
                all.push((name, vec![("a.zex".into(), src)]));
            }
        }
    }
    let seed = std::env::var("ZEX_ORDER_SEED").map_or(1, |s| s.parse().unwrap());
    for i in seed..seed + MADE {
        let src = Made(i.wrapping_mul(0x9e37_79b9_7f4a_7c15), i % 4 != 0).program();
        all.push((format!("made_{i}"), vec![("a.zex".into(), src)]));
    }
    let all: Vec<Program> = all.into_iter().filter(|(n, _)| n.contains(&filt)).collect();
    let all = of_shard("declaration_order", all, |x| &x.0);
    let dir = root().join("target/order");
    let tested = AtomicUsize::new(0);
    let bad = in_parallel(&all, |(name, files)| {
        let parts: Option<Vec<_>> = files
            .iter()
            .map(|(f, src)| {
                let zex = f.ends_with(".zex");
                if zex {
                    items(src)
                } else {
                    Some(vec![src.clone()])
                }
            })
            .collect();
        // A program that doesn't parse has no declarations to reorder.
        let parts = parts?;
        tested.fetch_add(1, Ordering::Relaxed);
        let mut first = None;
        for way in 0..4 {
            let at = dir.join(name).join(way.to_string());
            for ((f, _), part) in files.iter().zip(&parts) {
                let to = at.join(f);
                fs::create_dir_all(to.parent().unwrap()).unwrap();
                let text: Vec<&str> = order(part.len(), way).iter().map(|&i| &*part[i]).collect();
                fs::write(to, text.join("\n\n") + "\n").unwrap();
            }
            let single = files.len() == 1 && files[0].0 == "a.zex";
            let found = errors(&if single { at.join("a.zex") } else { at.clone() });
            match &first {
                None => first = Some(found),
                Some(f) if *f == found => {}
                Some(f) => {
                    let at = at.display();
                    return Some(format!("{name}: {f:?} as written, {found:?} in {at}"));
                }
            }
        }
        None
    });
    let n = bad.len();
    assert!(bad.is_empty(), "{n} of {}:\n{}", all.len(), bad.join("\n"));
    let tested = tested.into_inner();
    some_checked(
        filter().as_deref(),
        all.len(),
        tested,
        "tests/{run,native,fail,attack} and the made programs",
    );
    assert!(!filt.is_empty() || enough(tested, 1000));
}

/// Whether this run tested more than `least` programs. When split into `n` parts, half of its
/// share is enough, because the parts differ in size.
fn enough(tested: usize, least: usize) -> bool {
    match common::shard().1 {
        1 => tested > least,
        n => tested * n * 2 > least,
    }
}

/// Runs `f` on all programs in parallel and returns its messages in program order.
fn in_parallel(all: &[Program], f: impl Fn(&Program) -> Option<String> + Sync) -> Vec<String> {
    let (next, bad) = (AtomicUsize::new(0), Mutex::new(Vec::new()));
    let threads = common::jobs();
    std::thread::scope(|s| {
        for _ in 0..threads {
            let big = std::thread::Builder::new().stack_size(256 << 20);
            big.spawn_scoped(s, || {
                while let Some(p) = all.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Some(m) = f(p) {
                        bad.lock().unwrap().push(m);
                    }
                }
            })
            .unwrap();
        }
    });
    let mut bad = bad.into_inner().unwrap();
    bad.sort();
    bad
}

/// The functions of a module plus the methods its interfaces declare, and the `self` methods of
/// its types that have no type parameters.
fn methods(src: &str) -> (BTreeSet<String>, BTreeSet<String>) {
    let (mut declared, mut own) = (BTreeSet::new(), BTreeSet::new());
    for i in parsed(src).0.items {
        match i.kind {
            ItemKind::Interface(d) => declared.extend(d.methods.into_iter().map(|m| m.name.name)),
            ItemKind::Fn(f) => drop(declared.insert(f.name.name)),
            ItemKind::Type(d) => {
                let TypeBody::Members(ms) = d.body else {
                    continue;
                };
                for m in ms {
                    let Member::Method(f) = m else { continue };
                    let on_value = f.params.first().is_some_and(|p| p.is_self);
                    if on_value && f.generics.is_empty() {
                        own.insert(f.name.name);
                    }
                }
            }
            _ => {}
        }
    }
    (declared, own)
}

/// `src` with `more` inserted after each of `names` that follows `before` and precedes a `(`.
fn after_names(src: &str, names: &BTreeSet<String>, before: &str, more: &str) -> String {
    let mut out = String::new();
    let mut rest = src;
    while let Some(i) = rest.find(before) {
        let (head, tail) = rest.split_at(i + before.len());
        out.push_str(head);
        let end = tail
            .find(|c: char| !c.is_alphanumeric() && c != '_')
            .unwrap_or(tail.len());
        out.push_str(&tail[..end]);
        if names.contains(&tail[..end]) && tail[end..].starts_with('(') {
            out.push_str(more);
        }
        rest = &tail[end..];
    }
    out + rest
}

#[test]
fn written_type_arguments() {
    on_big_stack(written_type_arguments_here);
}

fn written_type_arguments_here() {
    let filt = filter().unwrap_or_default();
    let mut lib = BTreeSet::new();
    let mut dirs = vec![root().join("lib")];
    while let Some(d) = dirs.pop() {
        for e in fs::read_dir(d).unwrap() {
            let p = e.unwrap().path();
            if p.is_dir() {
                dirs.push(p);
            } else if p.extension().is_some_and(|e| e == "zex") {
                let (declared, own) = methods(&fs::read_to_string(&p).unwrap());
                lib.extend(declared.into_iter().chain(own));
            }
        }
    }
    assert!(lib.contains("to_str"));
    let dir = root().join("target/order");
    let tested = AtomicUsize::new(0);
    let all: Vec<Program> = programs()
        .into_iter()
        .filter(|(n, f)| f.len() == 1 && n.contains(&filt))
        .collect();
    let all = of_shard("written_type_arguments", all, |x| &x.0);
    let bad = in_parallel(&all, |(name, files)| {
        let src = &files[0].1;
        let (declared, mut own) = methods(src);
        own.retain(|m| !declared.contains(m) && !lib.contains(m));
        // Methods of built-in types aren't declared in any module.
        own.retain(|m| !["all", "view"].contains(&m.as_str()));
        if own.is_empty() {
            return None;
        }
        let made = after_names(src, &own, "fc ", "<Zq>");
        let made = after_names(&made, &own, ".", "<int>");
        tested.fetch_add(1, Ordering::Relaxed);
        let [a, b] = [(src, "plain"), (&made, "given")].map(|(text, way)| {
            let at = dir.join(name).join(way);
            fs::create_dir_all(&at).unwrap();
            fs::write(at.join("a.zex"), text).unwrap();
            errors(&at.join("a.zex"))
        });
        let at = dir.join(name).join("given");
        (a != b).then(|| format!("{name}: {a:?} as written, {b:?} in {}", at.display()))
    });
    let n = bad.len();
    assert!(bad.is_empty(), "{n} of {}:\n{}", all.len(), bad.join("\n"));
    let tested = tested.into_inner();
    some_checked(
        filter().as_deref(),
        all.len(),
        tested,
        "the one-file programs of tests/{run,native,fail,attack}",
    );
    assert!(!filt.is_empty() || enough(tested, 300));
}

/// The program with every list of two or more interfaces reversed (`type X: B, A` for
/// `type X: A, B`), and the number of such lists.
fn lists_flipped(src: &str) -> Option<(String, usize)> {
    let m = parse(src)?;
    let mut lists: Vec<Vec<(usize, usize)>> = Vec::new();
    for i in &m.items {
        let mut one = Vec::new();
        match &i.kind {
            ItemKind::Type(t) => {
                for r in &t.impls {
                    let (lo, hi) = (r.ty.span.lo as usize, r.ty.span.hi as usize);
                    let lo = if r.is_unsafe {
                        src.get(..lo)?.rfind("unsafe")?
                    } else {
                        lo
                    };
                    one.push((lo, hi));
                }
            }
            ItemKind::Interface(d) => {
                for s in &d.supers {
                    one.push((s.span.lo as usize, s.span.hi as usize));
                }
            }
            _ => {}
        }
        if one.len() >= 2 {
            lists.push(one);
        }
    }
    let mut out = src.to_string();
    for l in lists.iter().rev() {
        let parts: Vec<&str> = l
            .iter()
            .rev()
            .map(|&(lo, hi)| src.get(lo..hi))
            .collect::<Option<_>>()?;
        out.replace_range(l[0].0..l[l.len() - 1].1, &parts.join(", "));
    }
    Some((out, lists.len()))
}

/// The exit status and output of running the program.
fn ran(at: &Path) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zex"));
    cmd.current_dir(at.parent().unwrap())
        .arg("run")
        .arg(at.file_name().unwrap());
    let out = cmd.guarded_with(b"").unwrap();
    format!(
        "{:?} {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout)
    )
}

/// Every C file that `zex run` generates for the program, with its name, or `None` if there are
/// none. It is the same debug build. Both orders are in a file `a.zex` in the directory where
/// `zex` starts, so the C contains no directory name.
fn c_of(at: &Path) -> Option<Vec<u8>> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_zex"));
    cmd.current_dir(at.parent().unwrap())
        .args(["build", "--emit", "c"])
        .arg(at.file_name().unwrap());
    let out = cmd.guarded().unwrap();
    out.status.success().then_some(out.stdout)
}

#[test]
fn interface_list_order() {
    on_big_stack(interface_list_order_here);
}

fn interface_list_order_here() {
    let filt = filter().unwrap_or_default();
    let all: Vec<Program> = programs()
        .into_iter()
        .filter(|(n, f)| n.contains(&filt) && f.len() == 1 && f[0].0 == "a.zex")
        .collect();
    let all = of_shard("interface_list_order", all, |x| &x.0);
    let dir = root().join("target/iface_order");
    let [tested, same, differ] = [0; 3].map(AtomicUsize::new);
    let bad = in_parallel(&all, |(name, files)| {
        let (other, n) = lists_flipped(&files[0].1)?;
        if n == 0 {
            return None;
        }
        tested.fetch_add(1, Ordering::Relaxed);
        let mut seen = Vec::new();
        for (way, src) in [("as_written", &files[0].1), ("flipped", &other)] {
            let at = dir.join(name).join(way).join("a.zex");
            fs::create_dir_all(at.parent().unwrap()).unwrap();
            fs::write(&at, src).unwrap();
            seen.push((!errors(&at).is_empty(), at));
        }
        let ((a, a_at), (b, b_at)) = (&seen[0], &seen[1]);
        if a != b {
            let w = if *a { "refused" } else { "accepted" };
            return Some(format!("{name}: {w} as written, not in {}", b_at.display()));
        }
        if *a {
            return None;
        }
        // Same C, flags and C compiler mean the same program. Every byte counts, positions too.
        if c_of(a_at).is_some_and(|c| Some(c) == c_of(b_at)) {
            same.fetch_add(1, Ordering::Relaxed);
            if !common::full() {
                return None;
            }
        } else {
            differ.fetch_add(1, Ordering::Relaxed);
        }
        let (a, b) = (ran(a_at), ran(b_at));
        (a != b).then(|| {
            let at = b_at.display();
            format!("{name}: runs as `{a}`, and as `{b}` in {at}")
        })
    });
    let n = bad.len();
    assert!(bad.is_empty(), "{n} of {}:\n{}", all.len(), bad.join("\n"));
    let tested = tested.into_inner();
    let (same, differ) = (same.into_inner(), differ.into_inner());
    let ran = if common::full() { "all" } else { "those" };
    let none = if differ == 0 {
        "NO two had other C; "
    } else {
        ""
    };
    common::note(&format!(
        "order: C of the two orders: {same} pairs the same, {differ} not; {none}{ran} were run"
    ));
    some_checked(
        filter().as_deref(),
        all.len(),
        tested,
        "the one-file programs of tests/{run,native,fail,attack}",
    );
    assert!(!filt.is_empty() || enough(tested, 300));
}
