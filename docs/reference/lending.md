# Lending

A function can't return a borrow, because nothing would tell the caller how long it's good for. This chapter is about
the three things you can use instead: functions that lend a value for a while, functions that give out a sequence of
values, and types that hold a borrow. It builds on [Ownership](ownership.md).

| You want to give out | Use |
|---|---|
| one value that stays where it is | a function that returns `Lend<T>` |
| many values, one after the other | a function that returns `Seq<T>` |
| a borrow together with other data, such as a part of a list | a `view type` |

## Functions that lend: `Lend<T>`

A lending function doesn't return its value. It stops at `yield`, lets the caller use the value, and goes on when the
caller is done. Since the function is still there in the meantime, so is everything it borrowed.

`Lend<T>` lends a value for reading, with `yield place`. `Lend<mut T>` lends it for changing, with `yield mut place`:

```zex lending/lend_a_place.zex
type Player {
    name: str
    scores: [int]
}

type Team {
    players: [Player]

    fc captain(self): Lend<Player> {
        yield self.players[0]
    }

    fc captain_mut(mut self): Lend<mut Player> {
        yield mut self.players[0]
    }
}

fc main() {
    var team = Team(players: [Player(name: "Ann", scores: [3]), Player(name: "Bob", scores: [])])
    print(team.captain().name)
    team.captain_mut().scores.push(5)

    with captain = team.captain_mut() {
        captain.name = "Anna"
        captain.scores.push(8)
    }
    fix best = with captain = team.captain() {
        captain.scores.each().max() else 0
    }
    print("{team.captain().name} {best}")
}
```

prints

```text lending/lend_a_place.out
Ann
Anna 8
```

`with name = call { ... }` keeps the value for a whole block. The name is a borrow: with `Lend<mut T>` you can change
the value through it and even assign to it, but you can't move it. `with` is an expression, and its value is the value
of the block, which can't be the borrow itself. Clone it if you need it afterwards.

While the value is lent, whatever the function borrowed stays borrowed, `self` included:

```zex lending/lent_and_changed.zex
type Team {
    names: [str]

    fc first(self): Lend<str> {
        yield self.names[0]
    }
}

fc main() {
    var team = Team(names: ["Ann", "Bob"])
    with name = team.first() {
        team.names.clear()
        print(name)
    }
}
```

is refused:

```text lending/lent_and_changed.err
error[E0705]: change while borrowed for reading
  --> lent_and_changed.zex:12:9
   |
12 |         team.names.clear()
   |         ^^^^^^^^^^ cannot change (borrow with `mut`) `team.names` while it is borrowed for reading
   = note: borrowed by `team.first()` at lent_and_changed.zex:11:17
   = help: change (borrow with `mut`) `team.names` after the borrow's last use
error: could not compile: 1 error
```

### Without `with`

You can also use a lent value directly in an expression. It's given back as soon as it has been used:

| Use | Given back |
|---|---|
| reading something that's copied: the value, a field, an element | right after the copy |
| calling a method on it, or passing it to a parameter | when that call returns |
| assigning to a field or an element of it: `team.captain_mut().name = "Al"` | after the assignment |
| `match` or `loop` over it | after the `match` or the loop |

The lent value itself can't be assigned this way: `team.count_mut() += 1` is E0207. Give it a name with `with`, and assign
to that: `with n = team.count_mut() { n += 1 }`.

In an assignment the right side is evaluated first. As an argument, the lending function starts when its turn comes:

```zex lending/lend_order.zex
type Drawer {
    papers: [str]

    fc open(mut self): Lend<mut [str]> {
        print("open")
        yield mut self.papers
        print("close")
    }
}

fc count(papers: [str], unit: str): str { "{papers.len()} {unit}" }

fc unit(): str {
    print("unit")
    "papers"
}

fc letter(): str {
    print("letter")
    "a letter"
}

fc main() {
    var drawer = Drawer(papers: ["bill", "map"])
    print(count(drawer.open(), unit()))
    print("--")
    drawer.open()[0] = letter()
    print("--")
    fix first = drawer.open()[0]
    print(first)
}
```

prints

```text lending/lend_order.out
open
unit
close
2 papers
--
letter
open
close
--
open
close
a letter
```

