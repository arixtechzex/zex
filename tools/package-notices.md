# Third-party code and data

Zex is under the MIT license, see `LICENSE`. This file goes into every package as `THIRD-PARTY.md`. It lists the parts of
a package that build on other people's work: where they come from, their licenses, and the notices that must go with them.

The compiler is written in Zex and uses no package of anybody else.

## Parts that need a notice

| Part | Where | Source | License |
|---|---|---|---|
| Unicode 18.0.0 character tables: letters, upper case, lower case | `lib/core/unicode.zex` | generated from `char` in the Rust standard library, which is based on data of Unicode, Inc. | Unicode License v3, full text at the end of this file |

The Unicode tables also end up in programs built with Zex that use functions such as `upper`, `lower` or `is_alpha`. The
additional permission in `LICENSE` only covers the parts that belong to Zex; it doesn't replace the Unicode license.

## Published algorithms

Written for this project after the published algorithms; no source file of another implementation was
downloaded, as far as the project's records show.

| Part | Where | Algorithm |
|---|---|---|
| Shortest printing of floating-point numbers | `runtime/zex_rt.c`, `nearest_short` | Schubfach: R. Giulietti, "The Schubfach way to render doubles" |
| Reading floating-point numbers | `runtime/zex_rt.c`, `nearest` | M. Eisel, D. Lemire: D. Lemire, "Number parsing at a gigabyte per second" |
| SipHash-1-3 | `lib/std/hash.zex` | SipHash: J.-P. Aumasson, D. J. Bernstein |
| SplitMix64 random numbers | `lib/std/rand.zex` | SplitMix64: G. Steele, D. Lea, C. Flood |
| FNV-1a | `selfhost/src/kept.zex` | FNV: G. Fowler, L. C. Noll, P. Vo |
| Regular expressions | `lib/std/regex.zex` | Pike's machine: K. Thompson, "Regular expression search algorithm"; R. Pike; the same kind as RE2 |
| DEFLATE and gzip, CRC-32 | `lib/std/compress.zex` | RFC 1951, RFC 1952 |
| SHA-256 | `selfhost/src/sha256.zex` | FIPS 180-4 |

The table `tens` in `runtime/zex_rt.c` has 667 numbers of 128 bits, each a power of 10 rounded up. They were computed
again from that definition, and all 667 match. How the table was first generated was not recorded.

## Benchmark programs

The ideas of five programs in `bench/` come from The Computer Language Benchmarks Game: `nbody` (`n-body`), `fannkuch`
(`fannkuch-redux`), `spectral_norm` (`spectral-norm`), `binary_trees` (`binary-trees`) and `mandelbrot`. `nbody_n` is a
variant of `nbody`. The code is Zex's own; `nbody` uses the initial numbers of the five bodies from the original. The
packages don't contain `bench/`.

## Unicode license

```text
UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2024 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
```
