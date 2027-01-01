# Zex 0.x: a preview

Zex 0.x is an open source preview of the language, under the MIT license (`LICENSE`). It comes before version 1: the
language, its library and its tools may still change in ways that break programs, and it is not
finished. Don't use it for anything where a bug costs money, data or safety.

`zex --version` prints `zex 0.2.1`. What 0.2.1 brings to 0.2.0 is under [New in 0.2.1](#new-in-021) and
[Repaired in 0.2.1](#repaired-in-021).

0.2.0 is the language of 0.1.0. What is new is the compiler: it is written in Zex now, and 0.1.0's was written in Rust.
What was repaired is listed under [Repaired since 0.1.0](#repaired-since-010).

## What's in it

- **The language.** Records, sum types with exhaustive `match`, `T?` instead of `null`, `T!` with `try` and `else`
  instead of exceptions, types with `where`, generics and interfaces, closures, `Seq`, ownership with `mut` and `own`,
  views and lending, `unsafe` blocks, and integer overflow that always stops the program. Syntax
  planned for later versions is rejected, mostly with an `E09xx` code. The [language reference](reference/README.md)
  describes all of it.
- **The final spelling.** `fc`, `fix` and `var`; the return type after a colon; `->` in `match`; `[T]` and `{K: V}` for
  lists and maps. The command that converts the older spelling, `zex fmt --migrate`, isn't in 0.2.0. Use the one of
  0.1.0 for that. `zex check` still says how an old word is written now.
- **The tools.** The package has two programs: `zex`, and `zex-lsp` with the language server and `zex bindgen`, which
  `zex` starts when you ask for them, so keep the two together. `zex-interp`, `zex-fmt`, `zex-pkg` and `zex-bindgen` are
  links to them. The commands: `zex run`, `check`, `test`, `build` (also `--release`, `--pgo`, `--emit zir`), `fmt`,
  `lsp`, `new`, `clean`, `doctor`, and `explain` for every error code (also in `docs/ERRORS.md`). Packages: `zex add`,
  `remove`, `update`, `vendor`, `--locked`, `--offline`, and a `zex.lock`. `zex bindgen` reads a C header, `zex bundle`
  makes a macOS app, and `zex run --interp` runs a program without a C compiler. `zex help` lists everything.
- **The library.** Built in: lists, maps, strings, `print`. To import: `core.fmt`, `core.ops`, `core.ptr`, and `std.c`,
  `collections`, `env`, `fs`, `hash`, `io`, `math`, `mem`, `path`, `proc`, `rand`, `test`, `text`, `time` (see
  `zex explain E0906`). `std.time` covers clocks, dates and time zones.
- **Data and text.** `std.json`, `toml`, `csv`, `regex`, `url`, `html`, `decimal`, `compress` (DEFLATE and gzip),
  `base32`, `base58`, `base64`, `base85`, `hex`, `punycode`, `quoted_printable`, and `cli` for command-line tools.
- **Web building blocks, without sockets.** `std.http` reads and writes HTTP/1.1 messages. `std.http.router`, `form`,
  `jar`, `range`, `redirect`, `negotiate`, `conditional` and `date` implement the rules around them. There are also
  `std.cookie` and `multipart`; `std.db.sql` and `std.db.value` to build queries; and `std.breaker`, `cache`, `metrics`,
  `ratelimit`, `retry` and `steady`. All of these work on bytes and values: you bring the connection (`std.net`).
- **Tasks and threads.** `spawn`, `group`, `select` and channels, with cancellation and time limits
  ([tasks](reference/tasks.md)), and the modules `core.atomic`, `std.rt`, `std.sync`, `std.thread`, `std.par` and
  `std.net` (TCP and Unix sockets, host name lookup). New in 0.2.0: `thread.spawn_sized` starts a thread with a stack of
  the size you give.
- **The VS Code extension**, version 0.3.0, in `editors/vscode`: highlighting for the final spelling, and the `zex lsp`
  language server.

## What is not in it

- **No web server and no web client.** The library reads and writes HTTP messages, but nothing in it listens, connects
  or keeps a connection open for them, and there is no `get(url)`.
- **No HTTPS, no TLS of any kind.** Whatever a program sends through `std.net` can be read and changed on the way. Put a
  server that speaks TLS in front, or stay off networks you don't trust.
- **No HTTP/2, HTTP/3 or WebSocket.** `std.net` has no UDP.
- **No database drivers.** `std.db.sql` writes the text of a query; nothing sends it or reads a result.
- **No cryptography.** No password hashing, signatures or encryption, and therefore no signed cookies or tokens.
- **No decoding straight into your own types.** JSON and TOML give you a tree of values, CSV gives lists of strings.
  `std.cli` doesn't parse arguments into a type, and can't prompt for a password without echoing it.
- **Some modules need all the data in memory.** `std.multipart` and `std.compress` take a whole body or a whole input.
- `std.ui` and `std.crypto` can't be imported yet (E0906).

## Built-in limits

Input from outside has limits. Past a limit a reader returns an error rather than crashing, except
`std.http.range`, which ignores the header. Containers keep working when they're full: `std.cache` and `std.http.jar`
evict something, `std.ratelimit` may refuse a key it hasn't seen, and `std.metrics` counts the rest under `_other`. Most
limits are fields of a `Limits` value that you can change. **Those marked "fixed" can't be raised.**

| Module | Default | Fixed |
|---|---|---|
| `std.json` | 96 levels, 16 MiB, 100,000 elements | 96 levels |
| `std.toml` | 64 levels, 8 MiB, 500,000 values | 96 levels, counting the document itself |
| `std.db.sql` | 8 nested groups, 200 conditions, 999 parameters, pages of 1,000 rows | 48 groups |
| `std.regex` | | 199 levels, 100,000-byte patterns, counts up to 1,000 |
| `std.csv` | 1 MiB per field, 16 MiB and 65,536 fields per record | |
| `std.compress` | 64 MiB unpacked | |
| `std.url` | 8,192 bytes, 1,000 pairs in a query | |
| `std.http` | 8 KiB per line, 16 KiB and 100 fields per head, 1 MiB per body | |
| `std.http.router` | 10,000 routes, 64 segments, 8,192-byte paths | |
| `std.http.form` | 1 MiB, 1,000 pairs | |
| `std.multipart` | 1,000 parts, 16 MiB per part, 64 MiB per body | |
| `std.cookie` | 4,096 bytes per cookie, 200 cookies per header | |
| `std.http.jar` | 50 cookies per site, 3,000 in all | |
| `std.http.redirect` | 5 redirects; never from `https:` to `http:` | |
| `std.http.range` | 16 ranges | |
| `std.cache` | 10,000 values, 64 MiB | |
| `std.ratelimit` | 100,000 keys | |
| `std.base58` | 256 bytes | |
| `std.decimal` | | 28 digits |

The nesting limits are fixed because parsing recurses once per level and a task's stack doesn't grow. `std.regex`
doesn't recurse that way; its number is just a limit.

**The segment limit of `std.http.router` is yours to raise, with care.** The default is 64, for patterns and for request
paths. Nothing stops you from raising `Limits.segments`, but the router recurses once per segment of its longest
pattern. At 512 segments the worst case was 34,551 of the 262,144 bytes a task has in a release build, and 416,279 of
1,048,576 in a debug build (both on ARM64 Linux; full table below). More than 512 was not measured.

## What was measured, and where

The limits in the table come from the source, which is the same for these modules as in 0.1.0. Each row was
tried with 0.2.0 on Linux x86-64, with one program, and the limits were where the table says.

**The other numbers in this section are of 0.1.0, unless it says 0.2.0.** They were measured on programs built by the
compiler in Rust and were not measured again. A name like tree `63b1b572`, here and below, is a commit of our
development repository, whose history isn't in this one.

**The tests of 0.2.0:**

| | Tests | Passed | Failed | Skipped |
|---|---|---|---|---|
| macOS, Apple M4 | 6,649 | 6,648 | 0 | 1 |
| Linux x86-64 server, Ubuntu 24.04 | 6,649 | 6,648 | 0 | 1 |

These are the tests of the 28 packages of the compiler and the programs of five suites in `tests/`: `run`, `native`,
`late-drop`, `fail` and `attack`. One program counts as skipped because it has nothing to build on that system.

The packages passed the checks of `tools/test-package.py`: 175 for macOS, and 186 for Linux on Ubuntu 24.04.
AddressSanitizer, UndefinedBehaviorSanitizer and ThreadSanitizer were not run on 0.2.0.

**Stack use at the deepest input allowed** (0.1.0), in bytes; for the router, at the deepest that was tried. A task has
262,144 in a release build and 1,048,576 in a debug build.

| | gcc 13.3, release | gcc 13.3, debug | clang, release | clang, debug |
|---|---|---|---|---|
| JSON, 96 levels, x86-64 | 117,679 | 216,943 | 68,031 | 372,759 |
| JSON, 96 levels, ARM64 | 113,055 | 208,983 | 69,631 | 420,079 |
| SQL, 48 groups, x86-64 | 107,631 | 196,183 | 79,199 | 241,423 |
| SQL, 48 groups, ARM64 | 107,879 | 182,599 | 80,175 | 278,471 |
| router, 512 segments, x86-64 | 26,439 | 349,407 | 42,815 | 407,415 |
| router, 512 segments, ARM64 | 34,551 | 348,975 | 43,087 | 416,279 |
| TOML, 96 levels, x86-64 | 121,247 | 189,151 | 59,599 | 244,815 |
| TOML, 96 levels, ARM64 | 114,695 | | | |
| regex, 199 levels, x86-64 | 7,511 | | | |
| regex, 199 levels, ARM64 | 7,191 | | | |

x86-64 is a Linux server, ARM64 a Linux virtual machine on an Apple M4 Mac, both measured on 2026-12-30 with `clang`
18.1. JSON, SQL and the router were measured on tree `946e7516`, TOML on `ac583225`, regex on `2d03ae0e`. Empty cells
are numbers we don't have here. Every one stays under half of the stack.

**The web and data modules under AddressSanitizer and UndefinedBehaviorSanitizer** (0.1.0), on a Linux x86-64 server on
2026-12-30, with `gcc` 13.3 and `clang` 18.1, debug and release: 119 test programs (tree `049925b4`), no bug reported in
the library. Two programs failed at first, one because it asked for more levels than are now allowed, the other because
the sanitizer needs a larger stack. Both tests were changed and then ran clean (tree `946e7516`). One of the 119 ran in
debug only.

**The whole test suite of 0.1.0**, on tree `63b1b572` on 2026-12-30, from empty build directories and with no results
carried over from earlier runs:

| | Tests | Passed | Failed | Skipped |
|---|---|---|---|---|
| macOS, Apple M4 | 631 | 616 | 0 | 15 |
| Linux x86-64 server, Ubuntu 24.04 | 595 | 581 | 0 | 14 |
| Linux x86-64 on GitHub Actions, Ubuntu 24.04, debug build of `zex` | 595 | 579 | 0 | 16 |
| Linux ARM64 virtual machine, Ubuntu 24.04, `gcc` 13.3.0 | 595 | 581 | 0 | 14 |

The totals differ because 39 tests are for macOS only and 3 for Linux only. Of the skipped ones, 13 on each system need
switches that a release doesn't have; in a build with the switches all 13 passed on macOS, on the Linux x86-64 server
and on Linux ARM64, as did four more tests that inspect the switches or use them to check more. One on each is a
measurement, and one more on macOS is a part that other tests start. The two extra ones on GitHub Actions take minutes
with a debug `zex`. That run was split into 13 jobs, and ten tests that divide up their programs count once in each of
four parts, so its logs say 609 passed. On ARM64 the tests that start `zex` itself, except those of `zex lsp`, were also
run with `clang` 18.1.3: 250 passed, none failed, 13 skipped. The macOS package passed the 194 checks of
`tools/test-package.py`; for the Linux one see "Platforms and packages".

**`tests/run` and `tests/native` under AddressSanitizer with UndefinedBehaviorSanitizer** (0.1.0), on a Linux x86-64
server (Ubuntu 24.04, `gcc` 13.3.0, `clang` 18.1.3) on 2026-12-30, tree `63b1b572`:

| | Programs | Clean | Not applicable | Reports, all known |
|---|---|---|---|---|
| `gcc`, debug | 886 | 869 | 12 | 5 |
| `gcc`, release | 886 | 863 | 16 | 7 |
| `clang`, debug | 886 | 869 | 12 | 5 |
| `clang`, release | 886 | 863 | 16 | 7 |

The reports come from eight programs in `tests/native`, and the reason for each is known. `21_1_nothing_yet`,
`21_1_odd_requests`, `25_2_thread_start` and `36_test_memory` show up in all four configurations; `21_4_out_of_memory`
in all but `clang` debug; `25_1_layout` with `clang`; `28_c_waits` with `clang` release; `28_stacks_back` with `gcc`
release. A ninth, `07_6_long_function`, is counted among the seven of `gcc` release but never ran: building it took more
than the 3,000 MB of memory allowed for the run.

**Tasks and threads under ThreadSanitizer** (0.1.0), same server, day and tree: 152 programs, each with 1, 2 and 8
workers, so 456 runs per compiler. With each compiler 453 were clean, and no run reported a race. The other three are
`37_5_signal_small_stack_tasks`, whose output differs under this sanitizer.

**0.1.0 on Linux ARM64** (the virtual machine above, tree `63b1b572`, 2026-12-30) the sanitizers only ran on 79
programs, most of them from the data and web modules. With AddressSanitizer and UndefinedBehaviorSanitizer all 79 were
clean, with `gcc` and `clang`, debug and release. With ThreadSanitizer all 79 were right with both compilers, with 1, 2
and 8 workers.

## Known limits

Where 0.2.0 runs, and what to expect of it in some special cases. This isn't a complete list. Repairs come in patch
versions (0.2.x); the command that installs Zex also updates it.

### Memory safety

- **Memory safety is not proven.** The checks are meant to make a program without `unsafe` memory safe. That's a goal,
  not an established fact. Don't describe Zex as memory safe.

### Platforms and packages

- **Linux: a package for x86-64.** The package of 0.2.0 needs glibc 2.34 at most by its symbols; not run on Ubuntu
  22.04. Debian 12, RHEL 9 and other systems were not tried either, so for all of them that number is only a guide. The
  package of 0.1.0, built on Ubuntu 24.04, passed its 198 checks on Ubuntu 22.04.
- **Linux on ARM64 has no package.** Building 0.2.0 takes a released `zex`, and the only way to one there is to build
  0.1.0 from its source, with Rust. Going on from that to 0.2.0 was not tried.
- **On Linux ARM64 a release build needs a C compiler that supports `-fstack-clash-protection`, and Ubuntu 22.04's
  `clang` doesn't.** This was seen with 0.1.0 and not tried again. `zex build --release` then stops with E1101, "the C
  compiler cannot guard the stack", rather than build without the guard. Release builds use `clang` when it's installed
  and `CC` isn't set, even next to a `gcc`. Do as the message says: use a `gcc` or `clang` that takes the flag, or point
  `CC` at one; `zex doctor` shows what was found. Seen on 2026-12-30 (tree `63b1b572`) with a package made on Ubuntu
  24.04 ARM64. It passed the 198 checks of `tools/test-package.py` there; on Ubuntu 22.04 ARM64 debug builds worked and
  every release build was refused. `CC=gcc` was not tried on that system.
- **macOS on Intel is untested.** There is no package for it.
- **The macOS package is not signed with Apple.** Browsers mark what they download, and macOS then blocks a program that
  isn't signed. If you trust the place where you got the package, and its `.sha256` was right, remove the mark
  from everything in the folder, where you unpacked it: `xattr -dr com.apple.quarantine zex-*/`. A `zex` you
  build from source has no such mark.
- **`examples/sqlite_demo` needs SQLite's development package on Linux**: `libsqlite3-dev` on Debian and Ubuntu,
  `sqlite-devel` with dnf, `sqlite` with pacman. Without it `zex` says so (E1102, E1201).
- **With Ubuntu's `umask 002`, `zex` builds in its cache.** Directories made with `mkdir` are then group-writable, and
  `zex` doesn't trust a `target` below one. `zex run`, `build` and `test` still work; the first build of a project
  prints a note saying where it builds and which `chmod` fixes it. A project directly in a home directory with mode 750
  gets no note (tried with 0.1.0 only).

### Large functions

- **Checking a very large function takes a lot of memory, and more than in 0.1.0.** `zex check` of one `main` with N
  statements `x += 1`, one run each on 2027-01-01 on a busy Linux x86-64 server:

  | Statements | 0.1.0 | 0.2.0 |
  |---|---|---|
  | 100 000 | 8.3 s, 499 MB | 9.9 s, 763 MB |
  | 200 000 | 17.2 s, 1048 MB | 23.9 s, 1654 MB |
  | 300 000 | refused | refused |

  The refusal is E0439: by default the compiler may use 2048 MB. `ZEX_MEM_MB` raises that. Split the function instead. A
  source file can be at most 4 MiB (E0215).
- **On Ubuntu, `gcc` is slow on very long functions.** The time grows faster than the square of the length. This is so
  in 0.2.0 too; the numbers are older. Measured with `zex build` of one `main` of simple statements on 2026-12-23, on a
  development tree later than this one, in a virtual machine (Ubuntu 24.04, ARM64, `gcc` 13.3; one run each, five for
  4000 lines), in seconds of CPU time: 1000 lines 1.3, 2000 lines 3.7, 4000 lines 23 to 37, 8000 lines 211. `clang` 18.1
  took 2.5 for the 4000 lines. Ubuntu's `gcc` turns on `-fstack-protector-strong` by default, and most of the time goes
  there: without it one build of the 4000 lines took 8.3 instead of 34.6. Zex doesn't turn it off, because it guards the
  stack. Split the function, or build with `CC=clang zex build`.
- **On a machine with little memory, the system may kill `gcc` while it builds a very long function.** `zex` then says
  so (E1131). Seen on 2026-12-24 on Ubuntu 24.04 with 4 GB of memory, `gcc` 13.3, in release with AddressSanitizer. The
  same workarounds apply.

### The library and the runtime

- **Removing an entry from a `Map` or `Set` does extra work**, so that lookups, inserts and iteration don't slow down
  with what was removed earlier. It weighs more in small maps than in large ones. The repository has no benchmark for
  this, so there are no numbers here.
- **`env.args()` panics when an argument isn't UTF-8**, naming the argument (exit code 101). `env.args_raw()` returns
  every argument as bytes. Files are still opened by UTF-8 names only. `zex` itself refuses such an argument with an
  error (exit code 2), even after the `--` of `zex run`.
- **Blocking calls that never return use up a fixed number of threads.** `blocking_threads` in `zex.toml` is 64: at most
  56 for `rt.blocking`, with at least 8 kept for files and host names. When all threads of one kind hang (a network
  drive that's gone, a device that doesn't answer), later calls of that kind wait until one is free. The pool doesn't
  grow by itself; raise the number for a program with many such calls.
- **A program that starts with a closed standard stream needs `/dev/null`.** This is new in 0.2.0. It opens `/dev/null`
  in place of each stream that is closed, so that the first file it opens can't take the number of standard output.
  Where `/dev/null` can't be opened, as in a container without it, such a program ends at once with `SIGABRT` and says
  nothing. Programs that start with all three streams open are not affected.
- **Use `zex bindgen` only with headers you trust.**

## New in 0.2.1

- **Version lines.** The first two numbers of a version are its line: 0.2.1 is of the line 0.2. A line gets repairs only;
  what changes the language comes in a new line. Versions are installed side by side, and `zex` is one of them.
- `zex upgrade` goes to the newest version of the line in use. `zex upgrade --line 0.3` goes to another line and
  `zex upgrade --latest` to the newest one; the version before stays. `zex upgrade --check` only says what there is.
- `zex versions` lists the installed versions, and `zex use 0.2` or `zex use 0.2.1` goes to one of them.
- These commands are for a `zex` that the install script put there. From 0.2.0, run the install line again to get to
  0.2.1. The script has `--line` and `--print-versions` too. A `zex` from the installer of macOS says where the next
  installer is.
- The macOS package is built for macOS 11 or newer; 0.2.0 needs macOS 15.5. It was tested on macOS 26.6.2. The installer
  of macOS (`.pkg`) is made from the package by `tools/pkg-macos.sh`.
- Builds of large programs start their C compilers in a better order. Building the compiler's own command, a debug build
  of 180 C files on 16 cores, took 94 s with 0.2.0 and takes 75 s.

## Repaired in 0.2.1

- The rule that every path through a lending function passes exactly one `yield` covers conditions, `group` and the
  arguments of `a?.m(x)` too (E0721).
- Ignoring a `T!` is refused also when it is inside another value, such as the result of `?.`, a list, a map or a tuple
  (E0410).
- A `T!` inside an optional can be stored in a variable and handled with `try` later, and `zex run --interp` handles it
  as a compiled program does.

## Repaired since 0.1.0

Each of these was tried with both versions on Linux x86-64 on 2027-01-01.

The language and the library:

- `with x = try …` on a value that is lent as an optional is refused (E0725). Leave out the `try`, and write `if x !=
  none { ... }` in the block.
- `pow` on `i8`, `u8`, `i16`, `u16`, `i32` and `u32` uses the whole exponent, and a negative exponent is an error for
  unsigned types too.
- A number or another copied value that `match` or `loop` takes from a `static var` keeps its value when the variable
  changes afterwards.
- `min` and `max` of floats treat -0.0 as less than 0.0, whichever comes first.
- `print` is right in a program that starts with its standard output closed.
- `fs.remove_all` is right when something else removes files in the directory at the same moment.
- A program started by `std.proc` gets every variable of the environment, also when you set one of your own.
- `@export` refuses the names of variables of the C library (E0753).
- Borrows of a `@thread_local static` across a pause of a task are refused in more cases (E0752).

Programs that now build:

- A function can be stored in a `static var` of type `(fc())?`.
- A `T?` that was compared with `none` can be used in the closure of a thread next to a value that the closure changes.
- Two `Copy` types that hold each other build.
- A `match` on a `static var` whose guard or arm changes the variable builds in more cases.

Tools:

- `zex bindgen` is stricter about which files the C compiler read, and makes nothing when that isn't clear (E1205).
- A program built on a system with a new C library, such as Ubuntu 24.04, no longer asks for that version. One with a
  task needed glibc 2.38 and now needs 2.34.
- `zex run --interp` runs programs that use `StrBuilder` or `Duration.parse`, and `examples/hexdump.zex` and
  `examples/largest.zex`. When a program starts a task or a thread, which the interpreter can't do, the message says so
  and names your line.
- `\}` is allowed in a string, next to `\{`, and `"{" + "}"`, which is one string with ` + ` in it, gets a warning
  (W0005).

## Speed

The speed of programs wasn't measured on 0.1.0 or 0.2.0 as a whole, and no such figures are published with them. What was
measured is how long the compiler takes, and the code for `%` that is new in 0.2.0.

**`zex check` of 0.2.0 takes less time and memory than that of 0.1.0 for large programs.** For small ones it takes the
same time or less, and about the same memory. Processor time and peak memory on 2027-01-01, 0.2.0 against 0.1.0, on
Linux x86-64:

| Program | Time | Memory |
|---|---|---|
| `examples/hello.zex` | 24 % less | the same |
| `examples/todo` | 2 % less | 4 % more |
| the package manager of Zex, `selfhost/cmd/pkg` | 14 % less | 15 % less |
| the interpreter, `selfhost/cmd/interp` | 17 % less | 15 % less |
| the commands of `zex`, `selfhost/cmd/zex` | 16 % less | 15 % less |

On an Apple M4 that was busy with other work (load 8), the lowest and the highest of 3 runs in which the two took turns:

| Program | 0.1.0 | 0.2.0 |
|---|---|---|
| `examples/hello.zex` | 0.070–0.080 s, 19.9–20.7 MB | 0.040–0.050 s, 15.0–16.1 MB |
| the package manager of Zex, `selfhost/cmd/pkg` | 11.46–12.65 s, 879–885 MB | 8.65–9.60 s, 798–800 MB |

For one very large function see [Large functions](#large-functions).

`%` of two floats is slower than `fmod` of the C library in most cases. On a busy machine (load 55, Linux x86-64, glibc
2.39) `1000 % 360` took 22.8 ns against 10.6 ns with gcc and 39.1 against 31.4 ns with clang, and `1e15 % 0.1` 73.7
against 10.8 ns and 84.6 against 58.7 ns. `1e300 % 360` was faster with gcc, 289 against 422 ns, and slower with clang,
307 against 101 ns. The results are the same. `fmod` made a program that was built with glibc 2.38 or later need that
version; that is gone.

## Reporting a bug

The most important kind of bug is a program that `zex` accepts and that then reads or writes memory it shouldn't; please
include the program. Please also report messages that show a control character from a file name or path, and any panic
of `zex` itself (`internal error`).
