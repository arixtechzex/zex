//! Caches the programs the tests link, so that the same program isn't linked twice.
//!
//! macOS scans each new program on first launch, one at a time. That takes longer
//! than building it, and the tests build over twenty thousand. It recognizes a file
//! it has seen under any of its names, but not a copy, so a cached program is
//! handed out as a hard link.
//!
//!   cc-store set-up <folder> [<C compiler>]   creates <folder>/bin/cc, to use as `CC`
//!   cc-store plan <folder> [<C compiler>]     creates <folder>/plan/<hash>/cc, which compiles nothing (plan.rs)
//!   cc-store check <folder>                   checks that every program is intact; exits 1 if not
//!   cc-store clean <folder> <MB>              deletes the least recently used programs
//!   cc-store ways <folder>...                 checks whether zex would use what's in each; exits 1 if not
//!
//! `<folder>/bin/cc` passes everything on to the C compiler, except when it's asked to link
//! objects and knows every argument. The key is a SHA-256 of the objects' contents (and so of
//! all the C, the headers and the compile flags), the other arguments in order, the environment,
//! and the C compiler, linker and SDK. What a program did or printed is never stored. A cached
//! program is used only while its size and SHA-256 match what was recorded next to it.
//!
//! All names of a cached program are the same file, so anything that writes to its
//! own program changes the others' too. `check` detects that.
//!
//! With `-g`, a cached program refers to the objects of its first link, which may
//! no longer exist. A test in which a debugger, `dsymutil` or `atos` looks up C
//! source must run without the store.
//!
//! `<folder>/log` has a line for each link: `new`, `hit` or `damaged` with the key,
//! or `other` for one that isn't cached.

#[cfg(unix)]
mod plan;
#[cfg(unix)]
mod store;
#[cfg(unix)]
mod ways;

#[cfg(unix)]
fn main() {
    store::main();
}

/// Caches nothing, just runs the machine's C compiler.
#[cfg(not(unix))]
fn main() {
    let mut cc = std::process::Command::new("cc");
    match cc.args(std::env::args_os().skip(1)).status() {
        Ok(s) => std::process::exit(s.code().unwrap_or(1)),
        Err(e) => {
            eprintln!("cc-store: cc: {e}");
            std::process::exit(127);
        }
    }
}
