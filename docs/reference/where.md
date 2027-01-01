# Types with conditions

A condition after `where` says which values are allowed. It's tested when a value goes in, so the code that uses the
value doesn't have to test it again.

## A type with a condition

```text
[ "pub" ] "type" Name "=" type "where" condition
```

```zex where/age.zex
type Age = int where 0..=150
type Even = int where it % 2 == 0
fc in_ten_years(age: Age): Age {
    Age(age + 10)
}

fc main() {
    fix ann: Age = 31
    print(in_ten_years(ann))
    fix count = [1, 2, 3, 4].len()
    print(Even(count))
}
```

prints

```text where/age.out
41
4
```

In the condition, `it` is the value. A condition that is a range stands for `it in range`, so `0..=150` means
`it in 0..=150`.

A literal can be used directly where an `Age` is needed, as long as `Age` isn't itself based on a type with a condition.
Everything else is converted with `Age(value)`, which tests the
condition. An `int` never becomes an `Age` by itself:

```zex where/needs_conversion.zex
type Age = int where 0..=150
fc oldest(ages: [int]): int { ages.each().max() else 0 }
fc grow(mut n: int) { n += 1 }
fc main() {
    fix years = 31
    var age: Age = years
    age += 1
    grow(mut age)
    fix ages: [Age] = [30, 31]
    print(oldest(ages))
}
```

is refused:

```text where/needs_conversion.err
error[E0432]: conversion to a refined type needed
 --> needs_conversion.zex:6:20
  |
6 |     var age: Age = years
  |                    ^^^^^ expected Age, found int
  = help: convert with `Age(...)` or `Age.check(...)`
error[E0432]: conversion to a refined type needed
 --> needs_conversion.zex:7:12
  |
7 |     age += 1
  |            ^ expected Age, found int
  = help: write the assignment out: `x = Age(x ...)`
error[E0401]: mismatched types
 --> needs_conversion.zex:8:14
  |
8 |     grow(mut age)
  |              ^^^ expected int, found Age: a `mut` borrow does not convert
  = help: use a variable of type int
error[E0401]: mismatched types
  --> needs_conversion.zex:10:18
   |
10 |     print(oldest(ages))
   |                  ^^^^ expected [int], found [Age]
error: could not compile: 4 errors
```

The other way needs nothing: an `Age` can be used wherever an `int` can, except as a `mut` argument. It has the methods
and operators of `int`, and the results are plain `int`s again:

```zex where/based_on.zex
type Age = int where 0..=150
fc next(n: int): int { n + 1 }
fc main() {
    var age: Age = 30
    fix older = age + 1
    age = Age(older)
    print(next(age))
    print(age > 18)
    print("{age:05}")
    print(age.to_f64() / 2.0)
    var ages: [Age] = [3, 40]
    ages.push(age)
    print(ages)
}
```

prints

```text where/based_on.out
32
true
00031
15.5
[3, 40, 31]
```

That is why `age += 1` is refused and written `age = Age(age + 1)`. It goes for `clone` as well: the clone of a value of
`type Names = [str] where ...` is a `[str]`. A list `[Age]` isn't a list `[int]`. A `match` on an `Age` still needs an
arm for the numbers that can't occur.

The type after `=` can be any type, also a list, a tuple, a record or another type with a condition. For
`type Low = Age where it < 10`, an `int` is converted twice, `Low(Age(n))`, and a literal once, `Low(5)`. A type with a
condition can't have type parameters. For a record type such as `type Paid = Order where it.cents > 0`, the call takes a
whole record, `Paid(Order(...))`, not its fields.

`Name(value)` takes its argument without `own`. Give it a value that isn't in a variable, or a clone, when the type
moves: `Names(list.clone())`. In Zex 0.2.0, a program that passes the variable itself and uses it again afterwards is
refused with `error: ZIR verify` and the remark that the compiler has an error.

## Conditions on fields

```zex where/fields.zex
type Booking {
    guest: str where !it.is_empty()
    first_day: int where 1..=365
    last_day: int where it >= first_day
    beds: int where it in [1, 2, 4] = 2
}

type Payment {
    | Cash(cents: int where it > 0)
    | Free
}

fc main() {
    var booking = Booking(guest: "Ann", first_day: 10, last_day: 12)
    booking.last_day += 3
    print(booking)
    print(Payment.Cash(cents: 500))
}
```

prints

```text where/fields.out
Booking(guest: "Ann", first_day: 10, last_day: 15, beds: 2)
Payment.Cash(cents: 500)
```

The condition stands after the type and before the default. It can use the fields declared before it, here `first_day`,
but none that come later. The fields of a variant can have conditions in the same way, and here a generic type is
allowed: `items: [T] where it.len() > 0`.

