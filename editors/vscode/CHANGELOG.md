# Changelog

## 0.3.0

- The spelling of Zex decided in December 2026: `fc` and `fix` in place of `fn`
  and `let`, results after `:` (`fc f(x: int): int ! E`), `->` in the arms of
  `match`, and the types `[T]` and `{K: V}`. The colours, the snippets and the
  suggestions follow it. `fn`, `let` and `=>` are coloured as errors, as the
  compiler has them. It needs a `zex` of that spelling.
- Snippets: `fc`, `pfc`, `fcf` and `fix` in place of `fn`, `pfn`, `fnf` and
  `let`; new are `fce`, `fixelse`, `list` and `map`.
- Without `zex`, the suggestions after `import` are the modules of `std` of
  today, the same as with it: `std.cli`, `std.http.router`, `std.base64` and more.
- The licence (MIT) is in the package.
- A very long line of opened brackets no longer takes the colours long.

## 0.2.3

- The icons of `.zex` files are smaller, the size of other languages' icons on
  the tabs. They are the Z alone, about two thirds of the box, with no square
  behind it: `#3DDC84` in a dark theme, `#12A150` in a light one.

## 0.2.2

- The new logo: a green Z with a lightning bolt through it (`#3DDC84`) on a
  dark rounded square (`#0D1117`), in place of the purple Z.

## 0.2.1

- An icon for `.zex` files and for the extension.

## 0.2.0

- The first version: the grammar, language configuration and snippets, plus a
  client of `zex lsp` with no npm package. It covers completion, hover,
  signatures, definition, references, symbols, rename, inlay hints,
  formatting and diagnostics.
