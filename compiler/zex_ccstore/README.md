# cc-store

A tool for running the tests of this repository faster on macOS. It is not a part of `zex`: `zex` does not use it,
the packages do not have it, and nothing needs it. It is off unless you ask for it:

    tools/run-tests.py --cc-store target/cc-store

It stands in for the C compiler while the tests run and keeps the programs that they link, so that macOS does not look
at the same program again each time. It never keeps what a program did or printed. What it knows and what it does not
is written at the top of `src/main.rs`.

`cc-store plan <folder>` makes another stand-in, that compiles nothing: it writes down what a program would be made of.
With it the tests can tell that a program is the one that passed before, and do not run it again:

    tools/run-tests.py --known-runs ~/.cache/zex-known-runs

When that is right, and when it is not done, is written at the top of `compiler/zex_cli/tests/common/known.rs`.