When a record is made, all its values are computed first, and then the conditions are tested in the order in which the
fields are declared. When a field is assigned, every condition of the record that mentions the field is tested with the
new value. That is before it goes in: after a failure there is no record that breaks a condition, not even in a `defer`.

Moving two fields that depend on each other may take a certain order, or a new record. With a booking for days 10 to 12,
setting `first_day` to 20 fails even if `last_day` is set to 22 on the next line.

## Conditions on parameters

```zex where/parameters.zex
fc mean(values: [f64] where it.len() > 0): f64 {
    values.each().sum() / values.len().to_f64()
}

fc cut(text: str, length: int where 0..=text.len()): str {
    text.slice(0, length)
}

type Account {
    cents: int

    fc take(mut self, amount: int where it > 0 && it <= self.cents) {
        self.cents -= amount
    }
}

fc main() {
    print(mean([1.0, 2.0, 6.0]))
    print(cut("holiday", 4))
    var account = Account(cents: 500)
    account.take(200)
    print(account)
}
```

prints

```text where/parameters.out
3
holi
Account(cents: 300)
```

The condition can use the parameters before it, and in a method also `self`. All arguments are computed before the first
condition is tested, and the body runs only if all of them hold. The test is made in every call, also when the function
is called as a value, as in `numbers.map(half)`.

It says something about the start of the call only. In the body, a `mut` parameter can be changed freely.

Closures, results and local variables can't have a `where`. Use a type with a condition for those.

A method of an interface can have conditions too. The ones that are tested are those of the type's own method, not those
of the interface, and the compiler doesn't compare the two. If you leave a condition out in the type, it isn't tested at
run time there, not even in calls through the interface. Write it in both places.

## What a condition can contain

A condition has the type `bool`, or is a range with both ends. For one side only, write `it >= 5`. It can use:

- `it`, and the earlier fields or parameters
- literals and constants, including variants without fields such as `Color.Red`
- operators, tuples, `if`, `else` and `match`
- fields of a value: `it.cents > 0`, `it.0 < it.1`
- methods of built-in types that only read: `it.len()`, `it.contains("@")`, `it.to_lower() == it`

It can't call functions, or methods of your own types, not even through `it`. Closures, `try` and methods that change
something are out as well, and so are the sequences of a list, such as `it.each()`.

```zex where/not_allowed.zex
fc is_prime(n: int): bool { n == 2 || n % 2 == 1 }
type Prime = int where is_prime(it)
type Sum = [int] where it.each().sum() < 100
type Odd = int where it % 2
type Span {
    from: int where it < to
    to: int
}

type Filled<T> = [T] where it.len() > 0
fc main() {
    print(Prime(3))
}
```

is refused:

```text where/not_allowed.err
error[E0421]: invalid `where` condition
 --> not_allowed.zex:2:24
  |
2 | type Prime = int where is_prime(it)
  |                        ^^^^^^^^^^^^ a `where` condition may only use operators, constants, `it`, earlier names and read-only methods of built-in types
error[E0421]: invalid `where` condition
 --> not_allowed.zex:3:24
  |
3 | type Sum = [int] where it.each().sum() < 100
  |                        ^^^^^^^^^ a `where` condition may only use operators, constants, `it`, earlier names and read-only methods of built-in types
error[E0421]: invalid `where` condition
 --> not_allowed.zex:4:22
  |
4 | type Odd = int where it % 2
  |                      ^^^^^^ a `where` condition must be a `bool` or a range, found int
error[E0301]: unknown name
 --> not_allowed.zex:6:26
  |
6 |     from: int where it < to
  |                          ^^ unknown name `to`
error[E0421]: invalid `where` condition
  --> not_allowed.zex:10:13
   |
10 | type Filled<T> = [T] where it.len() > 0
   |             ^ a type with a condition cannot have generic parameters
   = help: write the type for the arguments you need: `type Names = [str] where ...`
error: could not compile: 5 errors
```

A `Cell` or a `weak` can't be looked at (E0421), because their contents can change without passing the condition.

If the condition itself fails, for example with an index out of range in `it[0] > 0`, a division by zero or an overflow,
the program ends with that panic. Test the length first: `it.len() > 0 && it[0] > 0`. A comparison with `nan` is false,
so `it >= 0.0` keeps it out.

## Constants are tested by the compiler

If a value and everything else that the condition mentions are constant expressions, a violation doesn't compile:

```zex where/constant.zex
type Age = int where 0..=150
type Booking {
    first_day: int
    last_day: int where it >= first_day
}

fc main() {
    fix age: Age = 200
    print(Age(-1))
    print(Booking(first_day: 10, last_day: 9))
    var booking = Booking(first_day: 10, last_day: 12)
    booking.last_day = 5
}
```

