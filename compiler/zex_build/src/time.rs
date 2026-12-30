//! `ZEX_TIME=1` prints how long each phase of a build takes, on stderr. For
//! measuring only; it changes nothing else.

use std::sync::OnceLock;
use std::time::Instant;

/// Whether timings are printed.
pub fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("ZEX_TIME").is_some_and(|v| v == "1"))
}

/// When `main` started. The first call sets it.
pub fn start() -> Instant {
    static START: OnceLock<Instant> = OnceLock::new();
    *START.get_or_init(Instant::now)
}

/// Prints how long `what` took, from `from` until now, and when it ended relative to
/// the start of `main`. The latter shows overlapping phases, such as the C files.
pub fn say(what: &str, from: Instant) {
    if on() {
        let ms = |t: Instant| t.duration_since(start()).as_secs_f64() * 1e3;
        let now = Instant::now();
        eprintln!(
            "zex time: {:8.1} ms at {:8.1} ms  {what}",
            now.duration_since(from).as_secs_f64() * 1e3,
            ms(now)
        );
    }
}

/// Runs `f` and prints how long it took.
pub fn phase<T>(what: &str, f: impl FnOnce() -> T) -> T {
    if !on() {
        return f();
    }
    let t = Instant::now();
    let r = f();
    say(what, t);
    r
}
