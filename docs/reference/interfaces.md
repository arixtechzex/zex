# Interfaces and generics

An interface is a list of methods that a type can promise to have. Generic functions and types work with many types, and
use interfaces to say what they need from them. The built-in interfaces, and those behind the operators, are here too.

## Declaring and implementing

```text
[ "pub" ] "interface" Name [ "<" type parameters ">" ] [ ":" interfaces ] "{"
    { "fc" name "(" parameters ")" [ ":" type ] [ block ] }
"}"
```

A type names its interfaces after a `:`, and has their methods among its own:

```zex interfaces/shapes.zex
interface Shape {
    fc area(self): f64
    fc name(self): str
}

type Square: Shape {
    side: f64

    fc area(self): f64 { self.side * self.side }
    fc name(self): str { "square" }
}

type Rect: Shape {
    width: f64
    height: f64

    fc area(self): f64 { self.width * self.height }
    fc name(self): str { "rectangle" }
}

fc total(shapes: [Shape]): f64 {
    var sum = 0.0
    loop shape in shapes {
        print("{shape.name()}: {shape.area()}")
        sum += shape.area()
    }
    sum
}

fc main() {
    print(total([Square(side: 2.0), Rect(width: 1.5, height: 4.0)]))
}
```

prints

```text interfaces/shapes.out
square: 4
rectangle: 6
10
```

A type implements only what it names. Having a method `area` with the right signature isn't enough. The list is written
where the type is declared, so you can't add an interface to a type from somewhere else, to a built-in type or to an
alias.

A method must have the parameters and the result of its declaration, with the same `self`, `mut self` or `own self`, and
the same `mut` and `own`. A missing method and a different one are both E0414:

```zex interfaces/missing.zex
interface Shape {
    fc area(self): f64
    fc name(self): str
}

type Circle: Shape {
    radius: f64

    fc area(self): int { 3 }
}

fc main() {
    print(Circle(radius: 1.0).area())
}
```

is refused:

```text interfaces/missing.err
error[E0414]: interface method missing or mismatched
 --> missing.zex:6:6
  |
6 | type Circle: Shape {
  |      ^^^^^^ `Circle` is missing method `name` required by interface `Shape`
error[E0414]: interface method missing or mismatched
 --> missing.zex:9:8
  |
9 |     fc area(self): int { 3 }
  |        ^^^^ method `area` does not match its declaration in interface `Shape`
error: could not compile: 2 errors
```

The names of the parameters may differ, and so may their default values. A call on the type itself uses the names and
defaults of the type; a call through the interface uses those of the interface.

An interface contains only functions, no fields. They are written without `pub`. A method that implements one can be
called from other modules even if the type doesn't mark it `pub`.

One type can implement several interfaces: `type Dog: Named, Aged`. If two of them have a method of the same name, it
must have the same signature in both, and one method serves for both.

### Methods with a body

A method with a body in the interface is a default. A type that doesn't write the method gets that one:

```zex interfaces/default_body.zex
interface Greeter {
    fc name(self): str

    fc hello(self): str {
        "Hello, {self.name()}!"
    }

    fc twice(self): str {
        "{self.hello()} {self.hello()}"
    }
}

type Guest: Greeter {
    fc name(self): str { "Ann" }
}

type Pirate: Greeter {
    fc name(self): str { "Bob" }
    fc hello(self): str { "Ahoy!" }
}

fc main() {
    print(Guest().twice())
    print(Pirate().twice())
}
```

prints

```text interfaces/default_body.out
Hello, Ann! Hello, Ann!
Ahoy! Ahoy!
```

On `self`, a default body can call the methods of the interface and of the interfaces it extends, and nothing else: it
knows nothing about the fields or the other methods of the type. To write `"{self}"` in one, extend `Display`. When two
interfaces of a type both have a body for the same method, the type must write its own (E0414).

### Extending other interfaces

Interfaces after the `:` of an interface are its parents. A type that implements the interface has to have the methods
of the parents too, and thereby implements them:

