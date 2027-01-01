# The Zex language reference

This reference describes the language of Zex 0.2.0: everything you can write, what it does, and what the compiler
refuses. To learn Zex from the start, read [Getting started](../GETTING-STARTED.md) first. Zex 0.2.0 is a preview, and
the language can still change in ways that break programs.

## Chapters

**The basics**

- [Lexical structure](lexical.md): comments, where statements end, names, keywords, and how to write numbers and strings
- [Types](types.md): the built-in types and converting between them
- [Bindings](bindings.md): `fix`, `var`, `const`, scope
- [Operators](operators.md): precedence, arithmetic and overflow, comparison, ranges, indexing
- [Control flow](control-flow.md): `if`, `loop`, `match`, `defer`
- [Functions](functions.md): parameters, defaults, function values, closures
- [Optional values and errors](errors.md): `T?`, `T!`, `try`, `else`, `fail`, panics

**Your own types**

- [Records and sum types](records.md): `type`, methods, variants and patterns
- [Interfaces and generics](interfaces.md): `interface`, type parameters, operators for your own types
- [Types with conditions](where.md): `where`

**Memory**

- [Ownership](ownership.md): owners, moves, borrows, `Drop`
- [Lending](lending.md): `with`, generators and `Seq`, `view type`
- [Sharing and allocation](sharing.md): `shared`, `weak`, `Cell`, allocators and arenas

**Programs**

- [Modules and packages](modules.md): `import`, `pub`, `zex.toml`, dependencies
- [Tests](tests.md): `test` and `zex test`
- [Tasks](tasks.md): `spawn`, channels, `select`, `group`
- [Unsafe code and C](unsafe.md): `unsafe`, raw pointers, `extern`, memory layout, `static`
- [At compile time](compile-time.md): constant expressions, `@if`, attributes

**To look things up**

- [Built-in functions and methods](builtins.md): what needs no import
- [Grammar](grammar.md): the complete syntax
- [Error codes](../ERRORS.md): every code, with an example and its correction

The standard library is not covered here. Its modules are listed by `zex explain E0906`.

## What the language doesn't have in 0.2.0

If you come from another language, these are the things you may look for and not find:

- **No inheritance and no exceptions.** Types share behaviour through [interfaces](interfaces.md), and a function that can
  fail says so in its result type ([errors](errors.md)).
- **No `async` and no `await`.** Any function can wait ([tasks](tasks.md)).
- **No macros, no functions that run at compile time, no attributes of your own**, and no way to look at the fields of a
  type ([at compile time](compile-time.md)).
- **No functions inside functions.** Use a [closure](functions.md).
- **No indexing of a `str`, and no direct loop over one.** Say whether you mean `chars()` or bytes
  ([built-in methods](builtins.md)). A slice has no `[i]` either, only `get(i)`.
- **No assignment to several variables at once**, as in `(a, b) = (b, a)`.
- **No patterns for lists** ([control flow](control-flow.md)).
- **No inline assembly** ([unsafe code and C](unsafe.md)).

What the library lacks is in the [release notes](../RELEASE-0.x.md#what-is-not-in-it).

## How to read it

A chapter introduces its subject with complete programs. Each one is a file in [`examples/`](examples), and what it
prints, or what the compiler says about it, is shown below it. Paths and messages are those of Zex 0.2.0 on macOS.

When a program is refused, the message has a code such as `E0401`. `zex explain E0401` prints the same text as
[Error codes](../ERRORS.md). Each chapter ends with the codes that belong to it. Codes that come from building or
bundling, and not from the language, are in that list only.

To run all the programs and compare them with the text:

```bash
python3 docs/reference/examples/check.py --zex /path/to/zex
```
