# Zex 0.x: a preview

Zex 0.x is an open source preview of the language, under the MIT license (`LICENSE`). It comes before version 1: the
language, its library and its tools may still change in ways that break programs, and it has the known limits listed
below. Don't use it for anything where a bug costs money, data or safety.

`zex --version` prints `zex 0.1.0`.

## What's in it

- **The language.** Records, sum types with exhaustive `match`, `T?` instead of `null`, `T!` with `try` and `else`
  instead of exceptions, types with `where`, generics and interfaces, closures, `Seq`, ownership with `mut` and `own`,
  views and lending, `unsafe` blocks, and integer overflow that always stops the program. Syntax
  planned for later versions is rejected, mostly with an `E09xx` code. "Spec" below is the language specification, a
  working document that isn't in this repository.
- **The final spelling.** `fc`, `fix` and `var`; the return type after a colon; `->` in `match`; `[T]` and `{K: V}` for
  lists and maps. `zex fmt --migrate` converts `.zex` and `.zexs` files, and `zex` blocks in `.md` files, from the older
  spelling.
- **The tools.** `zex run`, `check`, `test`, `build` (also `--release`, `--pgo`, `--emit zir`), `fmt`, `lsp`, `new`,
  `clean`, `doctor`, and `explain` for every error code (also in `docs/ERRORS.md`). Packages: `zex add`, `remove`,
  `update`, `vendor`, `--locked`, `--offline`, and a `zex.lock`. `zex bindgen` reads a C header, `zex bundle` makes a
  macOS app, and `zex run --interp` runs a program without a C compiler. `zex help` lists everything.
- **The library.** Built in: lists, maps, strings, `print`. To import: `core.fmt`, `core.ops`, `core.ptr`, and `std.c`,
  `collections`, `env`, `fs`, `hash`, `io`, `math`, `mem`, `path`, `proc`, `rand`, `test`, `text`, `time` (see
  `zex explain E0906`). `std.time` covers clocks, dates and time zones.
- **Data and text.** `std.json`, `toml`, `csv`, `regex`, `url`, `html`, `decimal`, `compress` (DEFLATE and gzip),
  `base32`, `base58`, `base64`, `base85`, `hex`, `punycode`, `quoted_printable`, and `cli` for command-line tools.
- **Web building blocks, without sockets.** `std.http` reads and writes HTTP/1.1 messages. `std.http.router`, `form`,
  `jar`, `range`, `redirect`, `negotiate`, `conditional` and `date` implement the rules around them. There are also
  `std.cookie` and `multipart`; `std.db.sql` and `std.db.value` to build queries; and `std.breaker`, `cache`, `metrics`,
  `ratelimit`, `retry` and `steady`. All of these work on bytes and values: you bring the connection (`std.net`).
- **Tasks and threads.** `spawn`, `group`, `select` and channels, with cancellation and time limits (spec
  §28 to §32), and the modules `core.atomic`, `std.rt`, `std.sync`, `std.thread`, `std.par` and `std.net` (TCP and Unix
  sockets, host name lookup).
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

The limits above come from the source. The numbers in this section were measured. A name like tree `63b1b572`, here and
below, is a commit of our development repository, whose history isn't in this one.

**Stack use at the deepest input allowed**, in bytes; for the router, at the deepest that was tried. A task has 262,144
in a release build and 1,048,576 in a debug build.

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

**The web and data modules under AddressSanitizer and UndefinedBehaviorSanitizer**, on a Linux x86-64 server on
2026-12-30, with `gcc` 13.3 and `clang` 18.1, debug and release: 119 test programs (tree `049925b4`), no bug reported in
the library. Two programs failed at first, one because it asked for more levels than are now allowed, the other because
the sanitizer needs a larger stack. Both tests were changed and then ran clean (tree `946e7516`). One of the 119 ran in
debug only.

**The whole test suite**, on tree `63b1b572` on 2026-12-30, from empty build directories and with no results carried
over from earlier runs:

| | Tests | Passed | Failed | Skipped |
|---|---|---|---|---|
| macOS, Apple M4 | 631 | 616 | 0 | 15 |
| Linux x86-64 server, Ubuntu 24.04 | 595 | 581 | 0 | 14 |
| Linux x86-64 on GitHub Actions, Ubuntu 24.04, debug build of `zex` | 595 | 579 | 0 | 16 |
| Linux ARM64 virtual machine, Ubuntu 24.04, `gcc` 13.3.0 | 595 | 581 | 0 | 14 |