is refused:

```text where/constant.err
warning[W0002]: unused variable
 --> constant.zex:8:9
  |
8 |     fix age: Age = 200
  |         ^^^ unused variable `age`
error[E0803]: constant violates `where`
 --> constant.zex:8:20
  |
8 |     fix age: Age = 200
  |                    ^^^ the constant 200 violates `Age`: 0..=150
error[E0803]: constant violates `where`
 --> constant.zex:9:15
  |
9 |     print(Age(-1))
  |               ^^ the constant -1 violates `Age`: 0..=150
error[E0803]: constant violates `where`
  --> constant.zex:10:44
   |
10 |     print(Booking(first_day: 10, last_day: 9))
   |                                            ^ the constant 9 violates `last_day`: it >= first_day
error: could not compile: 3 errors
```

The last line isn't among the errors: the compiler doesn't follow what is in `booking`, so that one ends the program
when it runs. A name declared with `fix` isn't a constant expression either, only a `const` is.

Some conditions can't be computed at compile time in Zex 0.2.0: for example ranges of characters and the methods of
`char`, `it[0]`, `trim`, `to_lower`, `if`, `else`, `match`, and the length of a map. With those, a constant in a call, a field or a
parameter is tested when the program runs. A literal that should become such a type directly is an error:

```zex where/not_known.zex
type Letter = char where 'a'..='z'
fc main() {
    print(Letter('q'))
    fix letter: Letter = 'q'
    print(letter)
}
```

is refused:

```text where/not_known.err
error[E0803]: constant violates `where`
 --> not_known.zex:4:26
  |
4 |     fix letter: Letter = 'q'
  |                          ^^^ the condition of `Letter` cannot be checked for this constant when compiling
  = help: convert with `Letter(...)`, which checks it when the program runs
error: could not compile: 1 error
```

## When a condition doesn't hold

At run time, a violation is a panic:

```zex where/violated.zex
type Booking {
    guest: str
    first_day: int
    last_day: int where it >= first_day
}

fc main() {
    var booking = Booking(guest: "Ann", first_day: 10, last_day: 12)
    fix days = "15 9".split(" ").to_list()
    booking.last_day = days[0].to_int() else 0
    print(booking)
    booking.last_day = days[1].to_int() else 0
    print(booking)
}
```

prints

```text where/violated.out
Booking(guest: "Ann", first_day: 10, last_day: 15)
```

and then ends with

```text where/violated.panic
panic: condition violated: last_day: 9 violates it >= first_day
  at violated.zex:12:5
```

The message has the name of the field, parameter or type, the value, and the condition as it was written. The position
is that of the assignment or call:

```zex where/violated_parameter.zex
fc share(cents: int where it >= 0, people: int where it > 0): int {
    cents / people
}

fc main() {
    fix nobody = "".len()
    print(share(100, nobody))
}
```

ends with

```text where/violated_parameter.panic
panic: condition violated: people: 0 violates it > 0
  at violated_parameter.zex:7:11
```

If the function was called as a value or through an interface, the position is that of the function. The message
contains the whole value, so think twice about conditions on passwords.

A panic is meant for mistakes in the program. It can't be caught with `else` or `try` ([Optional values and
errors](errors.md)).

## Testing data from outside: `check`

`Type.check(...)` takes the same arguments as `Type(...)`, and returns an error where that one would panic:

```zex where/check.zex
type Age = int where 0..=150
type User {
    name: str where it.len() in 1..=20
    age: Age
}

fc sign_up(name: str, age: str): User! {
    fix years = try age.to_int()
    try User.check(name: name, age: try Age.check(years))
}

fc main() {
    loop (name, age) in [("Ann", "31"), ("", "31"), ("Bob", "200"), ("Eve", "old")] {
        fix user = sign_up(name, age) else {
            print("refused: {err.message()}")
            continue
        }
        print(user)
    }
    fix problem = Age.check(151) else {
        print("{err.field} | {err.value} | {err.rule}")
        return
    }
    print(problem)
}
```

prints

```text where/check.out
User(name: "Ann", age: 31)
refused: name: "" violates it.len() in 1..=20
refused: Age: 200 violates 0..=150
refused: invalid integer: "old"
Age | 151 | 0..=150
```

The result is `User ! Invalid`. `Invalid` is a built-in error type with three texts, `field`, `value` and `rule`, and
its `message()` puts them together. Strings in `value` are quoted. The conditions are tested in the order of the fields,
and the first violation is the result.

`check` tests the conditions of that type and nothing else. A field of the type `Age` must be given an `Age`, so
`User.check(name: n, age: years)` doesn't compile when `years` is an `int`, and `Age.check` comes first. A failure inside a condition, such as an
index out of range, is still a panic.

