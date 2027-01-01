# Bindings

How to give a value a name with `fix`, `var` and `const`, how to change it afterwards, and where a name can be used.

## `fix` and `var`

`fix` names a value that doesn't change. `var` declares a variable that can.

```text
( "fix" | "var" ) pattern [ ":" type ] "=" value
```

```zex bindings/fix_and_var.zex
type Account {
    owner: str
    balance: int
}

fc main() {
    fix fee = 2
    var account = Account(owner: "Ann", balance: 100)
    account.balance -= fee
    var history = [100]
    history.push(account.balance)
    history[0] = 0
    var status = "open"
    status = "closed"
    print("{account} {history} {status}")
}
```

prints

```text bindings/fix_and_var.out
Account(owner: "Ann", balance: 98) [0, 98] closed
```

A `fix` name can't be assigned again:

```zex bindings/assign_to_fix.zex
fc main() {
    fix total = 10
    total = total + 5
    print(total)
}
```

is refused:

```text bindings/assign_to_fix.err
error[E0501]: assignment to an immutable variable
 --> assign_to_fix.zex:3:5
  |
3 |     total = total + 5
  |     ^^^^^ cannot assign to `total`: it was declared with `fix`
  = help: declare it with `var total` to change it
error: could not compile: 1 error
```

`fix` also covers what is inside the value. No field or element can be changed through it, and no method that changes
the value can be called:

```zex bindings/change_through_fix.zex
type Account {
    owner: str
    balance: int
}

fc main() {
    fix account = Account(owner: "Ann", balance: 100)
    account.balance = 50
    fix history = [100]
    history[0] = 0
    history.push(50)
    print("{account} {history}")
}
```

is refused:

```text bindings/change_through_fix.err
error[E0502]: modification through an immutable value
 --> change_through_fix.zex:8:5
  |
8 |     account.balance = 50
  |     ^^^^^^^^^^^^^^^ cannot change `account.balance`: `account` is not mutable
  = help: declare `account` with `var`
error[E0502]: modification through an immutable value
  --> change_through_fix.zex:10:5
   |
10 |     history[0] = 0
   |     ^^^^^^^^^^ cannot change `history[0]`: `history` is not mutable
   = help: declare `history` with `var`
error[E0503]: `mut self` method on an immutable value
  --> change_through_fix.zex:11:5
   |
11 |     history.push(50)
   |     ^^^^^^^ `push` changes `history`, which is not mutable
   = help: declare the variable with `var`
error: could not compile: 3 errors
```

Only `var` names can be changed, and parameters declared with `mut`. A plain parameter, the variable of a `loop` and the
names in the arms of a `match` behave like `fix`. The message for those also says "it was declared with `fix`". Names
that borrow with `mut` can change what they stand for: `fix b = mut a`, `loop x in mut xs` and `match mut a`
([Ownership](ownership.md)).

A closure that uses a `var` from outside can change it ([Functions](functions.md)). What happens to the old name when
you give a list or another value with one owner a second name is in [Ownership](ownership.md).

## The value and the type

Every binding has a value from the start. `var total: int` alone is a syntax error; where the value depends on a
condition, use `if` or `match` as the value.

The type comes from the value. Write it after the name where the value doesn't say enough, or where you want another
one than `int` or `f64` for a literal:

```zex bindings/with_types.zex
fc main() {
    fix port: u16 = 8080
    var names: [str] = []
    var nickname: str? = none
    names.push("ann")
    nickname = "annie"
    print("{port} {names} {nickname else "-"}")
}
```

prints

```text bindings/with_types.out
8080 ["ann"] annie
```

The type of a `var` stays the same. Assigning a value of another type is refused with E0401.

The value can't use the name that is being declared, because the name begins to exist after it. One `fix` declares one
pattern: `fix a = 1, b = 2` is a syntax error. Write two lines, or `fix (a, b) = (1, 2)`.

## Patterns

In the place of the name there can be a pattern that takes a tuple or a record apart:

```zex bindings/patterns.zex
type Point {
    x: int
    y: int
}

type Line {
    from: Point
    to: Point
}

fc main() {
    fix (name, (hour, minute)) = ("lunch", (12, 30))
    print("{name} at {hour}:{minute}")

    fix line = Line(from: Point(x: 1, y: 2), to: Point(x: 5, y: 9))
    fix Line(Point(left, _), to) = line
    fix Point(y: height, ..) = to
    print("{left} {to} {height}")

    var (low, high) = (3, 8)
    low += 1
    high -= 1
    print("{low}..{high}")
}
```

prints

```text bindings/patterns.out
lunch at 12:30
1 Point(x: 5, y: 9) 9
4..7
```

- `(a, b)` takes a tuple apart. It must have as many parts as the tuple.
- `Point(a, b)` takes a record apart in the order of its fields. `Point(y: height)` picks a field by its name. One
  pattern uses either positions or names, not both. Every field must be there, unless the pattern ends in `..`.
