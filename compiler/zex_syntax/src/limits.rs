//! Every limit on how much work a program can make the compiler do.
//!
//! A third-party package must not be able to hang the compiler or eat all the
//! memory. Any computation whose cost can grow faster than the source pays for
//! its steps through [`work`]. We count steps rather than measure time, so
//! that whether a program is accepted never depends on the machine. Giving up
//! is always reported as E0439; code is never accepted just because checking
//! it was too expensive.
//!
//! Steps alone don't bound memory, so `zex` also counts the bytes it allocates
//! (`zex_guard::mem`). When that gets close to `ZEX_MEM_MB`, the current phase
//! stops with E0439 at its next step.

use std::cell::Cell;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};

use crate::diag::Diagnostic;
use crate::span::{FileId, Span};

/// Maximum size of a source file (E0215). The compiler needs about 300 bytes of
/// memory per source byte, and offsets into a file are 32-bit.
pub const FILE_BYTES: u64 = 4 << 20;

/// Maximum size of a `zex.toml` (E0215). Each name in it is compared with all the
/// others, and brackets are parsed recursively.
pub const MANIFEST_BYTES: u64 = 128 << 10;

/// Maximum nesting of expressions, types, patterns and blocks
/// (E0210). Every later phase recurses over them, on a stack
/// of `STACK` bytes.
pub const NESTING: u32 = 2500;

/// Stack size of the threads that parse and check.
pub const STACK: usize = 512 << 20;

/// Maximum number of chained operators, calls and field accesses in one expression
/// (E0210): the tree for `a + b + c` is as deep as the chain is long.
pub const CHAIN: u32 = 10_000;

/// Maximum nesting of strings inside the `{ }` of other strings (E0210). The
/// innermost one is lexed once per level.
pub const TEXT_IN_TEXT: u32 = 16;

/// How many tokens of a file the parser may re-read (E0439) after what looked like `f<T>(...)`
/// turned out to be a comparison. Nesting such a spot in another one doubles the cost.
pub const READ_AGAIN: u64 = 4_000_000;

/// Maximum number of parts in a written-out type (E0439); `(int, List<str>)` has
/// four. A type that mentions another one twice is twice its size, so a chain of 40
/// such types would never finish. Types are spelled out in messages and function
/// names, and every check on a type walks all of it.
pub const TYPE_PARTS: u32 = 4096;

/// A long name counts as one extra type part per this many bytes.
pub const LONG_NAME: usize = 64;

/// Step limit for a single exhaustiveness check of a `match`. Arms written for the
/// purpose can double the work with every column. When we run out, the `match` is
/// required to have a `_` arm (E0601).
pub const MATCH: u32 = 500_000;

/// How many errors, and separately how many warnings, a phase keeps. Further
/// errors are only counted.
pub const DIAGNOSTICS: usize = 10_000;

/// How many characters of a source line are displayed, and likewise of a message.
pub const SHOWN_LINE: usize = 400;
pub const SHOWN_TEXT: usize = 4000;

// Per-phase step budgets, see `Budget`. The library's share is in `base`. The
// values are based on measurements with `ZEX_WORK=1`, which prints the steps each
// phase used: nothing in `tests/`, `bench/`, `examples/` or `lib/` went over a
// tenth of its budget, and a 1 MB program with 35,000 lines stayed under a fifth.
// Ten million steps take around a second and 100 to 400 MB.

/// Budget for type checking. The highest use measured is 0.59 million steps, or 2
/// per byte for a large program.
pub const CHECK: Budget = Budget {
    base: 10_000_000,
    per_byte: 30,
};

/// Budget for ownership and borrow checking. One step here is one fact about one
/// variable at one point, some 30 bytes. Highest use measured: 0.65 million, or 4
/// per byte for a large program.
pub const OWNERSHIP: Budget = Budget {
    base: 10_000_000,
    per_byte: 60,
};

/// Budget for generating code, counted again for every instance of a generic
/// function, and separately for verifying that code. Highest use measured: 1.3
/// million, or 20 per byte for a large program.
pub const CODEGEN: Budget = Budget {
    base: 14_000_000,
    per_byte: 100,
};

/// Maximum size of a value in bytes (E0439), enforced by both `zex check` and
/// `zex build`. Given a local array of 3 * 10^13 bytes, a C compiler uses more
/// than 2 GB of memory, and a value of that size wouldn't fit on a stack or in a
/// single allocation anyway.
pub const VALUE_BYTES: u64 = 1 << 31;

/// Maximum nesting depth of a value's type, and of patterns (E0439),
/// enforced by `zex check`. `cc -O3` needs a second for `(1, (1, (1, ...)))`
/// nested 200 deep and more than 200 seconds at 1,248: its time grows with
/// the cube of the depth.
pub const TYPE_DEPTH: usize = 128;

/// Maximum number of parts in a type argument (E0439). Applies to every
/// instance of a generic function or type in the program, and to the arguments
/// of each `List`, `Set`, `Map`, `shared`, `weak`, `Seq` or raw pointer it
/// writes or creates. `zex check` rejects oversized instances where the type
/// is written and where following the calls leads to one (`sizes.rs` follows
/// every function that might be instantiated that way); lowering rejects
/// exactly the same ones ([`arg_parts`]). A plain value of a larger type is
/// fine, since it isn't an instance.
pub const VALUE_PARTS: usize = 200;

