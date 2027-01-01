# At compile time

This chapter covers what the compiler computes or decides while it builds: constants, code that exists only in some
builds, and attributes. Zex 0.2.0 has no functions that run at compile time.

## Constant expressions

The value of a `const` is computed by the compiler, and so is the default of a field or a parameter. Such a value must be
a constant expression, which is built from:

- literals and `none`, including a string that puts constants into its text with `{…}`, but without a format after `:`
- the names of other constants, in any order of declaration
- operators on constant expressions: arithmetic, bits, comparisons, `&&`, `||`, `!`, `in`, ranges, and `+` on strings
- tuples, lists, maps and arrays of constant expressions
- records and variants constructed from constant expressions

```zex compile-time/constants.zex
const PER_HOUR = 60 * 60
const DAY = PER_HOUR * 24
const GREETING = "Hello" + ", {DAY}"
const PRIMES: [int] = [2, 3, 5, 7]
const PORTS = {"http": 80, "https": 443}
const ORIGIN = Point(x: 0)
const NOBODY: str? = none
const PAUSE = 5s * 2

type Point {
    x: int
    y: int = DAY / PER_HOUR
}

fc main() {
    const HALF = DAY / 2
    print(HALF)
    print(GREETING)
    print(PORTS["https"])
    print(ORIGIN)
    print(NOBODY)
    print(PAUSE)
    var mine = PRIMES
    mine.push(11)
    print("{mine} {PRIMES}")
}
```

prints

```text compile-time/constants.out
43200
Hello, 86400
443
Point(x: 0, y: 24)
none
10s
[2, 3, 5, 7, 11] [2, 3, 5, 7]
```

A `const` can stand at the top level or in a function. Without a type it gets the one of its value. A constant list or
map can't be changed, but a `var` that starts with it gets its own copy, as `mine` shows.

Calls are not constant expressions, not even a method on a number. Neither are `if`, `match` and `else`, function names,
closures, the field of a constant record, or an index. The element of a constant tuple, `PAIR.0`, is one.

```zex compile-time/not_constant.zex
fc seconds(hours: int): int { hours * 3600 }

const DAY = seconds(24)

fc main() {
    print(DAY)
}
```

```text compile-time/not_constant.err
error[E0420]: not a constant expression
 --> not_constant.zex:3:13
  |
3 | const DAY = seconds(24)
  |             ^^^^^^^^^^^ the value of a `const` must be a constant expression
  = help: use `fix` for values computed at run time
error: could not compile: 1 error
```

Use `fix` in a function for a value that has to be computed at run time. A module can keep one in a `static`
([Unsafe code and C](unsafe.md)).

What would stop a program at run time is an error here. This goes for a number that doesn't fit its type, a division of
whole numbers by zero, and a value that breaks its `where` condition:

```zex compile-time/too_large.zex
type Percent = int where 0..=100

const FULL: Percent = 101
const BYTE: u8 = 16 * 16
const RATIO = 1 / (2 - 2)

fc main() {
    print("{FULL} {BYTE} {RATIO}")
}
```

```text compile-time/too_large.err
error[E0803]: constant violates `where`
 --> too_large.zex:3:23
  |
3 | const FULL: Percent = 101
  |                       ^^^ the constant 101 violates `Percent`: 0..=100
error[E0802]: constant out of range
 --> too_large.zex:4:18
  |
4 | const BYTE: u8 = 16 * 16
  |                  ^^^^^^^ the value 256 does not fit in u8
error[E0801]: division by zero in a constant
 --> too_large.zex:5:19
  |
5 | const RATIO = 1 / (2 - 2)
  |                   ^^^^^^^ division by zero in a constant expression
error: could not compile: 3 errors
```

Build constants with the operators of built-in types. An operator that your own type defines is computed again at each
use of the constant, so it should give the same result every time.

## Code for some builds

`@if(condition)` before a declaration keeps it only if the condition is true. Two declarations can share a name as long
as only one of them is kept. `const if` does the same for code inside a function. It is a statement or an expression,
can have `else` and `else if`, and its braces are a block like any other.

```zex compile-time/const_if.zex
@if(build.os == "windows")
fc separator(): char { '\\' }

@if(build.os != "windows")
fc separator(): char { '/' }

fc bits(): int {
    const if build.pointer_bits == 64 { 64 } else { only_for_small_machines() }
}

fc main() {
    print("a{separator()}b, {bits()} bits")
    const if build.mode == "debug" && !build.test {
        print("a debug build")
    }
}
```

On macOS and Linux this prints

```text compile-time/const_if.out
a/b, 64 bits
a debug build
```

What isn't kept only has to be correct in its syntax. Names and types aren't checked there: `only_for_small_machines`
doesn't exist.

`@if` can stand before a function, a type, a `view type`, a method, a field, an `import`, a `static`, an `extern` block
and a declaration in one. It can't stand before a `const`, an `interface`, a test, a variant or a parameter.

### Conditions

A condition compares the values below with literals, using `==`, `!=`, `<`, `<=`, `>` and `>=`, and combines the results
with `&&`, `||` and `!`.