Because a copied value is given back at once, `board.set(0, board.get(1) + 1)` works when `get` lends an `int`.

`fix` and `var` can hold a lent value only if it's copied. `fix captain = team.captain()` is E0734: the variable would
have to keep the function waiting for an unknown time. Use `with`, or clone the value.

### Writing one

Every path through a lending function has to reach exactly one `yield`, and it can't be in a loop. Find the value first,
then yield it. If there may be nothing to lend, panic before the `yield`, or make the function fail (below). What you
yield may also be a local variable or a value without a name. Write the
`yield` straight in the body of the function, outside loops, `match`, `group` and `select`, and use no `group` in such a
function.

Code after the `yield` runs when the caller has finished normally. If the caller leaves with `return`, `fail`, `break`,
`continue` or a panic, that code is skipped. Only `defer` and the variables' own clean-up run in every case:

```zex lending/lend_and_leave.zex
type Draft {
    saved: [str]

    fc edit(mut self): Lend<mut [str]> {
        var lines: [str] = []
        defer print("editor closed")
        yield mut lines
        loop line in own lines { self.saved.push(own line) }
        print("saved")
    }
}

fc write(mut draft: Draft, line: str): int! {
    with lines = draft.edit() {
        lines.push(line)
        if line.is_empty() { fail error("empty line") }
        lines.len()
    }
}

fc main() {
    var draft = Draft(saved: [])
    print(write(mut draft, "Dear Ann,") else 0)
    print(write(mut draft, "") else 0)
    print(draft.saved)
}
```

prints

```text lending/lend_and_leave.out
saved
editor closed
1
editor closed
0
["Dear Ann,"]
```

A lending function that can fail returns `Lend<T>!`. It may only fail before the `yield` (E0723). The caller writes
`try` after the `=`, or uses `else` in an expression; `with` itself takes no `else`:

```zex lending/lend_or_fail.zex
type Shelf {
    books: {str: [str]}

    fc topic(self, name: str): Lend<[str]>! {
        if !self.books.contains(name) { fail error("no books on {name}") }
        yield self.books[name]
    }
}

fc first(shelf: Shelf, topic: str): str! {
    with books = try shelf.topic(topic) {
        books[0]
    }
}

fc main() {
    fix shelf = Shelf(books: {"maps": ["Atlas"], "food": ["Soups", "Bread"]})
    print(first(shelf, "food") else err.message())
    print(first(shelf, "law") else err.message())

    fix nothing: [str] = []
    print((shelf.topic("law") else nothing).len())
}
```

prints

```text lending/lend_or_fail.out
Soups
no books on law
0
```

In a `with`, `try` is only for that: a function that can fail before it lends. If a function lends a `T?`, leave out the
`try` and look at the value in the block, as in `with x = call() { if x != none { ... } }`. If it lends a `mut T?`, look
with `match mut x { none -> ..., y -> ... }`.

A function that returns `Lend<void>` lends nothing. It writes a bare `yield` and does something before and after a
block. `with` then has no name:

```zex lending/lend_void.zex
fc section(name: str): Lend<void> {
    print("<{name}>")
    defer print("</{name}>")
    yield
}

fc main() {
    with section("list") {
        loop item in ["tea", "", "milk"] {
            with section("item") {
                if item.is_empty() { continue }
                print(item)
            }
        }
    }
}
```

prints

```text lending/lend_void.out
<list>
<item>
tea
</item>
<item>
</item>
<item>
milk
</item>
</list>
```

`Lend<T>` can only be written as the return type of a function or a method, also in an interface. There is no
`Lend<T>?`, and a function that lends can't be used as a value or be a closure.

## Sequences: `Seq<T>`

A function that returns `Seq<T>` is a generator. It can `yield` as often as it likes, also in loops and in recursion,
and each `yield` runs the body of the caller's loop once:

```zex lending/generator.zex
fc multiples(of: int): Seq<int> {
    print("start")
    defer print("stop")
    var n = of
    loop {
        yield n
        n += of
    }
}

fc main() {
    fix sevens = multiples(7)
    print("nothing has run yet")
    loop n in sevens {
        if n > 20 { break }
        print(n)
    }
    print(multiples(5).take(3).sum())
}
```

prints