```zex interfaces/parents.zex
interface Named {
    fc name(self): str
}

interface Aged {
    fc age(self): int
}

interface Pet: Named, Aged {
    fc sound(self): str

    fc describe(self): str {
        "{self.name()}, {self.age()}, says {self.sound()}"
    }
}

type Dog: Pet {
    fc name(self): str { "Rex" }
    fc age(self): int { 4 }
    fc sound(self): str { "woof" }
}

fc greet(someone: Named) {
    print("Hi {someone.name()}")
}

fc main() {
    fix dog = Dog()
    greet(dog)
    fix pet: Pet = dog
    print(pet.describe())
    print(pet.age())
}
```

prints

```text interfaces/parents.out
Hi Rex
Rex, 4, says woof
4
```

An interface can't extend itself, directly or through others (E0417).

## Values of an interface type

The name of an interface can be used as a type. A value of it can be of any type that implements the interface, and a
call runs the method of that type:

```zex interfaces/values.zex
interface Job {
    fc run(mut self): int
}

type Count: Job {
    n: int = 0

    fc run(mut self): int {
        self.n += 1
        self.n
    }
}

type Double: Job {
    n: int

    fc run(mut self): int {
        self.n *= 2
        self.n
    }
}

fc add(mut jobs: [Job], own job: Job) {
    jobs.push(own job)
}

fc main() {
    var jobs: [Job] = [Count()]
    fix double = Double(n: 5)
    add(mut jobs, own double)
    loop _ in 0..2 {
        loop job in mut jobs {
            print(job.run())
        }
    }
    var first: Job = Count()
    first = Double(n: 50)
    print(first.run())
}
```

prints

```text interfaces/values.out
1
10
2
20
100
```

A value of a concrete type becomes one of the interface type when it is assigned, passed or returned, also inside a list
or tuple that is written out there. `fix` and a plain parameter borrow it; otherwise it's moved, with `own` for a
variable. An interface value always moves, even when the type in it is `Copy`.

Only the methods of the interface can be used, and only that one step is converted:

```zex interfaces/not_that_much.zex
interface Shape {
    fc area(self): f64
}

type Square: Shape {
    side: f64

    fc area(self): f64 { self.side * self.side }
}

fc count(shapes: [Shape]): int { shapes.len() }
fc main() {
    fix squares = [Square(side: 1.0)]
    print(count(squares))
    fix shape: Shape = Square(side: 2.0)
    print(shape)
    print(shape.side)
}
```

is refused:

```text interfaces/not_that_much.err
error[E0401]: mismatched types
  --> not_that_much.zex:14:17
   |
14 |     print(count(squares))
   |                 ^^^^^^^ expected [Shape], found [Square]
error[E0417]: interface requirement not met
  --> not_that_much.zex:16:11
   |
16 |     print(shape)
   |           ^^^^^ Shape does not implement `Display`
error[E0402]: no such field
  --> not_that_much.zex:17:17
   |
17 |     print(shape.side)
   |                 ^^^^ Shape has no field `side`
error: could not compile: 3 errors
```

- A list of squares isn't a list of shapes. Declare it as one: `fix squares: [Shape] = [Square(side: 1.0)]`.
- There is no `==` and no `clone` for interface values. They can be printed if the interface extends `Display`.
- A value of an interface isn't a value of its parent. With `pet: Pet`, `greet(pet)` from above is E0401. A generic
  function, `fc greet<T: Named>(someone: T)`, takes both.
- A variable of type `Count` can't be passed as `mut job: Job`, since something of another type could be put there. A
  generic function helps here too, or a variable that was declared with the interface type.

### Which interfaces can be types

An interface can't be the type of a value if one of its methods mentions `Self` other than as `self`, or has type
parameters. With two values in hand, nobody would know that both have the same type. Such an interface is only good for
bounds:

```zex interfaces/only_bound.zex
interface Twin {
    fc copy_of(self): Self
}

fc keep(twins: [Twin]): int { twins.len() }
fc main() {
    print(5)
}
```

is refused:

```text interfaces/only_bound.err
error[E0415]: interface usable only as a bound
 --> only_bound.zex:5:17
  |
5 | fc keep(twins: [Twin]): int { twins.len() }
  |                 ^^^^ interface `Twin` can only be used as a generic bound
  = help: write a generic parameter: `<T: Twin>`
error: could not compile: 1 error
```