Records without any condition have `check` too, and it always succeeds. Sum types have none (E0402). With `check`, a
constant is tested when the program runs, like any other value.

## Values that can't be changed in place

A condition is only tested where a value goes in. So the compiler refuses every way to change a value that would go past
the test. This concerns fields with a condition, fields that another condition mentions, and values whose type has a
condition:

```zex where/locked.zex
type Team {
    members: [str] where it.len() > 0
    note: str = ""
}

type Names = [str] where it.len() > 0
fc main() {
    var team = Team(members: ["Ann"])
    team.note = "new"
    team.members.clear()
    team.members[0] = ""
    loop name in mut team.members { name = "?" }
    var names: Names = ["Ann"]
    names.push("Bob")
}
```

is refused:

```text where/locked.err
error[E0440]: a condition would no longer hold
  --> locked.zex:10:5
   |
10 |     team.members.clear()
   |     ^^^^^^^^^^^^ cannot borrow `mut` `team.members`: a condition of `Team` speaks of `members`
   = help: assign a whole new value to `members`, so that the condition is tested
error[E0440]: a condition would no longer hold
  --> locked.zex:11:5
   |
11 |     team.members[0] = ""
   |     ^^^^^^^^^^^^^^^ cannot change `team.members[0]`: a condition of `Team` speaks of `members`
   = help: assign a whole new value to `members`, so that the condition is tested
error[E0440]: a condition would no longer hold
  --> locked.zex:12:22
   |
12 |     loop name in mut team.members { name = "?" }
   |                      ^^^^^^^^^^^^ cannot borrow `mut` `team.members`: a condition of `Team` speaks of `members`
   = help: assign a whole new value to `members`, so that the condition is tested
error[E0440]: a condition would no longer hold
  --> locked.zex:14:5
   |
14 |     names.push("Bob")
   |     ^^^^^ cannot borrow `mut` `names`: `Names` has a condition
   = help: make a new `Names` and assign that, so that the condition is tested
error: could not compile: 4 errors
```

They can't be passed with `mut`, borrowed with `fix x = mut ...`, changed by a `mut self` method, in a `loop ... in mut`
or in a `match mut`, and no part of them can be assigned. `note` isn't mentioned by any condition and is free. What
always works is a whole new value, which is tested:

```zex where/replace_whole.zex
type Team {
    members: [str] where it.len() > 0
    note: str = ""
}

fc main() {
    var team = Team(members: ["Ann"])
    team.note = "new"
    var members = team.members.clone()
    members.push("Bob")
    team.members = own members
    print(team)
}
```

prints

```text where/replace_whole.out
Team(members: ["Ann", "Bob"], note: "new")
```

`booking.last_day += 3` is such an assignment, and so allowed. A value of the type `Age` can be passed to a parameter
`mut age: Age`, because only another `Age` can be put there.

## In generic code

A type with a condition implements the interfaces of the type it's based on, except those whose methods return `Self` or
change the value. A generic function could use them to make a value that was never tested:

```zex where/generic_result.zex
interface Next {
    fc next(self): Self
}

type Step: Next {
    n: int

    fc next(self): Step { Step(n: self.n + 1) }
}

type LowStep = Step where it.n < 10
fc after<T: Next>(x: T): T { x.next() }
fc main() {
    print(after(Step(n: 9)))
    print(after(LowStep(Step(n: 9))))
}
```

is refused:

```text where/generic_result.err
error[E0417]: interface requirement not met
  --> generic_result.zex:15:11
   |
15 |     print(after(LowStep(Step(n: 9))))
   |           ^^^^^^^^^^^^^^^^^^^^^^^^^^ `LowStep` does not implement `Next`
error: could not compile: 1 error
```

`Add<T, T>` is one of these, for the same reason. `Clone` is the exception, because a copy is the same value. If a part
of the type has a `clone` written by hand, which could return something else, the type doesn't implement `Clone`. In the
same way, a record that has a condition, on whichever field, and holds such a part has no `clone` until you write one.

## What the compiler refuses

| Code | When |
|---|---|
| [E0421](../ERRORS.md#e0421-invalid-where-condition) | A condition that isn't a `bool` or a range, uses something that isn't allowed, or stands on a type with type parameters |
| [E0432](../ERRORS.md#e0432-conversion-to-a-refined-type-needed) | A value of the basic type where the type with the condition is needed |
| [E0440](../ERRORS.md#e0440-a-condition-would-no-longer-hold) | A change to a value that would go past its condition |

A constant that violates a condition is E0803 ([At compile time](compile-time.md)). A name in a condition that comes
later or doesn't exist is E0301 ([Bindings](bindings.md)).
