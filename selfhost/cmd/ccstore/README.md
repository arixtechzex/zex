# cc-store

A tool for running the tests of this repository faster on macOS. It is not a part of `zex`: `zex` does not use it,
the packages do not have it, and nothing needs it. It stands in for the C compiler while the tests run and keeps the
programs that they link, so that macOS does not look at the same program again each time. It never keeps what a program
did or printed. What it knows and what it does not is written at the top of `src/main.zex`.

The file that a build makes is called `ccstore`. Build it with `--release`: it hashes the whole C compiler in `set-up`,
and each object and program afterwards.

    ccstore set-up <folder>

prints the path of the `cc` to use as `CC`.

`ccstore plan <folder>` makes another stand-in, that compiles nothing: it writes down what a program would be made of.
With it the tests can tell that a program is the one that passed before, and do not run it again. When that is right,
and when it is not done, is written at the top of `selfhost/test/suite/src/known.zex`.

The tests in `src/` are of the flags it knows. Those in `run/` drive the finished program, with the machine's C compiler:

    CC_STORE=<path of ccstore> zex test selfhost/cmd/ccstore/run
