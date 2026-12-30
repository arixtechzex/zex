//! A view used as an interface value, in a program that moves interface values to other memory.
//! Such a program must be accepted even though a task exists somewhere in it. In the generated
//! C, the view's table has `zx_view_moved` in the slot where other types have their move
//! function (`L::move_glue` in zex_zir).

use std::path::Path;
use std::process::Command;

use zex_guard::Guarded;

/// A view as an interface value, and an owned value of the same interface.
const VIEW: &str = "interface Named { fc name(self): str }
type Num { n: int }
type Dog: Named { fc name(self): str { \"dog\" } }
view type Peek: Named {
    n: Num
    fc name(self): str { \"peek {self.n.n}\" }
}
fc show(x: Named) { print(x.name()) }
fc peek() {
    fix n = Num(n: 7)
    fix d: Named = Dog()
    show(d)
    show(Peek(n: n))
}
";

/// The same with a view from the library that is an allocator.
const FIXED: &str = "import std.mem
fc peek() {
    var buf: [u8; 256] = [0; 256]
    fix f = mem.FixedBuffer(mut buf)
    with allocator(f) {
        var xs: [int] = []
        xs.push(1)
        print(xs.len())
    }
}
";

/// Code that makes the program able to move closures or interface values to other memory.
const TASK: &str = "fc one(): int { 1 }
fc work() {
    fix t = spawn one()
    print(t.wait() else 0)
}
";
const THREAD: &str = "import std.thread
fc work() { thread.scope(fc() { thread.spawn(fc() { print(1) }) }) }
";
const OUT_OF_ARENA: &str = "import std.mem
fc work() {
    fix a = mem.Arena(mem.heap())
    fix f: fc(): int = with allocator(a) {
        fix xs = [1]
        own fc() { xs[0] }
    }
    print(f())
}
";
const REHOME: &str = "import std.mem
interface Any { fc id(self): int }
type Cat: Any { fc id(self): int { 9 } }
fc work() {
    fix c = mem.rehome<Any>(Cat())
    print(c.id())
}
";

fn program(parts: &[&str], calls: &str) -> String {
    let text = parts.concat();
    // Keep each import only once.
    let mut lines: Vec<&str> = Vec::new();
    for l in text.lines() {
        if !(l.starts_with("import ") && lines.contains(&l)) {
            lines.push(l);
        }
    }
    format!("{}\nfc main() {{ {calls} }}\n", lines.join("\n"))
}

/// The output of `zex <args> <at>`, which must succeed.
fn zex(args: &[&str], at: &Path) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(args)
        .arg(at)
        .guarded()
        .unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{args:?} {}: {err}", at.display());
    String::from_utf8(out.stdout).unwrap()
}

/// The `.move` entry of every table in the C whose name contains `ty`.
fn moves<'a>(c: &'a str, ty: &str) -> Vec<&'a str> {
    let mut out = Vec::new();
    for part in c.split("const struct ").skip(1) {
        let Some((head, rest)) = part.split_once(" = {\n    .zm_base = {.free = ") else {
            continue;
        };
        if head.contains(ty) {
            let (_, m) = rest.split_once(".move = ").unwrap();
            out.push(m.split_once('}').unwrap().0);
        }
    }
    out
}

#[test]
fn a_view_as_an_interface_value_beside_what_moves() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("zex-view-tables");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let file = |name: &str, text: &str| {
        let at = dir.join(format!("{name}.zex"));
        std::fs::write(&at, text).unwrap();
        at
    };
    let movers = [
        ("task", TASK),
        ("thread", THREAD),
        ("arena", OUT_OF_ARENA),
        ("rehome", REHOME),
    ];
    for (v, view) in [("view", VIEW), ("fixed", FIXED)] {
        zex(&["check"], &file(v, &program(&[view], "peek()")));
        for (m, mover) in movers {
            let both = program(&[view, mover], "peek(); work()");
            zex(&["check"], &file(&format!("{v}_{m}"), &both));
        }
        // Two programs in one package form a single ZIR module.
        let bin = dir.join(format!("{v}_package/src/bin"));
        std::fs::create_dir_all(&bin).unwrap();
        let toml = "[package]\nname = \"two\"\nversion = \"0.1.0\"\n";
        std::fs::write(dir.join(format!("{v}_package/zex.toml")), toml).unwrap();
        std::fs::write(bin.join("a.zex"), program(&[view], "peek()")).unwrap();
        std::fs::write(bin.join("b.zex"), program(&[TASK], "work()")).unwrap();
        zex(&["check"], &dir.join(format!("{v}_package")));
    }

    // Nothing moves, so the tables have no move functions.
    let c = zex(&["build", "--emit", "c"], &dir.join("view.zex"));
    assert_eq!(moves(&c, "Peek"), ["NULL"]);
    assert_eq!(moves(&c, "Dog"), ["NULL"]);
    for (m, _) in movers {
        let c = zex(
            &["build", "--emit", "c"],
            &dir.join(format!("view_{m}.zex")),
        );
        assert_eq!(moves(&c, "Peek"), ["zx_view_moved"], "{m}");
        let dog = moves(&c, "Dog");
        assert!(
            dog.len() == 1 && dog[0] != "NULL" && dog[0] != "zx_view_moved",
            "{m}: {dog:?}"
        );
    }
}
