# Optional values and errors

A value that may be missing has the type `T?`, a result that may be an error has the type `T!`. This chapter covers
both, and panics, which are for mistakes in the program itself.

## Optional values: `T?`

There is no null. A plain `T` is always there; where a value may be missing, the type says so with `?`, and the missing
value is `none`. A `T` can be given wherever a `T?` is expected.

```zex errors/optional.zex
type User {
    name: str
    city: str? = none

    fc initial(self): char? { self.name.chars().first() }
}

fc find(id: int): User? {
    if id == 1 { return User(name: "Ann", city: "Hue") }
    if id == 2 { return User(name: "Bob") }
    none
}

fc main() {
    fix name = find(1)?.name else "nobody"
    print(name)
    print(find(2)?.city else "unknown city")
    print(find(3)?.initial() else '?')

    loop id in 1..=3 {
        fix user = find(id) else {
            print("no user {id}")
            continue
        }
        print(user.name)
    }
}
```

prints

```text errors/optional.out
Ann
unknown city
?
Ann
Bob
no user 3
```

An optional value has to be handled before it's used. It has none of the fields, methods or operators of its `T`:

```zex errors/optional-unhandled.zex
type User {
    name: str
}

fc find(id: int): User? {
    if id == 1 { User(name: "Ann") } else { none }
}

fc main() {
    fix user = find(1)
    print(user.name)
    print("user: {user}")
    fix age: int? = 30
    print(age + 1)
}
```

is refused:

```text errors/optional-unhandled.err
error[E0409]: optional value used without handling
  --> optional-unhandled.zex:11:11
   |
11 |     print(user.name)
   |           ^^^^ `user` may be `none`
   = help: use `?.`, `else`, or check `!= none` first
error[E0409]: optional value used without handling
  --> optional-unhandled.zex:12:19
   |
12 |     print("user: {user}")
   |                   ^^^^ `user` may be `none`
   = help: handle it first with `else`, or check `!= none`
error[E0409]: optional value used without handling
  --> optional-unhandled.zex:14:11
   |
14 |     print(age + 1)
   |           ^^^^^^^ cannot apply `+` to int? and int: a value may be `none`
   = help: handle the absent case first with `else`
error: could not compile: 3 errors
```

It can be compared with `none` or with another `T?`, but not with a `T`. As an aid for a quick look, `print` accepts
one and prints the value or `none`. Text with `{...}` doesn't.

`T??` doesn't exist (E0211). `none` alone has no type, so `fix a = none` needs one: `fix a: int? = none`.

There are five ways to handle one: `?.`, `else`, a comparison with `none`, `match`, and `try`.

### `?.`

`a?.field` and `a?.method()` give `none` if `a` is `none`, and otherwise what `.` gives, as an optional value. If that
is optional already, it stays as it is. If the method returns a `T!`, two steps are needed, first for `none` and then for
the error: `fix r = a?.save() else return`, and then `try r` or `r else ...`.

```zex errors/optional-chain.zex
type Address {
    city: str
    zip: str? = none
}

type User {
    name: str
    address: Address? = none
}

fc log(text: str): str {
    print("log {text}")
    text
}

fc main() {
    fix ann = User(name: "Ann", address: Address(city: "Hue"))
    fix bob = User(name: "Bob")
    print(ann.address?.city)
    print(ann.address?.zip)
    print(ann.address?.zip?.len() else 0)
    print(ann.address?.city?.contains(log("H")) else false)
    print(bob.address?.city?.contains(log("H")) else false)
}
```

prints

```text errors/optional-chain.out
Hue
none
0
log H
true
false
```

After a `?.` the result is optional, so the next step needs `?.` as well: `bob.address?.city.contains("H")` is refused.
When the value is missing, the arguments of the method aren't computed; `log` ran only once. On a value that can't be
`none`, `?.` is an error.

### `else`

`a else b` is the value of `a`, or `b` if there is none. `b` is computed only when it's needed.

```zex errors/else-order.zex
fc ask(): int {
    print("asking")
    8
}

fc main() {
    fix cache = {"a": 1}
    fix backup = {"b": 2}
    print(cache.get("a") else ask())
    print(cache.get("z") else ask())
    print(cache.get("b") else backup.get("b") else 0)
    print(cache.get("a") else 0 + 100)
    print((cache.get("a") else 0) + 100)
}
```

prints

```text errors/else-order.out
1
asking
8
2
1
101
```

`else` binds more loosely than arithmetic, so `0 + 100` in the fourth line belongs to the replacement, and more tightly
than comparisons. In a chain `a else b else c`, all parts but the last must be optional.