/// Maximum number of parts in one type argument of a generic instance. It's
/// [`VALUE_PARTS`] for user code. Library types combine two of those, like the `(K,
/// V)` of a `Map<K, V>`, so they get twice that plus the tuple. `zex check` and
/// lowering both use this, so they reject the same instances.
pub fn arg_parts(lib: bool) -> usize {
    match lib {
        true => 2 * VALUE_PARTS + 1,
        false => VALUE_PARTS,
    }
}

/// Maximum length of a fixed array (E0439). An array of zero-sized elements takes
/// no space, so the size limit doesn't bound its length. `len()` returns an `int`
/// and C counts in 64 bits; this fits both, with headroom for multiplication.
pub const ARRAY_LEN: u64 = 1 << 60;

/// A phase's step budget: `base`, plus `per_byte` for every byte of tokens in files
/// outside the library (`SourceMap::bytes`).
#[derive(Clone, Copy, Debug)]
pub struct Budget {
    pub base: u64,
    pub per_byte: u64,
}

/// What the program has too much of, and what to do about it.
#[derive(Clone, Copy, Debug)]
pub struct What {
    pub what: &'static str,
    pub help: &'static str,
}

/// Why a phase was aborted.
#[derive(Debug)]
pub struct TooMuch {
    pub at: Span,
    pub what: String,
    pub help: String,
}

impl TooMuch {
    pub fn diagnostic(&self) -> Diagnostic {
        Diagnostic::error("E0439", self.at, self.what.clone()).with_help(self.help.clone())
    }
}

thread_local! {
    static LEFT: Cell<u64> = const { Cell::new(u64::MAX) };
    // Set while a phase is running, i.e. when running out of memory can be turned into an error.
    static IN: Cell<bool> = const { Cell::new(false) };
    static AT: Cell<Span> = const { Cell::new(Span { file: FileId(0), lo: 0, hi: 0 }) };
}

/// Runs a phase under `budget`, for a program of `bytes` bytes.
pub fn within<T>(budget: Budget, bytes: u64, f: impl FnOnce() -> T) -> Result<T, TooMuch> {
    let steps = budget.base + budget.per_byte * bytes;
    let saved = LEFT.replace(steps);
    let was_in = IN.replace(true);
    let r = catch_unwind(AssertUnwindSafe(f));
    IN.set(was_in);
    if std::env::var_os("ZEX_WORK").is_some() {
        let used = steps - LEFT.get().min(steps);
        eprintln!("work: {used} of {steps}");
    }
    LEFT.set(saved);
    match r {
        Ok(x) => Ok(x),
        Err(e) => match e.downcast::<TooMuch>() {
            Ok(t) => Err(*t),
            Err(e) => resume_unwind(e),
        },
    }
}

/// Sets the current location, which is where running out of budget gets reported.
/// Returns the previous one.
pub fn at(span: Span) -> Span {
    AT.replace(span)
}

/// The current location.
pub fn here() -> Span {
    AT.get()
}

/// Charges `steps` to the budget and aborts the phase if it's exhausted.
#[inline]
pub fn work(steps: usize, what: &'static What) {
    if zex_guard::mem::over() && IN.get() {
        stop(MEMORY.what, MEMORY.help);
    }
    let left = LEFT.get();
    match left.checked_sub(steps as u64) {
        Some(n) => LEFT.set(n),
        None => stop(what.what, what.help),
    }
}

/// Charges for walking a list of length `n`.
#[inline]
pub fn scan(n: usize) {
    work(n / 8, &CODE);
}

/// Aborts the phase with E0439 at the current location.
#[cold]
pub fn stop(what: impl Into<String>, help: impl Into<String>) -> ! {
    LEFT.set(0);
    resume_unwind(Box::new(TooMuch {
        at: AT.get(),
        what: what.into(),
        help: help.into(),
    }))
}

/// What we charge for. The text is shown at the point where the budget ran out.
pub const CODE: What = What {
    what: "the code here is too much work to check",
    help: "split it into smaller functions, or use fewer names in one place",
};
pub const CONSTS: What = What {
    what: "the value of this constant expression is too much work",
    help: "make the value smaller, or compute it when the program runs",
};
pub const OWN: What = What {
    what: "the code here is too much work for the check of ownership and borrows",
    help: "split the function: fewer variables in it, or fewer loops, `defer`s and branches in each other",
};
pub const LOWER: What = What {
    what: "the program code made from this is too large",
    help: "use fewer instances of generic functions, smaller constants, or smaller functions",
};
pub const TYPES: What = What {
    what: "the types here are too much work",
    help: "write the types with fewer parts, or give parts of them names with `type`",
};
pub const INTERFACES: What = What {
    what: "the interfaces that extend each other here are too much work",
    help: "extend fewer interfaces, or none that another one extends already",
};
pub const MEMORY: What = What {
    what: "the compiler needs more memory here than it may use (ZEX_MEM_MB)",
    help: "split the program into smaller functions and modules, or set ZEX_MEM_MB higher",
};

/// Whether `zex` has allocated more than a phase, or a program in the interpreter,
/// is still allowed to (see `zex_guard::mem`).
#[inline]
pub fn memory_over() -> bool {
    zex_guard::mem::over()
}

/// Bytes left to allocate before [`memory_over`] returns true.
pub fn memory_room() -> usize {
    zex_guard::mem::room()
}

/// With `ZEX_WORK` set, prints how many steps remain after `part` of the current
/// phase, to see where the budget goes.
pub fn say_left(part: &str) {
    if std::env::var_os("ZEX_WORK").is_some() {
        let mb = zex_guard::mem::used() >> 20;
        eprintln!("work: {} left after {part}, {mb} MB in use", LEFT.get());
    }
}
