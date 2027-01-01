# Zex error codes

Generated from the table in `compiler/zex_syntax/src/codes.rs` by `zex explain --markdown`. Don't edit this file by hand.

Ranges: `E01xx` tokens, `E02xx` syntax, `E03xx` names and modules, `E04xx` types, `E05xx` mutability and ownership, `E06xx` `match` and control flow, `E07xx` flow checks of ownership and borrows, `unsafe`, FFI and layout, `E08xx` constant evaluation and flags of the C compiler, `E09xx` not supported in this version, `E10xx` `zex.toml`, `E11xx` dependencies, `zex.lock`, the C compiler, C libraries and the build directory, `E12xx` `zex bindgen`, `E14xx` `zex bundle` and `std.ui.webview`, `W0xxx` warnings.

Reserved for typed annotations in a later version, not used by any message yet: `E1546`, `E1547`. They keep their numbers.

## E0101: unexpected character

```text
A character that cannot start any token was found.

Example:
    fix x = 5 $ 3

Corrected:
    fix x = 5 + 3
```

## E0102: unterminated string

```text
A string literal reaches the end of the line or file without its closing quote.

Example:
    fix s = "hello

Corrected:
    fix s = "hello"
```

## E0103: invalid escape sequence

```text
Only \n \r \t \\ \" \' \0 \{ \} and \u{HEX} are escapes.

Example:
    fix s = "a\qb"

Corrected:
    fix s = "a\\qb"
```

## E0104: invalid number literal

```text
A number literal has a digit that its base does not allow, a misplaced `_`, or a
missing digit after `.` or the exponent.

Example:
    fix n = 0b102

Corrected:
    fix n = 0b101
```

## E0105: unknown unit suffix

```text
A decimal number is followed by letters that are not a Duration suffix
(ns us ms s m h d) or a Size suffix (b kb mb gb tb).

Example:
    fix t = 5sec

Corrected:
    fix t = 5s
```

## E0106: unit literal is not a whole number

```text
A unit literal with a fraction must give a whole number of nanoseconds or bytes.

Example:
    fix s = 1.3b

Corrected:
    fix s = 1.5kb
```

## E0107: unterminated block comment

```text
A `/*` comment has no closing `*/`. Block comments do not nest.

Example:
    /* never closed

Corrected:
    /* closed */
```

## E0108: invalid character literal

```text
A character literal must hold exactly one character or escape and be closed by `'`.

Example:
    fix c = 'ab'

Corrected:
    fix c = 'a'      // or "ab", a str
```

## E0109: malformed multi-line string

```text
After an opening `"""` the line must end, and the closing `"""` must stand alone
on its line.

Example:
    fix s = """text
        """

Corrected:
    fix s = """
        text
        """
```

## E0110: line indented less than the closing quotes

```text
Every non-blank line of a multi-line string must start with the margin set by the
whitespace before the closing `"""`.

Example:
    fix s = """
      a
        """

Corrected:
    fix s = """
        a
        """
```

## E0111: invalid format spec

```text
The part after `:` in an interpolation must follow
[[fill]align][+][0][width][.precision][x|X|b|o|e].

Example:
    fix x = 1.5
    print("{x:>>q}")

Corrected:
    fix x = 1.5
    print("{x:>8.2}")
```

## E0112: unterminated or empty interpolation

```text
A `{` in a string starts an interpolation that must hold an expression and end
with `}`. Write `\{` for a literal brace.

Example:
    print("value: {}")

Corrected:
    fix n = 3
    print("value: {n}")      // for the sign itself: "\{"
```

## E0113: literal out of range

```text
A number or unit literal is too large to represent.

Example:
    fix n = 999999999999999999999999999999999999999999

Corrected:
    fix n = 999999999999999999
```

## E0201: unexpected token

```text
The parser found a token that cannot appear at this point.

Example:
    fix x = )

Corrected:
    fix x = 5
```

## E0202: unclosed delimiter

```text
An opening `(`, `[` or `{` has no matching closing delimiter.

