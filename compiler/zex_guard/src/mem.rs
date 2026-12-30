//! Counts the memory `zex` allocates.
//!
//! The compiler's memory limit is an actual count, not an estimate. `zex`
//! replaces the system allocator with [`Counting`], which adds up the bytes
//! of all live blocks. Above 7/8 of the limit, [`over`] returns true. The
//! compiler's phases and the interpreter check it often and stop with an
//! error (E0439) or a Zex panic, which frees what they hold. An allocation
//! that would exceed the limit itself is never made: the process prints why
//! and exits (2 when compiling, 101 when running a program), and never
//! aborts. Programs built by `zex build` aren't counted here, they have
//! their own allocator.

use std::alloc::{GlobalAlloc, Layout, System};
use std::io::Write;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

/// Limit used if `ZEX_MEM_MB` isn't set.
pub const DEFAULT_MB: usize = 2048;

static USED: AtomicUsize = AtomicUsize::new(0);
/// No limit until [`set_ceiling`], so the crates' test binaries aren't limited.
static CEILING: AtomicUsize = AtomicUsize::new(usize::MAX);
static SOFT: AtomicUsize = AtomicUsize::new(usize::MAX);
/// Set while the interpreter runs a program: report a panic, not E0439.
static RUNNING: AtomicBool = AtomicBool::new(false);
/// Set once we're exiting because of the limit. From then on every request is granted.
static ENDING: AtomicBool = AtomicBool::new(false);

/// The system allocator, with counting.
pub struct Counting;

// SAFETY: every call is passed on to `System` with the arguments we got; the count
// is only arithmetic on the side.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        take(l.size());
        let p = System.alloc(l);
        if p.is_null() {
            give(l.size());
        }
        p
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        take(l.size());
        let p = System.alloc_zeroed(l);
        if p.is_null() {
            give(l.size());
        }
        p
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        System.dealloc(p, l);
        give(l.size());
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
        let old = l.size();
        if new > old {
            take(new - old);
        }
        let q = System.realloc(p, l, new);
        match (q.is_null(), new > old) {
            // The old block is untouched.
            (true, true) => give(new - old),
            (true, false) => {}
            (false, true) => {}
            (false, false) => give(old - new),
        }
        q
    }
}

#[inline]
fn take(n: usize) {
    let before = USED.fetch_add(n, Relaxed);
    if before.saturating_add(n) > CEILING.load(Relaxed) {
        end();
    }
}

#[inline]
fn give(n: usize) {
    USED.fetch_sub(n, Relaxed);
}

/// Prints the reason and exits. Must not allocate: the text is fixed and the number
/// is formatted into a stack buffer.
#[cold]
fn end() {
    if ENDING.swap(true, Relaxed) {
        return;
    }
    let mut digits = [0u8; 20];
    let mut i = digits.len();
    let mut mb = CEILING.load(Relaxed) >> 20;
    loop {
        i -= 1;
        digits[i] = b'0' + (mb % 10) as u8;
        mb /= 10;
        if mb == 0 {
            break;
        }
    }
    let mb = &digits[i..];
    let mut e = std::io::stderr();
    let running = RUNNING.load(Relaxed);
    let parts: [&[u8]; 3] = match running {
        true => [b"panic: out of memory: the program and the interpreter need more than ", mb, b" MB (ZEX_MEM_MB)\n"],
        false => [
            b"error[E0439]: too much work at compile time\n  = note: the compiler needs more memory than it may use, ",
            mb,
            b" MB (ZEX_MEM_MB)\n  = help: split the program into smaller functions and modules, or set ZEX_MEM_MB higher\n",
        ],
    };
    for p in parts {
        let _ = e.write_all(p);
    }
    std::process::exit(if running { 101 } else { 2 });
}

/// Sets the limit to `mb` megabytes.
pub fn set_ceiling(mb: usize) {
    let bytes = mb.saturating_mul(1 << 20);
    CEILING.store(bytes, Relaxed);
    SOFT.store(bytes / 8 * 7, Relaxed);
}

/// The limit `ZEX_MEM_MB` asks for, or what's wrong with its value.
pub fn ceiling_from_env() -> Result<usize, String> {
    match std::env::var("ZEX_MEM_MB") {
        Err(_) => Ok(DEFAULT_MB),
        Ok(v) => match v.trim().parse::<usize>() {
            Ok(n) if n > 0 => Ok(n),
            _ => Err(format!(
                "ZEX_MEM_MB must be a number of megabytes above 0, not `{v}`"
            )),
        },
    }
}

/// Whether we're past 7/8 of the limit and should stop.
#[inline]
pub fn over() -> bool {
    USED.load(Relaxed) > SOFT.load(Relaxed)
}

/// How many more bytes can be allocated before [`over`] returns true.
pub fn room() -> usize {
    SOFT.load(Relaxed).saturating_sub(USED.load(Relaxed))
}

/// Bytes in live blocks.
pub fn used() -> usize {
    USED.load(Relaxed)
}

/// Whether exceeding the limit is a panic in an interpreted program (exit 101)
/// rather than a compiler error (exit 2).
pub fn running(on: bool) {
    RUNNING.store(on, Relaxed);
}