```text lending/generator.out
nothing has run yet
start
7
14
stop
start
stop
30
```

Nothing runs until somebody walks the sequence. If nobody does, the body never runs. When the caller leaves the loop
early, the generator stops at its `yield`, and its `defer`s and variables are cleaned up. A bare `return` in a generator
ends the sequence.

A `Seq` is used once. Looping over it, calling a method on it and passing it to a function all use it up, and a second
use is E0703. Make it again, or collect the elements with `to_list()`. Until it's used up, it borrows what it was made
from:

```zex lending/seq_borrows.zex
fc main() {
    var prices = [4, 12, 7]
    fix high = prices.each().filter(fc(p) { p > 5 })
    prices.push(20)
    print(high.sum())
}
```

is refused:

```text lending/seq_borrows.err
error[E0705]: change while borrowed for reading
 --> seq_borrows.zex:4:5
  |
4 |     prices.push(20)
  |     ^^^^^^ cannot change (borrow with `mut`) `prices` while it is borrowed for reading
  = note: borrowed by `prices.each().filter(fc(p) { p > 5 })` at seq_borrows.zex:3:16
  = note: the borrow is used later at seq_borrows.zex:5:11
  = help: change (borrow with `mut`) `prices` after the borrow's last use
error: could not compile: 1 error
```

There's little you can do with a `Seq` besides walking it:

- It can be named with `fix`, not with `var`. The type can't be written there: `fix s: Seq<int> = ...` is E0422.
- It can be the type of a parameter. You pass it without `own`.
- It can't be stored in a field, a list or a tuple, indexed, or taken or returned by a closure.
- A generator can't return another sequence. Loop over it and yield the elements.
- A generator can't fail: `Seq<T>!` isn't possible with `yield`. Let the elements be results, `Seq<own int!>`, or check
  what can go wrong before you call it.

```zex lending/chain.zex
fc total(amounts: Seq<int>): int {
    var sum = 0
    loop amount in amounts { sum += amount }
    sum
}

fc even_only(numbers: Seq<int>): Seq<int> {
    loop n in numbers {
        if n % 2 == 0 { yield n }
    }
}

fc main() {
    fix prices = [4, 12, 7]
    print(total(prices.each()))
    print(total(even_only(prices.each())))
    print(total((0..10).step(3)))

    fix labels = prices.each().filter(fc(p) { p > 5 }).map(fc(p) { "{p} EUR" })
    print(labels.join(", "))
}
```

prints

```text lending/chain.out
23
16
18
12 EUR, 7 EUR
```

A list isn't a `Seq`, so pass `prices.each()`, not `prices`. `each()` exists on lists and slices, so for a fixed array
write `row[..].each()`. Sets have none. For maps there are `keys()` and `values()`, for strings `chars()`, `lines()` and
`split(sep)`, and for ranges `step(n)` and `rev()`.

### Methods

These methods don't build a list on the way; each element goes through the whole chain before the next one is made.

| Method | Gives |
|---|---|
| `map(f)` | what `f` returns for each element |
| `filter(f)` | the elements for which `f` is true |
| `take(n)`, `skip(n)` | the first `n` elements, or all but those; a negative `n` counts as 0 |
| `take_while(f)`, `skip_while(f)` | the elements up to the first for which `f` is false, or those from there on |
| `enumerate()` | pairs `(i, element)`, counting from 0 |
| `flat_map(f)` | the elements of the lists that `f` returns |
| `chunks(n)` | lists of `n` elements, the last one maybe shorter; panics if `n` isn't positive |

These walk the sequence and give a result:

| Method | Gives |
|---|---|
| `to_list()`, `to_set()` | a collection with copies of the elements, or with the elements themselves for a `Seq<own T>` |
| `to_map()` | a map, from a sequence of pairs; for a repeated key the last pair counts |
| `count()` | the number of elements |
| `sum()` | the sum of numbers, 0 if there are none; panics on overflow |
| `min()`, `max()`, `first()`, `last()` | a `T?`, `none` if there are no elements |
| `find(f)` | the first element for which `f` is true, as a `T?` |
| `any(f)`, `all(f)` | a `bool`; without elements `any` is false and `all` is true |
| `fold(init, f)` | `f(f(init, a), b)` and so on |
| `join(sep)` | a `str`, from a sequence of `str` |
| `each(f)` | nothing; calls `f` for each element |

