# The Zex compiler, written in Zex

This package is a second compiler for Zex. It is a translation of the compiler in Rust (`compiler/`), part by part, and
it can build itself. The compiler that is released is still the one in Rust: use that one for your programs.

It goes the whole way from the source to an executable: lexer, parser, checker, ownership, ZIR and its steps, C, and the
call of the C compiler. It needs the C compiler, as `zex` does.

## Which Zex it knows

The language of 0.x without tasks and threads, and the library as it was then, which is in `lib-0x/`.
The compiler in Rust has gone on since then. It has, and this one has not:

- `spawn`, `Task`, `Channel`, `select`, `group`, `Send`, and the scheduler with `[runtime]` in `zex.toml`;
- the modules `core.atomic`, `std.net`, `std.par`, `std.rt`, `std.sync`, `std.sync_map`, `std.thread` and `std.time`: an
  import of one is the error E0906 here;
- the errors E0752, E0850 to E0859 and E1131, and E0728 for a view of a `@thread_local static` that leaves its
  function: this compiler accepts such a program;
- what was changed in the other modules since then, for example in `std.proc`, and in the runtime.

Its messages spell a type the older way: `List<int>` where the compiler in Rust writes `[int]`.

It is written in the Zex it knows, so both compile it.

## Building it with itself

From the top of the repository, on macOS (Apple silicon) or Linux (ARM64), the two systems where this was done. It needs
Python 3, for the script that puts the library into the source.

```bash
cargo build --release
```

```bash
bash selfhost/build.sh "$PWD/target/release/zex" --release
```

```bash
ZEX_TARGET_DIR=selfhost/target/again selfhost/target/release/selfhost build --release selfhost
```

The second command makes the compiler with the one in Rust, the third makes it again with itself. A release build of it is
one C file of 45 MB, and the C compiler needs a lot of memory for it: `clang` had 2.7 GB on macOS, and the whole build
3.5 GB, in 74 s on an Apple M4. On a machine with 8 GB or less make debug builds, which stayed under 3 GB: leave
`--release` out of the second and the third command, and write `selfhost/target/debug/selfhost` in the third.

Whether the compiler that made itself writes the same C as the one that Rust made:

```bash
bash selfhost/fixpoint.sh "$PWD/target/release/zex"
```

It uses debug builds, which write that C slowly: allow half an hour. With `--release` after the path it takes a few
minutes, and the memory above.

## What was measured

**You can check these yourself.**

| What | Result |
|---|---|
| `zex check selfhost`, by the compiler in Rust of this repository | no error; the test `the_compiler_in_zex_is_a_program` looks at it |
| `fixpoint.sh` on macOS, ARM64 | the C of itself by N0 (built by Rust) and by N1 (built by N0) is the same, 102,148,990 bytes, sha256 `5e92e2a1ec0b753cfc971bcb2f3d8f41099fd6e705907190542c68ce9a8227bc` |
| `fixpoint.sh --release` on Linux, ARM64, `gcc` 13.3, in a virtual machine | the same, 102,194,899 bytes, sha256 `4ec1e5d4fc12d2da067ae8dd044e32e7fee3f55ea84bbfec84695f3466942878` |
| The files of `lib-0x/` | `lib-0x/check.sh`: the sums, and where the history has the commit, the bytes |

**These you cannot check with this repository.** They were measured with scripts and commands that are not in it, on the
branch where this package was written, against the compiler in Rust of that time. They are about that compiler and Zex 0.x,
not about the one that is released with this file.

| What | Result |
|---|---|
| C of 574 programs and packages, debug and release, by the compiler that built itself and by the one in Rust, on macOS (ARM64) and on Linux (ARM64, a virtual machine) | on each: 542 the same byte for byte, 0 differ, 32 that neither gives C for |
| C of 26 more with their tests, macOS | 24 the same byte for byte, 0 differ, 2 that neither gives C for |
| `check` on the 5,065 programs and packages of `tests/fail`, `tests/zir_borrow` and `tests/attack`, macOS | the same messages and the same exit code for each |
| 21 examples, debug and release, built with both and run, macOS | the same output and exit code in all 42 cases |
| Programs of `tests/run`, built with it and run, on macOS and on Linux | on each: 54 of 56 print what they should, one needs a module that cannot be imported yet, one has no `main` on purpose |
| 1,576 faults planted one at a time in 22 files of `back/src` (the borrow check of the ZIR, the verifier, the steps on it), each taking one term out of a condition, before the last changes | the comparison sees 803; it does not see 773 |

The same C also means the same faults: what is known of those is in `docs/RELEASE-0.x.md`. These numbers show that the two
agree on these programs. They do not show that either is right, or that they agree on every program.

Of the 773 planted faults that were not seen, 495 are in code that some program reaches, with the same output on up to 8
programs each; for 278 no program makes the condition come out otherwise. A fault of these kinds in the version in Zex
would not have been found by the comparisons above.

## What is not here

- The commands `test`, `fmt`, `lsp`, `new`, `clean`, `doctor`, `explain`, `add`, `remove`, `update`, `vendor`,
  `bindgen` and `bundle`; `--interp` and `--pgo`. Each says that it is not in this version, with exit code 70.
- Packages from a git repository, and `zex.lock`. Packages with `path` work.
- It was not run on x86-64.
- It is slower to build than it should be, because a release build is one C file.

## Where things are

| Folder | What |
|---|---|
| `src/` | from the source to the checked program, the lowering, the command line |
| `back/` | ZIR, the steps on it, the generator of C |
| `base/` | what both use |
| `lib-0x/` | a copy, on purpose, of the library, the runtime and the explanations of the errors as they were then, which it carries |
| `c/` | the few functions of the system that it needs |
| `tools/` | `embed.py` writes `src/embed.zex` from `lib-0x/`; `unitab.rs` prints the two tables about characters |