The totals differ because 39 tests are for macOS only and 3 for Linux only. Of the skipped ones, 13 on each system need
switches that a release doesn't have; in a build with the switches all 13 passed on macOS, on the Linux x86-64 server and
on Linux ARM64, as did four more tests that inspect the switches or use them to check more. One on each is a
measurement, and one more on macOS is a part that other tests start. The two extra ones on GitHub Actions take minutes
with a debug `zex`. That run was split into 13 jobs, and ten tests that divide up their programs count once in each of
four parts, so its logs say 609 passed. On ARM64 the tests that start `zex` itself, except those of `zex lsp`, were also
run with `clang` 18.1.3: 250 passed, none failed, 13 skipped. The macOS package passed the 194 checks of
`tools/test-package.py`; for the Linux one see "Platforms and packages".

**`tests/run` and `tests/native` under AddressSanitizer with UndefinedBehaviorSanitizer**, on a Linux x86-64 server
(Ubuntu 24.04, `gcc` 13.3.0, `clang` 18.1.3) on 2026-12-30, tree `63b1b572`:

| | Programs | Clean | Not applicable | Reports, all known |
|---|---|---|---|---|
| `gcc`, debug | 886 | 869 | 12 | 5 |
| `gcc`, release | 886 | 863 | 16 | 7 |
| `clang`, debug | 886 | 869 | 12 | 5 |
| `clang`, release | 886 | 863 | 16 | 7 |

The reports come from eight programs in `tests/native`, and the reason for each is known. `21_1_nothing_yet`,
`21_1_odd_requests`, `25_2_thread_start` and `36_test_memory` show up in all four configurations; `21_4_out_of_memory` in
all but `clang` debug; `25_1_layout` with `clang`; `28_c_waits` with `clang` release; `28_stacks_back` with `gcc`
release. A ninth, `07_6_long_function`, is counted among the seven of `gcc` release but never ran: building it took more
than the 3,000 MB of memory allowed for the run.

**Tasks and threads under ThreadSanitizer**, same server, day and tree: 152 programs, each with 1, 2 and 8 workers, so
456 runs per compiler. With each compiler 453 were clean, and no run reported a race. The other three are
`37_5_signal_small_stack_tasks`, whose output differs under this sanitizer (see "ThreadSanitizer can't judge two of the
tests").

**On Linux ARM64** (the virtual machine above, tree `63b1b572`, 2026-12-30) the sanitizers only ran on 79 programs, most
of them from the data and web modules. With AddressSanitizer and UndefinedBehaviorSanitizer all 79 were clean, with
`gcc` and `clang`, debug and release. With ThreadSanitizer all 79 were right with both compilers, with 1, 2 and 8
workers.

## Known limits

These are the bugs and gaps we know of. Each number comes with what was measured and on which tree. Trees are named by
commits of the development history, which isn't part of this repository; neither are the logs of these runs.

### Correct programs that are refused

Zex checks borrows twice: once on the syntax tree, and once on ZIR, the form that programs are built
from. The second check is there to catch what the first one misses, and in places it is too strict. Its
message then usually says the compiler has an error, and that's so. Nothing is built in that case.

- **How often.** Our set of everyday programs (not in this repository) has 224 that are correct and safe. On the code of
  2026-12-23, before tasks were added (our own single run, on an Apple M4), `zex` built 213 of them, with the right
  output, and refused 11. All 11 are refused by the second check, with `error: ZIR verify: ... while it is borrowed` and
  a line number: a value is borrowed, the borrow holds a function or is lent for changing, and the check can't prove that
  what follows is safe. The message has no error code yet. It also doesn't say that the program couldn't be proven safe,
  as opposed to being wrong.
- **Loops over a `Seq`.** Known forms:
  - a function returning `i32!` that returns from inside the loop and doesn't end in `fail`. Store the value in a
    variable, `break`, and return it after the loop. `int!` is not affected;
  - a function returning `T!` that returns from two nested loops, one of them over a generator that calls itself and
    was given something the function only borrowed. The same workaround helps;
  - a loop over a generator that calls itself and was given a `Seq`, when the body moves a value away and then leaves
    with `break`. Move the value after the loop;
  - a loop that reads a view of a value, moves the value away and then leaves with `break`;
  - in an `own fc`, a loop over a generator that calls itself, changing one variable of the closure while a view of
    another is held. Change it in a function that takes it as `mut`, or hold a copy instead of the view;
  - in a function that takes a closure `f` that may fail, a loop over a generator that calls itself, letting the error of
    `f` out of the loop, as `try f(i)` does. Collect the items into a list first and loop over that.
- **A loop over a generator that was given a `Seq` can't take a variable out and refill it.** Seen on 2026-12-30 (tree
  `63b1b572`); the cause isn't known yet:

  ```zex
  fc eat(own l: [int]): int { l.len() }
  fc same(a: Seq<int>): Seq<int> { loop x in a { yield x } }

  fc main() {
      var got = [0]
      loop x in same([1, 2].each()) {
          print(eat(own got))
          got = [x]
      }
  }
  ```

  This gives "uses `got`, whose value was taken out" or, with another generator, "moves `got` while it is borrowed to
  change it". Filling it first and using the old value afterwards is refused as well. Doing both in one step works:
  `eat(mem.replace(mut got, [x]))`, with `import std.mem`. As far as we've tried, these are not affected: a loop over
  `xs.each()`, also with `map` or `filter`; a generator given a list and no `Seq`; a variable created inside the loop.