`first`, `find`, `any` and `all` stop as soon as they know the answer, so they can also work on an endless generator.
Methods that keep or return elements need a type with `Clone`, except for a `Seq<own T>`.

A generator can't walk two sequences side by side, and there is no `zip`. Use positions, or [cursors](#cursors).

### Lending for changing, and giving away

| Return type | In the generator | In the caller |
|---|---|---|
| `Seq<T>` | `yield x` | `loop x in s`: `x` can be read |
| `Seq<mut T>` | `yield mut place` | `loop x in mut s`: `x` can be changed |
| `Seq<own T>` | `yield own x`, or a value without a name | `loop x in s` or `loop x in own s`: `x` is yours, `own x` moves it |

```zex lending/seq_modes.zex
type Account {
    owner: str
    cents: int
}

fc in_debt(mut all: [Account]): Seq<mut Account> {
    loop account in mut all {
        if account.cents < 0 { yield mut account }
    }
}

fc pages(items: [str], size: int): Seq<own [str]> {
    var page: [str] = []
    loop item in items {
        page.push(item)
        if page.len() == size {
            yield own page
            page = []
        }
    }
    if !page.is_empty() { yield own page }
}

fc main() {
    var accounts = [Account(owner: "Ann", cents: 500), Account(owner: "Bob", cents: -20)]
    loop account in mut in_debt(mut accounts) { account.cents = 0 }
    print(accounts)

    var kept: [[str]] = []
    loop page in own pages(["a", "b", "c"], 2) { kept.push(own page) }
    print(kept)
}
```

prints

```text lending/seq_modes.out
[Account(owner: "Ann", cents: 500), Account(owner: "Bob", cents: 0)]
[["a", "b"], ["c"]]
```

## Loops that change or take

`loop x in xs` borrows. `loop x in mut xs` lets you change the elements in place, and `loop x in own xs` moves them out:

```zex lending/loop_modes.zex
fc main() {
    var prices = [10, 20, 30]
    loop price in mut prices { price += 1 }
    print(prices)

    var stock = {"tea": 3, "milk": 0}
    loop (name, count) in mut stock { count += name.len() }
    print(stock)

    var names = [["Ann", "Lee"], ["Bob"], ["Cid"]]
    var long: [[str]] = []
    loop parts in own names {
        if parts.len() == 1 { break }
        long.push(own parts)
    }
    print("{long} {names.len()}")
}
```

prints

```text lending/loop_modes.out
[11, 21, 31]
{"tea": 6, "milk": 4}
[["Ann", "Lee"]] 0
```

After a loop with `own` the collection is empty, even if the loop was left early. The elements not yet reached are
destroyed. The collection must be a `var` in both forms (E0511), even for `own`, so the result of a call needs a name
first. It can't be used inside the loop.

| | `loop x in c` | `in mut c` | `in own c` |
|---|---|---|---|
| list | element | element can be changed | moves the elements out |
| map | `(key, value)` | `(key, value)`, only the value can be changed | moves both out |
| set | element | not possible | moves the elements out |
| array `[T; n]` | element | element can be changed | not possible |
| range | number | | |

A `str` isn't looped over directly; use `chars()`.

### Your own types

A type can be used in a loop if it implements the interface for that form:

```text
interface Iterable<T>    { fc each(self): Seq<T> }                loop x in value
interface IterableMut<T> { fc each_mut(mut self): Seq<mut T> }    loop x in mut value
interface Drain<T>       { fc drain(own self): Seq<own T> }       loop x in own value
```