On the right there can be

- an expression of type `T`, which makes the result a `T`, or one of type `T?`, which keeps it optional;
- a block, whose value is taken: `else { print("default"); 8 }`;
- `return`, `fail`, `break` or `continue`, or anything else that leaves, such as `panic("...")`. The result is then a
  `T`.

Applied to a value that is neither `T?` nor `T!`, `else` is an error.

### Comparing with `none`

After `if x != none { ... }`, or after `if x == none { return }`, `x` has the type `T`. This holds for names that can't
change, and [Control flow](control-flow.md#conditions-that-narrow-a-type) has the exact rules.

### `match`

```zex errors/optional-match.zex
fc seats(free: int?): str {
    match free {
        none -> "not known"
        0 -> "full"
        n -> "{n} free"
    }
}

fc main() {
    print(seats(none))
    print(seats(0))
    print(seats(12))
}
```

prints

```text errors/optional-match.out
not known
full
12 free
```

A name or a literal looks at the value inside, `none` is a case of its own, and `_` covers both.

### `try`

In a function that returns a `T?`, `try x` gives the value of `x`, or leaves the function with `none`:

```zex errors/optional-try.zex
fc middle_name(full: str): str? {
    fix parts = full.split(" ").to_list()
    if parts.len() < 3 { none } else { parts[1] }
}

fc middle_initial(full: str): char? {
    fix name = try middle_name(full)
    name.chars().first()
}

fc main() {
    print(middle_initial("Ann Mai Lee"))
    print(middle_initial("Bob Stone"))
}
```

prints

```text errors/optional-try.out
M
none
```

The two types needn't be the same: here `try` takes a `str?` in a function that returns a `char?`.

## Results that may be errors: `T!`

There are no exceptions. A function that can fail says so in its type: `: T!`, or just `!` if it gives no value. It
fails with `fail`, and its caller has to do something about it.

```zex errors/fallible.zex
fc parse_port(text: str): int! {
    fix port = try text.to_int()
    if port < 1 || port > 65535 { fail error("port out of range: {port}") }
    port
}

fc check_all(texts: [str]) ! {
    loop t in texts { print(try parse_port(t)) }
    print("all good")
}

fc main() {
    print(parse_port("8080") else 80)
    print(parse_port("web") else 80)
    fix port = parse_port("70000") else {
        print("using 80: {err.message()}")
        80
    }
    print(port)
    check_all(["22", "x", "443"]) else print("stopped: {err.message()}")
}
```

prints

```text errors/fallible.out
8080
80
using 80: port out of range: 70000
80
22
stopped: invalid integer: "x"
```

- `fail e` leaves the function with the error `e`. `error("...")` makes one from a text.
- `try x` gives the value of `x`. If `x` is an error, the function fails with the same error.
- `x else b` works as for optional values. In `b` the name `err` stands for the error, and hides any other `err` of
  yours. With nested `else`, it's the error of the innermost one.

A plain `T` can be given wherever a `T!` is expected, so `port` on the last line of `parse_port` needs no wrapping. A
`!` function without a value simply ends.

`try` binds tightly: `try text.to_int() + 1` adds one to the result. To use a method or a field of the result, use
parentheses: `(try load(id)).name`. There is no `?.` for errors.

`fail` needs a function with `!` around it, and so does `try` on a `T!`:

```zex errors/needs-fail.zex
fc first(xs: [int]): int {
    xs.first() else fail error("empty list")
}

fc parse(text: str): int? {
    try text.to_int()
}

fc check(n: int) ! {
    if n < 0 { fail "negative" }
}

fc main() {
    try check(first([1]))
}
```

is refused:

```text errors/needs-fail.err
error[E0412]: invalid `fail`
 --> needs-fail.zex:2:21
  |
2 |     xs.first() else fail error("empty list")
  |                     ^^^^^^^^^^^^^^^^^^^^^^^^ `fail` needs a function returning `!`, but this one returns int
  = help: change the return type to `T!`
error[E0411]: invalid `try`
 --> needs-fail.zex:6:5
  |
6 |     try text.to_int()
  |     ^^^^^^^^^^^^^^^^^ `try` needs a function returning `!`, but this one returns int?
  = help: handle the error with `else`, or change the return type to `T!`
error[E0412]: invalid `fail`
  --> needs-fail.zex:10:21
   |
10 |     if n < 0 { fail "negative" }
   |                     ^^^^^^^^^^ str does not implement `Error`
error[E0411]: invalid `try`
  --> needs-fail.zex:14:5
   |
14 |     try check(first([1]))
   |     ^^^^^^^^^^^^^^^^^^^^^ `try` needs a function returning `!`, but this one returns void
   = help: handle the error with `else`, or change the return type to `T!`
error: could not compile: 4 errors
```

A closure can fail too. It needs its return type written, `fc(s: str): int! { ... }`, unless the place where it goes
gives it. `fail` and `try` in a closure leave the closure, not the function around it.

### Ignoring an error

Other results can be dropped, but not a `T!`:

```zex errors/ignored.zex
fc save(text: str) ! {
    if text == "" { fail error("nothing to save") }
}

fc count(text: str): int! { text.to_int() }

fc main() {
    save("a")
    fix _ = count("3")
    print(match count("3") {
        3 -> "three"
        _ -> "other"
    })
}
```

is refused:

```text errors/ignored.err
error[E0410]: error value ignored
 --> ignored.zex:8:5
  |
8 |     save("a")
  |     ^^^^^^^^^ this value of type ! may be an error, and it is ignored
  = help: handle it with `try` or `else`
error[E0410]: error value ignored
 --> ignored.zex:9:13
  |
9 |     fix _ = count("3")
  |             ^^^^^^^^^^ this value of type int! may be an error, and it is ignored
  = help: handle it with `try` or `else`
error[E0410]: error value ignored
  --> ignored.zex:10:17
   |
10 |     print(match count("3") {
   |                 ^^^^^^^^^^ this value of type int! may be an error, and `match` does not handle errors
   = help: handle the error with `try` or `else` first
error: could not compile: 3 errors
```

`match` and comparisons don't take one either. To ignore an error on purpose, write `save("a") else {}`. If there is a
value, the block has to supply one: `count("3") else 0`.

The same holds if the `T!` is inside another value: what `?.` gives, or a list, a map or a tuple with a `T!` in it. It's
refused as a statement, at the end of a function that returns `!` or nothing, for `_`, and in a comparison with `none`
of a value that has no name, such as `note?.save() != none`. Give the value a name first. Here `close` handles both, no
note and an error:

```zex errors/lost.zex
type Note {
    text: str

    fc save(self) ! {
        if self.text == "" { fail error("nothing to save") }
    }
}

fc close(note: Note?) ! {
    fix saved = note?.save() else {
        print("no note")
        return
    }
    try saved
    print("closed")
}

fc main() {
    close(none) else print(err.message())
    close(Note(text: "")) else print(err.message())
    close(Note(text: "milk")) else print(err.message())
}
```

prints

```text errors/lost.out
no note
nothing to save
closed
```

Zex accepts a `T!` in the text of a string, `"{count("x")}"`, and shows the message of the error there.

A `T!` can be put in a variable, a list or a field, and handled later. If you never look at such a variable, the
compiler only warns that it's unused, and says nothing if its name starts with `_`.

### Types of errors

An error is a value of a type that has the interface `Error`, which asks for one method, `message`:

```zex errors/own-error.zex
type OutOfStock: Error {
    item: str
    left: int

    fc message(self): str { "only {self.left} of {self.item} left" }
}

fc take(item: str, n: int): int! {
    if n < 1 { fail error("take at least one") }
    if n > 5 { fail OutOfStock(item: item, left: 5) }
    n
}

fc main() {
    loop n in [2, 9, 0] {
        fix taken = take("tea", n) else {
            fix short = err as OutOfStock
            if short != none {
                print("sold {short.left} instead of {n}")
            } else {
                print("refused: {err.message()}")
            }
            continue
        }
        print("sold {taken}")
    }
}
```

prints

```text errors/own-error.out
sold 2
sold 5 instead of 9
refused: take at least one
```

In a `T!` the error can be of any such type, and `err` has the type `Error`, which only has `message()`. `err as Name`
asks for one type: it gives a `Name?`, which is `none` for all the others. The result is a copy, so `Name` must be
cloneable, and a type with an `Error` among its fields isn't. `as` belongs to
[Interfaces and generics](interfaces.md).

An `Error` can be passed to a function, `fc show(e: Error)`, but not printed directly; print its message.

### Naming the error type

`T ! E` says that `E` is the only error a function fails with. Then `err` has that type, and with a sum type the caller
can tell the cases apart, with nothing forgotten:

```zex errors/typed-error.zex
type BadLine: Error {
    | Empty
    | NoNumber(text: str)

    fc message(self): str {
        match self {
            Empty -> "empty line"
            NoNumber(text) -> "'{text}' is not a number"
        }
    }
}

fc read(line: str): int ! BadLine {
    if line == "" { fail BadLine.Empty }
    line.to_int() else fail BadLine.NoNumber(text: line)
}

fc double(line: str): int ! BadLine { (try read(line)) * 2 }

fc triple(line: str): int! { (try read(line)) * 3 }

fc main() {
    loop line in ["21", "", "abc"] {
        fix n = double(line) else {
            match err {
                Empty -> print("skipped a line")
                NoNumber(text) -> print("strange: {text}")
            }
            continue
        }
        print(n)
    }
    print(
        triple("?") else {
            print(err.message())
            0
        },
    )
}
```

prints

```text errors/typed-error.out
42
skipped a line
strange: abc
'?' is not a number
0
```

`: void ! E` is the same as `! E`. In a `T!` function, as in `triple`, `try` passes on an error of any type. In a
function with a named error type it only passes on that one, and `fail` takes no other:

```zex errors/typed-error-mix.zex
type NotFound: Error {
    fc message(self): str { "not found" }
}

type Denied: Error {
    fc message(self): str { "denied" }
}

fc find(id: int): str ! NotFound {
    if id == 1 { "report" } else { fail NotFound() }
}

fc open(id: int): str ! Denied {
    if id > 100 { fail NotFound() }
    try find(id)
}

fc main() {
    print(open(1) else "-")
}
```

is refused:

```text errors/typed-error-mix.err
error[E0401]: mismatched types
  --> typed-error-mix.zex:14:24
   |
14 |     if id > 100 { fail NotFound() }
   |                        ^^^^^^^^^^ expected Denied, found NotFound
error[E0411]: invalid `try`
  --> typed-error-mix.zex:15:5
   |
15 |     try find(id)
   |     ^^^^^^^^^^^^ this function fails with Denied, but `try` passes on NotFound
error: could not compile: 2 errors
```

Convert such an error with `else`: `find(id) else fail Denied()`.

### Adding context

`else fail` replaces an error by one that says more. Take over the message, or keep the whole error in a field:

```zex errors/context.zex
type ConfigError: Error {
    key: str
    cause: Error

    fc message(self): str { "{self.key}: {self.cause.message()}" }
}

fc number(settings: {str: str}, key: str): int! {
    fix text = settings.get(key) else fail error("no setting '{key}'")
    text.to_int() else fail ConfigError(key: key, cause: own err)
}

fc start(settings: {str: str}) ! {
    fix port = number(settings, "port") else fail error("cannot start: {err.message()}")
    print("listening on {port}")
}

fc main() {
    start({"port": "80"}) else print(err.message())
    start({"port": "http"}) else print(err.message())
    start({}) else print(err.message())
}
```

prints

```text errors/context.out
listening on 80
cannot start: port: invalid integer: "http"
cannot start: no setting 'port'
```

`err` belongs to the `else`, so it can be moved with `own`. To do something about an error and still pass it on, end the
block with `fail err`.

### Between `T?` and `T!`

`try` only passes on the kind that the function returns. In a function that returns `T?!` it takes a `T!`; for a `T?`
write `else return none`. `else` converts:

```zex errors/convert.zex
fc first(xs: [int]): int! {
    xs.first() else fail error("empty list")
}

fc parse(text: str): int? {
    fix n = text.to_int() else return none
    n
}

fc setting(text: str): int?! {
    if text == "" { return none }
    fix n: int? = try text.to_int()
    n
}

fc main() {
    print(first([]) else -1)
    print(parse("x"))
    loop text in ["", "7", "x"] {
        fix found = setting(text) else {
            print("error: {err.message()}")
            continue
        }
        if found == none { print("not set") } else { print(found) }
    }
}
```

prints

```text errors/convert.out
-1
none
not set
7
error: invalid integer: "x"
```

`T?!` is a result that may be an error, or missing, or there. Handle the error first, then the missing value. A `T`
doesn't become a `T?!` in one step, so `setting` goes through a variable of type `int?`.

### When `main` fails

```zex errors/main-fails.zex
fc load(name: str): int! {
    defer print("closed {name}")
    fail error("{name} is empty")
}

fc main() ! {
    defer print("goodbye")
    fix n = try load("prices")
    print(n)
}
```

prints

```text errors/main-fails.out
closed prices
goodbye
```

on stdout and, on stderr,

```text errors/main-fails.panic
error: prices is empty
```

and ends with exit code 1. `main` can only be declared with a plain `!`, not with an error type of its own.

## Panics

A panic says that the program itself is wrong. It isn't part of a function's type, and neither `else` nor `try` can
catch it. Some of the causes:

| Cause | Message |
|---|---|
| `xs[i]` with no such element | `index out of range: index 3, length 1` |
| `xs[a..b]`, `slice(a, b)` outside of the value | `slice out of range: start 1, end 5, length 2` |
| a cut through the middle of a character | `slice is not on a character boundary: index 2` |
| `m[k]` with no such key | `key not found: "b"` |
| division or remainder by the integer 0 | `division by zero` |
| an integer result, conversion or shift that doesn't fit | `integer overflow` |
| a condition of a type broken ([Types with conditions](where.md)) | `condition violated: Age: 200 violates 0..=150` |
| recursion that is too deep | `stack overflow` |
| `panic("text")` | `text` |
| `assert(c)`, `assert(c, "text")` | `assertion failed`, `assertion failed: text` |
| `assert_eq(a, b)` | `assertion failed: 2 != 3` |

Functions of the library have more, and their messages say what was wrong. For many of these there is a way that gives a
`T?` or a `T!` instead, such as `xs.get(i)`, `m.get(k)` or `text.to_int()`. Arithmetic with floating-point numbers
doesn't panic.

```zex errors/panic-index.zex
fc median(sorted: [int]): int {
    defer print("median ends")
    sorted[sorted.len() / 2]
}

fc main() {
    defer print("main ends")
    print(median([1, 5, 9]))
    print(median([]))
    print("not reached")
}
```

prints

```text errors/panic-index.out
median ends
5
median ends
main ends
```

on stdout. On stderr it says what happened and where, before the deferred code runs:

```text errors/panic-index.panic
panic: index out of range: index 0, length 0
  at panic-index.zex:3:5
```

The exit code is 101.

### `assert` and `panic`

`assert(condition)` and `assert(condition, text)` check what should always be true, `assert_eq(a, b)` that two values
are equal; it takes no text of its own. They are always checked, in release builds too.

```zex errors/panic-own.zex
fc share(total: int, people: int): int {
    assert(people > 0, "nobody to share with")
    total / people
}

fc main() {
    assert_eq(share(12, 4), 3)
    share(12, 0)
}
```

ends with

```text errors/panic-own.panic
panic: assertion failed: nobody to share with
  at panic-own.zex:2:5
```

`panic(text)` has the type `never`, so it fits where a value of any type is needed:

```zex errors/unreachable.zex
fc days(month: int): int {
    match month {
        2 -> 28
        4 | 6 | 9 | 11 -> 30
        1..=12 -> 31
        _ -> panic("no month {month}")
    }
}

fc main() {
    print(days(2))
    print(days(12))
    print(days(13))
}
```

prints

```text errors/unreachable.out
28
31
```

and ends with

```text errors/unreachable.panic
panic: no month 13
  at unreachable.zex:6:14
```

### What is still cleaned up

A panic leaves the open blocks one after the other, from the inside out. In each, the deferred code runs and then the
variables are destroyed, with their `drop`. There are exceptions:

- After a stack overflow nothing is cleaned up.
- With `panic = "abort"` in the `[package]` table of `zex.toml` nothing is cleaned up after any panic. The message and
  the exit code stay the same.
- A second panic during the cleanup ends the program at once:

```zex errors/second-panic.zex
fc main() {
    defer print("not printed")
    defer panic("while cleaning up")
    panic("first")
}
```

ends with exit code 101 and

```text errors/second-panic.panic
panic: first
  at second-panic.zex:4:5
panic while unwinding: while cleaning up
  at second-panic.zex:3:11
abort: a second panic during clean-up
```

In a program with tasks, a panic ends only the task it happened in; see [Tasks](tasks.md).

## What the compiler refuses

| Code | When |
|---|---|
| [E0211](../ERRORS.md#e0211-invalid-optional-type) | a type has two question marks |
| [E0409](../ERRORS.md#e0409-optional-value-used-without-handling) | a `T?` is used as if it were a `T` |
| [E0410](../ERRORS.md#e0410-error-value-ignored) | a `T!` is ignored, or given to `match` |
| [E0411](../ERRORS.md#e0411-invalid-try) | `try` in a function whose return type doesn't fit |
| [E0412](../ERRORS.md#e0412-invalid-fail) | `fail` in a function without `!`, or with something that isn't an `Error` |

E0401 also comes up: when the replacement after `else` has the wrong type, when a `T!` is used as a `T`, or when `fail`
gives an error of another type than the function names ([Types](types.md)). A type declared as an `Error` without a
fitting `message` is E0414 ([Interfaces and generics](interfaces.md)). Errors of tasks have codes of their own in
[Tasks](tasks.md).