That goes for `Eq`, `Ord`, `Hash` and `Clone`, and for interfaces that extend them. An interface with a function without
`self` can't be the type of a value either. Zex 0.2.0 refuses that with a message that has no code
(``error: `symbol` without `self` in a vtable``).

### Back to the type: `as`

`value as Type` asks whether an interface value is of that type. The result is optional:

```zex interfaces/back.zex
interface Message {
    fc text(self): str
}

type Note: Message {
    body: str

    fc text(self): str { self.body }
}

type Alarm: Message {
    level: int

    fc text(self): str { "alarm" }
}

fc main() {
    fix inbox: [Message] = [Note(body: "Lunch?"), Alarm(level: 3)]
    loop message in inbox {
        fix alarm = message as Alarm else {
            print(message.text())
            continue
        }
        print("level {alarm.level}")
    }
    print(inbox[0] as Alarm == none)
}
```

prints

```text interfaces/back.out
Lunch?
level 3
true
```

The type must be a concrete one that implements the interface, otherwise it's E0423, as is `as` on anything that isn't
an interface value. Numbers are converted with methods, not with `as`. `as` gives a copy, so the type needs `clone`: a
type with a `drop` can't be taken out of an interface value this way unless it writes a `clone` as well (E0417). `as` is
mostly used on errors; see [Optional values and errors](errors.md).

## Generic functions

Type parameters stand in `<...>` after the name. A bound after the `:` says which interfaces the type must implement,
several of them joined with `+`:

```zex interfaces/largest.zex
fc largest<T: Ord + Clone>(items: [T]): T? {
    var best = items.first() else return none
    loop item in items {
        if item > best { best = item.clone() }
    }
    best
}

fc main() {
    print(largest([3, 9, 4]))
    print(largest(["pear", "fig"]))
    fix nothing: [f64] = []
    print(largest(nothing))
}
```

prints

```text interfaces/largest.out
9
pear
none
```

The body is checked once, for all types, with only what the bounds promise. A parameter without a bound can be borrowed,
moved, passed on and put into a list, but not compared, printed or copied:

```zex interfaces/body.zex
fc report<T>(a: T, b: T) {
    if a == b { print("same: {a}") }
}

fc main() {
    report(1, 1)
}
```

is refused:

```text interfaces/body.err
error[E0406]: invalid operands
 --> body.zex:2:8
  |
2 |     if a == b { print("same: {a}") }
  |        ^^^^^^ values of type T cannot be compared with `==`
error[E0417]: interface requirement not met
 --> body.zex:2:31
  |
2 |     if a == b { print("same: {a}") }
  |                               ^ T does not implement `Display`, so it cannot be interpolated
error: could not compile: 2 errors
```

Methods that hand out a copy of an element, such as `first`, `get` or `slice` of a list, need `Clone`. A bound includes
the parents of the interface, so `T: Ord` allows `==` as well as `<`.

A bound isn't a type: `fc show(x: Shape)` takes any shape and decides at run time what to call, while
`fc show<T: Shape>(x: T)` is about one type that the compiler knows. In `fc same<T: Shape>(a: T, b: T)`, `a` and `b`
have the same type. A value of an interface type fulfils a bound with that interface.

### Which type is meant

The type arguments are worked out from the arguments of the call or from the type that the result must have. You can
also write them after the name, and then all of them:

```zex interfaces/infer.zex
fc empty<T>(): [T] {
    []
}

fc pair<A, B>(own first: A, own second: B): (A, B) {
    (own first, own second)
}

fc main() {
    fix names: [str] = empty()
    print(names)
    print(empty<int>())
    print(pair("Ann", 31))
    print(pair<str, f64>("Bob", 1))
    fix show = fc(n: int): str { "{pair(n, n)}" }
    print(show(4))
}
```

prints

```text interfaces/infer.out
[]
[]
("Ann", 31)
("Bob", 1)
(4, 4)
```

If neither says what a parameter is, the call is E0405. The first argument decides, and the others have to fit:

```zex interfaces/infer_wrong.zex
fc empty<T>(): [T] {
    []
}

fc same<T: Eq>(a: T, b: T): bool { a == b }
fc main() {
    print(empty().len())
    print(same<int, int>(1, 2))
    print(same(1, "1"))
    print(same(fc() {}, fc() {}))
}
```

