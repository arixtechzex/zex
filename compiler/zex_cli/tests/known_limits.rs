//! Correct programs that this version of `zex` still rejects, and programs it rejects
//! with the wrong message. Each case pins today's behaviour. Once a limit is fixed its
//! case fails: turn it into a test of the correct behaviour and remove the limit from
//! "Known limits" in the release notes.

use std::path::Path;
use std::process::Command;

use zex_guard::Guarded;

/// The end of an error from the second check for something the first check missed.
const INTERNAL: &str = "error: internal: the ownership check let through";

/// A type that declares itself safe to send to another task, used through an interface.
const SAFE: &str = "unsafe interface Safe: Send { fc name(self): str }
type Cat: unsafe Safe {
    tag: str
    fc name(self): str { self.tag }
}
fc say(x: Safe) { print(x.name()) }
";

/// Name, whether it needs `SAFE`, the program, and what its errors contain.
const CASES: &[(&str, bool, &str, &[&str])] = &[
    // Correct: `Bad` only borrows, so it can never be the error that a task ends with.
    (
        "error_view_beside_a_task",
        false,
        "type Num { n: int }
view type Bad: Error {
    n: Num
    fc message(self): str { \"bad {self.n.n}\" }
}
fc hit(e: Error) { print(e.message()) }
fc one(): int { 1 }
fc main() {
    fix n = Num(n: 3)
    hit(Bad(n: n))
    fix t = spawn one()
    print(t.wait() else 0)
}
",
        &[
            "error: ZIR verify: main: `std.rt.task.spawn<int>` gets a result of Bad, which is not `Send`",
            INTERNAL,
        ],
    ),
    // Rejected by a rule of its own (E0727), with or without tasks: `show` could keep the value.
    (
        "view_as_a_type_argument",
        false,
        "interface Named { fc name(self): str }
type Num { n: int }
view type Peek: Named {
    n: Num
    fc name(self): str { \"peek {self.n.n}\" }
}
fc show<T: Named>(x: T) { print(x.name()) }
fc main() {
    fix n = Num(n: 7)
    show(Peek(n: n))
}
",
        &[
            "error[E0727]: view type as a type argument",
            "error: could not compile: 1 error",
        ],
    ),
    // Correct: both parts of `x` outlive the group.
    (
        "parts_of_a_tuple_in_a_group",
        true,
        "fc h(x: (Safe, int)) {
    fix (y, k) = x
    group { spawn { say(y); print(k) } }
}
fc main() { h((Cat(tag: \"a\"), 1)) }
",
        &["a value that borrows `k` goes into what `x` points to", INTERNAL],
    ),
    // Correct: `h.x` outlives the group.
    (
        "field_of_a_view_in_a_group",
        true,
        "view type Hold { x: Safe }
fc hold(h: Hold) { group { spawn say(h.x) } }
fc main() {
    fix d = Cat(tag: \"a\")
    hold(Hold(x: d))
}
",
        &["a value that borrows `h` goes into what `h` points to", INTERNAL],
    ),
    // Correct: `m` was iterated and never held a `V`. Accepted if `V` has no `drop`.
    (
        "seq_beside_a_view_with_a_drop",
        false,
        "view type V: Drop {
    items: [int]
    own log: [int]
    fc drop(mut self) { print(self.items.len()) }
}
fc main() {
    var xs = [1, 2]
    fix m = xs.each()
    print(m.to_list().len())
    xs.push(3)
    print(xs.len())
}
",
        &[
            "error[E0705]: change while borrowed for reading",
            "error: could not compile: 1 error",
        ],
    ),
    // Correct: the only type that implements `Mk` isn't a view. Accepted if `V` has no `Show`.
    (
        "self_as_an_argument_beside_a_view_with_a_default_body",
        false,
        "interface Mk {
    fc n(self): int
    fc go(self, mk: fc(): Self): int { W<Self>(k: 0).run(mk) }
}
view type W<T: Mk> {
    k: int
    fc run(self, mk: fc(): T): int {
        var keep: [T] = []
        keep.push(mk())
        keep[0].n()
    }
}
type P: Mk { x: int; fc n(self): int { self.x } }
interface Show {
    fc s(self): int
    fc twice(self): int { self.s() * 2 }
}
view type V: Show { xs: [int]; fc s(self): int { self.xs[0] } }
fc main() {
    print(P(x: 1).go(fc() { P(x: 4) }))
    fix a = [1]
    print(V(xs: a).twice())
}
",
        &[
            "error[E0727]: view type as a type argument",
            "error: could not compile: 1 error",
        ],
    ),
    // Rightly rejected, but it should be E0703 or a warning from the first check: the block
    // gives away something that `f` only borrows.
    (
        "borrowed_value_of_a_with_block",
        false,
        "import std.mem
fc f(x: [int]) {
    fix a = mem.Arena(mem.heap())
    with allocator(a) { x }
}
fc main() { f([1]) }
",
        &["moves out what is only read, behind a &List<int>", INTERNAL],
    ),
    // Rightly rejected, but the first check should report it (E0854 doesn't cover views).
    (
        "error_view_with_a_cell_in_a_thread",
        false,
        "import std.thread
view type Bad: Error {
    c: Cell<int>
    fc message(self): str {
        self.c.set(self.c.get() + 1)
        \"bad\"
    }
}
fc hit(e: Error) { print(e.message()) }
fc go(e: Error) { thread.scope(fc() { thread.spawn(fc() { hit(e) }) }) }
fc main() {
    fix c = Cell(0)
    go(Bad(c: c))
}
",
        &[
            "error: ZIR verify: go$closure: `std.thread.spawn_in<void>` gets Cell<int>, which is not `Send`",
            INTERNAL,
        ],
    ),
];

#[test]
fn what_is_refused_is_as_written() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("zex-known-limits");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for (name, safe, text, want) in CASES {
        let at = dir.join(format!("{name}.zex"));
        std::fs::write(&at, [if *safe { SAFE } else { "" }, text].concat()).unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_zex"))
            .arg("check")
            .arg(&at)
            .guarded()
            .unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        let errors: Vec<&str> = err.lines().filter(|l| l.starts_with("error")).collect();
        assert_eq!(errors.len(), want.len(), "{name}: {err}");
        for (e, w) in errors.iter().zip(*want) {
            assert!(e.contains(w), "{name}: {e:?} has no {w:?}");
        }
    }
}