- `_` stands for a part you don't need. It isn't a name, so it can't be read.
- Patterns nest. With `var` all the names in the pattern are variables of their own; changing them doesn't change the
  value they came from.
- A type goes after the whole pattern: `fix (a, b): (int, f64) = (1, 2)`.

[Records and sum types](records.md) has all patterns. In `fix` and `var` you can use only those that match every value
of the type:

```zex bindings/may_not_match.zex
type Payment {
    | Cash(amount: int)
    | Card(number: str)
}

fc main() {
    fix payment = Payment.Cash(amount: 20)
    fix Cash(amount) = payment
    print(amount)
}
```

is refused:

```text bindings/may_not_match.err
error[E0604]: refutable pattern in `fix`
 --> may_not_match.zex:8:9
  |
8 |     fix Cash(amount) = payment
  |         ^^^^^^^^^^^^ this pattern does not match every value, so it cannot be used with `fix`
  = help: use `match` to handle the other cases
error: could not compile: 1 error
```

`match` is for these. The variant of a type that has just one variant is allowed. A pattern that can't match the type
at all, such as `fix (a, b) = 5`, is refused with E0606.

## Values that may be missing

When the value is a `T?` or a `T!`, `else` after it says what to do without one. The block either gives another value
or leaves, with `return`, `break`, `continue`, `fail` or a panic. After it the name has the type `T`:

```zex bindings/else_leaves.zex
fc area(text: str): int {
    fix (width, height) = sides(text) else {
        print("bad size {text}: {err.message()}")
        return 0
    }
    width * height
}

fc sides(text: str): (int, int)! {
    fix parts = text.split("x").to_list()
    if parts.len() != 2 { fail error("two numbers are needed") }
    (try parts[0].to_int(), try parts[1].to_int())
}

fc main() {
    print(area("3x4"))
    print(area("3"))
}
```

prints

```text bindings/else_leaves.out
12
bad size 3: two numbers are needed
0
```

In the `else` of a `T!`, `err` is the error. [Optional values and errors](errors.md) has the rest.

## Assignment

```text
target = value
target += value
```

The target is a variable, a field such as `account.balance`, an element such as `xs[i]` or `m[key]`, or a chain of
these such as `m["a"].x`. Anything else, such as a call or a tuple, is refused with E0207. The operators that can
stand in front of `=` are `+`, `-`, `*`, `/`, `%`, `&`, `|`, `^`, `<<` and `>>`. There is no `++`.

```zex bindings/assignments.zex
fc main() {
    var stock = {"tea": 3}
    stock["tea"] += 2
    stock["milk"] = 1
    var flags = 0b0001
    flags |= 0b0100
    flags <<= 1
    var word = "zig"
    word += "zag"
    var (first, second) = (1, 2)
    fix old = first
    first = second
    second = old
    print("{stock} {flags:b} {word} {first} {second}")
}
```

prints

```text bindings/assignments.out
{"tea": 5, "milk": 1} 1010 zigzag 2 1
```

`m[key] = value` adds the key if it isn't there. `m[key] += value` has to read the old value first, so it panics
without the key. A `str` or `bytes` never changes in place: assign a new one to the variable.

An assignment is a statement and has no value, so `a = b = 3` and `if a = 3 { … }` are syntax errors. To swap two
variables you need a third name, as above; for two elements of a list there is `xs.swap(i, j)`.

The parts of the target are computed first, then the value. In an assignment with an operator the target is computed
only once:

```zex bindings/order.zex
fc place(i: int): int {
    print("place {i}")
    i
}

fc value(v: int): int {
    print("value {v}")
    v
}

fc main() {
    var seats = [0, 0]
    seats[place(1)] = value(7)
    seats[place(0)] += value(3)
    print(seats)
}
```

prints

```text bindings/order.out
place 1
value 7
place 0
value 3
[3, 7]
```

## Where a name can be used

A name can be used from the end of its declaration to the end of the block it is in. A block inside can declare the
same name again. That is a new value next to the old one, and after the block the old one is back:

```zex bindings/scopes.zex
const LIMIT = 3

fc main() {
    fix label = "outer"
    if LIMIT > 2 {
        fix label = "{label}, then inner"
        print(label)
    }
    loop label in 0..1 {
        print(label)
    }
    print(label)
    fix LIMIT = 10
    print(LIMIT)
}
```

prints

```text bindings/scopes.out
outer, then inner
0
outer
10
```

A block can also hide a parameter, and any block can hide a constant, a function, a type, an import and even a
built-in function such as `print`. Nothing warns you about it.

In one block a name can be declared only once. Parameters belong to the outermost block of their function:

```zex bindings/same_block.zex
fc parse(text: str): int {
    fix text = text.trim()
    fix n = text.to_int() else { 0 }
    fix n = n * 2
    n
}

fc main() {
    print(parse(" 4 "))
}
```

