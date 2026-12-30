//! Programs that this version of `zex` builds but that misbehave when run. Those it rejects are
//! in `known_limits.rs`. Each case pins today's behaviour: once a limit is fixed its case fails,
//! and should become a test of the correct behaviour.

use std::path::Path;
use std::process::{Command, Output};

use zex_guard::{Guarded, Limits};

/// An allocator that breaks the rules for allocators: its `alloc` reads the environment.
const ASKS: &str = "import std.mem
import std.mem.{Allocator}
import std.env

type Asks: unsafe Allocator {
    heap: mem.Heap
    asked: Cell<int>

    fc alloc(self, size: usize, align: usize): *u8 {
        fix on = with allocator(mem.heap()) { env.get(\"ZEX_NOBODY_SETS_THIS\") != none }
        if !on { self.asked.set(self.asked.get() + 1) }
        self.heap.alloc(size, align)
    }
    unsafe fc resize(self, ptr: *u8, old: usize, new: usize, align: usize): bool {
        self.heap.resize(ptr, old, new, align)
    }
    unsafe fc free(self, ptr: *u8, size: usize, align: usize) { self.heap.free(ptr, size, align) }
}
";

/// Builds `main` with `ASKS` in front of it and runs it for at most `secs` seconds.
fn run(dir: &Path, name: &str, main: &str, secs: u64) -> std::io::Result<Output> {
    std::fs::write(dir.join(format!("{name}.zex")), [ASKS, main].concat()).unwrap();
    let built = Command::new(env!("CARGO_BIN_EXE_zex"))
        .args(["build", &format!("{name}.zex")])
        .current_dir(dir)
        .guarded()
        .unwrap();
    let err = String::from_utf8_lossy(&built.stderr);
    assert!(built.status.success(), "{name}: {err}");
    let mut c = Command::new(dir.join("target/debug").join(name));
    zex_guard::output(&mut c, None, Limits { secs, mb: 1024 })
}

/// `env.get` holds the environment lock while it allocates its result, and `alloc`
/// then waits for that same lock.
#[test]
fn an_allocator_that_looks_at_the_environment_hangs() {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("zex-known-limits-run");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // With the same allocator under a list, nobody holds the lock.
    let list = "fc main() {
    fix a = Asks(heap: mem.heap(), asked: Cell(0))
    with allocator(a) { fix l = [1, 2, 3]; print(l.len()) }
    print(a.asked.get())
}
";
    let out = run(&dir, "list", list, 60).unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "3\n1\n");
    let variable = "fc main() {
    fix a = Asks(heap: mem.heap(), asked: Cell(0))
    with allocator(a) { print(env.get(\"PATH\") != none) }
}
";
    let e = run(&dir, "variable", variable, 5).expect_err("it ends now");
    assert!(e.to_string().contains("ran longer than 5 seconds"), "{e}");
}