is refused:

```text interfaces/infer_wrong.err
error[E0405]: cannot infer type
 --> infer_wrong.zex:7:11
  |
7 |     print(empty().len())
  |           ^^^^^^^ cannot infer the type `T` in this call to `empty`
  = help: give the result a type, such as `fix x: [int] = ...`
error[E0418]: wrong number of type arguments
 --> infer_wrong.zex:8:11
  |
8 |     print(same<int, int>(1, 2))
  |           ^^^^^^^^^^^^^^ `same` takes 1 type argument(s), found 2
error[E0401]: mismatched types
 --> infer_wrong.zex:9:19
  |
9 |     print(same(1, "1"))
  |                   ^^^ expected int, found str
  = help: convert with `"1".to_int()`
error[E0417]: interface requirement not met
  --> infer_wrong.zex:10:11
   |
10 |     print(same(fc() {}, fc() {}))
   |           ^^^^^^^^^^^^^^^^^^^^^^ `fc()` does not implement `Eq`
error: could not compile: 4 errors
```

A type that appears only in a bound isn't worked out from there: in `fc all<T, S: Source<T>>(source: S)`, a call has to
get `T` from the result or have both written out. There is no `_` for "work this one out", and there are no default type
arguments.

A generic function can't be stored or passed without being called, and `print_it<int>` isn't an expression by itself.
Wrap it: `fc(n: int) { print_it(n) }`.

## Generic types

Records, sum types and interfaces can have type parameters, and so can methods:

```zex interfaces/stack.zex
type Stack<T> {
    items: [T] = []

    fc push(mut self, own item: T) {
        self.items.push(own item)
    }

    fc pop(mut self): T? {
        self.items.pop()
    }

    fc convert<U>(self, change: fc(T): U): Stack<U> {
        var out = Stack<U>()
        loop item in self.items {
            out.push(change(item))
        }
        out
    }
}

type Found<T> {
    | Exactly(value: T)
    | Nothing
}

fc main() {
    var stack = Stack<int>()
    stack.push(4)
    stack.push(7)
    print(stack.convert(fc(n) { "no. {n}" }))
    print(stack.pop())
    print(Stack(items: ["a"]))
    print(Found.Exactly(value: 2.5))
    fix none_yet: Found<str> = Found.Nothing
    print(none_yet)
}
```

prints

```text interfaces/stack.out
Stack(items: ["no. 4", "no. 7"])
7
Stack(items: ["a"])
Found.Exactly(value: 2.5)
Found.Nothing
```

`Stack<int>` and `Stack<str>` are different types. The type arguments are worked out from the fields where that is
possible, so `Stack(items: ["a"])` needs none, while `Stack()` alone is E0405.

Bounds can be put on the parameters of a type, `type Sorted<T: Ord>`, and then hold in all of its methods; every use of
`Sorted<T>` in a generic function needs the bound too. There is no bound for a single method of the type. The things
that [every type can do](records.md#what-every-type-can-do) depend on the arguments: `Stack<int>` has `==`, a `Stack` of
functions doesn't.

An alias can have parameters as well, `type Pair<T> = (T, T)`; see [Types](types.md).

### Functions of the type

An interface can also ask for functions without `self`. In a generic function they are called on the type parameter:

```zex interfaces/through_type.zex
interface Unit {
    fc symbol(): str
    fc of(amount: int): Self
}

type Metre: Unit {
    amount: int

    fc symbol(): str { "m" }
    fc of(amount: int): Metre { Metre(amount: amount) }
}

type Gram: Unit {
    amount: int

    fc symbol(): str { "g" }
    fc of(amount: int): Gram { Gram(amount: amount) }
}

fc series<U: Unit>(up_to: int): [U] {
    print("in {U.symbol()}")
    var all: [U] = []
    loop n in 1..=up_to {
        all.push(U.of(n))
    }
    all
}

fc main() {
    print(series<Metre>(2))
    fix grams: [Gram] = series(1)
    print(grams)
}
```

prints

```text interfaces/through_type.out
in m
[Metre(amount: 1), Metre(amount: 2)]
in g
[Gram(amount: 1)]
```

`Self` in an interface is the type that implements it.

### Interfaces with type parameters

```zex interfaces/generic_interface.zex
interface Source<T> {
    fc next(mut self): T?

    fc skip(mut self, n: int): T? {
        loop _ in 0..n {
            self.next()
        }
        self.next()
    }
}

type Countdown: Source<int> {
    from: int

    fc next(mut self): int? {
        if self.from == 0 { return none }
        self.from -= 1
        self.from + 1
    }
}

fc sum<S: Source<int>>(mut source: S): int {
    var total = 0
    loop {
        fix n = source.next() else break
        total += n
    }
    total
}

fc main() {
    var source = Countdown(from: 5)
    print(source.skip(1))
    print(sum(mut source))
}
```

prints

```text interfaces/generic_interface.out
4
6
```

A type can implement an interface only once, so not both `Source<int>` and `Source<str>` (E0417).

## Values as parameters

A parameter can also be a value that is known at compile time, `const N: int`. It's mostly used for the length of [fixed
arrays](types.md):

