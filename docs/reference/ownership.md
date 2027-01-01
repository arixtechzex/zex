# Ownership

Zex has no garbage collector. The compiler decides where each value is destroyed, and for that it needs to know who is
responsible for it. This chapter is about those rules: owners, moves, borrows, and types that clean up after themselves.

## Owners and scope

Every value has exactly one owner. The owner is a variable, an `own` parameter, a field, or an element of a collection.
When the owner goes away, so does the value, and its memory is given back at that point. Nothing runs later in the
background.

To make this visible, the next program uses a type with a `drop` method, which runs when a value is destroyed
([below](#cleaning-up-drop)):

```zex ownership/scopes.zex
type Parcel: Drop {
    name: str

    fc drop(mut self) {
        print("{self.name} is gone")
    }
}

fc main() {
    fix desk = Parcel(name: "desk")
    fix lamp = Parcel(name: "lamp")
    {
        fix chair = Parcel(name: "chair")
        print("packed {desk.name}, {lamp.name}, {chair.name}")
    }
    print("end of main")
}
```

prints

```text ownership/scopes.out
packed desk, lamp, chair
chair is gone
end of main
lamp is gone
desk is gone
```

A variable belongs to the block it's declared in. At the end of the block its variables are destroyed in reverse order,
the last one declared first, because later ones may depend on earlier ones. Leaving a block early, with `return`,
`break`, `continue`, `fail`, `try` or a panic, destroys them just the same.

The rest of the order:

| Value | When it's destroyed |
|---|---|
| variable | at the end of its block, last declared first |
| `own` parameter | when the function is done, after the variables of its body, last parameter first |
| value without a name, as in `show(make())` | at the end of the statement, last made first. In the condition of an `if` or the value of a `match` that is after the body, in the condition of a `loop` before the body |
| the same in a part that may not run (right side of `&&`, `\|\|` or `else`, a branch, after `?.`) | when that part is done |
| old value of a variable, field or element | when it's assigned over, right after the new value is in place |
| fields of a record or tuple, data of a variant | with the whole value, first to last |
| elements of a list, entries of a map | with the collection, first to last |

`fix _ = make()` keeps nothing, so the value is destroyed at once. A variable whose name starts with `_`, such as
`_guard`, is an ordinary variable that lives to the end of its block; the underscore only turns off the warning about
unused variables.

## What is copied and what is moved

Assigning a number copies it. For a list that would mean copying all its elements, or having two variables own the same
memory. Zex does neither silently. Types come in two kinds:

| Copied | Moved |
|---|---|
| integers, floats, `bool`, `char`, `Duration`, `Size` | records, unless declared `: Copy` |
| `str`, `bytes` | sum types with data, unless declared `: Copy` |
| sum types whose variants hold no data | lists, maps, sets |
| records and sum types declared `: Copy` | closures and other function values |
| `shared T`, `weak T` ([Sharing](sharing.md)), `*T` | values of an interface type |
| ranges, tuples, arrays and `T?` made of copied types | tuples, arrays and `T?` that contain a moved type |
| | `T!`, whatever `T` is |

Copying never runs your code or allocates. Copying a `str` or a `shared` value doesn't copy the text or the contents;
both copies refer to the same bytes. A type can be declared `: Copy` only if all its fields are copied types
([Records](records.md)).

For most moved types, `clone()` makes an independent copy. Functions, interface values, `T!`, and types with a `Drop` or
a `Cell` in them have none.

```zex ownership/copies_and_moves.zex
fc main() {
    fix price = 40
    var reduced = price
    reduced -= 5
    print("{price} {reduced}")

    fix basket = ["tea", "milk"]
    var second = basket.clone()
    second.push("bread")
    print("{basket} {second}")
}
```

prints

```text ownership/copies_and_moves.out
40 35
["tea", "milk"] ["tea", "milk", "bread"]
```

Without `clone()` the compiler asks what you mean:

```zex ownership/moves_need_a_word.zex
fc main() {
    fix basket = ["tea", "milk"]
    var second = basket
    second.push("bread")
    print(second)
}
```

is refused:

```text ownership/moves_need_a_word.err
error[E0508]: move variable used without `own` or `clone()`
 --> moves_need_a_word.zex:3:18
  |
3 |     var second = basket
  |                  ^^^^^^ `basket` has type [str], which moves; it cannot be copied implicitly
  = help: write `own basket` to move it, or `basket.clone()` to copy it
error: could not compile: 1 error
```

`fix second = basket` would have been fine. It copies nothing: `second` is then a second name for the same list, a
[borrow](#borrowing-to-read).

In a generic function nothing is known about `T`, so it counts as a moved type. With `T: Copy` it can be copied, with
`T: Clone` you can call `clone()`.

## Moving with `own`

`own a` hands the value of `a` to a new owner. Moving never runs your code or allocates; only the handle changes hands.
Afterwards `a` is empty and can't be used, unless it's a `var` that gets a new value:

```zex ownership/own.zex
fc archive(own notes: [str]): int {
    notes.len()
}

fc main() {
    var notes = ["call Ann", "pay rent"]
    var today = own notes
    today.push("buy milk")
    print(archive(own today))
    print(archive(["a new list"]))

    notes = ["a fresh start"]
    print(notes)
}
```

prints

```text ownership/own.out
3
1
["a fresh start"]
```

Only a named variable needs the word `own`. A value that has no name yet, such as a list literal or the result of a
call, has no other owner to take it from. `own` on a copied type is allowed and copies. A call of a method with
`own self` moves its object without the word: after `upload.finish()`, `upload` is gone.

Inside a function an `own` parameter behaves like `fix`: you own the value, but to change it you move it into a `var`
first, `var mine = own notes`. `return a`, and `a` as the last expression of a function, move `a` out without the word.

Using a variable after it was moved is an error:

```zex ownership/moved_away.zex
fc archive(own notes: [str]): int {
    notes.len()
}

fc main() {
    fix notes = ["call Ann", "pay rent"]
    print(archive(own notes))
    print(notes.len())
}
```

is refused:

```text ownership/moved_away.err
error[E0701]: use of a moved value
 --> moved_away.zex:8:11
  |
8 |     print(notes.len())
  |           ^^^^^ `notes` is used after its value was moved
  = note: `notes` is moved at moved_away.zex:7:23
  = help: give `notes` a new value first, or move `notes.clone()` instead
error: could not compile: 1 error
```

If some path to a place moves the variable, it counts as moved there. A variable moved in only one branch of an `if`
can't be used after the `if`; one that wasn't moved on the path taken is destroyed at the end of its block as usual.

A loop body runs again, so it can't move a variable from outside the loop unless every path to the next pass gives it a
new value (E0702). This one does:

```zex ownership/refill_in_loop.zex
fc main() {
    var line: [int] = []
    var lines: [[int]] = []
    loop n in 1..=7 {
        line.push(n)
        if line.len() == 3 {
            lines.push(own line)
            line = []
        }
    }
    print("{lines} and {line}")
}
```

prints

```text ownership/refill_in_loop.out
[[1, 2, 3], [4, 5, 6]] and [7]
```

To take one of several variables, put `own` in front of the whole choice, not in the branches. All the variables named
in it count as moved. Without `own`, and with `fix`, a choice only borrows:

```zex ownership/choose_and_move.zex
fc main() {
    fix saved: [str]? = none
    fix defaults = ["en", "metric"]
    var settings = own saved else defaults
    settings.push("dark")
    print(settings)

    fix short = ["a"]
    fix long = ["a", "b", "c"]
    fix winner = if short.len() > long.len() { short } else { long }
    print(winner)
    print(short.len() + long.len())
}
```

prints

```text ownership/choose_and_move.out
["en", "metric", "dark"]
["a", "b", "c"]
4
```

Only an owner can give a value away. A parameter without `own`, a `mut` parameter, the variable of a loop without `own`,
a name from a pattern without `own`, and a borrowed name aren't owners, and moving them is E0703. Take the parameter as
`own`, or clone.

## Moving a part out

A field or an element can't be moved out with `own`, because its owner would be left with a hole:

```zex ownership/part_stays.zex
type Order {
    id: int
    items: [str]
}

fc ship(own items: [str]) {
    print("shipping {items}")
}

fc main() {
    fix order = Order(id: 7, items: ["lamp"])
    ship(own order.items)
}
```

is refused:

```text ownership/part_stays.err
error[E0509]: `own` on a field or element
  --> part_stays.zex:12:14
   |
12 |     ship(own order.items)
   |              ^^^^^^^^^^^ `own` cannot move a field or an element out of its owner
   = help: use `order.items.clone()`
error: could not compile: 1 error
```

`return order.items` is refused for the same reason (E0708). You have several ways to get at the part without copying
it. If you don't need the rest of the value any more, take it apart. `fix pattern = own value` moves every part into a
variable of its own; parts that the pattern skips with `_` or `..` are destroyed:

```zex ownership/take_apart.zex
type Order {
    id: int
    items: [str]
    notes: [str]
}

fc ship(own items: [str]) {
    print("shipping {items}")
}

fc items_of(own order: Order): [str] {
    fix Order(items: items, ..) = own order
    items
}

fc main() {
    fix first = Order(id: 7, items: ["lamp"], notes: ["fragile"])
    fix Order(id, items, notes) = own first
    ship(own items)
    print("{id} {notes}")

    fix second = Order(id: 8, items: ["desk"], notes: [])
    ship(items_of(own second))
}
```

prints

```text ownership/take_apart.out
shipping ["lamp"]
7 ["fragile"]
shipping ["desk"]
```

`match own` does the same for a value with several forms. A plain `match` borrows, so its names can only be read.
`match mut` lets you change the parts in place:

```zex ownership/match_own.zex
type Message {
    | Text(lines: [str])
    | Stop
}

fc keep(own lines: [str], mut log: [str]) {
    loop line in own lines { log.push(own line) }
}

fc main() {
    var log: [str] = []
    var message = Message.Text(lines: ["hello"])

    match message {
        Text(lines) -> print("{lines.len()} line")
        Stop -> {}
    }
    match mut message {
        Text(lines) -> lines.push("goodbye")
        Stop -> {}
    }
    match own message {
        Text(lines) -> keep(own lines, mut log)
        Stop -> {}
    }
    print(log)
}
```

prints

```text ownership/match_own.out
1 line
["hello", "goodbye"]
```

Only a whole variable or a value without a name can be taken apart this way, not `own order.items`. And a type with
`Drop` can't be taken apart at all, because its `drop` needs the whole value.

To keep the owner in use, call a method that leaves it complete, or put something else in the place:

| From | Without copying |
|---|---|
| list | `xs.pop()`, `xs.remove(i)`, or `loop x in own xs`, which takes them all |
| map | `m.remove(key)`, which gives a `V?` |
| `T?` in a field | `mem.take(mut a.field)`, which leaves `none` |
| any field or element | `mem.replace(mut a.field, new)` |

A field of a value without a name can simply be taken: `var items = load_order().items` moves the list out and destroys
the rest of the order. This doesn't work if the type has a `Drop` (E0508).

`xs[i]` and `m[key]` only borrow. `get`, `first` and `last` return a copy, so they need a type with `Clone`.

```zex ownership/take_from_collections.zex
type Song: Drop {
    title: str

    fc drop(mut self) {
        print("{self.title} deleted")
    }
}

fc main() {
    var queue = [Song(title: "one"), Song(title: "two"), Song(title: "three"), Song(title: "four")]
    fix playing = queue.remove(0)
    print("playing {playing.title}")
    fix last = queue.pop() else { return }
    print("last is {last.title}, {queue.len()} left")

    loop song in own queue {
        print("next {song.title}")
    }
    print("queue has {queue.len()}")
    queue.push(Song(title: "five"))
}
```

prints

```text ownership/take_from_collections.out
playing one
last is four, 2 left
next two
two deleted
next three
three deleted
queue has 0
four deleted
one deleted
five deleted
```

`queue` has to be a `var`: the loop leaves it empty, and it can be filled again. If the loop is left early, the elements
that weren't reached are destroyed.

## `std.mem`

These functions move values between places. They need `import std.mem`.

| Function | What it does |
|---|---|
| `mem.swap(mut a, mut b)` | exchanges two values of the same type |
| `mem.replace(mut a, own new)` | puts `new` in `a` and returns the old value |
| `mem.take(mut a)` | for an `a` of type `T?`: returns the value and leaves `none` |
| `mem.drop(own a)` | destroys the value now |
| `mem.rehome(own a)` | moves the memory of a value to the current allocator ([Sharing](sharing.md)) |
| `mem.size_of<T>()`, `mem.align_of<T>()` | size and alignment of a `T` in bytes, as `usize`; usable in a `const` |

```zex ownership/take_and_replace.zex
import std.mem

type Printer {
    job: [str]?
    log: [str]
}

fc main() {
    var printer = Printer(job: ["page 1", "page 2"], log: ["started"])

    fix job = mem.take(mut printer.job)
    print("{printer.job == none} {job == none}")

    fix old_log = mem.replace(mut printer.log, ["cleared"])
    print("{old_log} {printer.log}")

    var left = [1, 2]
    var right = [3]
    mem.swap(mut left, mut right)
    print("{left} {right}")
}
```

prints

```text ownership/take_and_replace.out
true false
["started"] ["cleared"]
[3] [1, 2]
```

`mem.take` accepts only a `T?`. For a list, use `mem.replace(mut xs, [])`. Two elements of one list can't be passed to
`mem.swap`; `xs.swap(i, j)` does that.

The other functions of `std.mem` are for [allocators](sharing.md) and for [unsafe code](unsafe.md).

## Borrowing to read

Most code only needs to look at a value. A borrow lets it do that while the owner stays the owner. These all borrow for
reading:

- passing `a` to a parameter without `mut` or `own`, and calling a method that takes `self`;
- `fix b = a`, `fix b = a.field`, `fix b = xs[i]`, for a moved type;
- `loop x in xs`, and the names in `match a` and `fix pattern = a`.

A borrow in a call ends with the call, one in a loop with the loop. A borrow with a name lasts from the `fix` to the
last use of that name, not to the end of the block. For a copied type `fix b = a.field` is a copy, and nothing stays
borrowed.

```zex ownership/read_borrow.zex
type User {
    name: str
    tags: [str]
}

fc main() {
    var users = [User(name: "ann", tags: ["admin"])]

    fix first = users[0]
    print("{first.name} {first.tags}")
    users.push(User(name: "bob", tags: []))

    fix name = users[0].name
    users.clear()
    print(name)
}
```

prints

```text ownership/read_borrow.out
ann ["admin"]
ann
```

`first` isn't used after the `print`, so `push` may change the list. `name` is a `str`, which was copied.

A borrow can't be stored in a field or a collection, and a function can't return one. That's why you never have to write
down how long a borrow lasts. [Lending](lending.md) shows what to do when a function should give access to something it
borrowed.

An element of a value without a name can't be borrowed for longer than the statement, because the value ends there:
`fix first = load_all()[0]` is refused (E0728, see [Lending](lending.md)). Give the whole value a name first.

## Borrowing to change

`mut` borrows a place so that it can be changed: `f(mut a)` for a `mut` parameter, a method with `mut self` (without
writing anything), `loop x in mut xs`, `match mut a`, and `fix b = mut a`. The owner has to be a `var`, or a `mut`
parameter. `mut` can't stand after `var`, because the name can't be made to borrow something else later.

`fix b = mut a` is useful as a short name for a place deep inside a value:

```zex ownership/mut_borrow.zex
type Totals {
    count: int
    sum: int
}

type Report {
    title: str
    totals: Totals
    lines: [str]
}

fc main() {
    var report = Report(title: "week 1", totals: Totals(count: 0, sum: 0), lines: [])
    loop amount in [30, 12] {
        fix totals = mut report.totals
        fix lines = mut report.lines
        totals.count += 1
        totals.sum += amount
        lines.push("{report.title}: {totals.sum}")
    }
    print(report.lines)

    var seats = [4, 4, 2]
    fix last = mut seats[2]
    last = 6
    print(seats)
}
```

prints

```text ownership/mut_borrow.out
["week 1: 30", "week 1: 42"]
[4, 4, 6]
```

Assigning to `last` changes the element, since `last` is a name for that place. The index is checked when the borrow
begins: `mut seats[9]` panics, and so does `mut m[key]` if the key isn't in the map.

## What can overlap

A *place* is a variable, a field of a variable, or an element of a collection. There are two rules:

- While a place is borrowed for reading, everyone can read it. It can't be changed, borrowed with `mut`, or moved.
- While a place is borrowed with `mut`, it can only be used through that borrow.

The reason is that a change can destroy or relocate what a borrow points to. When a list grows, its elements may move to
a new block of memory, and a borrow of `users[0]` would be left pointing at the old one:

```zex ownership/change_while_borrowed.zex
type User {
    name: str
    tags: [str]
}

fc main() {
    var users = [User(name: "ann", tags: ["admin"])]
    fix first = users[0]
    users.push(User(name: "bob", tags: []))
    print("{first.name} {first.tags}")
}
```

is refused:

```text ownership/change_while_borrowed.err
error[E0705]: change while borrowed for reading
 --> change_while_borrowed.zex:9:5
  |
9 |     users.push(User(name: "bob", tags: []))
  |     ^^^^^ cannot change (borrow with `mut`) `users` while it is borrowed for reading
  = note: borrowed by `users[0]` at change_while_borrowed.zex:8:17
  = note: the borrow is used later at change_while_borrowed.zex:10:13
  = help: change (borrow with `mut`) `users` after the borrow's last use
error: could not compile: 1 error
```

The message names the borrow, and the later use that keeps it alive. Often it's enough to move that use up, before the
change, as in the program further above. If you need the value afterwards, clone it.

A loop borrows what it walks over, so the list can't be changed inside it, not even one element:

```zex ownership/grow_in_loop.zex
fc main() {
    var sizes = [3, 12, 5]
    loop size in sizes {
        if size > 10 { sizes.push(size - 10) }
    }
    print(sizes)
}
```

is refused:

```text ownership/grow_in_loop.err
error[E0705]: change while borrowed for reading
 --> grow_in_loop.zex:4:24
  |
4 |         if size > 10 { sizes.push(size - 10) }
  |                        ^^^^^ cannot change (borrow with `mut`) `sizes` while it is borrowed for reading
  = note: `sizes` is being looped over (loop at grow_in_loop.zex:3:18)
  = help: collect the changes and apply them after the loop
error: could not compile: 1 error
```

Collect the changes and make them after the loop, or loop over the positions, which borrows nothing:

```zex ownership/grow_after_loop.zex
fc main() {
    var sizes = [3, 12, 5]
    var extra: [int] = []
    loop size in sizes {
        if size > 10 { extra.push(size - 10) }
    }
    loop size in extra { sizes.push(size) }
    print(sizes)

    var i = 0
    loop i < sizes.len() {
        if sizes[i] > 10 { sizes.remove(i) } else { i += 1 }
    }
    print(sizes)
}
```

prints

```text ownership/grow_after_loop.out
[3, 12, 5, 2]
[3, 5, 2]
```

### Fields are separate, elements aren't

Two different fields of a variable are different places. In the program with `report` above, `totals` and `lines` are
both borrowed with `mut` at the same time. The same goes for the parts of a tuple, `pair.0` and `pair.1`. A borrow of a
whole variable covers all of its fields.

Two elements of one collection always count as the same place. The compiler doesn't compare indexes, even constant ones:

```zex ownership/elements_overlap.zex
fc pour(mut from: [int], mut to: [int]) {
    fix top = from.pop() else { return }
    to.push(top)
}

fc main() {
    var stacks = [[1, 2], [3]]
    pour(mut stacks[0], mut stacks[1])
    print(stacks)
}
```

is refused:

```text ownership/elements_overlap.err
error[E0707]: conflicting arguments
 --> elements_overlap.zex:8:29
  |
8 |     pour(mut stacks[0], mut stacks[1])
  |                             ^^^^^^^^^ `stacks[1]` overlaps with `stacks[0]`, which an earlier argument borrows with `mut`
  = note: two arguments of one call (the receiver of a method counts as one) may not overlap when one of them borrows with `mut`; two elements of one collection always overlap (earlier argument at elements_overlap.zex:8:14)
  = help: pass the places in separate calls, or use a method of the collection (such as `xs.swap(i, j)`)
error: could not compile: 1 error
```

Take one of them out for the moment, or use a method such as `swap`:

```zex ownership/elements_apart.zex
import std.mem

fc pour(mut from: [int], mut to: [int]) {
    fix top = from.pop() else { return }
    to.push(top)
}

fc main() {
    var stacks = [[1, 2], [3]]
    var from = mem.replace(mut stacks[0], [])
    pour(mut from, mut stacks[1])
    stacks[0] = own from
    print(stacks)

    stacks.swap(0, 1)
    print(stacks)

    var pair = ([1, 2], [3])
    pour(mut pair.0, mut pair.1)
    print(pair)
}
```

prints

```text ownership/elements_apart.out
[[1], [3, 2]]
[[3, 2], [1]]
([1], [3, 2])
```

Calling a method borrows all of `self`, even if the method uses only one field. In a loop over `self.prices`, a call of
a `mut self` method on `self` is therefore refused (E0705). Assign to the field directly, or pass only the field that
changes to a function:

```zex ownership/through_a_function.zex
type Shop {
    prices: [int]
    total: int

    fc add_all(mut self) {
        loop price in self.prices { add(mut self.total, price) }
    }
}

fc add(mut total: int, price: int) { total += price }

fc main() {
    var shop = Shop(prices: [3, 4], total: 0)
    shop.add_all()
    print(shop.total)
}
```

prints

```text ownership/through_a_function.out
7
```

### Arguments of a call

Arguments are evaluated from left to right, and only then are the plain ones and the receiver borrowed. So an argument
may use the value that the method is going to change:

```zex ownership/arguments_first.zex
type Board {
    cells: [int]

    fc get(self, i: int): int { self.cells[i] }
    fc set(mut self, i: int, value: int) { self.cells[i] = value }
    fc widen(mut self): int {
        self.cells.push(0)
        self.cells.len()
    }
}

fc main() {
    var board = Board(cells: [1, 2])
    board.set(0, board.get(1) + 1)
    board.set(1, board.widen())
    print(board.cells)
    board.cells.push(board.cells.len())
    print(board.cells)
}
```

prints

```text ownership/arguments_first.out
[3, 3, 0]
[3, 3, 0, 3]
```

Some arguments hold a borrow from the moment they are evaluated: an element of a moved type (`people[0]`), a slice
(`xs[0..2]`), a view and a closure. A later argument of the same call can't change what they borrow. With
`show(people[0], add_one(mut people))` you get E0705; store the result of `add_one` in a variable first.

In one call, no argument may overlap with another that is borrowed with `mut`: `append(mut xs, xs)` is E0707. And an
expression can't give a variable a new value while an earlier part of the same expression is moving the old one (E0704).

## Closures

A closure borrows the variables it uses. It borrows for reading what it only reads, and with `mut` what it changes, and
the borrow lasts until the closure's last use:

```zex ownership/closure_borrows.zex
fc each_line(text: str, f: fc(str)) {
    loop line in text.lines() { f(line) }
}

fc main() {
    var longest = ""
    fix compare = fc(line: str) {
        if line.len() > longest.len() { longest = line }
    }
    each_line("tea\nbiscuits\nmilk", compare)
    each_line("sugar", compare)
    print(longest)
}
```

prints

```text ownership/closure_borrows.out
biscuits
```

Between the two calls, `print(longest)` would be E0706, because `compare` still has the variable. After the last call,
`longest` is free again. A closure borrows whole variables: while one that uses `order.items` is needed, no other field
of `order` can be changed.

Since it borrows, a `fc` closure can't outlive the block it's in. It can be given a name with `fix`, called, and passed
to a parameter without `own`. Putting it in a `var`, returning it, storing it in a field or a list, passing it to an
`own` parameter, or making it the value of a block is E0510.

`own fc` takes what it uses instead. Copied types are copied into the closure, moved types are moved into it, both at
the moment the closure is made. It can then go anywhere:

```zex ownership/closure_owns.zex
fc numbering(prefix: str): fc(): str {
    var n = 0
    own fc(): str {
        n += 1
        "{prefix}-{n}"
    }
}

fc greeter(names: [str]): fc(): str {
    fix mine = names.clone()
    own fc(): str { "hello {mine.join(" and ")}" }
}

fc main() {
    fix invoice = numbering("INV")
    fix order = numbering("ORD")
    print("{invoice()} {invoice()} {order()}")

    fix greet = greeter(["Ann", "Bob"])
    print(greet())
}
```

prints

```text ownership/closure_owns.out
INV-1 INV-2 ORD-1
hello Ann and Bob
```

Each closure has its own `n`. `greeter` only borrows `names`, so it can't give the list to the closure; it makes a copy
first. The closure owns what it captured and can be called many times, so its body can't move a captured variable out
again (E0703).

A closure has no `clone()`. A `shared` closure can't be called either: to use one closure in several places, put it in a
field of a record and share the record ([Sharing](sharing.md)). You can't call a field directly; write `fix f = r.run`
and then `f()`.

A closure that changes a captured variable has it to itself while it runs. If something it calls calls the closure again
before the first call is done, the program panics:
`a closure that changes what it captured is called again before it is done`. A closure that only reads can be called
again.

## Recursive types

A type can contain itself, directly or through other types. The compiler puts the inner value in memory of its own, and
you write nothing special. The inner value is owned like any other field, so a structure is always a tree:

```zex ownership/recursive.zex
type Folder {
    name: str
    size: int
    inside: [Folder]
}

type Step {
    name: str
    next: Step?
}

fc total(folder: Folder): int {
    folder.inside.fold(folder.size, fc(sum, f) { sum + total(f) })
}

fc main() {
    fix docs = Folder(name: "docs", size: 10, inside: [])
    fix home = Folder(
        name: "home",
        size: 1,
        inside: [own docs, Folder(name: "pics", size: 30, inside: [])],
    )
    print(total(home))

    var plan: Step? = none
    loop name in ["paint", "sand", "clean"] {
        plan = Step(name: name, next: own plan)
    }
    var at = own plan
    loop {
        fix step = own at else { break }
        fix Step(name, next) = own step
        print(name)
        at = own next
    }
}
```

prints

```text ownership/recursive.out
41
clean
sand
paint
```

A value needs an end somewhere: a list that can be empty, a `T?`, or a variant without the type in it. The compiler
accepts `type Endless { next: Endless }`, but you can never make a value of it. For structures in which something has
several owners, or that point back, see [Sharing](sharing.md).

Destroying a value destroys what's inside it, one call deeper for each level. For a very long chain that needs too much
stack: in a debug build on macOS, dropping a chain of 100,000 `Step`s ended with `panic: stack overflow`. Take a long
chain apart in a loop, like the loop at the end of the program above.

## Cleaning up: `Drop`

A type that holds something other than memory, such as a file, a lock or a connection, can say what happens at its end.
It implements the interface `Drop`, which has one method. Without `: Drop` behind the name of the type, a method called
`drop` is an ordinary one that nobody calls for you:

```text
interface Drop {
    fc drop(mut self)
}
```

```zex ownership/drop_basics.zex
import std.mem

type Lock: Drop {
    door: str

    fc drop(mut self) {
        print("unlock {self.door}")
    }
}

fc lock(door: str): Lock {
    print("lock {door}")
    Lock(door: door)
}

fc visit(own key: Lock) {
    defer print("leaving {key.door}")
    print("inside {key.door}")
}

fc main() {
    fix _front = lock("front")
    fix cellar = lock("cellar")
    visit(lock("attic"))
    mem.drop(own cellar)
    print("home")
}
```

prints

```text ownership/drop_basics.out
lock front
lock cellar
lock attic
inside attic
leaving attic
unlock attic
unlock cellar
home
unlock front
```

`drop` runs exactly once for each value, when its owner goes away. A value that was moved is destroyed by its new owner
only. To end a value early, give it to `mem.drop`; calling `x.drop()` yourself is E0730. `fix _ = own x` moves `x`, but
destroys it only at the end of the block.

`defer` statements of a block run before its variables are destroyed, so they can still use them.

After `drop`, the fields are destroyed one after the other. Here are most of the orders from the table at the start:

```zex ownership/drop_order.zex
type Lamp: Drop {
    name: str

    fc drop(mut self) { print("off: {self.name}") }
}

type Room: Drop {
    door: Lamp
    window: Lamp

    fc drop(mut self) { print("leaving the room") }
}

fc lit(lamp: Lamp): str { "{lamp.name} is on" }

fc main() {
    fix room = Room(door: Lamp(name: "door"), window: Lamp(name: "window"))
    fix hall = [Lamp(name: "hall 1"), Lamp(name: "hall 2")]
    var desk = Lamp(name: "old desk")
    desk = Lamp(name: "new desk")
    print(lit(Lamp(name: "torch")))
    print("{room.door.name}, {hall.len()}, {desk.name}")
}
```

prints

```text ownership/drop_order.out
off: old desk
torch is on
off: torch
door, 2, new desk
off: new desk
off: hall 1
off: hall 2
leaving the room
off: door
off: window
```

A type with `Drop` gives up a few things:

- It can't be `Copy` (E0733), since two copies would clean up twice.
- It has no `clone()` unless you write one, with `: Clone, Drop`.
- It can't be taken apart with `fix pattern = own x` or `match own x` (E0731), and a field can't be returned from it.
  Inside an `own self` method, move the value into a `var` and take what you need with `mem.take` or `mem.replace`. The
  value is still dropped, with what you left in its place.

`drop` can't report an error: `fail` in it is E0732, and `try` is refused as well. If cleaning up can fail in a way that
matters, add a method such as `finish(own self) !` that does the work and returns the error, and let `drop` handle the
case where nobody called it:

```zex ownership/drop_on_error.zex
type Upload: Drop {
    name: str
    done: bool = false

    fc finish(own self): int! {
        var upload = own self
        if upload.name.is_empty() { fail error("no name") }
        upload.done = true
        upload.name.len()
    }

    fc drop(mut self) {
        if !self.done { print("`{self.name}` was not finished, removing it") }
    }
}

fc send(name: str): int! {
    fix upload = Upload(name: name)
    if name.contains("/") { fail error("bad name {name}") }
    try upload.finish()
}

fc main() {
    loop name in ["cat.png", "a/b", ""] {
        fix sent = send(name) else {
            print("error: {err.message()}")
            continue
        }
        print("sent {sent}")
    }
}
```

prints

```text ownership/drop_on_error.out
sent 7
`a/b` was not finished, removing it
error: bad name a/b
`` was not finished, removing it
error: no name
```

### Drop and panics

A panic also runs the `defer`s and `drop`s of the blocks it leaves:

```zex ownership/drop_and_panic.zex
type Lock: Drop {
    door: str

    fc drop(mut self) { print("unlock {self.door}") }
}

fc main() {
    fix front = Lock(door: "front")
    fix cellar = Lock(door: "cellar")
    fix keys = [front.door, cellar.door]
    print(keys[2])
}
```

prints

```text ownership/drop_and_panic.out
unlock cellar
unlock front
```

and fails with

```text ownership/drop_and_panic.panic
panic: index out of range: index 2, length 2
  at drop_and_panic.zex:11:11
```

If a `drop` panics, the other variables are still destroyed, and then the program ends with that panic. If a `drop` or a
`defer` panics while another panic is already in progress, the program stops at once, without the remaining clean-up. It
shows both messages and `abort: a second panic during clean-up`. The exit code is 101 in all these cases.

`proc.exit` from `std.proc` ends the program without running any `drop`.

## When a correct program is refused

The compiler checks borrows twice, the second time on the code it's about to build. The second check is stricter in
places, and refuses some correct programs. You recognize it by a message that starts with `error: ZIR verify:` and ends
with `internal: the ownership check let through a borrow that does not hold`. Nothing is built then. These three are easy
to run into:

- A function can't assign a closure or an interface value that it was given, or a record holding one:
  `self.click = own f` in a method is refused. Keep a list of them, and push:

```zex ownership/closure_kept.zex
type Button {
    label: str
    clicks: [fc()] = []

    fc on_click(mut self, own f: fc()) { self.clicks.push(own f) }

    fc click(self) {
        loop f in self.clicks { f() }
    }
}

fc main() {
    var button = Button(label: "Save")
    fix names = ["a.txt", "b.txt"]
    button.on_click(own fc() { print("saving {names}") })
    button.on_click(own fc() { print("done") })
    button.click()
}
```

prints

```text ownership/closure_kept.out
saving ["a.txt", "b.txt"]
done
```

- `mem.replace` and `mem.take` on a `mut` parameter of an interface type give a value that the function often can't
  return or store. Keep the value in a list and take it out with `pop`.
- In a loop over a generator that was given a `Seq`, a variable from outside can't be moved out and refilled. Use
  `mem.replace(mut item, new)`, which does both in one step.

The checks are meant to keep a program without `unsafe` from using memory that's gone, but that [isn't
proven](../RELEASE-0.x.md#memory-safety).

## What the compiler refuses

Parameters with `mut` and `own`, and leaving those words out at a call, are in [Functions](functions.md).

| Code | When |
|---|---|
| [E0508](../ERRORS.md#e0508-move-variable-used-without-own-or-clone) | a value of a moved type is copied without `own` or `clone()` |
| [E0509](../ERRORS.md#e0509-own-on-a-field-or-element) | `own` is put on a field or an element |
| [E0510](../ERRORS.md#e0510-borrowing-closure-escapes) | a closure that borrows is returned, stored or given away |
| [E0701](../ERRORS.md#e0701-use-of-a-moved-value) | a variable is used after it was moved |
| [E0702](../ERRORS.md#e0702-move-of-an-outer-variable-in-a-loop) | a loop moves a variable from outside and doesn't refill it |
| [E0703](../ERRORS.md#e0703-move-of-something-that-is-not-an-owner-or-a-seq-used-twice) | something that isn't an owner is moved, or a `Seq` is used twice |
| [E0704](../ERRORS.md#e0704-move-while-borrowed) | a variable is moved while it's borrowed, or refilled in the expression that moves it |
| [E0705](../ERRORS.md#e0705-change-while-borrowed-for-reading) | a place is changed while it's borrowed for reading |
| [E0706](../ERRORS.md#e0706-use-while-borrowed-with-mut) | a place is used while it's borrowed with `mut` |
| [E0707](../ERRORS.md#e0707-conflicting-arguments) | two arguments of a call overlap and one of them is `mut` |
| [E0708](../ERRORS.md#e0708-moving-a-part-out-of-its-owner) | a field or an element is returned from a function |
| [E0730](../ERRORS.md#e0730-calling-drop-directly) | `drop` is called directly |
| [E0731](../ERRORS.md#e0731-splitting-a-value-with-drop) | a value with `Drop` is taken apart |
| [E0732](../ERRORS.md#e0732-fail-inside-drop) | `fail` is used in `drop` |
| [E0733](../ERRORS.md#e0733-a-type-with-drop-declared-copy) | a type is declared both `Copy` and `Drop` |