is refused:

```text bindings/same_block.err
error[E0303]: name defined more than once
 --> same_block.zex:2:9
  |
2 |     fix text = text.trim()
  |         ^^^^ `text` is already declared in this block
error[E0303]: name defined more than once
 --> same_block.zex:4:9
  |
4 |     fix n = n * 2
  |         ^ `n` is already declared in this block
error: could not compile: 2 errors
```

Give the second value its own name, or make the first a `var` if both have the same type.

The variable of a `loop` belongs to the loop, and the names of an arm in a `match` to that arm. The body of a loop is
a block inside, so it can declare the name of the loop variable again. Functions, types and constants of a module can
be used everywhere in it, above their declaration too ([Modules and packages](modules.md)). Variables can't be
declared outside of functions; a module can have a `static` instead ([Unsafe code and C](unsafe.md)).

## Names that aren't used

A `fix`, `var` or `const` in a function that nobody reads gives a warning, and so does an unused name in a pattern,
the variable of a `loop` and the parameter of a closure. The parameters of functions don't:

```zex bindings/unused.zex
fc size(name: str, scale: int): int { name.len() }

fc main() {
    fix total = 3
    fix (width, height) = (4, 5)
    fix _checked = true
    fix (_, last) = ("a", "z")
    loop i in 0..2 {
        print("{width} {last} {size("ab", 2)}")
    }
}
```

builds, with warnings:

```text bindings/unused.warn
warning[W0002]: unused variable
 --> unused.zex:4:9
  |
4 |     fix total = 3
  |         ^^^^^ unused variable `total`
warning[W0002]: unused variable
 --> unused.zex:5:17
  |
5 |     fix (width, height) = (4, 5)
  |                 ^^^^^^ unused variable `height`
warning[W0002]: unused variable
 --> unused.zex:8:10
  |
8 |     loop i in 0..2 {
  |          ^ unused variable `i`
```

A name that begins with `_`, such as `_checked`, never gives this warning. It is a normal name otherwise and can be
read. Use `_` alone when you don't need a name. Assigning to a variable counts as using it, and a `var` that never
changes gives no warning either.

`fix _ = "5".to_int()` is refused with E0410, because the result may be an error. With a name it's accepted: a
`fix x = …` that is never read gives only the warning, and `fix _x = …` not even that. The error is lost then, so handle
it where it arises.

## `const`

A `const` is a value that the compiler computes. It can be declared outside of functions, where every function can use
it, or in a block, where it follows the rules above:

```zex bindings/constants.zex
const MAX_USERS = 1000
const ADMINS: [str] = ["ann", "bob"]

fc has_room(users: int): bool {
    const RESERVED = 10
    users < MAX_USERS - RESERVED
}

fc main() {
    print("{has_room(989)} {has_room(990)}")
    loop name in ADMINS {
        print(name)
    }
}
```

prints

```text bindings/constants.out
true false
ann
bob
```

A constant can't be assigned or changed. Its name is a normal name; by custom it is in capitals. A constant that is
declared outside of functions can be the length of a fixed array. One declared in a function can't (E0433), and neither
can any other name except a value parameter of a type or function ([Interfaces and generics](interfaces.md)). In a
pattern the name of a constant doesn't stand for its value: `match n { MAX_USERS -> … }` declares a new name that
matches everything.

What can be in the value of a constant is in [At compile time](compile-time.md).

## What the compiler refuses

| Code | When |
|---|---|
| [E0207](../ERRORS.md#e0207-invalid-assignment-target) | An assignment to something that isn't a variable, a field or an element |
| [E0301](../ERRORS.md#e0301-unknown-name) | A name that doesn't exist, or doesn't exist here |
| [E0303](../ERRORS.md#e0303-name-defined-more-than-once) | A name declared twice in the same block, in the same pattern, or in a function that has a parameter of that name |
| [E0501](../ERRORS.md#e0501-assignment-to-an-immutable-variable) | An assignment to a `fix`, a constant, a parameter without `mut` or a loop variable |
| [E0502](../ERRORS.md#e0502-modification-through-an-immutable-value) | A change to a field or an element through one of those, or of a value that never changes |
| [E0503](../ERRORS.md#e0503-mut-self-method-on-an-immutable-value) | A call of a method that changes its value, on one of those |
| [E0604](../ERRORS.md#e0604-refutable-pattern-in-fix) | A pattern in `fix` or `var` that doesn't match every value |
| [W0002](../ERRORS.md#w0002-unused-variable) | A warning: a name that is never used |

A pattern with the wrong fields (E0607) is in [Records and sum types](records.md), one that can't match the type
(E0606) in [Control flow](control-flow.md), and a `mut` argument that needs a `var` (E0504) in
[Functions](functions.md).
