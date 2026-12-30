# The library of Zex 0.x, as it was

These files are a copy on purpose, not the library of this repository (that is `lib/` and `runtime/` at the top). The
compiler in `selfhost/` knows Zex 0.x without tasks, and it carries the library, the runtime and the explanations of the
errors of that language: those of the commit `1b6e5cf`, byte for byte. Do not change them here, and do not take a repair of
`lib/` over by itself: with other files the compiler makes another C than the one that was compared.

`modules.txt` has the names of the modules and their order. `SHA256SUMS` has the sum of each file. `check.sh` looks at the
sums, and at the commit too where the history of the repository has it.