- **A function can't store a function or interface value it was given by assigning it.** This affects every assignment of
  an `own` value that is or contains one, through a `mut` parameter or `mut self`: to a field, to a list element, or
  over the whole value. Seen on 2026-12-30 (tree `63b1b572`). The cause is known and a fix is written, but it isn't in
  this release:

  ```zex
  type Button {
      click: (fc())? = none

      pub fc on_click(mut self, own f: fc()) { self.click = own f }
  }
  ```

  This gives "a value that borrows what `f` points to goes into what `self` points to". So do `self.who = own who` when
  `who` has an interface type, `all[0] = own f`, and `self.items = own items` when `items` is a list of records holding a
  function. The workaround is to keep the function in a list and push it: make the field `click: [fc()] = []`, and in the
  method write `self.click = []` and `self.click.push(own f)`. For a list of such records, push the items one by one:
  `loop x in own items { self.items.push(own x) }`. Assigning to a `Map` key, `self.all[key] = own f`, is accepted, and
  so is assigning to a local variable.

  Can a wrong program get through here? We tried 18 that store a function or an interface value borrowing something
  that ends sooner, all 18 on this tree and 13 of them with the fix as well. All were refused. That is tried, not proved.
- **An interface value taken out of a parameter can't be passed on.** This is `fix l = mem.replace(mut t, other)`, or
  `mem.take`, where `t` is a `mut` parameter of an interface type, followed by `idle.push(own l)` into a list the
  function was given, or by returning `l`. The message is similar ("a value that borrows what `t` points to goes into what
  `idle` points to"), but the cause is a different one and the fix above doesn't help. It works with a record type
  instead of the interface, or when `t` is a local variable. Workaround: hold the value in a list and take it out with
  `pop`.
- **Some programs with views, interface values and tasks.** All of these are correct except the fourth, which breaks a
  rule:
  - a `view type` that is an `Error`, passed to a parameter of type `Error`, in a program with a `spawn` or `group`
    anywhere: "gets a result of ..., which is not `Send`". Take the view type itself;
  - a task in a `group` that uses two parts of a tuple the function only borrows, `fix (y, k) = x`, when one is an
    interface value: "a value that borrows `k` goes into what `x` points to". Pass the parts separately;
  - a task in a `group` that uses a field of a borrowed view, `h.x`, when the field is an interface value: same message.
    Pass the value itself;
  - a view as the type argument of a generic function of the program, `show<T: Named>(x: T)`, is E0727 with or without
    tasks. That's a rule, since the function could keep the value. Take the interface, `x: Named`;
  - when any file in the package has a `view type` with a `drop`: changing `xs` while a `Seq` made from it still exists,
    even if it isn't used any more, as in `fix m = xs.each()`, a loop over `m`, `xs.push(3)` (E0705). Put the `Seq` in its
    own block, or loop over `xs.each()` without naming it;
  - when any file in the package has a view with an interface that has a default body: `W<Self>` in the default body of
    another interface, when the view type `W<T>` keeps a `T` in a list, a map or a record (E0727). Write the body in each
    type.

  Two wrong programs get a message saying the compiler has an error instead of a proper error code: a
  `with allocator(a) { x }` whose value `x` is only borrowed, and a view that is an `Error`, holds a `Cell` and is used in
  another thread.
- **A program that needs too much work from the compiler is refused with E0439.** Each compiler phase has a step budget
  that grows with the size of the source (spec §1.5). Counted on 2026-12-30 with this release's `zex` on
  macOS: importing all 57 modules of `std` and `core` without calling any uses 1 % of the budget for generating code and
  32 % of the one for ownership checks, which also look at the library. The largest program we tried, 35 library test
  programs in one package (190 KB, 53 modules), uses 67 % of the first and 24 % of the second, and builds. No program in
  this repository that is meant to be correct is refused for this.

### Memory safety

- **Memory safety is not proven.** The checks are meant to make a program without `unsafe` memory safe. That's a goal, not
  an established fact: the review and attack rounds before this release found memory bugs, which were fixed, and no
  round has yet shown that there are none left. Don't describe Zex as memory safe.
- **The second borrow check has known gaps.** It has a rule that a value holding a borrow must not stay in memory that
  lives longer than what it borrows from. Its list of what can hold a borrow isn't assumed to be complete, and some gaps
  are known. It also doesn't always follow the parts of a value separately when one was moved out and the rest wasn't.
  In those places it won't catch a mistake of the first check.
- **AddressSanitizer was only run on Linux, and it only sees what the tests do.** On 2026-12-24 the programs of
  `tests/run` and `tests/native` (519) were built with it and with UndefinedBehaviorSanitizer and run on Linux ARM64 in a
  virtual machine (tree `c7803f6`), debug and release, with `clang` 18.1.3 and `gcc` 13.3.0. No run reported an access to
  memory that isn't there or no longer there. With `clang`, 483 programs finished without any report in debug and 477 in
  release; 20 use modules that `zex` didn't have at the time, and 11 (16 in release) don't apply to such a run. The rest:
  - three leave memory behind: arena blocks that the test doesn't give back, values kept in a cycle on purpose, and what
    a thread put in a `@thread_local static`, which is never freed, not even when the thread ends;
  - one asks for more memory than there can be, on purpose, which gives a warning;
  - one has C calling a Zex function through a pointer whose type is spelled differently in C (`clang` only; the results
    are right; see "C function types" below);
  - one brings its own `malloc` and doesn't start with AddressSanitizer in release. A C program with the same `malloc`
    and no Zex doesn't either.

  On ARM64 `gcc` 13.3 misses pointers into the stack of a returned function once that function has been called often, so
  only the `clang` runs count for that kind of bug. `07_6_long_function` couldn't be built with `gcc` in release: the
  machine has 4 GB of memory, and `gcc` needs more.

  Both sets ran again with both sanitizers on Linux x86-64 on 2026-12-30, including programs that use the web and data
  modules. Only known programs were reported; see "What was measured, and where".
- **UndefinedBehaviorSanitizer found nothing, but it only finds some bugs.** `tools/ubsan.sh` built and ran `tests/run`
  and `tests/native` with it on 2026-12-23 (tree `e5cdfb2`, macOS, Apple M4). Of 509 programs 479 ran, with no report. The
  other 30 say nothing: 20 couldn't be built because they use modules `zex` didn't have at the time, and 10 are programs
  that `zex` has to refuse. It looks for things like misaligned reads. It doesn't see a use after free, so it's no
  substitute for AddressSanitizer. Nor did it check the types of functions called through pointers (see "C function
  types"): Apple's `clang` on ARM64 accepts that flag and does nothing, which the script now says. The Linux runs of
  2026-12-30 included this sanitizer too.
- **On macOS a program built with `-fsanitize=address` or `-fsanitize=thread` may not start.** `ZEX_CFLAGS` accepts both
  flags. Measured on 2026-12-26 on one machine (Apple M4, macOS 26.6.2, Apple `clang` 17.0.0, SDK 15.5) with a C program
  that just returns 0 and has no Zex in it: with `address` it hangs before `main`, with `thread` it segfaults before
  `main`. In both cases the sanitizer's library calls the system while initializing, and the system calls back into the
  library before it's ready. So the problem is between the toolchain and that macOS version, not in the code Zex
  generates. Use a toolchain made for your macOS version; we haven't tried another one here. That `clang` refuses
  `-fsanitize=leak` on this system (E0805), and `-fsanitize=undefined` works. We run AddressSanitizer and
  ThreadSanitizer on Linux.
- **ThreadSanitizer can't judge two of the tests.** Under it, a signal handler doesn't run on the stack the program set
  aside for signals; a C program without Zex shows the same (`gcc` 13.3 and `clang` 18.1, Linux ARM64, 2026-12-25). So
  `tests/native/37_5_signal_small_stack_tasks.zex` prints something else there, in 15 of 15 runs with each compiler;
  without a sanitizer and with AddressSanitizer it is right in 15 of 15. `tests/native/28_stacks_back.zex` is skipped
  under ThreadSanitizer, because the memory it would measure is the sanitizer's.
- **With AddressSanitizer a task may need a larger stack.** Tasks have 256 KB unless `zex.toml` says otherwise. In release
  with `gcc` 13.3 and AddressSanitizer, each call of the recursive function in `tests/native/28_stacks_back.zex` takes
  1,616 bytes; 161 calls leave less than 2 KB, and the test ends with
  `panic: stack overflow in task 101; raise [runtime] stack` (Linux x86-64, 2026-12-25). It passes with `stack = "1mb"`
  in `[runtime]`, and with `clang`. Without a sanitizer it passes with both: there `gcc` makes a 6,272-byte frame where
  `clang` makes one of 1,064, but fits several calls, four to six on average, into each.

### Platforms and packages

- **Linux: a package for x86-64, tried on Ubuntu only.** `tools/package.sh` built it on Ubuntu 24.04 on 2026-12-30 (tree
  `63b1b572`), and it passed the 198 checks of `tools/test-package.py` on Ubuntu 22.04. It needs glibc 2.34 or newer.
  Debian 12, RHEL 9 and other systems were not tried, so for them that number is only a guide. There is no ARM64
  package, because it couldn't make release builds on Ubuntu 22.04 (next entry): build `zex` from source, as described in
  `README.md`.

  Earlier runs: on Linux ARM64 (Ubuntu 24.04, virtual machine) on 2026-12-24 (tree `c7803f6`), of 527 tests 510 passed,
  12 were skipped (they need switches a release doesn't have) and 5 failed. Four of the five failed on every system,
  because they use modules `zex` didn't have at the time. The fifth was a bug in the test: a `zex lsp` test took its files
  in directory order, which is different on Linux, and so tried fewer correct programs than it means to. It now sorts
  them, and the `zex lsp` tests all passed on Linux the same day, three times with different random edits (tree
  `dc9e2d3`). On 2026-12-25 `tools/package.sh` made an ARM64 package on Ubuntu 24.04 that passed the 198 checks there
  (tree `5d02d4d`); it was not released. On Linux x86-64 (Ubuntu 24.04, `rustc` 1.100.1) on 2026-12-26, with the compiler,
  library and runtime of tree `717be035`, 578 tests passed, none failed and 14 were skipped. That run doesn't include the
  `zex lsp` tests that wait for its answers (`m5_lsp`).
- **On Linux ARM64 a release build needs a C compiler that supports `-fstack-clash-protection`, and Ubuntu 22.04's `clang`
  doesn't.** `zex build --release` then stops with E1101, "the C compiler cannot guard the stack", rather than build
  without the guard. Release builds use `clang` when it's installed and `CC` isn't set, even next to a `gcc`. Do as the
  message says: use a `gcc` or `clang` that takes the flag, or point `CC` at one; `zex doctor` shows what was found. Seen
  on 2026-12-30 (tree `63b1b572`) with a package made on Ubuntu 24.04 ARM64. It passed the 198 checks of
  `tools/test-package.py` there; on Ubuntu 22.04 ARM64 debug builds worked and every release build was refused. `CC=gcc`
  was not tried on that system.
- **macOS on Intel is untested.** There is no package for it; build from source.
- **The macOS package is not signed with Apple.** Browsers mark what they download, and macOS then blocks a program that
  isn't signed. If you trust the place where you got the package, and its `.sha256` was right, remove the mark from `zex`
  alone, in the folder where you unpacked it: `xattr -d com.apple.quarantine zex-*/zex`. A `zex` you build from source has
  no such mark.
- **`examples/sqlite_demo` needs SQLite's development package on Linux**: `libsqlite3-dev` on Debian and Ubuntu,
  `sqlite-devel` with dnf, `sqlite` with pacman. Without it `zex` says so (E1102, E1201).
- **With Ubuntu's `umask 002`, `zex` builds in its cache.** Directories made with `mkdir` are then group-writable, and
  `zex` doesn't trust a `target` below one. `zex run`, `build` and `test` still work; the first build of a project prints
  a note saying where it builds and which `chmod` fixes it. A project directly in a home directory with mode 750 gets no
  note. Tried on 2026-12-23 on Ubuntu 24.04 (ARM64, virtual machine).

### Large functions

- **Checking a very large function takes a lot of memory.** `zex check` of one `main` with N statements `x += 1` (our own
  runs, one each, on 2026-12-22, Apple M4, on the code of this release before its last changes): 100 000 statements 1.2 s
  and 643 MB, 200 000 statements 2.4 s and 1126 MB; 300 000 went over 2048 MB in 3.3 s and were stopped there. A source
  file can be at most 4 MiB (E0215).
- **On Ubuntu, `gcc` is slow on very long functions.** The time grows faster than the square of the length. Measured with
  `zex build` of one `main` of simple statements on 2026-12-23, on a development tree later than this one, in a virtual
  machine (Ubuntu 24.04, ARM64, `gcc` 13.3; one run each, five for 4000 lines), in seconds of CPU time: 1000 lines 1.3,
  2000 lines 3.7, 4000 lines 23 to 37, 8000 lines 211. `clang` 18.1 took 2.5 for the 4000 lines. Ubuntu's `gcc` turns on
  `-fstack-protector-strong` by default, and most of the time goes there: without it one build of the 4000 lines took 8.3
  instead of 34.6. Zex doesn't turn it off, because it guards the stack. Split the function, or build with
  `CC=clang zex build`.
- **On a machine with little memory, the system may kill `gcc` while it builds a very long function.** `zex` then says so
  (E1131). Seen on 2026-12-24 on Ubuntu 24.04 with 4 GB of memory, `gcc` 13.3, in release with AddressSanitizer. The same
  workarounds apply. `zex` recognizes this only from `gcc`'s English output. With a `gcc` in another language, or behind a
  wrapper that only passes on the exit status, as some compiler caches may, it still says "internal error" and "a bug in
  zex". `LC_ALL=C zex build` shows the real reason with such a `gcc`.

### The library and the runtime

- **A `const` can change when an operator of your own type computes it.** The compiler accepts a `const` whose value comes
  from an operator or a comparison that the program defines itself (`add`, `neg`, `eq`, `compare`, `contains` and the
  like), and computes it again at each use. If that function isn't pure, two uses of the same `const` can differ. Memory
  stays safe. Compute such a value once in `main` and pass it on. The fix comes after 0.1.0. This prints two different
  numbers:

  ```zex
  import core.ops.{Add}
  import std.rand

  type Dice: Add<int, int> {
      sides: int
      fc add(self, rhs: int): int { rand.int(0..self.sides) + rhs }
  }

  const ROLL = Dice(sides: 1_000_000) + 1

  fc main() { print("{ROLL} {ROLL}") }
  ```

- **A time limit in the middle of a line loses the part that had already come.** When `time.timeout` or a cancellation
  stops `io.read_line` while a line has only arrived in part, that part is dropped without an error, and the next
  `io.read_line` returns the rest as if it were a whole line. `BufReader.read_line` does the same, and by its code so
  does `read_until`. It mostly concerns pipes and connections, because a terminal sends whole lines. After a time limit, treat
  the input as broken: stop reading from it, or close the connection. A fix for `io.read_line` comes after 0.1.0. Tried on
  2026-12-30 on macOS, debug and release. To see it, put this in `line.zex`, run `zex build line.zex`, and then
  `(printf 'ab'; sleep 1; printf 'c\n') | target/debug/line`. It prints `timed out` and `c`; the `ab` is gone:

  ```zex
  import std.io
  import std.time

  fc main() {
      fix first = time.timeout(300ms, fc(): str! { io.read_line() else "the end" }) else { err.message() }
      print(first)
      print(io.read_line() else "the end")
  }
  ```
- **Removing an entry from a `Map` or `Set` costs more than it used to.** Lookups, inserts and iteration no longer slow
  down with what was removed earlier; the price is a fixed amount of work per removal. When the author of the change tried
  it, removals took longer, more so in small maps than in large ones, and so did iterating over or `clear`ing a map that
  had lost half its entries. For adding and searching, the trial couldn't tell a difference from noise. The repository has no
  benchmark for this, so there are no numbers here.
- **`env.args()` panics when an argument isn't UTF-8**, naming the argument (exit code 101). `env.args_raw()` returns every
  argument as bytes. Files are still opened by UTF-8 names only. `zex` itself refuses such an argument with an error (exit
  code 2), even after the `--` of `zex run`.
- **Programs started by `std.proc` inherit files that Zex didn't open.** Tried on 2026-12-24 on macOS and Linux ARM64,
  debug and release: files opened by `std.fs` and pipes to other programs don't reach the new program. A file that C code
  opened without `O_CLOEXEC` does, and so does one the program itself was started with (`3<file` in a shell). In C, open
  files with `O_CLOEXEC`, and close what the new program shouldn't have before starting it.
- **Some error messages copy the whole input.** Messages of `std.fs`, `std.io`, `std.path` and `std.env` show at most 64
  characters of a path or name. Others still copy all of it, so a server that logs them can be made to log megabytes:
  `parse`, `to_int` and `to_f64`, a missing map key, a failed `where` constraint, and the program name in `std.proc`.
  Truncate such messages before logging them. To see it, put this in `long.zex` and run `zex run long.zex | wc -c`, which
  prints more than 1 000 000:

  ```zex
  fc main() {
      fix n = "x".repeat(1_000_000).to_int() else {
          print(err.message())
          return
      }
      print(n)
  }
  ```
- **A program stopped while it starts at a `unix:` address blocks others from starting there.** Zex programs take turns
  at this: `net.listen` briefly locks the directory of the socket. If a program is stopped at that moment (`SIGSTOP`, a
  debugger), or any other program holds a lock (`flock`) on that directory, every `net.listen` in it fails after 1 s, even
  for an unused name: "another program is starting there, or keeps the folder locked; try again". It works again once
  that program continues or exits, since the system then releases the lock. In a directory everyone can read, such as
  `/tmp`, any user can hold the lock, so give each service its own. The service needs read permission on it, or
  `net.listen` fails there.
- **At a `unix:` address only Zex programs take turns.** The socket of a server that is just starting looks dead for a
  moment, inside the system's `bind` call. When a non-Zex program starts at the same address as a Zex one, the Zex one looks
  twice, 5 ms apart, before it removes the file. That the other program's `bind` never takes longer than that is not
  proved.
- **What a thread puts in a `@thread_local static` is not dropped when the thread ends.** Its `drop` doesn't run, and the
  memory, file or lock it holds is not released. With a `static var`, set it to an empty value (`none`, `[]`) before the
  thread ends.
- **Blocking calls that never return use up a fixed number of threads.** `blocking_threads` in `zex.toml` is 64: at most 56
  for `rt.blocking`, with at least 8 kept for files and host names. When all threads of one kind hang (a network drive
  that's gone, a device that doesn't answer), later calls of that kind wait until one is free. The pool doesn't grow by
  itself; raise the number for a program with many such calls.
- **`zex test` may count a test without showing its line.** This happens when a thread left over from a test ends the
  program from C (`_exit`, `abort`) while the result is being written, or when C holds the stdout lock at that moment and the
  program ends. The totals are right, `zex test` says after which test the program ended, and it exits with 1, except
  when that was the last test and C ended the program with 0. The exit status in that message is the one the system
  reports: if two threads end the program at once, it may be the second one's. In the reason of a failed test it is
  always the first one's.
- **One task test once ran over its time limit, and we don't know why.** On 2026-12-25, during a full test run on Linux
  ARM64 (a virtual machine with 4 processors, `gcc` 13.3), `tests/native/30_2_leases.zex` was stopped after 60 seconds. It
  cancels tasks that acquire and release a `Mutex`. On its own right afterwards it took 10.7 seconds including the build.
  It then ran 1,956 times in 15 minutes, debug and release, with 1, 2 and 8 workers: always with the right output, and in
  at most 5.0 seconds. The machine was much busier when it was stopped than in those runs, so they show neither that load
  was the cause nor that it wasn't. We read through the steps of `Mutex` and found no lost wake-up.
- **C function types: a C library built to check the types of the functions it calls may stop at a Zex function.** This
  concerns C code built with `clang -fsanitize=function` (part of `-fsanitize=undefined`), `-fsanitize=cfi-icall` or
  `-fsanitize=kcfi`, and only when it calls back into Zex through a pointer. Ordinary builds don't check, and aren't
  affected. The C that Zex generates spells some types differently from a C program (`const` behind a pointer, `char *`,
  `long long`, enums, record names), though they're passed the same way. Tried on 2026-12-24 with Apple's `clang`, both
  sides built with the same flag: `-fsanitize=function` reported the call (for x86-64), and `-fsanitize=kcfi` stopped the
  program (on ARM64). With `kcfi` in the library alone the program was stopped too, even when the types matched: Zex's
  code would have to be built with that flag, and `zex` refuses the `cfi` flags (E0805). `cfi-icall` was not tried.

  The same shows up inside a single program built with `clang -fsanitize=undefined`. An `extern` declaration in Zex has no
  `const` for pointers, so a Zex function passed to C as a callback can't have the type `bsearch` and `qsort` ask for,
  `int (*)(const void *, const void *)`. By the letter of the C standard the two types are incompatible; on every system
  Zex builds for, both are called the same way. Two test programs are reported for this and nothing else: `25_1_layout` (a
  record and an enum with other names in C), and `28_c_waits` in release, where glibc's header puts the code of `bsearch`
  into the program itself (2026-12-25, Linux x86-64, `clang` 18.1.3, tree `5299d8d`).
- **The sources in `lib/` aren't formatted with `zex fmt` yet.**

## Fixed shortly before this release

Bugs in the compiler and the runtime that were found while this release was being prepared, and are not in it:

- **A `return` from a loop over a sequence inside a closure was refused.** This hit correct closures with a loop over a
  `Seq`, such as the ones `split`, `lines` and `each` return, that used an outside variable in the loop or were passed to
  a function such as `map`, and returned a `str` or another owning value from the loop. They ended with
  `internal: the ownership check let through a borrow that does not hold`, and so did `Lend<T>!` functions with such a
  loop. One bug was in the second borrow check. It also made that check miss some wrong programs of this form; the first
  check refuses the ones we found (`tests/zir_borrow/seq_closure_view_then_change.zex`), so no wrong program is known to
  have been built. The other was in inlining: such a closure now stays a function, called once per element.
- **A function returned by name was refused.** `fc pick(): fc(int): int { plus }`, where `plus` is a function of the
  program, ended with the same message. So did returning a list, a record, a `T?` or a `T!` containing such a function,
  `push`ing one into a list, and an `own fc` using a variable that holds one.
- **A panic in a function called back by C from a task didn't end the program.** Spec §23 says it does.
  Instead only the task ended, as after any panic, and the program went on: none of the function's `drop`s or `defer`s
  ran, and the C code in between was abandoned with whatever it held. It depended on where the stacks of the task and its
  thread were; it happened in every run we made, on macOS (ARM64) and Linux (ARM64). With AddressSanitizer on Linux most of
  these programs crashed or stopped with a report instead. Only development trees of 2026-12-25 had this, from the day
  tasks were added. Now the function's clean-up runs, both messages are shown and the exit code is 101.
  Fixed along with it: a panic in a thread created by C ended the program without the clean-up, and when a clean-up
  panicked too in a task, only the second message was shown.
- **A panic inside `time.timeout` or `rt.blocking` during clean-up, while another panic was in progress, ended the program
  with SIGABRT.** Spec §17 asks for both messages, the line "abort: a second panic during clean-up" and exit code 101. That
  line was missing, the shell showed 134, and in a task nothing was shown at all. It now behaves as §17 says. In the same
  area: `test.expect_panic` in a task returned an empty string instead of the message, mistook the end of a time limit for
  a panic, and during clean-up showed its message in place of the one in progress. On the main thread, too, the message was
  lost when a clean-up run by the caught panic used `test.expect_panic` itself. Every `zex` built from source has this from
  commit `8743a63d` (2026-12-25) up to the commit of this entry.
- **Threads created by C that panicked at the same moment in a test corrupted the test program's memory.** Each freed the
  test's message and wrote its own, without a lock, so `zex test` showed pieces of several messages, or that a signal ended
  the program. Now the first one is shown, whole. Only `zex test` was affected. Three more places where threads shared
  runtime memory without a lock were fixed too: region reports kept by several tasks at once (one could be lost), the
  report at the end of a `mem.Tracking` whose blocks others were still giving back, and the environment, which the runtime
  read for its settings while another thread could be in `env.set`.
- **Your own allocator (`unsafe mem.Allocator`) may be called by two threads at once.** The documentation of `Allocator`
  said no call runs while another one does. That holds for calls through one `with allocator(a)`. When two are active on
  one allocator, nested, with a copy of the value, or in two tasks when the type is `Send`, any two calls can overlap:
  `free` while the other allocates, or two `alloc`s. This was always so; only the documentation is new. In a program with
  tasks or threads such a type has to lock what it changes. The allocators in `std.mem` aren't affected; `mem.FixedBuffer`
  now has its own lock, which takes 32 more bytes of the buffer in such a program.
- **A view passed as an interface value was refused next to a task.** `show(view)` with `fc show(x: Named)`, and
  `with allocator(mem.FixedBuffer(mut buf))`, gave E0727 at a line in `lib/` when the program also had a task, a thread or
  `mem.rehome`. Both are accepted now.

## Speed

No speed figures were measured on this release, and none are published with it.

## Reporting a bug

The most important kind of bug is a program that `zex` accepts and that then reads or writes memory it shouldn't; please
include the program. Please also report messages that show a control character from a file name or path, and any panic
of `zex` itself (`internal error`).
