# The Zex compiler

This is the compiler of Zex, written in Zex: lexer, parser, checker, ownership, ZIR and its steps, C, and the call of the C
compiler. It is what the packages contain since 0.2.0. Zex 0.1.0 had a compiler written in Rust, and this one started as
a translation of it, part by part.

It carries `lib/`, `runtime/` and `docs/ERRORS.md` inside: `cmd/embed` puts them into the source, as `src/embed.zex`, which
is made and not in the repository.

## Building it

You need a C compiler, clang or gcc, and a released Zex; 0.1.0 was used so far. The sources use only what the last release
knows, so that it can build them. From the top of the repository:

```bash
bash selfhost/build.sh "$(command -v zex)" --release --whole
```

A release build of it is one C file, for which `clang` takes one processor and about 2 GB of memory. Debug builds need less
of both: leave `--release` out.

## The `zex` that is shipped

`cmd/zex` has every command but `zex run --interp`; `zex lsp` and `zex bindgen` start `zex-lsp`, which has to be beside it.
`cmd/whole` makes what is in a package: `zex` with the interpreter inside, and `zex-lsp`. `--whole` builds both too:

```bash
bash selfhost/build.sh "$(command -v zex)" --release --whole
```

The order matters. Zex 0.1.0 builds `cmd/zex`, which needs nothing that it doesn't have. The language server, and its
tests, need `thread.spawn_sized`: a check recurses as deep as the limits of the compiler allow, and a thread of the usual
8 MiB runs out of stack before that. So the `zex` that was just built builds `cmd/whole`.

In a package, `zex-interp`, `zex-fmt` and `zex-pkg` are links to `zex`, and `zex-bindgen` to `zex-lsp`. Under each of these names
it takes the arguments of that command alone: `zex-fmt a.zex` is `zex fmt a.zex`. `zex` itself doesn't need the links, and
`zex doctor` says which are missing. `zex-lsp` has the commands that start threads. With the language server inside,
`zex check` of a small program took 6 to 12 % longer.

## It builds itself

```bash
bash selfhost/fixpoint.sh "$(command -v zex)" --release
```

This makes the compiler three times: A by the Zex you name, B by A, and C by B. B and C have to write the same C for the
compiler, and to be the same program, byte for byte.

For 0.2.0 it did, as release builds started with the released 0.1.0: on macOS with Apple silicon and on Linux x86-64
(Ubuntu 24.04, clang 18), on 2027-01-01. The C of A, B and C was the same too.

## Testing it

The tests of a package are beside its code. Those in `test/` run a finished `zex`, which they find by its full path:

```bash
ZEX_TEST_ZEX="$PWD/selfhost/cmd/whole/target/release/zex" zex test selfhost/test/commands
```

`test/suite` builds a program that runs the programs of `tests/` and compares what they print, and `test/borrow` one for the
programs that the ownership check has to accept or refuse.

For 0.2.0, on 2027-01-01, these passed: on macOS the tests of the 28 packages here, 767 tests, and on Linux x86-64 those
of 27, 733 tests, without `cmd/lsp`. The suites `run`, `native`, `late-drop`, `fail` and `attack` on both, 5,881
programs. `test/borrow` in all its parts on Linux, 12,653 programs, and its part `library` on macOS, 48 programs.

## Where things are

| Folder | What |
|---|---|
| `cmd/zex/` | the program: the command line, `build`, `run`, `check`, `test` |
| `cmd/whole/` | what is shipped: `zex` with the interpreter inside, and `zex-lsp` with the language server and `zex bindgen` |
| `cmd/embed/` | writes `src/embed.zex` from `lib/`, `runtime/` and `docs/ERRORS.md` |
| `cmd/zex_dev/` | the same program with commands that print what each part gives, for the tests; never shipped |
| `src/` | the compiler as a library: from the source to the checked program, the lowering, the call of the C compiler |
| `back/` | ZIR, the steps on it, the generator of C |
| `base/` | what both use |
| `pe/` | writes a program file for Windows x64 from machine code; nothing uses it yet |
| `sys/` | the functions of the system that `std` does not have, some of them in C (`sys/c/`) |
| `test/` | the tests that run a finished `zex`, or need more of the compiler than one module: `kit` is what they share |
| `tools/` | `unitab.rs` prints the two tables about characters |
