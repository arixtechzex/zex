# Records and sum types

`type` declares a type of your own. It has either fields, and is then a record, or variants, and is then a sum type.
Both can have methods. There are no classes and there is no inheritance; what several types have in common is described
by an [interface](interfaces.md).

`type Name = ...`, with an `=`, only gives another name to an existing type. That is in [Types](types.md), and with a
condition added in [Types with conditions](where.md).

## Records

```text
[ "pub" ] "type" Name [ "<" type parameters ">" ] [ ":" interfaces ] "{"
    { [ "pub" ] field ":" type [ "where" condition ] [ "=" default ] }
    { [ "pub" ] function }
"}"
```

A record is made by calling its type with the name of every field:

```zex records/create.zex
type Book {
    title: str
    pages: int
    year: int
}

fc main() {
    fix book = Book(title: "Maps", pages: 180, year: 1998)
    fix same = Book(year: 1998, title: "Maps", pages: 180)
    print(book.title)
    print(book)
    print(book == same)
}
```

prints

```text records/create.out
Maps
Book(title: "Maps", pages: 180, year: 1998)
true
```

The order of the fields doesn't matter in a call. The values are computed in the order in which they are written there.
A comma may follow the last one. In the declaration, fields are on lines of their own, or separated by `;`, not by
commas. Fields and functions can be mixed in any order, but `print` and patterns go by the order in which the fields are
declared.

Every field has to be named, even when there is only one, and a variable with the same name as the field is no
exception: it's `Book(title: title)`. Every field without a default must be there:

```zex records/create_wrong.zex
type Book {
    title: str
    pages: int
}

fc main() {
    print(Book(title: "Maps"))
    print(Book("Maps", 180))
    print(Book(title: "Maps", pages: 180, price: 12))
}
```

is refused:

```text records/create_wrong.err
error[E0404]: wrong arguments
 --> create_wrong.zex:7:11
  |
7 |     print(Book(title: "Maps"))
  |           ^^^^^^^^^^^^^^^^^^^ missing field `pages` in the call to `Book`
error[E0404]: wrong arguments
 --> create_wrong.zex:8:16
  |
8 |     print(Book("Maps", 180))
  |                ^^^^^^ the fields of `Book` must be named
  = help: write `title: "Maps"`
error[E0404]: wrong arguments
 --> create_wrong.zex:8:24
  |
8 |     print(Book("Maps", 180))
  |                        ^^^ the fields of `Book` must be named
  = help: write `pages: 180`
error[E0404]: wrong arguments
 --> create_wrong.zex:9:43
  |
9 |     print(Book(title: "Maps", pages: 180, price: 12))
  |                                           ^^^^^ `Book` has no field `price`
error: could not compile: 4 errors
```

A record without fields is allowed too. For `type Marker { }`, the value is `Marker()`, and all of them are equal.

Types are declared at the top level of a file, never inside a function or another type. They can be used above the line
where they are declared.

### Defaults

A field with `= value` can be left out:

```zex records/defaults.zex
const SMTP = 25

type Server {
    host: str
    port: int = SMTP
    retries: int = 2 + 1
    tags: [str] = []
    proxy: str? = none
}

fc main() {
    var first = Server(host: "a.example")
    first.tags.push("main")
    print(first)
    print(Server(host: "b.example", port: 2525))
}
```

prints

```text records/defaults.out
Server(host: "a.example", port: 25, retries: 3, tags: ["main"], proxy: none)
Server(host: "b.example", port: 2525, retries: 3, tags: [], proxy: none)
```

Each record gets a default of its own, so pushing to `tags` in one doesn't change another. The default must be a
constant expression ([At compile time](compile-time.md)): it can't call a function or use another field.

```zex records/default_call.zex
fc next_id(): int { 1 }

type Ticket {
    id: int = next_id()
}

fc main() {
    print(Ticket())
}
```

is refused:

```text records/default_call.err
error[E0420]: not a constant expression
 --> default_call.zex:4:15
  |
4 |     id: int = next_id()
  |               ^^^^^^^^^ a default value must be a constant expression
  = help: compute the value inside the function instead
error: could not compile: 1 error
```