| Name | Value |
|---|---|
| `build.os` | `"macos"`, `"linux"`, `"windows"`, `"freebsd"` or `"none"` |
| `build.arch` | `"aarch64"`, `"x86_64"` and other names of processors |
| `build.target` | Both together, such as `"aarch64-apple-darwin"` or `"x86_64-unknown-linux-gnu"` |
| `build.mode` | `"debug"`, or `"release"` with `--release` |
| `build.test` | `true` under `zex test` |
| `build.feature("name")` | `true` if the package has this feature turned on ([Modules and packages](modules.md)) |
| `build.tier` | `"core"`, `"alloc"` or `"std"`, from `zex.toml` |
| `build.endian` | `"little"` or `"big"` |
| `build.pointer_bits` | 64 on the systems Zex 0.2.0 has packages for |

`build` can be used in conditions only: `print(build.os)` is an unknown name. The other way round, your own constants
can't be used in a condition:

```zex compile-time/condition.zex
const VERBOSE = true

fc main() {
    const if VERBOSE {
        print("starting")
    }
}
```

```text compile-time/condition.err
error[E0437]: invalid `@if` condition
 --> condition.zex:4:14
  |
4 |     const if VERBOSE {
  |              ^^^^^^^ this is not a constant expression on the `build` module
  = help: a condition uses the constants of `build` (`build.os`, `build.arch`, `build.target`, `build.mode`, `build.tier`, `build.endian`, `build.pointer_bits`, `build.test`, `build.feature("name")`), literals, `== != < <= > >=`, `&&`, `||` and `!`
error: could not compile: 1 error
```

## Attributes

An attribute begins with `@` and stands before the declaration it belongs to. A declaration can have several, but each
only once, and not two that say the opposite, such as `@inline` and `@noinline`.

| Attribute | Before | What it does |
|---|---|---|
| `@if(condition)` | see above | Keeps the declaration only if the condition is true |
| `@skip`, `@skip("reason")` | a test | `zex test` doesn't run it ([Tests](tests.md)) |
| `@inline` | a function or method | Asks for the function to be put into its callers |
| `@noinline` | a function or method | Asks for the opposite |
| `@cold` | a function or method | Says that the function is seldom called |
| `@repr(…)`, `@packed`, `@align(n)` | a type; `@align` also a `static` | Layout in memory ([Unsafe code and C](unsafe.md)) |
| `@thread_local` | a `static` | One value for each thread ([Unsafe code and C](unsafe.md)) |
| `@link("name")`, `@export("name")` | `extern` | Linking with C ([Unsafe code and C](unsafe.md)) |

`@inline`, `@noinline` and `@cold` never change what a program does.

Any other attribute is ignored with a warning, whether the name is mistyped or belongs to a list that Zex 0.2.0 knows
but doesn't act on: `@deprecated`, `@must_use`, `@allow`, `@bench`, `@bits`, `@pad`, `@entry`, `@interrupt` and
`@panic`.

```zex compile-time/ignored.zex
@must_use
fc total(prices: [int]): int { prices.fold(0, fc(sum, p) { sum + p }) }

fc main() {
    total([3, 4])
    print("done")
}
```

`zex check` accepts this and says

```text compile-time/ignored.warn
warning[W0001]: annotation ignored
 --> ignored.zex:1:1
  |
1 | @must_use
  | ^^^^^^^^^ annotation `@must_use` has no effect in this version
```

A few more names are for the standard library alone and are refused elsewhere. You can't declare attributes of your
own.

## What Zex 0.2.0 doesn't have

`const fc`, parameters marked `const`, `const assert` and `const loop` are refused with E0904, and `annotation` with
E0902. A program can't look at the fields of a type while it compiles, and it can't embed a file or read an environment
variable at build time.

## What the compiler refuses

| Code | When |
|---|---|
| [E0420](../ERRORS.md#e0420-not-a-constant-expression) | A constant expression is needed, and this is none |
| [E0437](../ERRORS.md#e0437-invalid-if-condition) | `@if` in a place where it can't stand, or a condition that isn't made of the values above |
| [E0744](../ERRORS.md#e0744-a-misplaced-or-malformed-annotation) | An attribute in the wrong place, in a wrong form or written twice, or one that only the library can use |
| [E0801](../ERRORS.md#e0801-division-by-zero-in-a-constant) | A division of whole numbers by zero in a constant |
| [E0802](../ERRORS.md#e0802-constant-out-of-range) | A constant that doesn't fit its type |
| [E0803](../ERRORS.md#e0803-constant-violates-where) | A constant that breaks its `where` condition |
| [E0804](../ERRORS.md#e0804-circular-constant) | A constant that needs itself |
| [E0902](../ERRORS.md#e0902-construct-of-a-later-version) | `annotation` |
| [E0904](../ERRORS.md#e0904-compile-time-form-of-a-later-version) | `const fc`, `const` parameters, `const assert`, `const loop` |
| [W0001](../ERRORS.md#w0001-annotation-ignored) | A warning: an attribute that has no effect |