Example:
    fc main() {
        print(1

Corrected:
    fc main() {
        print(1)
    }
```

## E0203: operators cannot be chained

```text
Comparison operators and range operators are non-associative: `a < b < c` and
`a..b..c` are errors. Use `&&` or parentheses.

Example:
    fix x = 3
    if 1 < x < 5 { print(x) }

Corrected:
    fix x = 3
    if 1 < x && x < 5 { print(x) }
```

## E0204: positional argument after named argument

```text
In a call, positional arguments come first and named arguments after (§6.2).

Example:
    fc connect(host: str, port: int) { }
    connect(port: 1, "db")

Corrected:
    fc connect(host: str, port: int) { }
    connect("db", port: 1)
```

## E0205: fields and variants mixed in one type

```text
A `type` body holds either fields (a record) or variants (a choice), never both (§7).

Example:
    type T {
        x: int
        | A
    }

Corrected:
    type T {
        | A(x: int)
    }
```

## E0206: expected a declaration

```text
A module holds only declarations: import, const, static, fc, type, interface,
extern, test. There are no statements at module level (§13).

Example:
    // src/main.zex
    print(1)
    fc main() { }

Corrected:
    // src/main.zex
    fc main() { print(1) }
```

## E0207: invalid assignment target

```text
The left side of an assignment must be a variable, a field or an element (§3).
`self` itself can be given a new value only in a `mut self` method (§7.1).

Example:
    fc f(): int { 1 }
    f() = 3

Corrected:
    var x = 1
    x = 3
```

## E0208: invalid pattern

```text
The pattern does not follow the pattern grammar of §5.4. A qualified variant
must be written bare in a pattern, and literal patterns cannot be negative.

Example:
    type Status { | Pending | Done }
    fix s = Status.Pending
    print(match s { Status.Pending -> 0, _ -> 1 })

Corrected:
    type Status { | Pending | Done }
    fix s = Status.Pending
    print(match s { Pending -> 0, _ -> 1 })
```

## E0209: expected end of statement

```text
Statements end at a newline or `;`. Another token followed on the same line.

Example:
    fix x = 1 fix y = 2

Corrected:
    fix x = 1
    fix y = 2
```

## E0210: nesting too deep

```text
Expressions, types or blocks are nested deeper than the compiler supports.

Example:
    fix x = ((((((...))))))

Corrected:
    fix a = (1 + 2) * 3      // name the parts
    fix x = (a + 4) * 5
```

## E0211: invalid optional type

```text
`T??` is not a type: an optional cannot be optional again (§2.2).

Example:
    fix x: int?? = none

Corrected:
    fix x: int? = none
```

## E0212: `mut` is not allowed here

```text
`mut` as a use-site marker is only valid in a call argument, after `fix`,
after `in` of a loop, and after `match` and `yield` (§6.1, Appendix A.4).

Example:
    var y = 1
    var x = 2
    x = mut y

Corrected:
    var y = 1
    fix x = mut y            // or x = y, for a copy
    x += 1
```

## E0214: range without an end outside index brackets

```text
Only inside index brackets can a range leave out an end (§4): `xs[..b]`, `xs[a..]`,
`xs[..]`, `xs[..=b]`. A missing start is `0`, a missing end is `xs.len()`.
Everywhere else a range has both ends.

Example:
    fix r = ..3

Corrected:
    fix r = 0..3
```

## E0215: source file too large

```text
A source file has at most 4 MiB (4194304 bytes), and a `zex.toml` at most 128 KiB.
The compiler keeps the whole file in memory, with some hundred bytes for each of it.
Data does not belong into source files: read it when the program runs.

Example:
    const WORDS = ["a", "b"]    // and so on for ten million words

Corrected:
    import std.fs
    fc main() ! {
        fix words = try fs.read_str("words.txt")
        print(words.len())
    }
```

## E0213: invalid test name

```text
The name of a test block must be a plain string literal without interpolation.

Example:
    test "case {n}" { }

Corrected:
    test "case 1" { }
```

## E0216: `fn` is written `fc`

```text
A function, a method, a closure and a function type start with `fc` (§6).
`fn` is the spelling before December 2026; it stays a reserved word so that it
gives this error. The compiler reads it as `fc` and goes on.

Example:
    fn add(a: int, b: int): int { a + b }

Corrected:
    fc add(a: int, b: int): int { a + b }
```

## E0217: `let` is written `fix`

```text
A name that is not assigned again is bound with `fix`; `var` stays as it is (§3).
`let` is the spelling before December 2026; it stays a reserved word so that it
gives this error. The compiler reads it as `fix` and goes on.

Example:
    let total = 1
    print(total)

Corrected:
    fix total = 1
    print(total)
```

## E0218: `=>` in a match arm is written `->`

```text
A `match` arm puts `->` between its pattern and its value (§5). `=>` is the
spelling before December 2026 and is no longer a token of the language; the
compiler reads it as `->` and goes on.

Example:
    fix n = 2
    fix s = match n {
        0 => "zero"
        _ => "many"
    }
    print(s)

Corrected:
    fix n = 2
    fix s = match n {
        0 -> "zero"
        _ -> "many"
    }
    print(s)
```

## E0219: `->` before a return type

```text
What a function gives back is written right after the `)` of its parameters, the
same for a closure and a function type: `: T` for a value, `! E` for an error
only, `: T ! E` for both, `!` and `: T!` for any error, nothing for nothing (§6).
`-> T` is the spelling before December 2026; the compiler reads it as before and
goes on.

Example:
    fc double(x: int) -> int { x * 2 }

Corrected:
    fc double(x: int): int { x * 2 }
```

## E0301: unknown name

```text
The name is not a local variable, parameter, constant, function, type or import
visible here.

Example:
    fix total = 1
    print(totl)

Corrected:
    fix total = 1
    print(total)
```

## E0302: unknown type

```text
The name used as a type is not a builtin type, a type, an interface, a generic
parameter or an imported type.

Example:
    fix x: Strng = "a"

Corrected:
    fix x: str = "a"
```

## E0303: name defined more than once

```text
A name is declared twice in the same scope, or a declaration reuses a name the
language defines (builtin types and functions, prelude interfaces).
Parameters share the scope of the top level of the function body (§15 point 6).

Example:
    fc f(x: int) { fix x = 1 }

Corrected:
    fc f(x: int) { fix y = 1 }
```

## E0304: module not found

```text
An `import app.x` names a module that has no file `src/x.zex`
in the package.

Example:
    // src/main.zex
    import app.nothing
    fc main() { }

Corrected:
    // src/main.zex
    import app.lines
    fc main() { }
    // src/lines.zex
    pub fc count(): int { 0 }
```

## E0305: circular import

```text
Modules import each other in a cycle (§13).

Example:
    // src/main.zex
    import app.a
    fc main() { }
    // src/a.zex
    import app.b
    pub fc f(): int { b.g() }
    // src/b.zex
    import app.a
    pub fc g(): int { 1 }

Corrected:
    // src/main.zex
    import app.a
    fc main() { }
    // src/a.zex
    import app.b
    pub fc f(): int { b.g() }
    // src/b.zex
    pub fc g(): int { 1 }
```

## E0306: private item

```text
The item is not `pub`, so it cannot be used from another module (§13). Of a package
with a `src/lib.zex`, others see that module and those it names in a `pub import`
(§38.1).

Example:
    // src/main.zex
    import app.db.{secret}
    fc main() { print(secret()) }
    // src/db.zex
    fc secret(): int { 1 }

Corrected:
    // src/main.zex
    import app.db.{secret}
    fc main() { print(secret()) }
    // src/db.zex
    pub fc secret(): int { 1 }
```

## E0307: module has no such item

```text
The imported module does not declare the requested name.

Example:
    import std.math.{tau}
    print(tau)

Corrected:
    import std.math.{pi}
    print(2.0 * pi)
```

## E0308: `app` import outside a package

```text
`import app.x` needs a package (a directory with zex.toml). A single file can only
import `std` and `core` modules. A file in `tests/` is outside too: it imports the
package by its name and sees what is `pub` (§36).

Example:
    import app.models        // in a file of its own, outside `src/`
    print(models.one())

Corrected:
    // src/main.zex
    import app.models
    fc main() { print(models.one()) }
    // src/models.zex
    pub fc one(): int { 1 }
```

## E0309: missing or invalid `main`

```text
`zex run` and `zex build` need `fc main()` or `fc main() !` in the entry file, with no
parameters (§6). `zex check` takes a file without `main`, and looks at one that is
there.

Example:
    fc main(n: int) { }

Corrected:
    fc main() { }            // the arguments are in std.env.args()
```

## E0310: unknown loop label

```text
`break` and `continue` with a label need an enclosing loop with that label (§5.3).

Example:
    loop { break outer }

Corrected:
    outer: loop { break outer }
```

## E0311: not a value

```text
The name refers to a type, interface or module, which cannot be used as a value.

Example:
    fix x = List

Corrected:
    fix x: [int] = []
```

## E0401: mismatched types

```text
The expression has a different type than the place it is used requires. Zex has
no implicit conversions except, on assignment, argument passing and return, `T` to
`T?`/`T!` (§15 point 7) and a type to an interface that it declares (§7.4).

Example:
    fix n: int = "5"

Corrected:
    fix n: int = 5
```

## E0402: no such field

```text
The type has no field with this name, or the field is private to another module.

Example:
    type Point { x: int; y: int }
    fix p = Point(x: 1, y: 2)
    print(p.z)

Corrected:
    type Point { x: int; y: int }
    fix p = Point(x: 1, y: 2)
    print(p.y)
```

## E0403: no such method

```text
The type has no method with this name, or the method is private to another module.

Example:
    5.shout()

Corrected:
    fc shout(n: int) { print("{n}!") }
    shout(5)
```

## E0404: wrong arguments

```text
The call has too many or too few arguments, a named argument that does not
exist, or the same parameter given twice (§6.2).

Example:
    fc add(a: int, b: int): int { a + b }
    print(add(1, 2, 3))

Corrected:
    fc add(a: int, b: int): int { a + b }
    print(add(add(1, 2), 3))
```

## E0405: cannot infer type

```text
`[]`, `{}`, `none` and closures with untyped parameters need a type from context
(§15 point 5).

Example:
    fix xs = []

Corrected:
    fix xs: [int] = []
```

## E0406: invalid operands

```text
The operator does not apply to these operand types. Numeric operators need both
sides of the same type; there is no truthiness (§4).

Example:
    fix n = 1
    print(n + 2.0)

Corrected:
    fix n = 1
    print(n.to_f64() + 2.0)
```

## E0407: not callable

```text
Only functions, methods, constructors and values of function type can be called.

Example:
    fix n = 5
    print(n())

Corrected:
    fix n = fc() { 5 }
    print(n())
```

## E0408: `if` without `else` used as a value

```text
An `if` without `else` has type void and cannot produce a value (§5.2).

Example:
    fix ok = true
    fix x = if ok { 1 }

Corrected:
    fix ok = true
    fix x = if ok { 1 } else { 0 }
```

## E0409: optional value used without handling

```text
A `T?` value must be handled with `else`, `?.`, `match` or a `!= none` test before
it is used as `T` (§8).

Example:
    fix n: int? = none
    print(n + 1)

Corrected:
    fix n: int? = none
    print((n else 0) + 1)
```

## E0410: error value ignored

```text
A `T!` value cannot be discarded: handle it with `try` or `else` (§9). `match` does not
take one. A value with a `T!` in it, such as what `a?.save()` gives or a list of results,
cannot be discarded either: give it a name, and handle each error in it.

Example:
    fc save(s: str) ! { }
    fc main() { save("a") }

Corrected:
    fc save(s: str) ! { }
    fc main() ! { try save("a") }
```

## E0411: invalid `try`

```text
`try` needs a `T!` operand inside a function returning `!`, or a `T?` operand
inside a function returning `?`. In a `T ! E` function the error must be `E` (§9). An error of an interface
other than `Error` cannot be passed on as `Error`.

Example:
    fc f(s: str): int { try s.to_int() }

Corrected:
    fc f(s: str): int! { try s.to_int() }
```

## E0412: invalid `fail`

```text
`fail e` needs a function returning `!`, and `e` must implement `Error` (§9). In a `T!` function
`e` is not a value of another interface.

Example:
    fc f(): int { fail error("x") }

Corrected:
    fc f(): int! { fail error("x") }
```

## E0413: missing return value

```text
A function with a return type must produce a value on every path (§6).

Example:
    fc f(x: int): int {
        if x > 0 { return 1 }
    }

Corrected:
    fc f(x: int): int {
        if x > 0 { return 1 }
        0
    }
```

## E0414: interface method missing or mismatched

```text
A type that declares an interface must provide every method without a default
body, with the declared signature (§7.4). One name is one method: methods of the
same name in two interfaces of a type, or in an interface and its parents, have the
same signature, and `to_str`, `eq` and `clone` of a type have the signature the
language calls them with.

Example:
    interface Shape { fc area(self): f64 }
    type Circle: Shape { r: f64 }

Corrected:
    interface Shape { fc area(self): f64 }
    type Circle: Shape { r: f64
        fc area(self): f64 { 3.14 * self.r * self.r }
    }
```

## E0415: interface usable only as a bound

```text
An interface that mentions `Self` outside the receiver, or has generic methods,
can only be a generic bound, not a value type (§7.4).

Example:
    fc f(x: Eq) { }

Corrected:
    fc f<T: Eq>(x: T) { }
```

## E0416: value is not iterable

```text
`loop x in e` needs a Range, List, Set, Map, Seq, slice or fixed array, or a type with
a method `each` that gives a `Seq` (§5.3).

Example:
    loop x in 5 { print(x) }

Corrected:
    loop x in 0..5 { print(x) }
```

## E0417: interface requirement not met

```text
A type does not implement an interface that a bound, a `T ! E` error type, or a
`Copy` declaration requires. What gives a value of a collection (`get`, `first`,
`slice`, `to_list`, …) makes a copy, which needs `Clone`; a type with `Drop` has none
unless it declares its own `clone` (§8, §17). A type is `Copy` only when every
field is (in a view type: a read borrow or a copied value), and a choice with `Drop`
is never `Copy`. In a default method `Self` has only the interface and its parents.

Example:
    fc show<T: Display>(x: T) { print(x) }
    show(fc() { })

Corrected:
    fc show<T: Display>(x: T) { print(x) }
    show(5)
```

## E0418: wrong number of type arguments

```text
A generic type or function was given a different number of type arguments than it
declares.

Example:
    fix m = Map<str>()

Corrected:
    fix m = Map<str, int>()
```

## E0419: invalid constructor

```text
A variant with fields is made with `(...)` and all of its fields, one without fields
without parentheses; a choice type itself and a type alias cannot be called (§7).

Example:
    type Status { | Pending | Done(at: int) }
    fix s = Status.Pending()
    fix d = Status.Done

Corrected:
    type Status { | Pending | Done(at: int) }
    fix s = Status.Pending
    fix d = Status.Done(at: 5)
```

## E0420: not a constant expression

```text
Constants, defaults, variant numbers and compile-time `where` checks need a
constant expression: literals, `none`, constants, operators on them, and
constructors of constants (§3).

Example:
    fc read(): int { 5 }
    const N = read()

Corrected:
    const N = 5
```

## E0421: invalid `where` condition

```text
A `where` condition must be a bool (or a Range, meaning `it in range`) and may use
only operators, constants, `it`, earlier fields or parameters, and read-only
methods of builtin types (§10). It cannot read a `Cell` or a `weak`: others
change what they give. A type with a condition has no generic parameters.

Example:
    fc even(n: int): bool { n % 2 == 0 }
    type A = int where even(it)

Corrected:
    type A = int where it % 2 == 0
```

## E0422: invalid use of `Seq` or `Lend`

```text
`Seq<T>` and `Lend<T>` are second-class (§18). A `Seq<T>` is only a parameter type or
a return type. A `Seq` value can be named with `fix`, iterated with `loop`, passed to
a `Seq` parameter, returned, or used as a method receiver, and is used up by that.
`Lend<T>` is only a return type. A function value (`fc(..): T`, a closure, or a named
function used as a value) takes and gives no `Seq` or `Lend`.

Example:
    fc nums(): Seq<int> { yield 1 }
    var s = nums()

Corrected:
    fc nums(): Seq<int> { yield 1 }
    fix s = nums()           // or var s = nums().to_list()
    print(s.sum())
```

## E0423: invalid `as`

```text
`x as T` needs an interface value `x` (including errors) and gives `T?` (§7.4).

Example:
    print(5 as str)

Corrected:
    print(5.to_str())
```

## E0424: invalid `self` or `Self`

```text
`self` is only the first parameter of a method; `Self` is only valid inside a
type or interface.

Example:
    fc f(self) { }

Corrected:
    type P { n: int
        fc f(self) { }
    }
```

## E0425: invalid default parameter

```text
Parameters with defaults must come after those without, and a `mut` parameter
cannot have a default (§6.2).

Example:
    fc f(a: int = 1, b: int) { }

Corrected:
    fc f(b: int, a: int = 1) { }
```

## E0426: function has no body

```text
Every function and type method needs a body; only interface methods may omit it.

Example:
    fc twice(n: int): int

Corrected:
    fc twice(n: int): int { n * 2 }
```

## E0429: duplicate member

```text
A type names the same field, variant or method twice.

Example:
    type Point { x: int; x: f64 }

Corrected:
    type Point { x: int; y: f64 }
```

## E0430: invalid variant number

```text
Only choices without data can number their variants with `= n`, and numbers must
be distinct, written or counted on from the one before, and fit `int` (§7.2).

Example:
    type K {
        | A = 1
        | B = 1
    }

Corrected:
    type K {
        | A = 1
        | B = 2
    }
```

## E0432: conversion to a refined type needed

```text
A value of the base type is not automatically a refined type; convert with
`T(v)` (panics when the condition fails) or `T.check(v)` (returns `T ! Invalid`).
Constants are checked at compile time (§10). So is `x += 1` for an `x` of a
refined type: it gives a value of the base type.

Example:
    type Age = int where 0..=150
    fc f(n: int): Age { n }

Corrected:
    type Age = int where 0..=150
    fc f(n: int): Age { Age(n) }
```

## E0433: invalid value parameter

```text
A value parameter `const N: T` must have an integer type, `bool`, `char`, or a
fixed array of those, and its argument must be a constant expression: a literal,
a `const` name, another value parameter, or `+ - *` on them. A type argument
goes to a type parameter and a value to a value parameter (§24.2).

Example:
    type Buf<const N: usize> { data: [u8; N] }
    fix b: Buf<int> = Buf(data: [0; 3])

Corrected:
    type Buf<const N: usize> { data: [u8; N] }
    fix b: Buf<3> = Buf(data: [0; 3])
```

## E0434: array index out of range

```text
A constant index into a fixed array `[T; N]` must be less than `N`; a
non-constant index is checked when the program runs (§24.1).

Example:
    fix a: [int; 3] = [1, 2, 3]
    print(a[3])

Corrected:
    fix a: [int; 3] = [1, 2, 3]
    print(a[2])
```

## E0436: type is not `Send`

```text
A `static` without `var` lives for the whole program and can be reached from
every task, so its type must be `Send`; `Cell<T>` is not (§20.4, §25.2).

Example:
    static COUNT: Cell<int> = Cell(0)

Corrected:
    fc main() {
        fix count = Cell(0)      // pass it on; `Atomic` comes later
        count.set(count.get() + 1)
    }
```

## E0437: invalid `@if` condition

```text
`@if(condition)` stands before a declaration (function, type, field, `import`,
`static`), and its condition is a constant `bool` expression over the `build`
module (§25.3).

Example:
    @if(build.os == 1)
    fc f() { }

Corrected:
    @if(build.os == "linux")
    fc f() { }
```

## E0438: move out of a `static`

```text
A `static` is never destroyed and keeps one place for the whole program, so its
value, or a part of it, cannot be moved out; read it, borrow it, or copy it with
`clone()` (§25.2).

Example:
    static NAMES: [str] = ["a", "b"]
    fc main() {
        fix xs = own NAMES
    }

Corrected:
    static NAMES: [str] = ["a", "b"]
    fc main() {
        fix xs = NAMES.clone()
    }
```

## E0439: too much work at compile time

```text
The program is short, but what the compiler would have to do for it is not: a type
that is made of itself many times over, a constant that doubles with each step, a
generic function that needs itself for ever larger types, or one function with very
many variables, branches and borrows. The compiler counts its steps and gives up after
a fixed number of them, which grows with the size of the code (comments and blank
space do not count). What it counts and where it stops are the same on
every machine with the same system and processor. It counts the work that the tool at
hand does: `zex build`, `zex check`, `zex test` and `zex run` without `--interp` leave
out what the program does not need of the library, so a tool that checks all of it, such
as the language server, can reach the limit slightly earlier. The sizes of types may lead to at
most 16384 generic functions with their type arguments, and those of the library that
the program needs are among them. For a program that only prints a number these are 54,
and 53 with `--release`, which keeps no list of the memory in use. A tool that checks all
of the library counts 114, or 111 on Linux with arm64, where `c_char` is `u8`. So a
program just under that cap may be taken by one of them and refused by another; a later
version will count the part of the library by itself. The compiler also counts the memory it
uses, and stops past `ZEX_MEM_MB` megabytes (2048 unless that is set). The shape of a
type is taken or refused by `zex check` at once: a type is nested at most 128 levels
deep, has at most 4096 parts as it is written and at most 200 as a type argument (a
`type` with fields is one part, however large), and a value has fewer than 2^31 bytes; a pattern is nested at most 128 levels deep. The
message says what was too much and what to do about it.

Example:
    type Eight<T> = (T, T, T, T, T, T, T, T)
    fc f(x: Eight<Eight<Eight<Eight<Eight<int>>>>>) { }

Corrected:
    fc f(x: [int]) { }
```

## E0440: a condition would no longer hold

```text
A `where` condition is tested where a value goes in, and holds from then on. So
there is no way in without a test: a field that a condition speaks of, and a value
whose type is a name with a condition, cannot be borrowed `mut` (by a `mut`
argument, a `mut self` method, `swap`, `loop ... in mut`, `match mut`) and cannot be
changed in part. Assign a whole new value; that is tested (§10).

Example:
    type Team { names: [str] where it.len() > 0 }
    fc main() {
        var t = Team(names: ["An"])
        t.names.clear()
    }

Corrected:
    type Team { names: [str] where it.len() > 0 }
    fc main() {
        var t = Team(names: ["An"])
        t.names = ["Ha"]
    }
```

## E0441: the compiler disagrees with itself

```text
An error of the compiler, not of the program: the checker gave a value a type that
the lowering cannot convert without a test the checker said was not needed, such as
a `T?` used as a `T` that was never compared with `none`, or a value put into a type
with `where` that was never tested. The build stops rather than read what may not be
there. Please report it with the program.

Example:
    (no program gives it while the checker is right)

Corrected:
    (none needed)
```

## E0501: assignment to an immutable variable

```text
Only `var` variables can be assigned; `fix`, parameters without `mut`, and loop
variables are immutable (§3).

Example:
    fix x = 1
    x = 2

Corrected:
    var x = 1
    x = 2
```

## E0502: modification through an immutable value

```text
Fields and elements can only be changed through a `var` variable, a `mut`
parameter, or `mut self` (§3, §6.1).

Example:
    type Point { x: int; y: int }
    fix p = Point(x: 1, y: 2)
    p.x = 5

Corrected:
    type Point { x: int; y: int }
    var p = Point(x: 1, y: 2)
    p.x = 5
```

## E0503: `mut self` method on an immutable value

```text
A method declared with `mut self` needs a receiver that can be modified.

Example:
    fix xs = [1]
    xs.push(2)

Corrected:
    var xs = [1]
    xs.push(2)
```

## E0504: `mut` argument needs a `var`

```text
The argument for a `mut` parameter must be a `var` variable (or a field or element
of one, or another `mut` parameter) (§6.1).

Example:
    fc grow(mut xs: [int]) { xs.push(1) }
    fix xs = [1]
    grow(mut xs)

Corrected:
    fc grow(mut xs: [int]) { xs.push(1) }
    var xs = [1]
    grow(mut xs)
```

## E0505: missing `mut` at the call

```text
A `mut` parameter needs `mut` written at the call site (§6.1).

Example:
    fc grow(mut xs: [int]) { xs.push(1) }
    var xs = [1]
    grow(xs)

Corrected:
    fc grow(mut xs: [int]) { xs.push(1) }
    var xs = [1]
    grow(mut xs)
```

## E0506: unexpected `mut` or `own`

```text
`mut` or `own` was written at the call site for a parameter that does not take it.

Example:
    var x = 1
    print(mut x)

Corrected:
    var x = 1
    print(x)
```

## E0507: missing `own`

```text
Passing a named variable of a move type to an `own` parameter needs `own` at the
call site (§6.1, §12); so does putting one into a cell: `shared own n` (§20.2).

Example:
    fc store(own xs: [int]) { }
    fix list = [1]
    store(list)

Corrected:
    fc store(own xs: [int]) { }
    fix list = [1]
    store(own list)          // or store(list.clone())
```

## E0508: move variable used without `own` or `clone()`

```text
Copying a variable of a move type (records, choices with data, List, Map, Set,
closures, interface values) into another variable, field or collection needs
`own a` or `a.clone()` (§12).

Example:
    fix a = [1]
    var b = a

Corrected:
    fix a = [1]
    var b = a.clone()        // or own a
```

## E0509: `own` on a field or element

```text
`own` applies only to a whole named variable, not to `a.field` or `xs[i]`
(§12).

Example:
    type P { name: [int] }
    fc take(own xs: [int]) { }
    fix p = P(name: [1])
    take(own p.name)

Corrected:
    type P { name: [int] }
    fc take(own xs: [int]) { }
    fix p = P(name: [1])
    take(p.name.clone())
```

## E0510: borrowing closure escapes

```text
A closure written with `fc` borrows its surroundings and cannot be returned, stored,
passed to an `own` parameter or be the value of a block; write `own fc` (§6.3,
§16.5).

Example:
    fc make(): fc(): int {
        fix n = 1
        fc() { n }
    }

Corrected:
    fc make(): fc(): int {
        fix n = 1
        own fc() { n }
    }
```

## E0511: cannot loop with `mut` or `own` over an immutable value

```text
`loop x in mut xs` changes the elements of `xs`, and `loop x in own xs` empties it
(or moves it), so `xs` must be a `var` variable, a `mut` parameter or `mut self`
(§18.3).

Example:
    fix xs = [1, 2]
    loop x in mut xs { x = x + 1 }

Corrected:
    var xs = [1, 2]
    loop x in mut xs { x = x + 1 }
```

## E0601: non-exhaustive match

```text
The arms do not cover every value. Choices, bool, `T?` and tuples of these are
checked; numbers and strings need `_` or a binding (§5.4).

Example:
    fix b = true
    print(match b { true -> 1 })

Corrected:
    fix b = true
    print(match b { true -> 1, false -> 0 })
```

## E0602: `break` or `continue` outside a loop

```text
`break` and `continue` must be inside a loop of the same function (§5.3).

Example:
    fc f() { break }

Corrected:
    fc f() { return }
```

## E0603: jump out of `defer`

```text
A deferred statement cannot use `return`, `fail` or `try`, nor `break` or `continue`
of a loop around it; a `T!` must be handled with `else` (§5.5).

Example:
    fc close() ! { }
    fc f() ! {
        defer try close()
    }

Corrected:
    fc close() ! { }
    fc f() ! {
        defer { close() else { eprint("not closed") } }
    }
```

## E0604: refutable pattern in `fix`

```text
A `fix` pattern must always match: names, `_`, and tuples and records of those (§3).

Example:
    type V { | Some(n: int) | Other }
    fix v = V.Some(n: 1)
    fix Some(x) = v

Corrected:
    type V { | Some(n: int) | Other }
    fix v = V.Some(n: 1)
    fix x = match v { Some(n) -> n, Other -> 0 }
```

## E0605: alternatives bind different names

```text
Every alternative of an `a | b` pattern must bind the same names with the same
types (§5.4), and in a `match own` each name takes its value in all of them or
borrows it in all of them.

Example:
    type Shape { | Circle(r: int) | Square(s: int) }
    fix x = Shape.Circle(r: 1)
    print(match x { Circle(r) | Square(s) -> r })

Corrected:
    type Shape { | Circle(r: int) | Square(s: int) }
    fix x = Shape.Circle(r: 1)
    print(match x { Circle(r) | Square(r) -> r })
```

## E0606: pattern does not match the type

```text
The pattern can never match a value of the scrutinee's type.

Example:
    fix n = 1
    print(match n { "a" -> 1, _ -> 0 })

Corrected:
    fix n = 1
    print(match n { 1 -> 1, _ -> 0 })
```

## E0607: wrong fields in a pattern

```text
A constructor pattern uses either positions or names, must list every field unless
it ends with `..`, and can only name fields that exist (§5.4).

Example:
    type Shape { | Rect(w: int, h: int) }
    fix x = Shape.Rect(w: 1, h: 2)
    print(match x { Rect(w) -> w })

Corrected:
    type Shape { | Rect(w: int, h: int) }
    fix x = Shape.Rect(w: 1, h: 2)
    print(match x { Rect(w, _) -> w })
```

## E0801: division by zero in a constant

```text
A constant expression divides by zero.

Example:
    const N = 1 / 0

Corrected:
    const N = 1 / 2
```

## E0802: constant out of range

```text
A constant expression overflows its type, or a literal does not fit the type it
is used as (§15 point 11).

Example:
    fix b: u8 = 300

Corrected:
    fix b: u16 = 300
```

## E0803: constant violates `where`

```text
A constant value given to a refined type, a field or a parameter breaks its
`where` condition; this is checked at compile time (§10).

Example:
    type Age = int where 0..=150
    const OLD: Age = 200

Corrected:
    type Age = int where 0..=150
    const OLD: Age = 120
```

## E0804: circular constant

```text
A constant refers to itself, directly or through other constants.

Example:
    const A = B
    const B = A

Corrected:
    const A = 1
    const B = A
```

## E0805: C flag or C compiler that is not allowed

```text
The safety of a built program rests on what zex tells the C compiler, so the user's
flags come from a short list of those that do not change what the C means, each form
written whole, never a prefix: an option the list does not know may take the next word,
zex's own flag, as its value. `ZEX_CFLAGS` takes only: `-O0` to `-O3`, `-Os`, `-Oz`,
`-Og` (not `-Ofast`); `-g`, `-g0` to `-g3`, `-ggdb`, `-ggdb0` to `-ggdb3`, `-gdwarf-2` to
`-gdwarf-5`, `-gline-tables-only`, `-gz`; `-march=<name>`, `-mcpu=<name>`, `-mtune=<name>`
(a name is letters, digits, `_`, `+`, `.`, `-`; no other `-m...`); `-fsanitize=` with
`address`, `undefined`, `leak`, `thread` only, alone or joined by commas;
`-fno-omit-frame-pointer`, `-fPIC`, `-fPIE`, `-pie`; and `-W<name>` of small letters,
digits, `=`, `+`, `-` (no comma, so no `-Wl,`, `-Wa,`, `-Wp,`; not
`-Wframe-larger-than=`). Never `-D`, `-U` or `-I`. A flag of the list that the C compiler
does not know, or for which it warns about zex's test of the stack, is refused too. No
`-flto` in any form, in this version: it is refused until zex can check that a program
built with it still probes its stack.

No variable gives the linker flags. `-L`, `-l` and `ZEX_LDFLAGS`, which older versions
read, are refused: name a C library in `[link] libs` of `zex.toml` or with `@link`, and
its directory in `ZEX_LIB_DIRS` (see E1102). `CC` names one program, with no arguments;
a space is only for the absolute path of a file, such as `/opt/my tools/cc`.
zex's own flags come after those of the user. Tell the project if you need another flag.

Example:
    $ ZEX_CFLAGS=-DZX_ONE_THREAD zex build main.zex

Corrected:
    $ ZEX_CFLAGS=-O1 zex build main.zex
```

## E0701: use of a moved value

```text
A variable is used after its value was moved out with `own` (§16.2). A `var` can be
given a new value with `=` and used again; a `fix` cannot. A variable moved in only
one branch counts as moved after the branches meet. An argument that moves the owner of
what the same call borrows is this error too: `v.items.push(eat(own v))`.

Example:
    var a = [1, 2, 3]
    var b = own a
    print(a.len())           // a was moved on the line above

Corrected:
    var a = [1, 2, 3]
    var b = a.clone()
    print(a.len())
```

## E0702: move of an outer variable in a loop

```text
Inside a loop body, a variable declared outside the loop is moved, and some path
back to the start of the loop does not give it a new value first (§16.2). Assign it
again before the next pass, or move a copy.

Example:
    var item = [1]
    var all = List<[int]>()
    loop i in 0..3 {
        all.push(own item)     // item is empty on the second pass
    }

Corrected:
    var item = [1]
    var all = List<[int]>()
    loop i in 0..3 {
        all.push(item.clone())
    }
```

## E0703: move of something that is not an owner, or a `Seq` used twice

```text
Only an owner can give its value away (§16.2): not a borrowed parameter, a borrow
name (`fix b = a`), a loop variable, a name bound by a pattern, or a variable
captured by a closure. `try r` takes the error out of `r`, so `r` is an owner too;
`try` on a field or an element of something is this error.

A `Seq` value is used once (§18.2): walking it, calling a method on it, or passing
it uses it up, so a second use is also E0703, including the next pass of a loop.

Example:
    fc keep(own xs: [int]) { }
    fc f(xs: [int]) {
        keep(own xs)           // xs is borrowed
    }
    fc g(s: Seq<int>): int {
        s.sum() + s.sum()      // s is used up by the first sum()
    }

Corrected:
    fc keep(own xs: [int]) { }
    fc f(xs: [int]) {
        keep(xs.clone())
    }
    fc g(s: Seq<int>): int {
        fix n = s.sum()
        n + n
    }
```

## E0704: move while borrowed

```text
A variable is moved while a borrow of it is still in use (§16.2, §16.3 rule 1).
Move it after the last use of the borrow, or move a copy. Nor can an expression give
a variable a new value while an earlier part of it still moves the old one.

Example:
    var a = [1, 2]
    fix b = a                // b borrows a
    var c = own a            // a is still borrowed
    print(b.len())

Corrected:
    var a = [1, 2]
    fix b = a
    print(b.len())
    var c = own a
```

## E0705: change while borrowed for reading

```text
A place is changed, or borrowed with `mut`, while a read borrow of it is still in
use (§16.3 rule 1). This includes changing a collection inside a loop over it.

Example:
    var groups = [[1], [2]]
    fix g = groups[0]        // g borrows groups
    groups.push([3])         // groups is borrowed
    print(g)

Corrected:
    var groups = [[1], [2]]
    fix g = groups[0]
    print(g)
    groups.push([3])
```

## E0706: use while borrowed with `mut`

```text
A place borrowed with `mut` may only be used through that borrow until its last
use (§16.3 rule 2).

Example:
    var stats = [0, 0]
    fix s = mut stats
    print(stats.len())       // stats is borrowed by s
    s.push(1)

Corrected:
    var stats = [0, 0]
    fix s = mut stats
    s.push(1)
    print(stats.len())
```

## E0707: conflicting arguments

```text
Two arguments of one call borrow overlapping places and at least one of them
borrows with `mut` (§16.3). Two elements of one collection always overlap; two
different fields of one variable do not.

Example:
    fc swap(mut a: int, mut b: int) { fix t = a; a = b; b = t }
    var xs = [1, 2]
    swap(mut xs[0], mut xs[1])

Corrected:
    var xs = [1, 2]
    xs.swap(0, 1)
```

## E0708: moving a part out of its owner

```text
`return`, `fail` and the last expression of a function body move a named variable
out, but not a field or an element of one (§12). The value of a block is moved out of
it in the same way. Return a copy instead.

Example:
    fc first(own xs: [[int]]): [int] {
        return xs[0]
    }

Corrected:
    fc first(own xs: [[int]]): [int] {
        return xs[0].clone()
    }
```

## E0720: `yield` outside a lending function

```text
`yield` is only allowed in the body of a function that returns `Lend<T>` or
`Seq<T>` (§18), and not inside an anonymous function or a `defer`.

Example:
    fc f() {
        yield 1
    }

Corrected:
    fc f(): Seq<int> {
        yield 1
    }
```

## E0721: a lending function must yield exactly once

```text
Every path through a function that returns `Lend<T>` passes exactly one `yield`, or
fails before it (§18.1). The `yield` is not inside a `group`. Return `Seq<T>` to yield
many values.

Example:
    type Stack { items: [int]
        fc top(self): Lend<int> {
            if self.items.len() > 0 {
                yield self.items[0]
            }
        }
    }

Corrected:
    type Stack { items: [int]
        fc top(self): Lend<int> {
            if self.items.len() == 0 { panic("the stack is empty") }
            yield self.items[0]
        }
    }
```

## E0722: `yield` in a loop of a lending function

```text
A function that returns `Lend<T>` yields once, so its `yield` is not inside a loop
(§18.1). Find the value in the loop and `yield` after it.

Example:
    type Table { items: [int]
        fc all(self): Lend<int> {
            loop x in self.items { yield x }
        }
    }

Corrected:
    type Table { items: [int]
        fc all(self): Seq<int> {
            loop x in self.items { yield x }
        }
    }
```

## E0723: failing after `yield`

```text
A lending function may fail only before its `yield`: code after the `yield` runs
after the caller is done, and cannot report an error to it (§18.1).

Example:
    type File { path: str
        fc close(mut self) ! { }
    }
    fc open(p: str): Lend<File>! {
        var f = File(path: p)
        yield f
        try f.close()
    }

Corrected:
    type File { path: str
        fc close(mut self) ! { }
    }
    fc open(p: str): Lend<File>! {
        var f = File(path: p)
        yield f
        f.close() else { eprint("not closed") }
    }
```

## E0724: wrong `yield` mode

```text
A `Lend<mut T>` or `Seq<mut T>` function lends places with `yield mut x`; a
`Seq<own T>` function gives values away with `yield own x` or a temporary value; a
plain `Lend<T>` or `Seq<T>` function writes `yield x` (§18.2).

Example:
    type Stack { items: [int]
        fc each_mut(mut self): Seq<mut int> {
            loop i in 0..self.items.len() { yield self.items[i] }
        }
    }

Corrected:
    type Stack { items: [int]
        fc each_mut(mut self): Seq<mut int> {
            loop i in 0..self.items.len() { yield mut self.items[i] }
        }
    }
```

## E0725: invalid `with`

```text
`with name = call { }` needs a call of a lending function; a `Lend<T>!` call is
written `with x = try call() { }`; the form without a name is for `Lend<void>`
(§18.1).
`try` is refused there if the function lends a `T?` and cannot fail before that: look at
the value in the block. What a function that lends a `T!` gives is used without `with`.

Example:
    with n = 5 { print(n) }

Corrected:
    fix n = 5                // `with` is for what a call lends
    print(n)
```

## E0726: view value in a place that outlives it

```text
A view value lives only in local variables, parameters, fields of other views and
function results; not in a field of an ordinary type, a collection, a `static` or an
`Error` (§19 rule 1).

Example:
    type Holder { s: Slice<int> }

Corrected:
    type Holder { s: [int] }
```

## E0727: view type as a type argument

```text
A view type is a type argument only of another view, `Lend` or `Seq`, never of an
ordinary type (§19 rule 4). The same goes for types the compiler finds by itself, and
for the type parameters of functions; `map` of a `Seq` may give views.

Example:
    fix all: [Slice<int>] = []

Corrected:
    fix all: [[int]] = []
```

## E0728: view leaves the place where it is valid

```text
A function returns only views built from its parameters; a view of a local
variable would outlive what it borrows (§19 rule 3). A view of a fixed array and a
view made in a `with` block stay in their block. The value of a block cannot borrow
a variable that ends with the block (§16.3). A variable or a field that holds a view
only gets views of what is older than it is, and a view of a value without a name
ends with its statement. A value that is given where a borrowed `T?`, `T!` or interface
value is asked for becomes a new one for the borrow, which ends with the block.
A `yield` lends what is there, not the value of a block.

Example:
    fc evens(): Slice<int> {
        fix xs = [2, 4]
        xs[0..2]
    }

Corrected:
    fc evens(): [int] {
        [2, 4]
    }
```

## E0729: misplaced `mut` or `own`

```text
`mut` and `own` in a type are only allowed on the element of `Seq` and `Lend`
(`Lend<mut T>`, `Seq<own T>`) and on the fields of a `view type` (§18, §19);
`Lend<own T>` does not exist.

Example:
    type Editor { mut lines: [str] }

Corrected:
    type Editor { lines: [str] }
```

## E0730: calling `drop` directly

```text
`drop` of a type with `Drop` runs by itself, exactly once, when the owner goes out
of scope (§17). To destroy a value early, move it into `mem.drop`.

Example:
    type TempFile: Drop { path: str
        fc drop(mut self) { }
    }
    var f = TempFile(path: "a.txt")
    f.drop()

Corrected:
    import std.mem
    type TempFile: Drop { path: str
        fc drop(mut self) { }
    }
    var f = TempFile(path: "a.txt")
    mem.drop(own f)
```

## E0731: splitting a value with `Drop`

```text
`match own` and `fix pattern = own e` take a value apart, but a type with `Drop`
cannot be split: its `drop` must see the whole value (§16.4, §17).

Example:
    type TempFile: Drop { path: [int]
        fc drop(mut self) { }
    }
    fix f = TempFile(path: [1])
    fix TempFile(path) = own f

Corrected:
    type TempFile: Drop { path: [int]
        fc drop(mut self) { }
    }
    fix f = TempFile(path: [1])
    fix path = f.path.clone()
```

## E0732: `fail` inside `drop`

```text
`drop` returns no error and cannot `fail`; handle a cleanup error where it
happens, or add an explicit method such as `close(own self) !` (§17).

Example:
    type Link: Drop { n: int
        fc drop(mut self) {
            fail error("cannot close")
        }
    }

Corrected:
    type Link: Drop { n: int
        fc drop(mut self) {
            eprint("cannot close")
        }
    }
```

## E0733: a type with `Drop` declared `Copy`

```text
A value with `Drop` has exactly one owner, so its type cannot be `Copy` (§17).

Example:
    type Handle: Copy, Drop { id: int
        fc drop(mut self) { }
    }

Corrected:
    type Handle: Drop { id: int
        fc drop(mut self) { }
    }
```

## E0734: a lent value bound with `fix`

```text
A value that a lending call lends, or a view of it, cannot be held by `fix` or
`var` unless it is copied: the lending function must finish at a fixed point, and
the value may be its own temporary (§18.1). Use `with` for a block, or use the
value directly in an expression.

Example:
    type Stack { items: [[int]]
        fc top(self): Lend<[int]> { yield self.items[0] }
    }
    fix stack = Stack(items: [[1]])
    fix u = stack.top()
    print(u)

Corrected:
    type Stack { items: [[int]]
        fc top(self): Lend<[int]> { yield self.items[0] }
    }
    fix stack = Stack(items: [[1]])
    with u = stack.top() { print(u) }
```

## E0735: a value with a `Cell` lent in a copy

```text
A borrowed `T` becomes a `T?` or a `T!` by copying its bytes for the time of the
borrow. A `Cell` in it would be copied too, and what is written to the copy would
be lost (§20.4). Store the value as a `T?` from the start, or move it with `own`. The pairs of
`loop e in map` and `enumerate` are such copies too: write `loop (k, v) in map`. A
generic function that makes such a copy cannot be called with a type that holds a `Cell`;
`shared T` can be copied.

Example:
    type Counter { hits: Cell<int> }
    fc hit(c: Counter?) { }
    fix c = Counter(hits: Cell(0))
    hit(c)

Corrected:
    type Counter { hits: Cell<int> }
    fc hit(c: Counter?) { }
    fix c: Counter? = Counter(hits: Cell(0))
    hit(c)
```

## E0736: an allocator that cannot keep blocks

```text
A collection made with `List<T>.in(a)` or `Map<K, V>.in(a)` belongs to `a` for life,
and an allocator made on top of `a` may outlive the variable. So `a` must be one that
stays as long as there is a block of it: `mem.heap()`, `mem.Arena`, `mem.Pool` or
`mem.Tracking` (§21.2). Any other allocator can be the current one for a while:
`with allocator(a) { ... }`.

Example:
    import std.mem
    var buf: [u8; 1024] = [0; 1024]
    fix fixed = mem.FixedBuffer(mut buf)
    fix xs = List<int>.in(fixed)

Corrected:
    import std.mem
    fix arena = mem.Arena(mem.heap())
    fix xs = List<int>.in(arena)
```

## E0737: a borrow counted behind `shared` or `weak`

```text
The second check of borrows, on the code the compiler makes, does not know what a value
behind a `shared` or a `weak` holds. So it counts such a value as holding a borrow of
whatever it was reached through, unless it knows that it holds none, and it counts what
goes into memory that others may own too as kept for ever. A
program that reads a `shared` handle with a function in it, or a function behind a
`shared`, out of memory it only borrows (`self`, a parameter without `own`, a `with`) and
puts it into a list, a `Cell` or another `shared` is refused by it, though the first check
accepts it. Give the handle to the code by value and read it out there.

Example:
    type H { f: fc(): int }
    fc copy_first(xs: [shared H], mut out: [shared H]) { out.push(xs[0]) }

Corrected:
    type H { f: fc(): int }
    fc add(h: shared H, mut out: [shared H]) { out.push(h) }
    // the caller: add(xs[0], mut out)
```

## E0740: an unsafe operation outside `unsafe`

```text
Reading or writing through a raw pointer, calling an `unsafe fc` or a function of C,
and using a `static var` are only allowed inside `unsafe { ... }` or the body of an
`unsafe fc` (§22.1): the compiler cannot check that they keep the rules of memory.

Example:
    fc first(p: *int): int {
        p.read()
    }

Corrected:
    fc first(p: *int): int {
        // SAFETY: the caller gives a pointer that can be read
        unsafe { p.read() }
    }
```

## E0741: an `unsafe fc` used as a value

```text
Whoever calls a function value or a method of an interface does not see that the
function behind it is `unsafe`. So an `unsafe fc` cannot be a `fc` value and cannot
implement a method of an interface that is not an `unsafe fc` there (§22.1). Wrap the call in a function that keeps
what it asks for.

Example:
    import core.ptr
    unsafe fc peek(a: usize): u8 { ptr.from_addr<u8>(a).read() }
    fix f = peek

Corrected:
    import core.ptr
    unsafe fc peek(a: usize): u8 { ptr.from_addr<u8>(a).read() }
    // SAFETY: only called with addresses of the device
    fix f = fc(a: usize) { unsafe { peek(a) } }
```

## E0742: a type that cannot cross to C

```text
Only numbers, `bool`, raw pointers, `extern fc` pointers, records with `@repr(c)`,
choices without data that have `@repr(c_int)` or another integer type, and fixed
arrays of these inside a record can be passed to or returned from C (§23).

Example:
    import std.c.{c_char, c_int}
    extern "C" {
        fc puts(s: str): c_int
    }

Corrected:
    import std.c.{c_char, c_int}
    extern "C" {
        fc puts(s: *c_char): c_int
    }
```

## E0743: a bad `extern` declaration

```text
A function declared with `extern "C"` follows the rules of C: no generic parameters,
no `mut` or `own`, no default values, `...` only as the last parameter and only in a
function without a body (§23).

Example:
    import std.c.{c_void}
    extern "C" {
        fc free(own p: *c_void)
    }

Corrected:
    import std.c.{c_void}
    extern "C" {
        fc free(p: *c_void)
    }
```

## E0744: a misplaced or malformed annotation

```text
`@repr`, `@packed`, `@align`, `@link`, `@export`, `@thread_local`, `@inline`,
`@noinline`, `@cold` and `@skip` each have a fixed form and a fixed place (§35).
Others, such as `@pure`, `@fresh`, `@no_overflow` and `@lang`, are promises that
the compiler builds on without a check: only the library in `lib/` may write them.

Example:
    @packed type Kind { | A | B }
    @pure fc f(x: int): int { x }

Corrected:
    @packed type Kind { a: u8; b: u32 }
    fc f(x: int): int { x }
```

## E0746: `unsafe` denied by the package

```text
The package has `unsafe = "deny"` in its `zex.toml` (§22.1), so `unsafe { }`,
`unsafe fc` and `unsafe` before an interface are errors in all of its files.

Example:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    unsafe = "deny"
    // src/main.zex
    fc first(p: *int): int { unsafe { p.read() } }
    fc main() { }

Corrected:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    unsafe = "deny"
    // src/main.zex
    fc first(p: [int]): int { p[0] }
    fc main() { }
```

## E0747: an opaque C type used by value

```text
A `type` declared inside `extern "C" { }` has no known size: only a pointer to it can
be used (§23).

Example:
    extern "C" { type Db }
    fc f(db: Db) { }

Corrected:
    extern "C" { type Db }
    fc f(db: *Db) { }
```

## E0748: a `mut` borrow, a slice or a view of a part of a packed record

```text
A field of a `@packed` record may stand at an address its type does not allow, so it
cannot be borrowed `mut` (§25.1). Copy it, change the copy, and store it back. For the
same reason an array in such a record has no slice (`a[i..j]`), no `view()` and no
`contains`: copy the array first.

Example:
    @packed type Head { kind: u8; size: u32 }
    fc grow(mut n: u32) { n += 1 }
    var head = Head(kind: 1, size: 2)
    grow(mut head.size)

Corrected:
    @packed type Head { kind: u8; size: u32 }
    fc grow(mut n: u32) { n += 1 }
    var head = Head(kind: 1, size: 2)
    var n = head.size
    grow(mut n)
    head.size = n
```

## E0749: an `unsafe interface` without `unsafe`, or the other way round

```text
A type with an `unsafe interface` promises what the compiler cannot check: an
`Allocator` gives memory that nobody else uses, as much as was asked for. Safe code
relies on it, so the type says `unsafe` before the interface (§22.1). An interface that
extends one is an `unsafe interface` too. Before any other interface `unsafe` says
nothing and is an error.

Example:
    unsafe interface Source { unsafe fc at(self, i: int): *u8 }
    type Bytes: Source { data: *u8
        unsafe fc at(self, i: int): *u8 { self.data.offset(i.to_isize()) }
    }

Corrected:
    unsafe interface Source { unsafe fc at(self, i: int): *u8 }
    type Bytes: unsafe Source { data: *u8
        unsafe fc at(self, i: int): *u8 { self.data.offset(i.to_isize()) }
    }
```

## E0750: above the tier of the package

```text
`tier` in `zex.toml` says how much a package may use (§27.1): `core` allocates no
memory, `alloc` does, and `std` also has the operating system. What only tests have (a
`test` block, what stands under `@if(build.test)`, files in `tests/`) may use all.

Example:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    tier = "core"
    // src/lib.zex
    pub fc names(): [str] { [] }

Corrected:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    tier = "alloc"
    // src/lib.zex
    pub fc names(): [str] { [] }
```

## E0751: a `@thread_local static` whose first value is made by code

```text
Every thread has its own copy of a `@thread_local static`, and it finds the first value
there because that value is part of the program file (§25.2). A number, a text, `none`,
`ptr.null()`, an empty collection, and arrays, tuples, records and variants of those can be
part of it. Code makes the rest: a collection with items in it, a field of the type it is
a field of (`next: Node?`), a record with a `where`, a conversion like `Age(80)`, arithmetic
with `f32`. That code runs once, on the first thread, so every other thread would find
zeros. Start with a value of the first kind, and make the rest where a thread needs it.

Example:
    @thread_local static var SEEN: [int] = [1, 2]

Corrected:
    @thread_local static var SEEN: [int] = []
```

## E0752: a borrow of a `@thread_local static` across a pause of the task

```text
After a pause (a sleep, a channel, a lock, a file, the end of a `group`) a task may go on
in another thread, and every thread has its own copy of a `@thread_local static` (§25.2).
A view or another borrow of it that is still used then would show the copy of the thread
that the task left. So in a program that starts tasks no such borrow is alive across a call
that may pause. That is every call of which the compiler cannot prove that it does not: it
follows the calls of the whole program, also those through function values and interfaces
and the `drop` at the end of a block. Copy the value out before the call, or end the use of
the borrow before it and take the variable by its name again after it.

Example:
    import std.time
    @thread_local static STEPS: [int; 3] = [1, 5, 20]
    fc main() {
        spawn {
            fix steps = STEPS.view()
            time.sleep(1ms)
            loop n in steps { print(n) }
        }
    }

Corrected:
    import std.time
    @thread_local static STEPS: [int; 3] = [1, 5, 20]
    fc main() {
        spawn {
            fix steps = STEPS
            time.sleep(1ms)
            loop n in steps { print(n) }
        }
    }
```

## E0753: a C name that a function cannot be exported under

```text
The name in `@export` is one for the whole program, the C library included (§23). So it
is not one that C keeps (`_` at the start), not `main`, not one of Zex's runtime (`zx_`
at the start), and not one of a variable of the C library, such as `errno`, `stdout` or
`optarg`: the library would read the code of the function as its variable. The list of the
variables is the same on every system. A function of the C library may be replaced. Then
the library calls yours too, so it must have the types and the behaviour that C gives it:
the compiler does not check that.

Example:
    import std.c.{c_int}
    @export("errno")
    extern "C" fc last(): c_int { 0 }

Corrected:
    import std.c.{c_int}
    @export("shop_last_error")
    extern "C" fc last(): c_int { 0 }
```

## E0850: a value that cannot go to another task

```text
What a task or a thread uses moves there, and its result comes back, so both must be
`Send` (§31.1). A `Cell`, a raw pointer, a view, a function value and whatever holds one
of them are not: two threads could change the same memory at once. The closure of
`thread.spawn` is written in the call, where what it holds can be seen. A task of a
`group` may use a view, when what the view borrows is `Send` (§30.1), and so may the
closure of `rt.blocking`.

Example:
    fix seen = shared Cell(0)
    fix t = spawn { seen.set(1) }
    t.wait() else { print(err.message()) }

Corrected:
    import std.sync.{Atomic}
    fix seen = shared Atomic(0)
    fix t = spawn { seen.store(1) }
    t.wait() else { print(err.message()) }
```

## E0851: `mut` argument of a task

```text
A task started with `spawn` may live longer than the function that started it, so it
cannot borrow a variable to change it (§28.2). Give it a value of its own and take the
result back with `wait`, or share a `Mutex`. A task of a `group` may borrow a variable
that is declared before the `group` (§30.1), but not one of the `group` itself.

Example:
    fc count(mut n: int) { n += 1 }
    var n = 0
    spawn count(mut n)

Corrected:
    fc count(n: int): int { n + 1 }
    fix t = spawn count(0)
    print(t.wait() else 0)
```

## E0852: `return` in a `spawn` block

```text
The block runs in another task, so it cannot return from the function around it. The
last value of the block is the result of the task; `fail` ends the task with an error
(§28.1).

Example:
    fix t = spawn { return 1 }

Corrected:
    fix t = spawn { 1 }
    print(t.wait() else 0)
```

## E0853: the error of a task is lost

```text
A task that can fail was started and its handle thrown away: nobody would hear of the
error (§28.1). Keep the handle and `wait` for it, handle the error inside the task, or
write `fix _ = spawn ...` when it does not matter.

Example:
    fc save(n: int)! { if n < 0 { fail error("below zero") } }
    spawn save(1)

Corrected:
    fc save(n: int)! { if n < 0 { fail error("below zero") } }
    fix t = spawn save(1)
    t.wait() else { print(err.message()) }
```

## E0854: an `Error` type that cannot leave its task

```text
Any error can be the result of a task, and an `Error` does not show which type it is. So
a type that is an `Error` holds only what is `Send` (§31.1): no `Cell`, no raw pointer and
no function value. A program that starts no task and no thread may have such a type.

Example:
    import std.thread
    type Broken: Error {
        retry: fc(): bool
        fc message(self): str { "broken" }
    }

Corrected:
    type Broken: Error {
        can_retry: bool
        fc message(self): str { "broken" }
    }
```

## E0855: an arm that a `select` cannot wait for

```text
An arm of a `select` begins with `ch.recv()`, `ch.send(...)` or `t.wait()`, where `ch`
is a channel or one end of it and `t` a task with a name (§29.1). The result of `wait`
needs a name, as it may be an error. Besides those arms there is one `after`, or one
`else`, or neither.

Example:
    fix ch = Channel<int>(capacity: 1)
    select {
        n = ch.len() -> print(n)
        else -> print("nothing yet")
    }

Corrected:
    fix ch = Channel<int>(capacity: 1)
    select {
        n = ch.recv() -> print(n else 0)
        else -> print("nothing yet")
    }
```

## E0856: a change to the copy of a variable in a task

```text
A `spawn` block takes a copy of each variable that can be copied (§28). A change to that
copy, by an assignment, as a `mut` argument or by a method with `mut self`, would be lost:
the variable outside stays as it is. Give the new value back as
the result of the task, or share an `Atomic` or a `Mutex`. A task that needs a variable
to work with declares one. In a `group` a task borrows the variables from outside of it,
and may change them (§30.1).

Example:
    var n = 0
    fix t = spawn { n += 1 }
    t.wait() else { print(err.message()) }
    print(n)

Corrected:
    var n = 0
    fix t = spawn { n + 1 }
    n = t.wait() else 0
    print(n)
```

## E0857: a change from parts that run at the same time

```text
A function value for `std.par` runs in several tasks at the same time (§37.7). It may
read what is outside of it and change only what it is given: with a change to a variable
outside, the result would depend on which part comes first. Give the new value back and
let `par.sum` or `par.reduce` put the parts together, or share an `Atomic` or a `Mutex`.

Example:
    import std.par
    fix xs = [1, 2, 3]
    var n = 0
    fix ys = par.map(xs, fc(x) { n += x; x * 2 })

Corrected:
    import std.par
    fix xs = [1, 2, 3]
    fix ys = par.map(xs, fc(x) { x * 2 })
    fix n = par.sum(0..xs.len(), fc(i) { xs[i] })
```

## E0858: a `thread.scope` that cannot see its threads

```text
The threads that the closure of `thread.scope` starts with `thread.spawn` may borrow what
is outside of it, and all have ended when the call is over (§32.2). Which they are is read
from the closure, so it is written in the call. A name that hides `std.thread` or its
`scope` is refused for the same reason.

Example:
    import std.thread
    fix n = 3
    fix f = fc() { print(n) }
    thread.scope(f)

Corrected:
    import std.thread
    fix n = 3
    thread.scope(fc() {
        thread.spawn(fc() { print(n) })
    })
```

## E0859: tasks or threads with `panic = "abort"`

```text
With `panic = "abort"` a panic ends the program at once, and nothing is cleaned up. Tasks
and threads need the other way: who waits for one is told of its panic, and one that is
cancelled leaves through its `defer` and `drop` (§28.1, §30.2). A program that starts one,
itself or through a package or `std`, keeps `panic = "unwind"`.

Example:
    $ zex build      # zex.toml: panic = "abort", and main.zex has `spawn`

Corrected:
    $ zex build      # zex.toml: panic = "unwind", or without the line
```

## E0902: construct of a later version

```text
`annotation` declarations are not supported yet.

Example:
    annotation route(path: str)
    fc home(): str { "home" }

Corrected:
    fc home(): str { "home" }
```

## E0904: compile-time form of a later version

```text
`const fc`, `const loop`, `const assert` and `const` parameters are not supported
yet.

Example:
    const fc square(n: int): int { n * n }

Corrected:
    fc square(n: int): int { n * n }
```

## E0906: module not available

```text
The modules of the library that a program can import in this version are
core.atomic, core.fmt, core.ops, core.ptr, std.base32, std.base58, std.base64,
std.base85, std.breaker, std.c, std.cache, std.cli, std.collections,
std.compress, std.cookie, std.csv, std.db.sql, std.db.value, std.decimal,
std.env, std.fs, std.hash, std.hex, std.html, std.http, std.http.conditional,
std.http.date, std.http.form, std.http.jar, std.http.negotiate, std.http.range,
std.http.redirect, std.http.router, std.io, std.json, std.math, std.mem,
std.metrics, std.multipart, std.net, std.par, std.path, std.proc, std.punycode,
std.quoted_printable, std.rand, std.ratelimit, std.regex, std.retry, std.rt,
std.steady, std.sync, std.test, std.text, std.thread, std.time, std.toml and
std.url. Modules of this package are under `app`, those of others under the name
of the package.

Example:
    import std.db

Corrected:
    import std.fs
```

## E0907: key type not supported

```text
Map keys and Set elements need `Hash` (§7.4). Integer types, bool, char, str, bytes,
Duration and Size have it, and so does a type, a tuple, a list or an optional when all
of its parts do. `f32` and `f64` have none, as `nan` is not equal to itself. A type
with an `eq` of its own needs a `hash` of its own, and a type parameter the bound
`Hash`.

Example:
    fix m = Map<f64, int>()

Corrected:
    fix m = Map<int, int>()
```

## E0908: literal form of a later version

```text
`x.[a, b]` is not supported yet.

Example:
    fix q = p.[a, b]

Corrected:
    fix q = [1, 2]
```

## E0909: not for the interpreter

```text
`--interp` runs a program without building it. The interpreter has no raw memory and
no C, so a program with `unsafe` or `extern` runs only as an executable (§39.1):
without `--interp`.

Example:
    $ zex run --interp sqlite.zex

Corrected:
    $ zex run sqlite.zex
```

## E1001: `zex.toml` cannot be read

```text
The file is not TOML, or it uses a form of TOML that `zex.toml` has no use for: keys
with a `.`, lists of tables, texts of several lines, numbers with a fraction, dates.

Example:
    # zex.toml
    [package]
    name = shop
    version = "0.1.0"

Corrected:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
```

## E1002: unknown key in `zex.toml`

```text
A key or a table that has no meaning is an error: a typing mistake must not silently
turn a setting off (§38.2).

Example:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    teir = "core"

Corrected:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    tier = "core"
```

## E1003: wrong value in `zex.toml`

```text
The value does not fit its key, or a key that must be there is missing (§38.2).

Example:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    tier = "os"

Corrected:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    tier = "std"
```

## E1004: part of `zex.toml` that is not supported yet

```text
The table belongs to a later version.

Example:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    [workspace]
    members = ["api", "worker"]

Corrected:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
```

## E1101: the C compiler cannot guard the stack

```text
Below the stack of a program there is a guard: memory that faults when it is touched,
so a program that runs out of stack stops with "panic: stack overflow". A function
with a large local value, such as a fixed array of many megabytes, could jump over the
guard and write into other memory. So `zex build` asks the C compiler to touch every
page of a large frame in order from the top: `-fstack-clash-protection` on Linux,
`-fstack-check` on macOS. zex gives that flag itself, after those of `ZEX_CFLAGS`, and does
not rest on what a C compiler turns on by default. A C compiler that does not take that
flag, or takes it and makes the same code, cannot build a program that keeps its memory
safe, and `zex build` stops. `zex doctor` says which compiler it found and what it said.

Example:
    $ CC=old-cc zex build app.zex

Corrected:
    $ CC=clang zex build app.zex
```

## E1102: C library not found

```text
A C library named in `[link] libs` of `zex.toml` or with `@link` was not found, or
`ZEX_LIB_DIRS` is wrong. zex looks for the file itself and gives the linker its path:
first in the directories of `ZEX_LIB_DIRS`, in their order, then where the C compiler has
its libraries (on macOS `usr/lib` of the SDK). For the library `z` that is `libz.so` or
`libz.a` on Linux (only `libz.a` for a program that is linked static), and on macOS
`libz.tbd`, `libz.dylib` or `libz.a`, in that order. On Windows it is `libz.a`, then
`libz.dll.a`: with that one the program needs the DLL when it runs. `ZEX_LIB_DIRS` is split as `PATH` is, and each directory
is an absolute path: an empty or a relative one is this error.

Example:
    $ ZEX_LIB_DIRS=vendor/lib zex build

Corrected:
    $ ZEX_LIB_DIRS=/opt/vendor/lib zex build
```

## W0001: annotation ignored

```text
This annotation has no effect: it is one of the language that this version does not
use yet, or one that zex does not know.

Example:
    @must_use
    fc f(): int { 1 }

Corrected:
    fc f(): int { 1 }
```

## W0002: unused variable

```text
A variable is declared but never used. Prefix the name with `_` to silence this.

Example:
    fix x = 5

Corrected:
    fix _x = 5               // or use it
```

## W0003: unreachable match arm

```text
An arm can never match because earlier arms already cover every value it would.

Example:
    fix b = true
    print(match b { _ -> 0, true -> 1 })

Corrected:
    fix b = true
    print(match b { true -> 1, _ -> 0 })
```

## W0004: `unsafe` without its reason

```text
Under `zex check --strict` every `unsafe { }` block needs a comment that says why
the code in it is sound, on the same line or right above. The comment starts with
exactly `// SAFETY:` (§22.1).

Example:
    fc f(p: *int): int { unsafe { p.read() } }

Corrected:
    // SAFETY: p points to a local that is still alive
    fc f(p: *int): int { unsafe { p.read() } }
```

## W0005: nothing but a string in an interpolation

```text
A string holds an interpolation, and the interpolation is nothing but another string.
That is allowed and rarely meant: in `"{" + "}"` the first `{` starts an interpolation,
which holds the string ` + `. Write `\{` for a brace. A string with a format after it,
as in `{"a":>8}`, is not reported.

Example:
    print("{" + "}")

Corrected:
    print("\{" + "}")
```

## E1103: two sources for one package

```text
In a build a package is its name and the large number of its version. Two places ask
for the same one from two addresses, or at two commits that have no order (`rev`). Zex
does not choose one silently (§38.3).

Example:
    $ zex add https://example.com/zex/html   # needs markdown from another address

Corrected:
    $ zex remove markdown     # the one of this package
    $ zex add https://example.com/zex/html
```

## E1104: tag does not fit the version

```text
The tag of a release is `v` and the `version` in the `zex.toml` of the package at that
commit (§38.3).

Example:
    $ zex add https://example.com/zex/markdown --tag stable

Corrected:
    $ zex add https://example.com/zex/markdown --tag v1.4.0
```

## E1105: content of a package has changed

```text
What was fetched is not what `zex.lock` has the hash of: the files are others than when
the package was added. A tag may have been moved, or someone is between you and the
repository. Nothing is built from it. `zex vendor` writes the files in `vendor/` again
when those were changed. It is also this error when `zex.lock` says that a package has no
`unsafe`, no C functions or no C code, and the files have (§38.3).

Example:
    $ zex build

Corrected:
    $ zex remove markdown      # only when the change is meant to be there
    $ zex add https://example.com/zex/markdown --tag v1.4.1
```

## E1106: `zex.lock` does not fit `zex.toml`

```text
`zex.toml` asks for a package, a version or a feature that `zex.lock` does not have.
Only `zex add`, `zex remove` and `zex update` change `zex.lock`; a build uses it as it
is (§38.3).

Example:
    $ zex build      # after editing [dependencies] by hand

Corrected:
    $ zex update
```

## E1107: `zex.lock` has more than is needed

```text
With `--locked` the lock file has exactly the packages of the build (§38.3).

Example:
    $ zex build --locked

Corrected:
    $ zex update
```

## E1108: files of a package not accepted

```text
A package has plain files and directories with names that mean the same on every
system. Links, `..`, a file named `.git`, names that are not UTF-8, two names that
differ only in the case of letters and names such as `A.ZEX` are refused, so that a package cannot reach
outside of its directory (§38.3).

Example:
    $ zex add https://example.com/zex/links --tag v1.0.0

Corrected:
    $ zex add https://example.com/zex/links --tag v1.0.1
```

## E1109: package is too large

```text
A package has at most 200 MB, 50,000 files and 50,000 directories, so that one cannot
fill the disk. All that one command fetches has at most ten times as much. `--max-size`
gives another limit on the size, not on the number of files, and only for the command
it stands in: a larger package in the cache is refused too when a later command does
not have it (§38.3).

Example:
    $ zex add https://example.com/zex/models --tag v1.0.0

Corrected:
    $ zex add https://example.com/zex/models --tag v1.0.0 --max-size 500mb
```

## E1110: git failed

```text
Packages are fetched with the `git` of the machine, which is missing or gave the error
that is shown. `zex doctor` shows whether there is one (§38.3).

Example:
    $ zex add https://example.com/zex/markdwon --tag v1.4.0

Corrected:
    $ zex add https://example.com/zex/markdown --tag v1.4.0
```

## E1111: package is not at hand

```text
With `--offline` nothing is fetched, and this package is not in the cache nor in
`vendor/`. `zex lsp` works like that always (§38.3).

Example:
    $ zex build --offline

Corrected:
    $ zex build
```

## E1112: package of a higher tier

```text
A package can need only packages of its own tier or a lower one (§38.3): one of tier
`core` needs `core`, one of tier `alloc` needs `core` and `alloc`.

Example:
    $ zex build      # tier = "core", and a package in [dependencies] of tier "std"

Corrected:
    $ zex build      # tier = "std"
```

## E1113: package can do more than before

```text
The new version has `unsafe`, declares C functions or brings C code, and the one in
`zex.lock` did not, or `zex update` brings a package that is new and has them. That may
be right, and it is also what an attack through a small update looks like, so someone
has to look at it. `zex add` and `zex remove` can change the version of another package
too (§38.3).

Example:
    $ zex update markdown

Corrected:
    $ zex update markdown --allow markdown
```

## E1114: `zex.lock` cannot be read

```text
The file is written by `zex add`, `zex remove` and `zex update`, not by hand. Here it has
a key or a value that they do not write, or it is of a newer version of Zex. A command
that reads the package says so even when the package needs no other.

Example:
    $ zex build      # zex.lock: lock = 99

Corrected:
    $ zex update     # after removing zex.lock
```

## E1115: packages need each other

```text
A package needs itself, directly or through others. What both use goes into a third
package (§38.3).

Example:
    $ zex build      # a needs b, and b needs a

Corrected:
    $ zex build      # a and b need c
```

## E1116: no package there

```text
The directory has no `zex.toml` and `src/lib.zex`: only a library can be used by other
packages (§38.1). It is also this error when `zex update` is given a name that no
package of the build has.

Example:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    [dependencies]
    models = { path = "../no_such_dir" }

Corrected:
    $ zex new models --lib      # next to this package
```

## E1117: no such tag or commit

```text
The repository has no tag or commit of that name (§38.3).

Example:
    $ zex add https://example.com/zex/markdown --tag v9.9.9

Corrected:
    $ zex add https://example.com/zex/markdown --tag v1.4.0
```

## E1118: package has no such feature

```text
The features of a package are those under `[features]` in its `zex.toml` (§38.2).

Example:
    $ zex add https://example.com/zex/imaging --tag v0.9.2 --features webpp

Corrected:
    $ zex add https://example.com/zex/imaging --tag v0.9.2 --features webp
```

## E1119: import of a package that is not asked for

```text
A package sees `std`, its own modules under `app`, and the packages of its
`[dependencies]`; those of `[dev-dependencies]` only in the files of `tests/` (§38.1). What other
packages need is not seen.

Example:
    // src/main.zex
    import markdown

    fc main() { }

Corrected:
    // src/main.zex
    fc main() { }
```

## E1120: command cannot change `zex.toml`

```text
`zex add` and `zex remove` change one entry and leave everything else of the file as it
is. Here the entry is there already, is not there, or is written in a way they do not
change (§38.3).

Example:
    $ zex remove markdwon

Corrected:
    $ zex remove markdown
```

## E1121: `zex.lock` or `zex.toml` leads out of the package

```text
`zex add`, `zex remove`, `zex update` and `zex vendor` write what a link named
`zex.lock` or `zex.toml` leads to only when that file is in the package too. A project
that someone sends could otherwise have zex change the files of another one (§38.3).

Example:
    $ zex update      # zex.lock -> ../other/zex.lock

Corrected:
    $ zex update      # zex.lock is a file of the package
```

## E1122: `ZEX_HOME` can be written by others

```text
Packages are kept in `ZEX_HOME` (`~/.zex` when it is not set) only while it and its
directories are real directories, not links, of the user who runs zex, that neither
their group nor others can write: anybody who can write there could put a package in
place of another. zex never changes the modes itself; the help says what does it.
Builds do not use the objects kept there either, and each of them says so (§39.2).

Example:
    $ zex update      # ~/.zex is drwxrwxr-x

Corrected:
    $ chmod go-w ~/.zex ~/.zex/*
    $ zex update
```

## E1123: `target` leads through a link to what zex did not make

```text
zex removes nothing by going through a link, and does not decide by what a directory
holds. When `target`, a directory under it on the way to what zex makes, or a directory
of the path typed to it (`zex build sub` with `sub -> ../other`), is a link and the
stamp of this user is not there (`target/.zex-stamp`, with a copy in
`ZEX_HOME/targets`), zex neither removes nor writes anything and stops. A project that
someone sends could otherwise have zex remove files elsewhere. `zex clean` does not
remove anything through a link either (§39.2).

Example:
    $ zex build       # target -> ../other

Corrected:
    $ rm target && zex build
    $ mkdir ../mine && ZEX_TARGET_DIR=../mine zex build    # an empty directory of your own
```

## E1125: others can write the output directory

```text
zex builds in `target/` only while it, each directory above it (by lstat, links
included) and each directory under it that zex uses (of the machine, of the profile,
`gen.c`, `gen.o`, `pgo`) belong to the user who runs zex or to root, and neither their
group nor others can write them; above `target/` the sticky bit is enough (as on `/tmp`)
when what is passed through in it is the user's. Otherwise anybody who can write there
could put an object in place of one zex made, or swap `target/` while zex builds, so zex
builds in `ZEX_HOME/cache` instead, says so once for the project, and reads and runs
nothing from `target/`; without a `ZEX_HOME` it can use, in a new temporary directory
that goes afterwards. E1125 is when not even that can be made. It also comes when a
level changes while zex makes `target/` or removes what is in it: zex stops, removes
nothing, and forgets the stamp of that `target/`, so once the modes are right what is
there is removed and built again. zex never changes the modes itself; the help says
what does it (§39.2).

Example:
    $ TMPDIR=/shared zex build   # target/ is drwxrwxrwx, ZEX_HOME is drwxrwxr-x

Corrected:
    $ chmod go-w target ~/.zex
    $ zex build
```

## E1126: the lock of the output directory is not a file

```text
Every zex holds `target/.zex-stamp.lock` while it builds, and one that has to remove
what is in `target/` waits until the others are done. When that file is a symbolic link,
or not a file (a directory, a fifo), zex stops rather than build without the lock, and
removes nothing; `zex clean` too. A project that someone sends could otherwise have zex
remove what another zex is building, or wait for ever (§39.2).

Example:
    $ zex build       # target/.zex-stamp.lock -> /dev/null

Corrected:
    $ rm target/.zex-stamp.lock && zex build
```

## E1127: a name of zex on what zex cannot remove

```text
When the stamp of `target/` is not the same, and in `zex clean`, zex removes only files
and links with the names it gives to what it makes, in the directories it names
(`gen.c`, `gen.o`, `pgo` of each profile); everything else stays. Something with such a
name that is not a file or a link (a directory, a fifo, a device), or a file that is
still there after zex removed it, is not removed: zex stops, and uses nothing in that
`target/` (§39.2).

Example:
    $ zex build       # target/debug/gen.o/0123456789abcdef0123456789abcdef.o/ is a directory

Corrected:
    $ mv target/debug/gen.o/0123456789abcdef0123456789abcdef.o ~/kept && zex build
```

## E1128: `--pgo` where others can write the output directory

```text
`zex build --pgo` runs a command, and the command runs the program. When others can
write `target/` or a directory above it, zex builds in `ZEX_HOME/cache` and runs
nothing from `target/`, but it cannot know what a command runs: a script, `sh -c`, or
another spelling of the path could start a program that someone else put in
`target/release/`. So `--pgo` is refused there, before anything is built. Make
`target/` safe, or build elsewhere (§39.2). With umask 002, as on Ubuntu, the group can
write every new directory; `chmod g-w` on those that the error names is enough then.

Example:
    $ zex build --release --pgo ./bench.sh     # target/ is drwxrwxrwx

Corrected:
    $ chmod go-w target && zex build --release --pgo ./bench.sh
    $ ZEX_TARGET_DIR=~/build/app zex build --release --pgo ./bench.sh
```

## E1129: address of a package not accepted

```text
A package comes from `https://...`, `ssh://...` or `user@host:path`. Another kind of
address, one with a password in it, or one that git could take for an option is refused
before git sees it. So is a commit after `--rev` that is not written in full (40 or 64
digits from `0` to `f`). A directory is given with `path` (§38.3).

Example:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    [dependencies]
    markdown = { git = "file:///srv/markdown", tag = "v1.4.0" }

Corrected:
    # zex.toml
    [package]
    name = "shop"
    version = "0.1.0"
    # with the address it has on the network:
    # markdown = { git = "https://example.com/zex/markdown", tag = "v1.4.0" }
```

## E1130: package has another name

```text
The name in `[dependencies]` is the one in the `zex.toml` of the package (§38.3).

Example:
    $ zex build      # zex.toml: md = { path = "../markdown" }

Corrected:
    $ zex build      # zex.toml: markdown = { path = "../markdown" }
```

## E1131: the C compiler did not finish

```text
The C compiler, or a program that it started (`cc1` of gcc, the frontend of clang, the
linker), was stopped by a signal, got no more memory, or could not be started. It did
not refuse the code, so there may be nothing wrong with the program. zex keeps nothing
of what was half made: once the cause is gone, the same command builds it.

SIGKILL usually comes from the system when memory is short. Free some memory and build
again; to split a very long function can help too, as a C compiler can need much memory
for one. SIGSEGV, SIGABRT, SIGILL, SIGBUS, SIGFPE and SIGTRAP mean that the compiler
crashed. That is usually a fault in the C compiler, though the C code that it was
given, also what zex wrote, may have set it off: another version, or another compiler
in `CC`, may do. On Linux `zex bindgen` lets the C compiler use 4096 MB of memory at
most, and one that needs more often crashes: there a header that includes less may do.
gcc says it when it gets no more memory, and ends by itself. When a program could not
be started, the machine had no room for one more, or the C compiler is not installed
whole.

Example:
    $ zex build       # while other programs use nearly all the memory

Corrected:
    $ zex build       # once they have ended
```

## E1201: header cannot be read

```text
`zex bindgen` has the C compiler expand the header, and the compiler refuses it, or the
file cannot be read. What the compiler said is shown. Directories for `#include` are
given with `-I`, macros with `-D` (§23).

Example:
    $ zex bindgen no_such_file.h

Corrected:
    $ zex bindgen -I /opt/sqlite/include /opt/sqlite/include/sqlite3.h
```

## E1202: header is over a limit

```text
After the C compiler expanded it the header has more than 256 MB, more than 1,048,576
declarations or types, or declarations that are nested more than 256 deep; the result
has more than 65,536 declarations and fields, for which `--allow` takes a part; or the C
compiler did not end in 60 seconds (§23).

Example:
    $ zex bindgen deep.h

Corrected:
    $ zex bindgen sqlite3.h
```

## E1203: declarations do not fit the header

```text
The C compiler compared what `zex bindgen` made with the header itself, and something
differs: a size, the place of a field, the type of a function. Nothing is written, as
such a declaration would corrupt memory. This is a bug in `zex`; `--block <prefix>`
leaves the declaration out (§23).

Example:
    $ zex bindgen strange.h

Corrected:
    $ zex bindgen strange.h --block strange_fn
```

## E1204: nothing to translate

```text
Of what was asked for, the header declares nothing: no name begins with the prefix
after `--allow`, or there is no `enum` of the name after `--enum-choice`, or one with
two names for one number, which no choice has. A header can also consist only of
`#include`: what those files declare needs `--include` (§23).

Example:
    $ zex bindgen sqlite3.h --allow sqlite4_

Corrected:
    $ zex bindgen sqlite3.h --allow sqlite3_
```

## E1205: output of the C compiler is not understood

```text
`zex bindgen` learns from what the C compiler writes which files a header reads, and
checks each of them. When it cannot tell which ones those are, it makes nothing: a file
could go unchecked. `CC` names the C compiler; gcc and clang are known (§23).

Example:
    $ CC=my-cc zex bindgen sqlite3.h

Corrected:
    $ CC=clang zex bindgen sqlite3.h
```

## E1400: `zex bundle` has nothing to make

```text
`zex bundle` makes an app of macOS, on macOS, from a package whose `zex.toml` has a
`[bundle]` table with an `id` (§37.9).

Example:
    $ zex bundle --target linux-x64

Corrected:
    $ zex bundle --target macos-arm64
```

## E1401: id of the app not accepted

```text
`[bundle] id` is two or more parts of `A-Z a-z 0-9 -` joined by `.`, at most 155
characters, as macOS wants it (§37.9).

Example:
    $ zex bundle      # zex.toml: [bundle] id = "notes"

Corrected:
    $ zex bundle      # zex.toml: [bundle] id = "com.example.notes"
```

## E1402: name or version of the app not accepted

```text
`[bundle] name` has 1 to 64 characters, does not start with `.` or `-`, and has no `/`,
`:`, `\`, control character or mark of writing direction. `version` is one to three
numbers of at most 9 digits joined by `.` (§37.9).

Example:
    $ zex bundle      # zex.toml: [bundle] name = "Notes/2"

Corrected:
    $ zex bundle      # zex.toml: [bundle] name = "Notes 2"
```

## E1403: icon of the app not accepted

```text
`[bundle] icon` is a PNG file of the package, named by a relative path with no `.` or
`..`, not through a symbolic link, of at most 16 MiB (§37.9).

Example:
    $ zex bundle      # zex.toml: [bundle] icon = "../logo.png"

Corrected:
    $ zex bundle      # zex.toml: [bundle] icon = "assets/logo.png"
```

## E1404: a tool of the system failed

```text
`zex bundle` runs `/usr/bin/sips`, `iconutil`, `codesign`, `ditto` and `hdiutil` by
their full paths, never from `PATH`. One of them failed or is missing; what it said is
shown. It is also this error when a file of the app cannot be written, or when
`bundle/` or the app in `target/` is a symbolic link (§37.9).

Example:
    $ zex bundle

Corrected:
    $ zex bundle --no-dmg      # when only the disk image cannot be made
```

## E1405: `Info.plist` not accepted

```text
`/usr/bin/plutil -lint` refused the `Info.plist` that `zex bundle` wrote. This is a bug
in `zex` (§37.9).

Example:
    $ zex bundle

Corrected:
    $ zex bundle      # with what `plutil` said, in a report of the bug
```

## E1406: part of `[bundle]` not made yet

```text
`file_types` and `url_schemes` are not put into the app in this version: the window
cannot receive the files or addresses yet (§37.9).

Example:
    $ zex bundle      # zex.toml: [bundle] url_schemes = ["notes"]

Corrected:
    $ zex bundle      # without url_schemes
```

## E1450: program of `std.ui.webview` without pages

```text
A program that uses `std.ui.webview` serves the pages of the directory that `[ui] dir`
names; there is none (§37.9). This version of Zex has no `std.ui.webview` yet (E0906),
so no program gives this error.

Example:
    $ zex build      # zex.toml without [ui]

Corrected:
    $ zex build      # zex.toml: [ui] dir = "ui"
```

## E1451: directory of the pages not accepted

```text
`[ui] dir` is a directory inside the package and not the package itself: a relative
path with no `.` or `..`, whose parts do not start with `.` (§37.9). This version of
Zex has no `std.ui.webview` yet (E0906), so no program gives this error.

Example:
    $ zex build      # zex.toml: [ui] dir = "."

Corrected:
    $ zex build      # zex.toml: [ui] dir = "ui"
```

## E1452: symbolic link among the pages

```text
No link is followed in the directory of the pages, also one that points inside it, and
a file with a second name (a hard link) is refused: what is served is what the
directory holds (§37.9). This version of Zex has no `std.ui.webview` yet (E0906), so no
program gives this error.

Example:
    $ zex build      # ui/shared -> ../shared

Corrected:
    $ zex build      # ui/shared is a copy
```

## E1453: file that cannot be a page

```text
A page has one of the extensions css, html, ico, jpg, js, json, mjs, png, svg, txt,
webp, woff2, and a name of `A-Z a-z 0-9 . _ -`. `zex.toml`, code of Zex and other files
never go into the app. Names that start with `.` are left out (§37.9). This version of
Zex has no `std.ui.webview` yet (E0906), so no program gives this error.

Example:
    $ zex build      # ui/notes.zex

Corrected:
    $ zex build      # notes.zex in src/
```

## E1454: address in `[ui]` not accepted

```text
`[ui] open` takes `https://host[:port][/path]`, `connect` and `img` take
`https://host[:port]`: no `user@`, query, `%`, wildcard or other scheme (§37.9). This
version of Zex has no `std.ui.webview` yet (E0906), so no program gives this error.

Example:
    $ zex build      # zex.toml: [ui] open = ["https://example.com@evil.test"]

Corrected:
    $ zex build      # zex.toml: [ui] open = ["https://example.com/docs/"]
```

## E1455: pages too large

```text
The pages are at most 4096 files of at most 16 MiB each and 64 MiB together, with paths
of at most 1000 bytes (§37.9). This version of Zex has no `std.ui.webview` yet (E0906),
so no program gives this error.

Example:
    $ zex build      # ui/video.webp of 200 MiB

Corrected:
    $ zex build      # the video served from a server named in [ui] connect
```
