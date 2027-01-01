# Control flow

How a program chooses, repeats and leaves: `if`, `loop`, `match` and `defer`, and what a block is worth.

## Blocks

A block is a pair of braces with statements in it. It opens a new scope: names declared inside end with it, and they may
hide names from outside.

If the last thing in a block is an expression, that's the value of the block. A block that ends with a declaration, an
assignment or a loop has no value, which is written `void` where a type is needed. A block that can't reach its end,
because it finishes with `return`, `fail`, `break`, `continue` or a call that never returns, such as `panic(...)`, fits
wherever any type is asked for.

When nobody needs the value it is dropped without a warning. An error (`T!`) is the exception, see [Optional values and
errors](errors.md#ignoring-an-error).

A brace opens a block at the start of a statement, after a condition, and after `else` and `->`. Anywhere else it starts
a map. So a block can't be written directly after `=`: `fix n = { 3 }` is a syntax error. The other way round, a map
literal at one of the block positions goes into parentheses, as in `if ({"a": 1}).contains(key) { ... }`.

## `if`

```zex control-flow/ticket.zex
fc price(age: int): int {
    if age < 6 {
        0
    } else if age < 18 {
        5
    } else {
        12
    }
}

fc main() {
    fix age = 15
    print(price(age))

    fix group = if age < 18 { "child" } else { "adult" }
    print(group)

    if group == "child" {
        fix limit = 18 - age
        print("adult in {limit} years")
    }
}
```

prints

```text control-flow/ticket.out
5
child
adult in 3 years
```

The condition needs no parentheses and must be a `bool`; numbers, strings and optional values don't count as true or
false. The braces are always required, and the opening one stands on the same line as the end of the condition. `else`
may start a new line.

`if` is an expression. Used for its value it needs an `else`, and all branches must have the same type. A branch that
leaves, for example with `return`, doesn't take part in that. This program breaks both rules:

```zex control-flow/if-value.zex
fc main() {
    fix stock = 3
    fix label = if stock > 0 { "in stock" }
    fix left = if stock > 0 { stock } else { "none" }
    print("{label}: {left}")
}
```

It is refused:

```text control-flow/if-value.err
error[E0408]: `if` without `else` used as a value
 --> if-value.zex:3:17
  |
3 |     fix label = if stock > 0 { "in stock" }
  |                 ^^^^^^^^^^^^^^^^^^^^^^^^^^^ `if` without `else` used as a value
  = help: add an `else` branch
error[E0401]: mismatched types
 --> if-value.zex:4:44
  |
4 |     fix left = if stock > 0 { stock } else { "none" }
  |                                            ^^^^^^^^^^ the branches have different types: int and str
error: could not compile: 2 errors
```

One branch may give a `T` and a later one `none`. The result is a `T?`: `fix n = if ok { 1 } else { none }`. With `none`
first, the type has to be written: `fix n: int? = if ok { none } else { 1 }`.

## Conditions that narrow a type

A value of type `T?` may be `none` ([Optional values and errors](errors.md)). Once a condition has compared it with
`none`, the compiler knows more, and in the places where the value must be there its type is `T`:

```zex control-flow/narrow.zex
fc describe(name: str?, age: int?) {
    if name == none {
        print("nobody")
        return
    }
    if age != none && age >= 18 {
        print("{name}, adult")
    } else {
        print("{name}, {name.len()} letters")
    }
}

fc main() {
    describe("Ann", 30)
    describe("Bob", none)
    describe(none, 40)

    loop reading in [4, none, 7] {
        if reading == none { continue }
        print(reading * 10)
    }
}
```

prints

```text control-flow/narrow.out
Ann, adult
Bob, 3 letters
nobody
40
70
```

What is learned, and where it holds:

- `x != none` being true, or `x == none` being false, makes `x` a `T`. `none != x` works too.
- After `a && b` is true, both are known, and `b` already sees what `a` says. After `a || b` is false, both are known to
  be false, and `b` already sees that `a` was. `!` turns true and false around.
- The block of the `if` sees what follows from a true condition, `else` what follows from a false one.
- If the block of an `if` without `else` always leaves, the rest of the enclosing block sees what follows from a false
  condition. That's how `name` becomes a `str` above.

This works for names that can't change: `fix`, loop variables, and parameters without `mut`. It doesn't work for a
`var`, a field or an element:

```zex control-flow/narrow-field.zex
type User {
    name: str
    email: str? = none
}

fc main() {
    fix user = User(name: "Ann", email: "ann@example.com")
    if user.email != none { print(user.email.len()) }

    var tries: int? = 3
    if tries != none { tries = tries - 1 }
}
```

is refused:

```text control-flow/narrow-field.err
error[E0409]: optional value used without handling
 --> narrow-field.zex:8:35
  |
8 |     if user.email != none { print(user.email.len()) }
  |                                   ^^^^^^^^^^ `user.email` may be `none`
  = help: use `?.`, `else`, or check `!= none` first
error[E0409]: optional value used without handling
  --> narrow-field.zex:11:32
   |
11 |     if tries != none { tries = tries - 1 }
   |                                ^^^^^^^^^ cannot apply `-` to int? and int: a value may be `none`
   = help: handle the absent case first with `else`
error: could not compile: 2 errors
```

Give the value a name with `fix` first:

```zex control-flow/narrow-copy.zex
type User {
    name: str
    email: str? = none
}

fc main() {
    fix user = User(name: "Ann", email: "ann@example.com")
    fix email = user.email
    if email != none { print(email.len()) }

    var tries: int? = 3
    fix left = tries
    if left != none { tries = left - 1 }
    print(tries)
}
```

prints

```text control-flow/narrow-copy.out
15
2
```

Only the condition itself counts. Storing it first, as in `fix ok = x != none`, and testing `ok` narrows nothing. The
condition of a `loop` doesn't narrow in its body, and neither does a `match` for the code after it. If `x` already has
type `T`, comparing it with `none` is an error (E0406).

Comparing with `none` is the only test that narrows. `match` takes other values apart, and `else` handles a missing
value in one step.

## `loop`

There is one keyword for all loops:

```text
loop { ... }                    until something leaves it
loop condition { ... }          as long as the condition is true
loop name in values { ... }     once for each value
loop (a, b) in values { ... }   the same, taking tuples apart
```

```zex control-flow/loop-forms.zex
fc main() {
    var balance = 100
    var years = 0
    loop balance < 130 {
        balance += balance / 10
        years += 1
    }
    print("{years} years, {balance}")

    var n = 27
    var steps = 0
    loop {
        if n == 1 { break }
        n = if n % 2 == 0 { n / 2 } else { 3 * n + 1 }
        steps += 1
    }
    print("{steps} steps")
}
```

prints

```text control-flow/loop-forms.out
3 years, 133
111 steps
```

The condition is checked before every round, so the body may run zero times. `break` leaves the innermost loop and
`continue` goes on with its next round. A loop is a statement and has no value; `break` can't carry one.

After `loop`, a name followed by `in` always starts a loop over values. To use the operator `in` as a condition, put it
in parentheses: `loop (task in open_tasks) { ... }`.

### Ranges

```zex control-flow/ranges.zex
fc main() {
    var seen: [str] = []
    loop i in 0..4 { seen.push("{i}") }
    loop i in 7..=9 { seen.push("{i}") }
    loop c in 'a'..='c' { seen.push("{c}") }
    print(seen.join(" "))

    loop i in 5..5 { print("never {i}") }
    loop i in 5..0 { print("never {i}") }

    loop i in (0..3).rev() { print("down {i}") }
    loop i in (0..10).step(4) { print("by four {i}") }
}
```

prints

```text control-flow/ranges.out
0 1 2 3 7 8 9 a b c
down 2
down 1
down 0
by four 0
by four 4
by four 8
```

`a..b` stops before `b`, `a..=b` includes it. A range whose end is not after its start is empty, and the loop does
nothing; it never counts down by itself. Use `.rev()` for that, and `.step(n)` for steps other than one. A step of zero
or less is a panic: `step must be positive, found 0`. `a..=b` may end at the largest value of its type. Ranges are made
of integers or characters, not of floating-point numbers.

The expression after `in` is computed once, before the first round. Changing `n` in the body of `loop i in 0..n`
doesn't change the number of rounds.

### Lists, maps, sets, strings

```zex control-flow/collections.zex
fc main() {
    fix cities = ["Hue", "Oslo"]
    loop city in cities { print(city) }
    loop (i, city) in cities.enumerate() { print("{i}: {city}") }

    fix ages = {"Bob": 41, "Ann": 30}
    loop (name, age) in ages { print("{name} is {age}") }
    loop name in ages.keys() { print(name) }

    var seen = Set<int>()
    seen.add(8)
    seen.add(3)
    seen.add(8)
    loop n in seen { print(n) }

    loop c in "né".chars() { print(c) }
    loop word in "red green".split(" ") { print(word) }
    loop _ in 0..2 { print("again") }
}
```

prints

```text control-flow/collections.out
Hue
Oslo
0: Hue
1: Oslo
Bob is 41
Ann is 30
Bob
Ann
8
3
n
é
red
green
again
again
```

A map gives `(key, value)` tuples. Maps and sets go in the order in which the keys were first added. `(a, b)` after
`loop` names the parts of a tuple of any size; the names can't be nested, so take an inner tuple apart in the body.
`_` stands for a part that isn't needed.

The index comes from `.enumerate()`, starting at 0. Lists have it, and so does everything that gives a sequence, such as
`chars()`, `split()`, `keys()` or `step()`. Ranges, maps, sets, fixed arrays and slices don't have it themselves. For an
array write `row[..].each().enumerate()`.

A string isn't a list of characters, so you have to say what you want to walk through:

```zex control-flow/loop-string.zex
fc main() {
    loop c in "abc" { print(c) }
}
```

is refused:

```text control-flow/loop-string.err
error[E0416]: value is not iterable
 --> loop-string.zex:2:15
  |
2 |     loop c in "abc" { print(c) }
  |               ^^^^^ a `str` cannot be iterated directly
  = help: iterate its characters with `.chars()`
error: could not compile: 1 error
```

`.lines()` gives the lines and `.split(sep)` the pieces between separators. `bytes` can't be looped over; use an index.

### Sequences

A function with the return type `Seq<T>` produces values one at a time, with `yield`. The loop runs its body for each,
and the function goes on when the body is done:

```zex control-flow/own-seq.zex
fc evens(limit: int): Seq<int> {
    var n = 0
    loop n < limit {
        yield n
        n += 2
    }
}

fc main() {
    loop n in evens(6) { print(n) }
    loop (i, n) in evens(100).enumerate() {
        if i == 2 { break }
        print("{i}: {n}")
    }
}
```

prints

```text control-flow/own-seq.out
0
2
4
0: 0
1: 2
```

Leaving the loop ends the function at its `yield`, so nothing after that is computed. A sequence can be used once.
[Lending](lending.md) explains generators, the methods of `Seq`, and how your own types can be looped over.

### Changing and emptying a collection

The loop variable can't be assigned. With `mut` after `in` it stands for the element itself and can change it; with
`own` the loop takes the elements out and leaves the collection empty, even if it stops early:

```zex control-flow/in-place.zex
fc main() {
    var prices = [10, 20]
    loop p in mut prices { p += 1 }
    print(prices)

    var stock = {"tea": 2, "salt": 5}
    loop (_, count) in mut stock { count *= 2 }
    print(stock)

    loop p in own prices { print(p) }
    print(prices)
}
```

prints

```text control-flow/in-place.out
[11, 21]
{"tea": 4, "salt": 10}
11
21
[]
```

With `mut`, the collection must be a `var` or a `mut` parameter; of a map, only the values can change, and a set can't
be walked through with `mut` at all. `own` also takes a `fix` or an `own` parameter, which is then moved and can't be
used after the loop. It doesn't work for a fixed array.

While a loop walks through a collection, the body can't change it in any other way:

```zex control-flow/change-while-looping.zex
fc main() {
    var queue = [3, 1, 2]
    loop job in queue {
        if job > 2 { queue.push(job - 1) }
    }
}
```

is refused:

```text control-flow/change-while-looping.err
error[E0705]: change while borrowed for reading
 --> change-while-looping.zex:4:22
  |
4 |         if job > 2 { queue.push(job - 1) }
  |                      ^^^^^ cannot change (borrow with `mut`) `queue` while it is borrowed for reading
  = note: `queue` is being looped over (loop at change-while-looping.zex:3:17)
  = help: collect the changes and apply them after the loop
error: could not compile: 1 error
```

Collect the changes in a second list, or count with an index: `loop i < queue.len() { ... }` checks the length again
each round.

### Labels

A name and a colon before `loop` label it. `break name` and `continue name` then act on that loop from any loop inside:

```zex control-flow/labels.zex
fc main() {
    fix rows = [[4, 8], [5, -1, 6], [7, 0, 9], [1]]
    rows: loop (i, row) in rows.enumerate() {
        loop cell in row {
            if cell < 0 {
                print("row {i} is damaged")
                continue rows
            }
            if cell == 0 {
                print("end mark in row {i}")
                break rows
            }
        }
        print("row {i} is good")
    }
}
```

prints

```text control-flow/labels.out
row 0 is good
row 1 is damaged
end mark in row 2
```

The same label may be used again on an inner loop, and then means the inner one. Only loops have labels. A closure
inside a loop can't `break` or `continue` that loop.

## `match`

`match` compares a value with patterns, from top to bottom, and takes the first arm that fits:

```zex control-flow/match-numbers.zex
fc describe(degrees: int): str {
    match degrees {
        0 -> "freezing point"
        n if n < 0 -> "{-n} below zero"
        1..10 -> "cold"
        10 | 20 -> "a round number"
        11..=24 -> "mild"
        _ -> "warm"
    }
}

fc main() {
    loop d in [0, -5, 9, 10, 24, 25] { print(describe(d)) }
}
```

prints

```text control-flow/match-numbers.out
freezing point
5 below zero
cold
a round number
mild
warm
```

An arm is a pattern, `->`, and what to do: an expression, a block, or one of `return`, `fail`, `break` and `continue`.
Arms are separated by line ends or commas. Like `if`, `match` is an expression, and then all arms must give the same
type, except those that leave.

```zex control-flow/match-text.zex
fc run(command: str): bool {
    match command {
        "quit" | "exit" -> return false
        "" -> {}
        "help" -> {
            print("quit  leaves")
            print("help  shows this")
        }
        other -> print("unknown: {other}")
    }
    true
}

fc main() {
    loop line in ["help", "", "dance", "exit", "help"] {
        if !run(line) { break }
    }
    print("bye")
}
```

prints

```text control-flow/match-text.out
quit  leaves
help  shows this
unknown: dance
bye
```

### Patterns

| Pattern | Fits |
|---|---|
| `_` | everything |
| `name` | everything, and gives it that name in the arm; for a `T?`, everything but `none` |
| `5`, `"quit"`, `'a'`, `true`, `2.5`, `10s`, `2kb` | that value |
| `1..10`, `1..=9`, `'a'..='z'` | integers or characters in the range; both ends are needed |
| `none` | the missing value of a `T?` |
| `(p, q)` | a tuple whose parts fit; needs a pattern for every part |
| `Name`, `Name(p, q)`, `Name(field: p, ..)` | a variant or a record, see [Records and sum types](records.md) |
| `p \| q` | what fits one of them |

Patterns can be nested. A few details:

- Literals can't be negative. Use a guard: `n if n < 0 -> ...`.
- There are no patterns for lists, and none for the end of a string.
- For a `T?`, any pattern except `none` and `_` looks at the value inside and gives it the type `T`.
- The patterns joined by `|` must bind the same names with the same types.
- A name in a pattern is always new. It doesn't compare with a variable or a constant of that name; that takes a guard.

```zex control-flow/match-tuples.zex
fc delivery(express: bool, floor: int?): str {
    match (express, floor) {
        (true, none) -> "today, at the door"
        (true, _) -> "today"
        (false, none) -> "this week, at the door"
        (false, 0) -> "this week, ground floor"
        (false, n) -> "this week, floor {n}"
    }
}

fc main() {
    print(delivery(true, none))
    print(delivery(true, 2))
    print(delivery(false, 0))
    print(delivery(false, 4))
}
```

prints

```text control-flow/match-tuples.out
today, at the door
today
this week, ground floor
this week, floor 4
```

### Guards

`if` after the pattern adds a condition, which can use the names of the pattern. It's computed only when the pattern
fits; when it's false, `match` goes on with the next arm. After `p | q`, the guard applies to all of them. A guard can't
move a variable (E0703).

```zex control-flow/match-const.zex
const LIMIT = 10

fc main() {
    fix n = 3
    match n {
        x if x == LIMIT -> print("at the limit")
        _ -> print("elsewhere")
    }
}
```

prints

```text control-flow/match-const.out
elsewhere
```

Had the first arm been `LIMIT -> ...`, it would have fit every number.

### Every case must be covered

If a value could get past all arms, the program is refused:

```zex control-flow/match-gap.zex
fc light(red: bool, green: bool): str {
    match (red, green) {
        (true, _) -> "stop"
        (_, true) -> "go"
    }
}

fc size(n: int): str {
    match n {
        0..10 -> "small"
        n if n >= 10 -> "large"
    }
}

fc main() {
    print(light(false, true))
    print(size(4))
}
```

The messages name a case that is missing, where there is one to name:

```text control-flow/match-gap.err
error[E0601]: non-exhaustive match
 --> match-gap.zex:2:5
  |
2 |     match (red, green) {
  |     ^^^^^^^^^^^^^^^^^^ this `match` does not cover every case: `(false, false)` is not handled
  = help: add an arm for `(false, false)`, or a `_` arm
error[E0601]: non-exhaustive match
 --> match-gap.zex:9:5
  |
9 |     match n {
  |     ^^^^^^^ this `match` does not cover every case: `_` is not handled
  = help: add an arm for the remaining values, for example `_ -> ...`
error: could not compile: 2 errors
```

The compiler works this out for `bool`, optional values, sum types, integers and characters, and for tuples of these. An
arm with a guard counts for nothing, even when the guards together cover everything, as in `size`. Strings and
floating-point numbers always need `_` or a name. Since patterns can't be negative, so do the signed integer types,
`int` among them. An unsigned type can do without:

```zex control-flow/match-full.zex
fc half(byte: u8): str {
    match byte {
        0..=127 -> "low"
        128..=255 -> "high"
    }
}

fc main() {
    print(half(12))
    print(half(200))
}
```

prints

```text control-flow/match-full.out
low
high
```

An arm that nothing can reach is allowed, with a warning. This one

```zex control-flow/match-unreachable.zex
fc grade(points: int): str {
    match points {
        0..=50 -> "fail"
        40..=45 -> "nearly"
        _ -> "pass"
    }
}

fc main() {
    print(grade(42))
}
```

gives

```text control-flow/match-unreachable.warn
warning[W0003]: unreachable match arm
 --> match-unreachable.zex:4:9
  |
4 |         40..=45 -> "nearly"
  |         ^^^^^^^ this pattern can never match: earlier arms cover it
```

An empty range such as `9..5` gets the same warning.

`match` doesn't take a value of type `T!`; handle the error first. It only looks at the value and doesn't move it. To
take a value apart and own the parts, there is `match own`, in [Records and sum types](records.md).

## `defer`

`defer` puts off an expression or a block until the enclosing block ends:

```zex control-flow/defer-order.zex
fc main() {
    defer print("lights off")
    defer {
        print("close the till")
        print("lock the door")
    }
    loop customer in 1..=3 {
        defer print("goodbye {customer}")
        if customer == 2 { continue }
        print("serving {customer}")
    }
    print("closing")
}
```

prints

```text control-flow/defer-order.out
serving 1
goodbye 1
goodbye 2
serving 3
goodbye 3
closing
close the till
lock the door
lights off
```

It belongs to the innermost block around it, and that can be the body of an `if` or one round of a loop. It runs however
the block ends: at its last line, with `return`, `fail`, `break` or `continue`, when `try` passes on an error, and when
a panic goes through ([with exceptions](errors.md#what-is-still-cleaned-up)). Several of them run in reverse order. A
`defer` that was never reached doesn't run.

The code is not computed in advance; it sees the variables as they are at the end. That is why a variable it uses can't
be moved after the `defer`, not even by returning a list or a record that is in it (E0701). Return a `clone()` then. The
value of the block, or of a `return`, is computed before:

```zex control-flow/defer-value.zex
fc next_ticket(): int {
    var n = 41
    defer {
        n = 0
        print("n is {n}")
    }
    n + 1
}

fc main() {
    print(next_ticket())
}
```

prints

```text control-flow/defer-value.out
n is 0
42
```

After the deferred code, the variables of the block are destroyed. That matters for types with `Drop`, which are often
the better choice when the cleanup belongs to a value and not to a place in the program ([Ownership](ownership.md)).

Deferred code can't leave through its own end: no `return`, `fail` or `try`, and no `break` or `continue` of a loop
outside. An error in it must be handled on the spot.

```zex control-flow/defer-try.zex
fc flush() ! {
    fail error("disk full")
}

fc save() ! {
    defer try flush()
    defer flush()
    print("saved")
}

fc main() ! {
    try save()
}
```

is refused:

```text control-flow/defer-try.err
error[E0603]: jump out of `defer`
 --> defer-try.zex:6:11
  |
6 |     defer try flush()
  |           ^^^^^^^^^^^ `try` cannot leave a `defer`
error[E0410]: error value ignored
 --> defer-try.zex:7:11
  |
7 |     defer flush()
  |           ^^^^^^^ this value of type ! may be an error, and it is ignored
  = help: handle it with `try` or `else`
error: could not compile: 2 errors
```

With `else` it works:

```zex control-flow/defer-handled.zex
fc flush() ! {
    fail error("disk full")
}

fc main() {
    defer flush() else print("not flushed: {err.message()}")
    print("saved")
}
```

prints

```text control-flow/defer-handled.out
saved
not flushed: disk full
```

## What the compiler refuses

| Code | When |
|---|---|
| [E0208](../ERRORS.md#e0208-invalid-pattern) | a pattern is malformed: a negative literal, a list, a variant without fields with the name of its type before it |
| [E0218](../ERRORS.md#e0218--in-a-match-arm-is-written--) | an arm has `=>` where `->` belongs |
| [E0310](../ERRORS.md#e0310-unknown-loop-label) | `break` or `continue` names a label that no loop around it has |
| [E0408](../ERRORS.md#e0408-if-without-else-used-as-a-value) | an `if` without `else` is used for its value |
| [E0416](../ERRORS.md#e0416-value-is-not-iterable) | the value after `in` can't be looped over |
| [E0511](../ERRORS.md#e0511-cannot-loop-with-mut-or-own-over-an-immutable-value) | `loop ... in mut` or `in own` on something that can't change |
| [E0601](../ERRORS.md#e0601-non-exhaustive-match) | a `match` doesn't cover every case |
| [E0602](../ERRORS.md#e0602-break-or-continue-outside-a-loop) | `break` or `continue` outside a loop |
| [E0603](../ERRORS.md#e0603-jump-out-of-defer) | deferred code tries to leave with `return`, `fail`, `try`, `break` or `continue` |
| [E0605](../ERRORS.md#e0605-alternatives-bind-different-names) | patterns joined by `\|` bind different names |
| [E0606](../ERRORS.md#e0606-pattern-does-not-match-the-type) | a pattern can't fit a value of that type, or a tuple has another number of parts |
| [W0003](../ERRORS.md#w0003-unreachable-match-arm) | warning: an arm can never be reached |

A condition that isn't a `bool` and branches of different types are E0401 ([Types](types.md)). Assigning to the loop
variable is E0501 ([Bindings](bindings.md)), changing the collection of a loop E0705 ([Ownership](ownership.md)).
Patterns in `fix` and `var` are in [Bindings](bindings.md), those of records and variants in
[Records and sum types](records.md).