```zex lending/own_iterable.zex
type Tree: Iterable<int> {
    | Empty
    | Node(left: Tree, value: int, right: Tree)

    fc each(self): Seq<int> {
        match self {
            Empty -> {}
            Node(left, value, right) -> {
                loop x in left { yield x }
                yield value
                loop x in right { yield x }
            }
        }
    }
}

type Playlist: Iterable<str>, IterableMut<str>, Drain<str> {
    songs: [str]

    fc each(self): Seq<str> {
        loop song in self.songs { yield song }
    }

    fc each_mut(mut self): Seq<mut str> {
        loop song in mut self.songs { yield mut song }
    }

    fc drain(own self): Seq<own str> {
        fix Playlist(songs) = own self
        var all = own songs
        loop song in own all { yield own song }
    }
}

fc leaf(value: int): Tree { Tree.Node(left: Tree.Empty, value: value, right: Tree.Empty) }

fc main() {
    fix tree = Tree.Node(left: leaf(1), value: 2, right: leaf(3))
    loop n in tree { print(n) }
    print(tree.each().map(fc(n) { n * n }).to_list())

    var list = Playlist(songs: ["one", "two"])
    loop song in mut list { song = song.to_upper() }
    loop song in own list { print(song) }
}
```

prints

```text lending/own_iterable.out
1
2
3
[1, 4, 9]
ONE
TWO
```

`loop song in own list` moves the whole `list` here, so unlike a built-in list it can't be used afterwards. Lists, maps
and sets don't implement these interfaces themselves. A function that should accept anything that can be walked takes a
`Seq<T>`.

## Types that hold a borrow: `view type`

A field of an ordinary type owns its value. In a `view type` a field can borrow. This one looks at a part of a list:

```zex lending/view_window.zex
view type Window {
    values: [int]
    start: int
    size: int

    fc sum(self): int {
        self.values[self.start..self.start + self.size].each().sum()
    }

    fc advance(mut self): bool {
        self.start += 1
        self.start + self.size <= self.values.len()
    }
}

fc window(values: [int], size: int): Window {
    Window(values: values, start: 0, size: size)
}

fc main() {
    fix rain = [2, 0, 5, 1]
    var days = window(rain, 2)
    fix first = days
    loop {
        print("{days.start}: {days.sum()}")
        if !days.advance() { break }
    }
    print("{first.start}: {first.sum()}")
}
```

prints

```text lending/view_window.out
0: 2
1: 5
2: 6
0: 2
```

The fields are declared like parameters, and are given like arguments when you make a view:

| Field | Holds | When making it |
|---|---|---|
| `x: T`, copied type | a copy | `x: value` |
| `x: T`, moved type | a borrow for reading | `x: value` |
| `mut x: T` | a borrow for changing | `x: mut value` |
| `own x: T` | the value itself | `x: own value` |

```zex lending/view_changes.zex
view type Cart {
    mut items: [str]
    own notes: [str]
    limit: int

    fc add(mut self, item: str) {
        if self.items.len() < self.limit {
            self.items.push(item)
        } else {
            self.notes.push("no room for {item}")
        }
    }

    fc finish(own self): [str] {
        fix Cart(notes: notes, ..) = own self
        notes
    }
}

fc main() {
    var items = ["tea"]
    var cart = Cart(items: mut items, notes: [], limit: 2)
    cart.add("milk")
    cart.add("bread")
    print(cart.finish())
    print(items)
}
```

prints

```text lending/view_changes.out
["no room for bread"]
["tea", "milk"]
```

As long as the view is used, `items` is borrowed with `mut` and can only be reached through the view. A borrow in a
field can't be exchanged later: a borrowing field without `mut` can't be assigned at all, and with `mut` an assignment
changes what's borrowed. For that the view itself has to be in a `var` (E0502). A view whose fields are all copies or
borrows for reading is copied like a number, as `first = days` shows. Other views are moved.

A view type can have methods, defaults, type parameters, interfaces, and, unless it is copied, a `drop` (E0733). A view
with a `drop` counts as used until the end of its block, because that's where its `drop` runs.

### Where a view can go

A view can be in a local variable, a parameter, a field of another view, or a function's result, also as `T?`, as `T!`
or in a tuple. It can't be in a place that might outlive what it borrows:

```zex lending/view_kept.zex
view type Page {
    lines: [str]
    number: int
}

type Reader {
    page: Page
}

fc main() {
    fix lines = ["one", "two"]
    fix pages = [Page(lines: lines, number: 1)]
    print(pages.len())
}
```

is refused:

```text lending/view_kept.err
error[E0726]: view value in a place that outlives it
 --> view_kept.zex:7:11
  |
7 |     page: Page
  |           ^^^^ a field of an ordinary type cannot hold a view (Page)
  = help: make the type a `view type`, or store the data the view borrows
error[E0726]: view value in a place that outlives it
  --> view_kept.zex:12:17
   |
12 |     fix pages = [Page(lines: lines, number: 1)]
   |                 ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ a list cannot hold views (Page)
   = help: keep the start and end positions instead, or a list of copies
error: could not compile: 2 errors
```

Nor can a view be a type argument of anything but another view, `Seq` and `Lend` (E0727). An interface value can't own a
view, but you can pass a view to a parameter of an interface type without `own`.

A function can return a view of its parameters, though not of a fixed array or `bytes`, and never of its own variables:

```zex lending/view_of_a_local.zex
fc longest_run(): Slice<int> {
    fix runs = [3, 8, 5]
    runs[1..2]
}

fc main() {
    print(longest_run().get(0))
}
```

is refused:

```text lending/view_of_a_local.err
error[E0728]: view leaves the place where it is valid
 --> view_of_a_local.zex:3:5
  |
3 |     runs[1..2]
  |     ^^^^^^^^^^ cannot return `runs[1..2]`: it is a view of a local variable
  = note: a returned view may only borrow the parameters of the function; the local variable is destroyed when the function returns
  = help: build the view from a parameter, or return an owned value (such as a list)
error: could not compile: 1 error
```

The compiler doesn't look into the function to find out which arguments the view borrows. It assumes all of them, except
those of copied types. With `fc front(xs: [int], limits: [int]): Slice<int>`, both lists stay borrowed as long as the
result is used, even if the function only reads the length of `limits`. Pass `limits.len()` instead.

Four more cases are E0728:

- A view of a value without a name, such as `fix n = Page(lines: load(), number: 1)`. The value ends with the statement.
  Give it a name first. Passing such a view straight to a function is fine.
- A `var` or a `mut` parameter gets a view of something that ends before it does.
- A view of a fixed array or of `bytes` is returned or assigned to a variable. It stays in the block that makes it.
- A plain `T` is given to a borrowed field of type `T?`, `T!` or an interface. That makes a new value, which lasts until
  the end of the block, so the view can't leave the block.

### Slices

Indexing a list or an array with a range gives a view of that part. `xs[a..b]` is a `Slice<T>`, `mut xs[a..b]` a
`SliceMut<T>`. Either end can be left out, and `xs.view()` is the same as `xs[..]`:

```zex lending/slices.zex
fc total(part: Slice<int>): int {
    var sum = 0
    loop n in part { sum += n }
    sum
}

fc halves(all: [int]): (Slice<int>, Slice<int>) {
    fix middle = all.len() / 2
    (all[..middle], all[middle..])
}

fc clear(mut part: SliceMut<int>) {
    loop n in mut part { n = 0 }
}

fc main() {
    var sales = [10, 20, 30, 40]
    print(total(sales[1..3]))
    print(total(sales[..]))
    fix (first, second) = halves(sales)
    print("{total(first)} {total(second)} {second.get(0)}")

    clear(mut sales[..2])
    fix last = mut sales[3..]
    last.set(0, 45)
    print(sales)
}
```

prints

```text lending/slices.out
50
100
30 70 30
[0, 0, 30, 45]
```

The range must lie within the list, or the program panics; an empty range such as `xs[4..4]` is fine. A list isn't
converted to a `Slice` by itself, so pass `xs[..]`. In `fix last = mut sales[3..]` the name can be used for changes
without a `var`, as with any `mut` borrow.

| Method | |
|---|---|
| `len()`, `is_empty()` | |
| `get(i)` | lends the element at `i`, counted from the start of the slice; panics outside it |
| `slice(a, b)` | a smaller slice |
| `each()` | a `Seq<T>` |
| `get_mut(i)`, `set(i, own value)`, `each_mut()` | only `SliceMut` |

A slice can't be indexed: write `part.get(0)`, not `part[0]`. Two `mut` slices of the same list can't be used at the
same time, even if they don't overlap. A `str` has no slices of this kind; `text.slice(a, b)` gives a new `str` that
uses the same bytes.

### Cursors

With a cursor you ask for the next element yourself. That lets you walk two lists together, or stop and go on later. A
cursor starts before the first element:

```zex lending/cursors.zex
fc main() {
    fix names = ["Ann", "Bob", "Cid"]
    fix points = [7, 9]
    var name = names.cursor()
    var point = points.cursor()
    loop name.advance() && point.advance() {
        print("{name.index()} {name.current()} {point.current()}")
    }

    var text = "width = 42;".cursor()
    fix key = text.take_while(fc(c) { c.is_alpha() })
    text.skip_spaces()
    if text.eat('=') {
        text.skip_spaces()
        fix value = text.take_while(fc(c) { c.is_digit() })
        print("{key}: {value}, then `{text.rest()}` at {text.offset()}")
    }
}
```

prints

```text lending/cursors.out
0 Ann 7
1 Bob 9
width: 42, then `;` at 10
```

| `Cursor<T>`, from `xs.cursor()` | |
|---|---|
| `advance()` | goes to the next element; false if there is none |
| `current()` | lends the element; panics before the first `advance()` and after the end |
| `index()` | the position, -1 at the start; it goes on counting when `advance()` is called after the end |

| `StrCursor`, from `text.cursor()` | |
|---|---|
| `peek()`, `peek_at(n)` | the next character, or the one `n` further, as `char?`, without moving |
| `next()` | the next character as `char?`, and moves past it |
| `eat(c)` | moves past the next character if it is `c`; tells whether it was |
| `take_while(f)` | moves on while `f` is true, and returns what it passed as a `str` |
| `skip_while(f)`, `skip_spaces()` | the same without returning it |
| `at_end()`, `offset()`, `rest()` | whether nothing is left, the position in bytes, what's left as a `str` |

Methods that move the cursor need a `var`.

## Known limits

The compiler refuses some correct programs with generators and views. Its message then starts with `error: ZIR verify:`.
These are the ones you're most likely to meet.

- In a loop over a generator that was given a `Seq`, moving a variable from outside and refilling it. `mem.replace` does
  both in one step.
- A `return` from inside a loop over a `Seq` in some functions that return `T!`. Store the value in a variable, leave
  with `break`, and return it after the loop.
- In a loop over a generator that calls itself and was given a `Seq`: moving a value away and then leaving with `break`.
  Move it after the loop.
- A view type that is an `Error`, passed as an `Error`, in a program that uses tasks.

## What the compiler refuses

| Code | When |
|---|---|
| [E0422](../ERRORS.md#e0422-invalid-use-of-seq-or-lend) | a `Seq` or a `Lend` is stored, returned, or used in another place where it can't be |
| [E0720](../ERRORS.md#e0720-yield-outside-a-lending-function) | `yield` in a function that doesn't return `Lend` or `Seq`, or in a closure or a `defer` |
| [E0721](../ERRORS.md#e0721-a-lending-function-must-yield-exactly-once) | a path through a lending function without a `yield`, or with two |
| [E0722](../ERRORS.md#e0722-yield-in-a-loop-of-a-lending-function) | `yield` in a loop of a lending function |
| [E0723](../ERRORS.md#e0723-failing-after-yield) | a lending function fails after its `yield` |
| [E0724](../ERRORS.md#e0724-wrong-yield-mode) | `yield`, `yield mut` or `yield own` doesn't fit the return type |
| [E0725](../ERRORS.md#e0725-invalid-with) | `with` without a lending call, without `try` where it can fail, with a name for `Lend<void>`, or without one for anything else |
| [E0726](../ERRORS.md#e0726-view-value-in-a-place-that-outlives-it) | a view is put where it could outlive what it borrows |
| [E0727](../ERRORS.md#e0727-view-type-as-a-type-argument) | a view type is a type argument of an ordinary type or function |
| [E0728](../ERRORS.md#e0728-view-leaves-the-place-where-it-is-valid) | a view or another borrow leaves the place where it's valid |
| [E0729](../ERRORS.md#e0729-misplaced-mut-or-own) | `mut` or `own` in a type where it isn't allowed |
| [E0734](../ERRORS.md#e0734-a-lent-value-bound-with-fix) | `fix` or `var` holds a value that is lent |

A second use of a `Seq` is E0703, in [Ownership](ownership.md). E0416 and E0511, for a loop over something that can't be
walked or changed, are in [Control flow](control-flow.md).