```zex interfaces/sizes.zex
type Grid<const W: int, const H: int> {
    cells: [[int; W]; H]

    fc turned(self): Grid<H, W> {
        var cells: [[int; H]; W] = [[0; H]; W]
        loop y in 0..H {
            loop x in 0..W {
                cells[x][y] = self.cells[y][x]
            }
        }
        Grid(cells: cells)
    }
}

fc average<const N: int>(values: [f64; N]): f64 {
    var sum = 0.0
    loop v in values { sum += v }
    sum / N.to_f64()
}

fc with_zero<const N: int>(values: [int; N]): [int; N + 1] {
    var out = [0; N + 1]
    loop i in 0..N { out[i] = values[i] }
    out
}

fc main() {
    fix grid = Grid<3, 2>(cells: [[1, 2, 3], [4, 5, 6]])
    print(grid.turned())
    print(average([1.0, 2.0, 6.0]))
    print(with_zero([7, 8]))
}
```

prints

```text interfaces/sizes.out
Grid(cells: [[1, 4], [2, 5], [3, 6]])
3
[7, 8, 0]
```

In the body `N` is a constant. Its type can be any integer type, `bool`, `char`, or a fixed array of those. Not `str`
and not `f64`. `Grid<3, 2>` and `Grid<2, 3>` are different types.

The argument is a literal, the name of a `const` at the top level of a file, another value parameter, or `+`, `-` and
`*` on these, without parentheses, as in `Buffer<SIZE * 2>`. A `const` inside a function doesn't work here. An array has to be given by the name of a `const`. As with types, the arguments
are worked out where possible. For a parameter `values: [int; N + 1]` the compiler doesn't calculate backwards, so `N`
has to be written.

```zex interfaces/sizes_wrong.zex
type Buffer<const N: u8> {
    data: [u8; N]
}

fc first(buffer: Buffer<4>): u8 { buffer.data[0] }
fc main() {
    fix size = 4
    print(first(Buffer<3>(data: [0; 3])))
    print(Buffer<300>(data: [0; 300]))
    print(Buffer<size>(data: [0; 4]))
    print(Buffer<8 / 2>(data: [0; 4]))
}
```

is refused:

```text interfaces/sizes_wrong.err
warning[W0002]: unused variable
 --> sizes_wrong.zex:7:9
  |
7 |     fix size = 4
  |         ^^^^ unused variable `size`
error[E0401]: mismatched types
 --> sizes_wrong.zex:8:17
  |
8 |     print(first(Buffer<3>(data: [0; 3])))
  |                 ^^^^^^^^^^^^^^^^^^^^^^^ expected Buffer<4>, found Buffer<3>
error[E0433]: invalid value parameter
 --> sizes_wrong.zex:9:11
  |
9 |     print(Buffer<300>(data: [0; 300]))
  |           ^^^^^^^^^^^^^^^^^^^^^^^^^^^ the value 300 does not fit `N`: u8
error[E0433]: invalid value parameter
 --> sizes_wrong.zex:9:11
  |
9 |     print(Buffer<300>(data: [0; 300]))
  |           ^^^^^^^^^^^^^^^^^^^^^^^^^^^ `N` would be 300, which is no u8
error[E0302]: unknown type
  --> sizes_wrong.zex:10:18
   |
10 |     print(Buffer<size>(data: [0; 4]))
   |                  ^^^^ unknown type `size`
error[E0433]: invalid value parameter
  --> sizes_wrong.zex:11:18
   |
11 |     print(Buffer<8 / 2>(data: [0; 4]))
   |                  ^^^^^ `8 / 2` is not a constant value argument
   = help: a value argument is a literal, a `const` name, a value parameter, or `+ - *` on them
error: could not compile: 5 errors
```