For a value that has to be computed, write a function that makes the record, as shown under [Methods](#methods).

## Reading and changing fields

`record.field` reads a field. In a `var`, a field can be assigned, at any depth, and so can the whole record:

```zex records/change.zex
type Address {
    street: str
    city: str
}

type Person {
    name: str
    address: Address
    emails: [str] = []
}

fc main() {
    var ann = Person(name: "Ann", address: Address(street: "Hill 3", city: "Hue"))
    ann.name = "Ann Lee"
    ann.address.city = "Vinh"
    ann.emails.push("ann@example.com")
    var twin = ann.clone()
    twin.name = "Eve Lee"
    twin.address = Address(street: "Lake 9", city: "Hue")
    print(ann)
    print(twin)
}
```

prints

```text records/change.out
Person(name: "Ann Lee", address: Address(street: "Hill 3", city: "Vinh"), emails: ["ann@example.com"])
Person(name: "Eve Lee", address: Address(street: "Lake 9", city: "Hue"), emails: ["ann@example.com"])
```

There is no expression for "the same record with one field changed". Clone it into a `var` and assign the field, as with
`twin` here.

A record *moves*: it has one owner, and `var twin = ann` is refused (E0508). You write `own ann` to hand it over or
`ann.clone()` to copy it. `fix same = ann` is allowed, and borrows. [Ownership](ownership.md) has the rules, also for
taking a field out of a record.

A small record can be declared to be copied instead, with `: Copy`:

```zex records/copied.zex
type Point: Copy {
    x: int
    y: int = 0
}

fc main() {
    fix start = Point(x: 1)
    var here = start
    here.x += 10
    print("{start} {here}")
}
```

prints

```text records/copied.out
Point(x: 1, y: 0) Point(x: 11, y: 0)
```

All of its fields must be copied types themselves: numbers, `bool`, `char`, `str`, `bytes`, `Duration`, `Size`, other
types with `Copy`, and tuples, ranges, optional values and fixed arrays of those. A list isn't:

```zex records/copied_wrong.zex
type Route: Copy {
    name: str
    stops: [str]
}

fc main() {
    print(Route(name: "7", stops: []))
}
```

is refused:

```text records/copied_wrong.err
error[E0417]: interface requirement not met
 --> copied_wrong.zex:1:6
  |
1 | type Route: Copy {
  |      ^^^^^ `Route` cannot implement `Copy`: field `stops` has type [str], which moves
error: could not compile: 1 error
```

### Taking a record apart

A pattern with the name of the record gives names to its fields, in `fix` and in `match`:

```zex records/apart.zex
type Color: Copy {
    red: int
    green: int
    blue: int
}

fc name(c: Color): str {
    match c {
        Color(0, 0, 0) -> "black"
        Color(red: 255, ..) -> "very red"
        Color(red: r, green: g, blue: b) if r == g && g == b -> "gray {r}"
        Color(_, _, b) -> "blue part {b}"
    }
}

fc main() {
    fix Color(r, g, b) = Color(red: 10, green: 20, blue: 30)
    fix Color(green: only, ..) = Color(red: 1, green: 2, blue: 3)
    print("{r + g + b} {only}")
    loop c in [
        Color(red: 0, green: 0, blue: 0),
        Color(red: 7, green: 7, blue: 7),
        Color(red: 255, green: 1, blue: 2),
    ] {
        print(name(c))
    }
}
```

prints

```text records/apart.out
60 2
black
gray 7
very red
```

The patterns inside the parentheses are either all by position, in the order of the declaration, or all by name. With
`..` at the end the other fields can be left out. A `loop` takes tuples apart but not records.

## Methods

A function inside the braces of a `type` belongs to it. When its first parameter is `self`, it's a method and is called
on a value: `account.show()`. Without `self` it's called on the type: `Account.open("Ann")`.

```zex records/methods.zex
type Account {
    owner: str
    cents: int = 0
    log: [str] = []

    fc open(owner: str): Account {
        Account(owner: owner)
    }

    fc show(self): str {
        "{self.owner}: {self.cents}"
    }

    fc deposit(mut self, cents: int): int {
        self.cents += cents
        self.log.push("+{cents}")
        self.cents
    }

    fc close(own self): [str] {
        print("closing {self.show()}")
        match own self {
            Account(log: entries, ..) -> entries
        }
    }
}

fc main() {
    var account = Account.open("Ann")
    print(account.deposit(500))
    account.deposit(20)
    print(account.show())
    print(account.close())
}
```

prints

```text records/methods.out
500
Ann: 520
closing Ann: 520
["+500", "+20"]
```

The word before `self` says what the method does with the value:

| Parameter | The method | It is called on |
|---|---|---|
| `self` | reads the value | any value |
| `mut self` | may change it | a `var`, a `mut` parameter, or a field or element of one |
| `own self` | takes it; the caller can't use it afterwards, unless the type is `Copy` | a value that the caller owns |

`self` has no type written after it, and it's always the first parameter. The caller doesn't write `mut` or `own` for
it, unlike for the other arguments. A method with `mut self` can't be called on a value without a name, so
`Counter(count: 0).bump()` is E0503. After a call that takes the value, the variable is empty:

```zex records/used_up.zex
type Ticket {
    seat: str

    fc tear(own self): str { self.seat }
}

fc main() {
    fix ticket = Ticket(seat: "4B")
    print(ticket.tear())
    print(ticket.tear())
}
```

is refused:

```text records/used_up.err
error[E0701]: use of a moved value
  --> used_up.zex:10:11
   |
10 |     print(ticket.tear())
   |           ^^^^^^ `ticket` is used after its value was moved
   = note: `ticket` is moved at used_up.zex:9:11
   = help: give `ticket` a new value first, or move `ticket.clone()` instead
error: could not compile: 1 error
```

There is no constructor with a special name or meaning. Functions such as `Account.open` are ordinary functions, and
`Account(...)` with the fields always works in the same module.

Inside a type, fields and methods are always reached through `self`, and functions without `self` through the name of
the type. A method isn't a value, so it can't be stored without calling it; write a closure for that.

```zex records/methods_wrong.zex
type Counter {
    count: int

    fc zero(): Counter { Counter(count: 0) }
    fc next(self): int { count + 1 }
    fc bump(self) { self.count += 1 }
}

fc main() {
    fix c = Counter.zero()
    print(c.zero())
    print(Counter.next(c))
    fix f = c.next
}
```

is refused:

```text records/methods_wrong.err
error[E0301]: unknown name
 --> methods_wrong.zex:5:26
  |
5 |     fc next(self): int { count + 1 }
  |                          ^^^^^ unknown name `count`
error[E0502]: modification through an immutable value
 --> methods_wrong.zex:6:21
  |
6 |     fc bump(self) { self.count += 1 }
  |                     ^^^^^^^^^^ cannot change `self.count`: `self` is not mutable
  = help: declare the method with `mut self`
error[E0402]: no such field
  --> methods_wrong.zex:11:13
   |
11 |     print(c.zero())
   |             ^^^^ `Counter.zero` does not take `self`
   = help: call it on the type: `Counter.zero(...)`
error[E0402]: no such field
  --> methods_wrong.zex:12:19
   |
12 |     print(Counter.next(c))
   |                   ^^^^ `Counter.next` takes `self`
   = help: call it on a value: `x.next(...)`
warning[W0002]: unused variable
  --> methods_wrong.zex:13:9
   |
13 |     fix f = c.next
   |         ^ unused variable `f`
error[E0402]: no such field
  --> methods_wrong.zex:13:15
   |
13 |     fix f = c.next
   |               ^^^^ `next` is a method of Counter, not a field
   = help: call it: `.next()`
error: could not compile: 5 errors
```

A name can be used once in a type: a field and a method can't share one (E0429), and there is no overloading. Methods
can have type parameters of their own; see [Interfaces and generics](interfaces.md).

### `Self`

Inside a type, `Self` is another way to write the type, with its type parameters if it has any. It works wherever the
name works, also to make a value or to call a function. In a `mut self` method, `self = value` replaces the whole value:

```zex records/replace.zex
type Timer {
    label: str
    left: int = 3

    fc named(label: str): Self {
        Self(label: label)
    }

    fc tick(mut self) {
        if self.left == 0 {
            self = Self.named("{self.label}*")
        } else {
            self.left -= 1
        }
    }
}

fc main() {
    var timer = Timer.named("tea")
    loop _ in 0..5 {
        timer.tick()
    }
    print(timer)
}
```

prints

```text records/replace.out
Timer(label: "tea*", left: 2)
```

In a method with `self` or `own self`, assigning `self` is E0207.

### Functions in fields

A field can hold a function. `button.on_click(...)` would look for a method with that name, so take the function out
first:

```zex records/function_field.zex
type Button {
    text: str
    on_click: fc(str): str

    fc click(self): str {
        fix run = self.on_click
        run(self.text)
    }
}

fc main() {
    fix button = Button(text: "Save", on_click: own fc(text) { "{text} was clicked" })
    print(button.click())
    print(button)
}
```

prints

```text records/function_field.out
Save was clicked
Button(text: "Save", on_click: <fn>)
```

`own fc` is needed because the closure is stored; see [Functions](functions.md).

## What other modules see

Without `pub`, a type can only be used in its own module. The same goes for every field and every function in it, one by
one. In a package with these two files, `src/safe.zex`

```zex records/privacy/src/safe.zex
pub type Safe {
    pub owner: str
    code: int

    pub fc make(owner: str, code: int): Safe {
        Safe(owner: owner, code: code)
    }

    pub fc opens(self, code: int): bool {
        self.matches(code)
    }

    fc matches(self, code: int): bool {
        self.code == code
    }
}
```

and `src/main.zex`

```zex records/privacy/src/main.zex
import app.safe.{Safe}

fc main() {
    fix safe = Safe.make("Ann", 4711)
    print("{safe.owner} {safe.opens(1234)}")
    print(safe.code)
    print(safe.matches(4711))
    print(Safe(owner: "Eve", code: 1))
}
```

`main.zex` is refused:

```text records/privacy.err
error[E0306]: private item
 --> privacy/src/main.zex:6:16
  |
6 |     print(safe.code)
  |                ^^^^ field `code` of `Safe` is private
error[E0306]: private item
 --> privacy/src/main.zex:7:16
  |
7 |     print(safe.matches(4711))
  |                ^^^^^^^ method `matches` of `Safe` is private
error[E0306]: private item
 --> privacy/src/main.zex:8:11
  |
8 |     print(Safe(owner: "Eve", code: 1))
  |           ^^^^^^^^^^^^^^^^^^^^^^^^^^^ `Safe` has private fields, so it can only be constructed inside module `safe`
error: could not compile: 3 errors
```

As the last message says, a record with a private field can only be made in its module, even if that field has a
default. A pattern can't name a private field either; `Safe(owner: o, ..)` is fine. Privacy is about names, not about
secrecy: `print(safe)` shows every field.

Variants and their fields have no `pub`. Whoever sees a sum type sees all of it, except its private functions.

## What every type can do

Some things work without being declared:

```zex records/by_itself.zex
type Seat {
    row: int
    letter: char
}

type Booking {
    name: str
    seat: Seat
    price: f64 = 20.0
}

fc main() {
    fix a = Booking(name: "Ann \"A\"", seat: Seat(row: 4, letter: 'B'))
    fix b = a.clone()
    print(a)
    print("{b.seat} {b.to_str().len()}")
    print(a == b)
    print(a != Booking(name: "Ann", seat: Seat(row: 4, letter: 'B')))
    var taken: {Seat: str} = {}
    taken[Seat(row: 4, letter: 'B')] = "Ann"
    print(taken.contains(b.seat))
    print(taken)
}
```

prints

```text records/by_itself.out
Booking(name: "Ann \"A\"", seat: Seat(row: 4, letter: 'B'), price: 20)
Seat(row: 4, letter: 'B') 70
true
true
true
{Seat(row: 4, letter: 'B'): "Ann"}
```

- **Text.** `print(x)`, `"{x}"` and `x.to_str()` show the type and its fields. Text and characters inside are quoted. A
  function shows as `<fn>`.
- **Equality.** `==` and `!=` compare field by field. A record with an `f64` that is `nan` isn't equal to itself. If a
  field holds a function or a value of an interface type, the record has no `==` (E0406).
- **Copying.** `x.clone()` copies everything inside. A record that holds a function or an interface value has no `clone`
  (E0403), and neither has a type with a `drop`, or one that holds such a type, unless it writes its own.
- **Being a key.** A type can be a key of a map or an element of a set when all of its parts can. Floating-point
  numbers, ranges, maps, sets, functions and values of an interface type can't (E0907).

A type can replace `to_str`, `eq`, `hash` and `clone` with its own; [Interfaces and
generics](interfaces.md#the-built-in-interfaces) shows how. Order doesn't come by itself:

```zex records/no_order.zex
type Version {
    major: int
    minor: int
}

fc main() {
    print(Version(major: 1, minor: 2) < Version(major: 1, minor: 3))
}
```

is refused:

```text records/no_order.err
error[E0406]: invalid operands
 --> no_order.zex:7:11
  |
7 |     print(Version(major: 1, minor: 2) < Version(major: 1, minor: 3))
  |           ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ values of type Version cannot be ordered with `<`
  = help: implement the `Ord` interface
error: could not compile: 1 error
```

## Types inside types

A field can have any type, also the type that is being declared. The compiler puts the inner value elsewhere in memory
by itself; there is nothing to write for it.

```zex records/tree.zex
type Folder {
    name: str
    size: int = 0
    inside: [Folder] = []

    fc total(self): int {
        var sum = self.size
        loop folder in self.inside {
            sum += folder.total()
        }
        sum
    }
}

type Link {
    word: str
    next: Link? = none
}

fc main() {
    fix home = Folder(
        name: "home",
        inside: [
            Folder(name: "docs", size: 20),
            Folder(name: "music", size: 300, inside: [Folder(name: "jazz", size: 80)]),
        ],
    )
    print(home.total())
    fix chain = Link(word: "one", next: Link(word: "two"))
    print(chain)
    print(chain == chain.clone())
}
```

prints

```text records/tree.out
400
Link(word: "one", next: Link(word: "two", next: none))
true
```

The value has to end somewhere, so the type goes into a list, a map or an optional field, or, in a sum type, there is a
variant without it. `type Link { next: Link }` is accepted, but no value of it can be made. Two types can contain each
other in the same way.

Freeing, cloning, comparing and printing such a value goes one call deeper for every level. A chain of 200,000 links
could be built when we tried, but freeing it ended the program with `panic: stack overflow`. Use a list for long
sequences.

## Sum types

A value of a sum type is one of several variants. Each variant begins with `|` and can have fields:

```zex records/payment.zex
type Payment {
    | Cash
    | Card(last_four: str, fee: int = 30)
    | Transfer(bank: str, days: int)
}

fc main() {
    fix all = [
        Payment.Cash,
        Payment.Card(last_four: "4242"),
        Payment.Transfer(days: 2, bank: "North"),
    ]
    loop payment in all {
        print(payment)
    }
    print(all[0] == Payment.Cash)
    print(all[1] == Payment.Card(last_four: "4242", fee: 0))
}
```

prints

```text records/payment.out
Payment.Cash
Payment.Card(last_four: "4242", fee: 30)
Payment.Transfer(bank: "North", days: 2)
true
false
```

A variant with fields is made like a record, with the names of the fields and with defaults. One without fields has no
parentheses. In an expression the type always stands in front, `Payment.Cash`, while patterns use the bare name.

The value has the type `Payment`. `Payment.Card` isn't a type, and the fields of a variant can't be read with a dot, as
the value might be another variant:

```zex records/variant_wrong.zex
type Payment {
    | Cash
    | Card(last_four: str)
}

fc main() {
    print(Payment.Cash())
    print(Payment.Card)
    print(Payment(last_four: "4242"))
    fix paid: Payment = Cash
    print(Payment.Card(last_four: "4242").last_four)
}
```

is refused:

```text records/variant_wrong.err
error[E0419]: invalid constructor
 --> variant_wrong.zex:7:11
  |
7 |     print(Payment.Cash())
  |           ^^^^^^^^^^^^^^ variant `Payment.Cash` has no fields
  = help: write `Payment.Cash` without parentheses
error[E0419]: invalid constructor
 --> variant_wrong.zex:8:11
  |
8 |     print(Payment.Card)
  |           ^^^^^^^^^^^^ variant `Payment.Card` has fields
  = help: construct it with `Payment.Card(...)`
error[E0419]: invalid constructor
 --> variant_wrong.zex:9:11
  |
9 |     print(Payment(last_four: "4242"))
  |           ^^^^^^^^^^^^^^^^^^^^^^^^^^ `Payment` is a choice type and cannot be called
  = help: construct one of its variants, such as `Payment.Cash`
warning[W0002]: unused variable
  --> variant_wrong.zex:10:9
   |
10 |     fix paid: Payment = Cash
   |         ^^^^ unused variable `paid`
error[E0301]: unknown name
  --> variant_wrong.zex:10:25
   |
10 |     fix paid: Payment = Cash
   |                         ^^^^ unknown name `Cash`
error[E0402]: no such field
  --> variant_wrong.zex:11:43
   |
11 |     print(Payment.Card(last_four: "4242").last_four)
   |                                           ^^^^^^^^^ Payment has no field `last_four`
error: could not compile: 5 errors
```

A type can't have both fields and variants (E0205). For something that all variants share, make a record with a field of
the sum type.

What [every type can do](#what-every-type-can-do) goes for sum types too. Two values are equal when they are the same
variant with equal fields. When no variant has fields, the type is copied and needs no `Copy`. Otherwise it moves,
unless it is declared `: Copy`.

### Variants as numbers

If no variant has fields, each one has a number:

```zex records/numbers.zex
type Status {
    | Ok = 200
    | Created
    | NotFound = 404
    | Gone = 410
}

type Level {
    | Low
    | Middle
    | High
}

fc main() {
    print(Status.Created.to_int())
    print(Level.High.to_int())
    print(Status.from_int(404))
    print(Status.from_int(500))
    fix level = Level.from_int(7) else Level.Low
    print(level)
}
```

prints

```text records/numbers.out
201
2
Status.NotFound
none
Level.Low
```

The first variant is 0 and each following one is one more than the one before. `= number` sets it; that has to be an
integer literal, such as `404`, `0x20` or `-1`, not a constant. `x.to_int()` gives the number, and `Type.from_int(n)`
gives an optional value, `none` when no variant has that number. A type with fields in any variant has neither.

Put each numbered variant on its own line. On one line, `| Low = 2 | High = 3` is read as `2 | High`, which is an
operation on bits.

Two variants can't have the same number, also when one of them was counted:

```zex records/numbers_twice.zex
type Priority {
    | Low = 2
    | Normal = 1
    | High
}

fc main() {
    print(Priority.High)
}
```

is refused:

```text records/numbers_twice.err
error[E0430]: invalid variant number
 --> numbers_twice.zex:4:7
  |
4 |     | High
  |       ^^^^ variant number 2 is used twice: by `Low` and by `High`
  = help: a variant without a number has the one after the variant before it
error: could not compile: 1 error
```

### Changing from one variant to another

Methods work as in a record. `self = ...` switches to another variant, `match mut self` changes the fields in place, and
`match own self` moves them out:

```zex records/state.zex
type Job {
    | Waiting
    | Running(done: int, log: [str])
    | Finished(log: [str])

    fc step(mut self) {
        match mut self {
            Waiting -> {
                self = Job.Running(done: 0, log: [])
            }
            Running(done, log) -> {
                done += 50
                log.push("{done}%")
            }
            Finished(_) -> {}
        }
    }

    fc finish(own self): Job {
        match own self {
            Running(_, log) -> Job.Finished(log: own log)
            Waiting -> Job.Finished(log: [])
            Finished(log) -> Job.Finished(log: own log)
        }
    }
}

fc main() {
    var job = Job.Waiting
    job.step()
    job.step()
    job.step()
    print(job)
    print(job.finish())
}
```

prints

```text records/state.out
Job.Running(done: 100, log: ["50%", "100%"])
Job.Finished(log: ["50%", "100%"])
```

An assignment isn't an expression, so an arm that only assigns needs braces.

## Matching variants

`match` finds out which variant a value is and gives names to its fields. The general rules, with guards, ranges and
blocks, are in [Control flow](control-flow.md). For variants, these are the forms:

| Pattern | Matches |
|---|---|
| `Dot` | the variant `Dot`, which has no fields |
| `Rect(w, h, n)` | `Rect`; the names go to the fields in the order of the declaration |
| `Rect(width: w, height: h, name: n)` | the same by name, in any order |
| `Rect(w, ..)`, `Rect(name: n, ..)` | `Rect`, leaving out the other fields; `..` comes last |
| `Rect(..)` | `Rect`, whatever is in it |
| `Rect(3, _, "door")` | `Rect` when each field matches its own pattern |
| `Shape.Circle(r)` | the same as `Circle(r)`; only for variants with fields |

```zex records/matching.zex
type Shape {
    | Dot
    | Circle(radius: int)
    | Rect(width: int, height: int, name: str)
}

fc describe(shape: Shape): str {
    match shape {
        Dot -> "a dot"
        Circle(0) -> "a circle without a size"
        Circle(1..=9) -> "a small circle"
        Circle(r) -> "a circle of {r}"
        Rect(name: "door", ..) -> "the door"
        Rect(w, h, _) if w == h -> "a square of {w}"
        Rect(height: h, width: w, name: n) -> "{n}: {w} by {h}"
    }
}

fc main() {
    fix shapes = [
        Shape.Dot,
        Shape.Circle(radius: 0),
        Shape.Circle(radius: 5),
        Shape.Circle(radius: 50),
        Shape.Rect(width: 1, height: 2, name: "door"),
        Shape.Rect(width: 3, height: 3, name: "tile"),
        Shape.Rect(width: 4, height: 3, name: "desk"),
    ]
    loop shape in shapes {
        print(describe(shape))
    }
}
```

prints

```text records/matching.out
a dot
a circle without a size
a small circle
a circle of 50
the door
a square of 3
desk: 4 by 3
```

The first arm that matches is taken. Every field is a pattern in its turn: a literal, a range, a name, `_`, `none`, a
tuple, a record or another variant.

```zex records/nested.zex
type Unit {
    | Metre
    | Foot
}

type Reading {
    | Length(value: int, unit: Unit)
    | Note(text: str?)
    | Pair(both: (int, int))
}

fc show(reading: Reading): str {
    match reading {
        Length(v, Metre) -> "{v} m"
        Length(v, Foot) -> "{v} ft"
        Note(none) -> "no text"
        Note(text) -> "note: {text}"
        Pair((0, n)) | Pair((n, 0)) -> "only {n}"
        Reading.Pair((a, b)) -> "{a} and {b}"
    }
}

fc main() {
    print(show(Reading.Length(value: 3, unit: Unit.Foot)))
    print(show(Reading.Note(text: none)))
    print(show(Reading.Note(text: "dry")))
    print(show(Reading.Pair(both: (0, 8))))
    print(show(Reading.Pair(both: (1, 8))))
}
```

prints

```text records/nested.out
3 ft
no text
note: dry
only 8
1 and 8
```

`|` joins whole patterns, not parts of one, and each side has to give the same names (E0605).

A pattern lists all fields, or says `..`. Positions and names can't be mixed:

```zex records/fields_wrong.zex
type Event {
    | Quit
    | Key(code: int, shift: bool)
}

fc main() {
    fix event = Event.Key(code: 65, shift: true)
    print(match event {
        Quit -> 0
        Key(code) -> code
    })
    print(match event {
        Quit() -> 0
        Key(65, shift: true) -> 1
        Key -> 2
    })
}
```

is refused:

```text records/fields_wrong.err
error[E0607]: wrong fields in a pattern
  --> fields_wrong.zex:10:9
   |
10 |         Key(code) -> code
   |         ^^^^^^^^^ the pattern does not list field(s) `shift` of `Key`
   = help: list every field, or end the pattern with `..`
error[E0607]: wrong fields in a pattern
  --> fields_wrong.zex:13:9
   |
13 |         Quit() -> 0
   |         ^^^^^^ variant `Quit` has no fields
   = help: write `Quit` without parentheses
error[E0607]: wrong fields in a pattern
  --> fields_wrong.zex:14:9
   |
14 |         Key(65, shift: true) -> 1
   |         ^^^^^^^^^^^^^^^^^^^^ sub-patterns must be all positional or all named
   = help: write every sub-pattern as `field: pattern`, or none of them
error[E0607]: wrong fields in a pattern
  --> fields_wrong.zex:15:9
   |
15 |         Key -> 2
   |         ^^^ variant `Key` has fields
   = help: write `Key(..)` to match it
error: could not compile: 4 errors
```

### Every variant must be handled

A `match` that leaves something out doesn't compile. An arm with a guard doesn't count, because the guard may be false.
The message names the first case that is missing:

```zex records/missing_case.zex
type Light {
    | Red
    | Yellow(seconds: int)
    | Green
}

fc wait(light: Light): int {
    match light {
        Red -> 60
        Yellow(s) if s > 0 -> s
    }
}

fc main() {
    print(wait(Light.Green))
}
```

is refused:

```text records/missing_case.err
error[E0601]: non-exhaustive match
 --> missing_case.zex:8:5
  |
8 |     match light {
  |     ^^^^^^^^^^^ this `match` does not cover every case: `Yellow(..)` is not handled
  = help: add an arm for `Yellow(..)`, or a `_` arm
error: could not compile: 1 error
```

Here `Green` is missing as well, and would be reported next. A last arm `_ -> ...` handles everything else. Without it,
the compiler points out every such `match` when the type gets a new variant.

A bare name that isn't a variant is a new name for the whole value and matches everything. A misspelled variant
therefore isn't an error, but you get two warnings:

```zex records/misspelled.zex
type Fruit {
    | Apple
    | Pear
}

fc price(fruit: Fruit): int {
    match fruit {
        Aple -> 3
        Pear -> 4
    }
}

fc main() {
    print(price(Fruit.Pear))
}
```

is accepted, and `zex check` says:

```text records/misspelled.warn
warning[W0002]: unused variable
 --> misspelled.zex:8:9
  |
8 |         Aple -> 3
  |         ^^^^ unused variable `Aple`
warning[W0003]: unreachable match arm
 --> misspelled.zex:9:9
  |
9 |         Pear -> 4
  |         ^^^^ this pattern can never match: earlier arms cover it
```

### A type with one variant

`fix` needs a pattern that always matches (E0604), so it takes a variant only if the type has no other:

```zex records/one_variant.zex
type Id {
    | User(number: int)
}

fc main() {
    fix User(number) = Id.User(number: 12)
    print(number)
}
```

prints

```text records/one_variant.out
12
```

## What the compiler refuses

| Code | When |
|---|---|
| [E0205](../ERRORS.md#e0205-fields-and-variants-mixed-in-one-type) | A type with both fields and variants |
| [E0402](../ERRORS.md#e0402-no-such-field) | A field that the type doesn't have, or a method used without calling it |
| [E0403](../ERRORS.md#e0403-no-such-method) | A method that the type doesn't have |
| [E0419](../ERRORS.md#e0419-invalid-constructor) | A variant made without its fields, or with parentheses it doesn't need; a call of a sum type or an alias |
| [E0424](../ERRORS.md#e0424-invalid-self-or-self) | `self` outside a method or not as the first parameter; `Self` outside a type |
| [E0429](../ERRORS.md#e0429-duplicate-member) | Two members of a type with the same name |
| [E0430](../ERRORS.md#e0430-invalid-variant-number) | A variant number that is used twice, isn't an integer literal, doesn't fit `int`, or stands in a type whose variants have fields |
| [E0607](../ERRORS.md#e0607-wrong-fields-in-a-pattern) | A pattern that leaves out fields without `..`, or mixes positions and names |

Fields that are missing, given twice or unknown in a call are E0404 ([Functions](functions.md)). Private fields and
methods are E0306 ([Modules and packages](modules.md)), changes through something that can't be changed are in
[Bindings](bindings.md), and a `match` that doesn't cover everything is in [Control flow](control-flow.md).