Zex 0.2.0 has no `const` parameters among the ordinary ones, `fc f(const n: int)` (E0904).

## The built-in interfaces

These need no import, and their names can't be used for other types (E0303):

| Interface | Method | Who has it |
|---|---|---|
| `Display` | `to_str(self): str` | every record and sum type; built-in types except `bytes` and functions |
| `Eq` | `eq(self, other: Self): bool` | everything whose parts have it; not functions or interface values |
| `Ord`, extends `Eq` | `compare(self, other: Self): int` | numbers, `char`, `str`, `Duration`, `Size`; your types when they declare it |
| `Hash`, extends `Eq` | `hash(self, mut h: Hasher)` | everything whose parts have it; not `f32`, `f64`, `Range`, maps and sets |
| `Clone` | `clone(self): Self` | everything whose parts have it; not functions and interface values; types with `Drop` only when they write it |
| `Copy` | none | see [Records](records.md#reading-and-changing-fields) |
| `Error` | `message(self): str` | types that declare it; see [Optional values and errors](errors.md) |
| `Drop` | `drop(mut self)` | types that declare it; see [Ownership](ownership.md) |
| `Iterable<T>`, `IterableMut<T>`, `Drain<T>` | `each`, `each_mut`, `drain` | types that declare them; see [Lending](lending.md) |
| `Send` | none | what may go to another task; see [Tasks](tasks.md) |

`bool`, `bytes`, lists, tuples and optional values have no order.

### Your own text, equality and copy

`to_str`, `eq` and `clone` replace what a type has by itself as soon as they are written, whether or not the type names
the interface. They are used everywhere, also when the value is inside another one. With another signature they are
E0414.

```zex interfaces/own_text.zex
type Money {
    cents: int

    fc to_str(self): str {
        "{self.cents / 100}.{self.cents % 100:02} €"
    }
}

type Item {
    name: str
    price: Money
}

fc main() {
    fix price = Money(cents: 1205)
    print(price)
    print("{price:>10}")
    print(Item(name: "Lamp", price: own price))
}
```

prints

```text interfaces/own_text.out
12.05 €
   12.05 €
Item(name: "Lamp", price: 12.05 €)
```

### Order

`Ord` has to be named and `compare` written. The result is negative, zero or positive, as `self` comes before, with or
after `other`:

```zex interfaces/own_order.zex
type Version: Ord {
    major: int
    minor: int

    fc compare(self, other: Version): int {
        if self.major != other.major {
            return self.major.compare(other.major)
        }
        self.minor.compare(other.minor)
    }
}

fc main() {
    fix old = Version(major: 1, minor: 9)
    fix new = Version(major: 1, minor: 10)
    print(old < new)
    print(old >= new)
    print(old == new)
    var all = [Version(major: 2, minor: 0), own new, own old]
    all.sort()
    print(all)
}
```

prints

```text interfaces/own_order.out
true
false
false
[Version(major: 1, minor: 9), Version(major: 1, minor: 10), Version(major: 2, minor: 0)]
```

`<`, `<=`, `>`, `>=`, `sort`, `min` and `max` use `compare`, and `==` uses `eq`. Nothing checks that the two agree: if
`compare` ignores a field that `==` looks at, `a <= b` and `b <= a` can both be true while `a == b` is false. Prefer
`self.n.compare(other.n)` to `self.n - other.n`, because the subtraction can overflow, and that ends the program.

### Keys

A type with an `eq` of its own can no longer be a key by itself (E0907). It has to name `Hash` and write a `hash` that
does the same for equal values:

```zex interfaces/own_key.zex
type Tag: Eq, Hash {
    text: str

    fc eq(self, other: Tag): bool {
        self.text.to_lower() == other.text.to_lower()
    }

    fc hash(self, mut h: Hasher) {
        self.text.to_lower().hash(mut h)
    }
}

fc main() {
    print(Tag(text: "New") == Tag(text: "NEW"))
    print([Tag(text: "New")].contains(Tag(text: "new")))
    var tags = Set<Tag>()
    tags.add(Tag(text: "New"))
    tags.add(Tag(text: "NEW"))
    tags.add(Tag(text: "Sale"))
    print(tags)
}
```

prints

```text interfaces/own_key.out
true
true
{Tag(text: "New"), Tag(text: "Sale")}
```

`x.hash(mut h)` feeds a part into the hasher. If two equal values are fed differently, a map or a set may hold both.

## Operators for your own types

An operator on a type of yours calls the method of an interface from `core.ops`, which has to be imported:

```zex interfaces/operators.zex
import core.ops.{Add, Mul, Neg}

type Vector: Copy, Add<Vector, Vector>, Mul<int, Vector>, Neg<Vector> {
    x: int
    y: int

    fc add(self, rhs: Vector): Vector {
        Vector(x: self.x + rhs.x, y: self.y + rhs.y)
    }

    fc mul(self, rhs: int): Vector {
        Vector(x: self.x * rhs, y: self.y * rhs)
    }

    fc neg(self): Vector {
        Vector(x: -self.x, y: -self.y)
    }

    fc dot(self, other: Vector): int {
        self.x * other.x + self.y * other.y
    }
}

fc main() {
    fix a = Vector(x: 1, y: 2)
    var b = Vector(x: 10, y: 20)
    print(-(a + b * 2))
    b += a
    b *= 3
    print(b)
    print(a.dot(b))
}
```

prints

```text interfaces/operators.out
Vector(x: -21, y: -42)
Vector(x: 33, y: 66)
165
```

| Written | Interface | Method |
|---|---|---|
| `a + b`, `a - b`, `a * b`, `a / b`, `a % b` | `Add`, `Sub`, `Mul`, `Div`, `Rem`, each `<R, Out>` | `add`, `sub`, `mul`, `div`, `rem`: `(self, rhs: R): Out` |
| `a & b`, `a \| b`, `a ^ b`, `a << b`, `a >> b` | `BitAnd`, `BitOr`, `BitXor`, `Shl`, `Shr`, each `<R, Out>` | `bit_and`, `bit_or`, `bit_xor`, `shl`, `shr`: `(self, rhs: R): Out` |
| `-a`, `~a` | `Neg<Out>`, `BitNot<Out>` | `neg`, `bit_not`: `(self): Out` |
| `a += b` and the others with `=` | `AddAssign<R>`, `SubAssign<R>`, ..., `ShrAssign<R>` | `add_assign`, ..., `shr_assign`: `(mut self, rhs: R)` |
| `b in a` | `Contains<T>` | `contains(self, item: T): bool` |
| `a[i]` | `Index<I, T>` | `at(self, i: I): Lend<T>` |
| `a[i] = v`, `a[i] += v`, `a[i].f = v` | `Index`, and `IndexMut<I, T>` | `at_mut(mut self, i: I): Lend<mut T>` |
| `a == b`, `a < b` and the like | `Eq`, `Ord` | see above |

`R` is the type on the right and `Out` the type of the result. Both operands are borrowed, so neither is used up. A type
implements each interface once, which gives each operator one type on the right; for the other product of vectors there
is a method with a name, `dot`. The left operand decides:

```zex interfaces/operators_wrong.zex
import core.ops.{Mul}

type Price: Mul<int, Price> {
    cents: int

    fc mul(self, rhs: int): Price {
        Price(cents: self.cents * rhs)
    }
}

fc main() {
    fix price = Price(cents: 250)
    print(2 * price)
    print(price * 1.5)
    print(price + price)
}
```

is refused:

```text interfaces/operators_wrong.err
error[E0406]: invalid operands
  --> operators_wrong.zex:13:11
   |
13 |     print(2 * price)
   |           ^^^^^^^^^ cannot apply `*` to int and Price
   = help: the left operand decides the operator: put the Price on the left
error[E0401]: mismatched types
  --> operators_wrong.zex:14:19
   |
14 |     print(price * 1.5)
   |                   ^^^ expected int, found f64
   = help: convert with `1.5.to_int()`
error[E0406]: invalid operands
  --> operators_wrong.zex:15:11
   |
15 |     print(price + price)
   |           ^^^^^^^^^^^^^ cannot apply `+` to Price and Price
   = help: implement `Add` for Price
error: could not compile: 3 errors
```

The numbers and `str` don't implement these interfaces, although they have the operators. A generic function with the
bound `Add<T, T>` therefore doesn't take an `int`.

`&&`, `||`, `!`, `=`, `else`, `?.`, `as` and `..` can't be defined.

### `+=` and `in`

Without `AddAssign`, `a += b` means `a = a + b`, as for the vectors. With it, the method changes `a` in place, and `Add`
isn't needed:

```zex interfaces/assign_in.zex
import core.ops.{AddAssign, Contains}

type Basket: AddAssign<str>, Contains<str> {
    items: [str] = []

    fc add_assign(mut self, rhs: str) {
        self.items.push(rhs)
    }

    fc contains(self, item: str): bool {
        self.items.contains(item)
    }
}

fc main() {
    var basket = Basket()
    basket += "milk"
    basket += "bread"
    print("milk" in basket)
    print(!("tea" in basket))
    print(basket)
}
```

prints

```text interfaces/assign_in.out
true
true
Basket(items: ["milk", "bread"])
```

A method `contains` alone doesn't make `in` work; the type has to name `Contains`.

### `a[i]`

The methods for an index lend the element with `yield` instead of returning it ([Lending](lending.md)). The index can be
of any type:

```zex interfaces/indexing.zex
import core.ops.{Index, IndexMut}

type Board: Index<(int, int), char>, IndexMut<(int, int), char> {
    width: int
    cells: [char]

    fc at(self, i: (int, int)): Lend<char> {
        yield self.cells[i.1 * self.width + i.0]
    }

    fc at_mut(mut self, i: (int, int)): Lend<mut char> {
        yield mut self.cells[i.1 * self.width + i.0]
    }
}

fc main() {
    var board = Board(width: 2, cells: ['.', '.', '.', '.'])
    board[(1, 0)] = 'x'
    board[(0, 1)] = board[(1, 0)]
    print(board[(0, 1)])
    print(board.cells)
}
```

prints

```text interfaces/indexing.out
x
['.', 'x', 'x', '.']
```

In `a[i] = v`, `v` is computed before `at_mut` is called. A type with `Index` alone can only be read (E0406). An element
that moves can be used in place, as in `f(a[i])` or `a[i].name`, but not kept with `fix x = a[i]` (E0734); use
`with x = a[i] { ... }` or `a[i].clone()`. When the index type is `Range<int>`, `a[2..]` and `a[..2]` work as well if
the type has a method `len`, which gives the missing end.

## What the compiler refuses

| Code | When |
|---|---|
| [E0414](../ERRORS.md#e0414-interface-method-missing-or-mismatched) | A type lacks a method of its interface or has it with another signature |
| [E0415](../ERRORS.md#e0415-interface-usable-only-as-a-bound) | An interface as the type of a value although it mentions `Self` or has generic methods |
| [E0417](../ERRORS.md#e0417-interface-requirement-not-met) | A type doesn't implement what a bound, a method or `Copy` asks for, or implements an interface twice |
| [E0423](../ERRORS.md#e0423-invalid-as) | `as` on something that isn't an interface value, or to a type that can't be in it |
| [E0433](../ERRORS.md#e0433-invalid-value-parameter) | A value parameter of a type that isn't allowed, or an argument that isn't a constant or doesn't fit |

A type that can't be worked out (E0405), a wrong number of type arguments (E0418) and a type that can't be a key (E0907)
are in [Types](types.md). An operator that a type doesn't have is E0406 ([Operators](operators.md)). An
`unsafe interface` is described in [Unsafe code and C](unsafe.md).
