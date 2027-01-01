# Sharing and allocation

A value has one owner, and most programs need nothing else. This chapter is about values that several places keep, and
about where the memory of values comes from.

| You need | Use |
|---|---|
| one owner, and others who look at the value or change it for a while | an ordinary value, with borrows and `mut` |
| the same text in many places | `str`, which is shared already |
| several owners, nobody changes the value | `shared T` |
| several owners who change it, in one task | `shared Cell<T>` |
| several tasks that change it | `shared Mutex<T>`, `shared Atomic<T>` or a channel ([Tasks](tasks.md)) |
| a way back to an owner, as from a child to its parent | `weak T` |

Try the first line first. Often a function only needs to borrow, or a list can own the items and the others keep an
index.

## Text and bytes

The contents of a `str` or a `bytes` never change. So a copy uses the same memory, and so does a slice:

```zex sharing/text_is_shared.zex
import std.text

fc main() {
    fix line = "name=Ann"
    fix copy = line
    fix value = line.slice(5, 8)
    print("{copy} {value}")

    var greeting = "Hello"
    fix before = greeting
    greeting += ", {value}"
    print("{before} | {greeting}")

    var out = text.StrBuilder()
    loop n in 1..=3 { out.add("{n};") }
    print(out.to_str())
}
```

prints

```text sharing/text_is_shared.out
name=Ann Ann
Hello | Hello, Ann
1;2;3;
```

`greeting += ...` puts a new text into the variable. Other variables with the old text keep it. The memory is freed with
the last `str` that uses it, which can be a short slice of a long text. `clone()` doesn't help there, since it shares
too. To build a text out of many pieces, `StrBuilder` from `std.text` adds to one buffer.

## `shared T`

`shared value` moves the value into memory of its own and gives a handle to it. A copy of the handle is another owner of
the same value. The last handle that goes away destroys the value:

```zex sharing/shared_basics.zex
type Settings: Drop {
    host: str
    ports: [int]

    fc drop(mut self) { print("settings dropped") }
}

type Worker {
    name: str
    settings: shared Settings
}

fc make(names: [str]): [Worker] {
    fix settings = shared Settings(host: "localhost", ports: [80, 443])
    var workers: [Worker] = []
    loop name in names { workers.push(Worker(name: name, settings: settings)) }
    workers
}

fc main() {
    var workers = make(["Ann", "Bob"])
    print("{workers[0].name} {workers[0].settings.host}")
    print(workers[1].settings.ports[1])
    workers.remove(0)
    print("one left")
    workers.clear()
    print("none left")
}
```

prints

```text sharing/shared_basics.out
Ann localhost
443
one left
settings dropped
none left
```

Handles are copied without `own`, and copying one takes the same time however large the value is. If the value is in a
variable and has a type that's moved, write `shared own settings`; a field has to be cloned.

Fields, methods and indexing work through the handle as if the value were there. `print` shows the value, and `==`
compares the values, not the handles. For some things the handle isn't enough:

- `shared T` isn't a `T`. A function that takes a `Settings` doesn't accept a `shared Settings`; let it take the handle.
- You can't calculate with a `shared int`, compare it with `<`, or loop over a `shared [T]`. Loop over `list.each()`.
- A pattern doesn't look through it (E0606).
- `m[key]` on a `shared {K: V}` is refused in Zex 0.2.0 with `error: ZIR verify`. Use `m.get(key)`.
- `clone()` on the handle gives another handle. To get a value of your own, clone a field, or write a method that
  returns `self.clone()`.
- A `shared fc` can't be called. Share a record with the function in a field and read the function out of it first, as
  below.

An interface value can be shared as well:

```zex sharing/shared_interface.zex
interface Shape {
    fc area(self): int
}

type Square: Shape {
    side: int

    fc area(self): int { self.side * self.side }
}

type Rule {
    test: fc(int): bool
}

fc main() {
    fix tile: shared Shape = shared Square(side: 3)
    fix floor: [shared Shape] = [tile, tile, shared Square(side: 1)]
    print(floor.each().map(fc(s) { s.area() }).sum())

    fix limit = 10
    fix small = shared Rule(test: own fc(n) { n < limit })
    fix same = small
    fix test = same.test
    print("{test(5)} {test(50)}")
}
```

prints

```text sharing/shared_interface.out
19
true false
```

What several owners can see must not change under them, so the value is read-only, even if the handle is in a `var`:

```zex sharing/shared_is_read_only.zex
type Settings {
    ports: [int]
}

fc main() {
    var settings = shared Settings(ports: [80])
    settings.ports.push(443)
    print(settings.ports)
}
```

is refused:

```text sharing/shared_is_read_only.err
error[E0502]: modification through an immutable value
 --> shared_is_read_only.zex:7:5
  |
7 |     settings.ports.push(443)
  |     ^^^^^^^^^^^^^^ `push` changes `settings.ports`: `settings` is `shared`, and its contents are read-only
  = help: to change shared contents, share a `Cell`: `shared Cell(value)`, then `.edit()` or `.set(...)`
error: could not compile: 1 error
```

A `var` with a handle can get another handle. That doesn't affect the other owners.

## `Cell<T>`

A `Cell` holds a value that can be changed through a borrow for reading, and so also behind `shared`. The compiler's
checks for overlapping borrows don't see into it. The cell does them while the program runs.

```zex sharing/cell_basics.zex
type Cart {
    items: [str]
    cents: int
}

fc add(cart: shared Cell<Cart>, item: str, cents: int) {
    with c = cart.edit() {
        c.items.push(item)
        c.cents += cents
    }
}

fc main() {
    fix cart = shared Cell(Cart(items: [], cents: 0))
    fix till = cart
    add(cart, "tea", 450)
    add(cart, "milk", 120)
    cart.edit().cents -= 70
    print(till.read().cents)
    print(till.read().items.join(", "))

    fix clicks = Cell(0)
    fix click = fc() { clicks.set(clicks.get() + 1) }
    click()
    click()
    print(clicks.get())
}
```

prints

```text sharing/cell_basics.out
500
tea, milk
2
```

| Method | |
|---|---|
| `Cell(value)` | makes a cell, and moves the value into it |
| `get()` | a copy of the value; only for types that are copied |
| `set(value)` | puts in a new value and destroys the old one |
| `read()` | lends the value for reading |
| `edit()` | lends the value for changing |

`read` and `edit` lend like any [lending function](lending.md): use the result directly, or with `with`. To change a
number in a cell, write `c.set(c.get() + 1)`, since `c.edit() += 1` isn't allowed. Many `read()`s can be going on at
once, and `get()` counts as one, but an `edit()` or a `set()` must be alone. Otherwise the program panics:

```zex sharing/cell_twice.zex
fc main() {
    fix names = Cell(["Ann", "Bob"])
    print(names.read().len())
    loop name in names.read() {
        if name == "Bob" { names.edit().push("Bobby") }
    }
}
```

prints

```text sharing/cell_twice.out
2
```

and then ends with

```text sharing/cell_twice.panic
panic: Cell already borrowed: `edit()` while a `read()` is in progress
  at cell_twice.zex:5:28
```

Such a panic often comes from a function called inside a `with`, which uses the same cell. Keep these blocks short: take
out what you need, leave the block, then call other code.

A cell is moved, not copied. It has no `clone()` and no `==`, and can't be printed by itself, and a type with a `Cell`
in a field can't be `Copy` or cloned. It isn't `Send`, so it can't go to another task or be a `static`
([Tasks](tasks.md)).

In a few places a borrow makes a copy behind the scenes. A change to a cell in that copy would be lost, so those are
refused:

```zex sharing/cell_in_a_copy.zex
type Counter {
    hits: Cell<int>
}

fc hit(counter: Counter?) {
    if counter != none { counter.hits.set(counter.hits.get() + 1) }
}

fc main() {
    fix counter = Counter(hits: Cell(0))
    hit(counter)
    print(counter.hits.get())
}
```

is refused:

```text sharing/cell_in_a_copy.err
error[E0735]: a value with a `Cell` lent in a copy
  --> cell_in_a_copy.zex:11:9
   |
11 |     hit(counter)
   |         ^^^^^^^ cannot lend `counter` as `Counter?`: it holds a `Cell`
   = note: a `Counter` becomes a `Counter?` by copying it, and changes of the `Cell` in the copy would be lost
   = help: store it as a `Counter?` from the start, move it with `own`, or let the function take a `Counter`
error: could not compile: 1 error
```

The same goes for keeping a whole pair with a cell in it: write `loop (key, cell) in map` and
`loop (i, cell) in list.enumerate()`, with a name for each part.

## `weak T`

If two values keep each other with `shared`, neither count ever gets to zero, and both stay in memory until the program
ends. Their `drop` doesn't run. Zex has nothing that looks for such cycles. Decide which direction owns, and make the
other one `weak`:

```zex sharing/weak_parent.zex
type Folder: Drop {
    name: str
    parent: weak Folder?
    children: Cell<[shared Folder]>

    fc drop(mut self) { print("drop {self.name}") }
}

fc add(parent: shared Folder, name: str): shared Folder {
    fix child = shared Folder(name: name, parent: parent.weak(), children: Cell([]))
    parent.children.edit().push(child)
    child
}

fc path(folder: shared Folder): str {
    fix link = folder.parent else { return folder.name }
    fix parent = link.get() else { return folder.name }
    "{path(parent)}/{folder.name}"
}

fc main() {
    fix home = shared Folder(name: "home", parent: none, children: Cell([]))
    fix music = add(add(home, "ann"), "music")
    print(path(music))
}
```

prints

```text sharing/weak_parent.out
home/ann/music
drop home
drop ann
drop music
```

`handle.weak()` makes a weak handle, which doesn't keep the value alive. `get()` gives a `shared T?`, and that's `none`
once the value is gone:

```zex sharing/weak_ends.zex
fc main() {
    var latest = (shared "nothing").weak()
    print(latest.get() == none)
    {
        fix page = shared "page one"
        latest = page.weak()
        print(latest.get() else shared "gone")
    }
    print(latest.get() else shared "gone")
}
```

prints

```text sharing/weak_ends.out
true
page one
gone
```

Weak handles are copied like shared ones. There's no weak handle that points to nothing from the start; use a `weak T?`
with `none`, as in `parent`. They can't be printed or compared.

## A refusal behind `shared`

The compiler checks borrows twice. The second check doesn't know what a function or an interface value behind a `shared`
holds, and refuses to have such a handle read out of a borrowed place and then stored in another or returned:

```zex sharing/function_behind_shared.zex
type Rule {
    test: fc(int): bool
}

type Rules {
    all: [shared Rule]
    active: [shared Rule]

    fc activate(mut self, i: int) {
        self.active.push(self.all[i])
    }
}

fc main() {
    var rules = Rules(all: [shared Rule(test: own fc(n) { n > 0 })], active: [])
    rules.activate(0)
    print(rules.active.len())
}
```

is refused:

```text sharing/function_behind_shared.err
error[E0737]: a borrow counted behind `shared` or `weak`
  --> function_behind_shared.zex:10:9
   |
10 |         self.active.push(self.all[i])
   |         ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ in `Rules.activate`: a value that borrows what `self` points to goes into memory that others may own too (behind `shared`, `weak`, raw memory, an interface value or a global)
   = note: the second check of borrows counts what is behind a `shared` or a `weak` as holding a borrow unless it knows that it holds none, and what goes into memory that others may own too as kept for ever; without those rules it finds nothing wrong in this program
   = help: give the handle itself to the code that needs what is behind it, by value (`fc run(reg: shared Cell<T>)`), and read the value out there, instead of reading it out of memory reached through a borrow (`self`, a parameter without `own`, a `with`); see `zex explain E0737`
error: could not compile: 1 error
```

Nothing is wrong with this program. Let the caller read the handle, and pass it by itself:

```zex sharing/function_by_value.zex
type Rule {
    test: fc(int): bool
}

type Rules {
    all: [shared Rule]
    active: [shared Rule]

    fc activate(mut self, rule: shared Rule) {
        self.active.push(rule)
    }
}

fc main() {
    var rules = Rules(all: [shared Rule(test: own fc(n) { n > 0 })], active: [])
    rules.activate(rules.all[0])
    print(rules.active.len())
}
```

prints

```text sharing/function_by_value.out
1
```

Handles to values without functions and interface values aren't affected.

## Allocators

Lists, maps, text and shared values need memory. They get it from the current allocator, which is the heap unless you
choose another one. You can write whole programs without this. Another allocator is of use when a piece of work makes
many values and drops them all at the end, or when you want to count memory or limit it.

These are in `std.mem`:

| Allocator | |
|---|---|
| `mem.heap()` | the default |
| `mem.Arena(inner, chunk: 64kb)` | puts blocks one behind the other, and frees them all together |
| `mem.Pool<T>(inner)` | for many blocks of the size of a `T`; larger ones come from `inner` |
| `mem.Tracking(inner)` | passes everything on to `inner` and counts it |
| `mem.FixedBuffer(mut buffer)` | uses a `[u8; n]` that you give it, and nothing else |

`inner` is where the allocator gets its own memory. It can be any of the first four. Give it a name first,
`fix t = mem.Tracking(mem.heap())` and then `mem.Arena(t)`. Written in one expression, the inner one ends too early and
prints a false warning about memory that is still in use.

`with allocator(a) { ... }` makes `a` the current allocator while the block runs, also in the functions called from it:

```zex sharing/arena.zex
import std.mem

fc lines(count: int): [str] {
    var all: [str] = []
    loop i in 0..count { all.push("line {i}") }
    all
}

fc main() {
    fix arena = mem.Arena(mem.heap())
    fix last = with allocator(arena) {
        fix all = lines(100)
        print("{all.len()} lines, {arena.blocks()} blocks")
        all[99]
    }
    print("{last}, {arena.blocks()} blocks")
}
```

prints

```text sharing/arena.out
100 lines, 101 blocks
line 99, 0 blocks
```

The value of the block may leave it. It's copied to the allocator outside where needed, and so is a value that leaves
with `return` or `fail`. `blocks()` is the number of blocks in use.

Some details:

- Every block goes back to the allocator it came from. A list also grows with the allocator it started with, whichever
  is current at that time. An empty `[]` or `{}` has no memory yet, and takes the allocator that's current when it first
  needs some.
- A generator or lending function that sets an allocator sets it for its own code. The caller's loop or `with` block
  keeps the caller's.
- A new task starts with the heap.
- In an arena, `shared` values don't go into the arena, but to the allocator around it.

`List<T>.in(a)`, `Map<K, V>.in(a)` and `Set<T>.in(a)` make an empty collection that uses `a` from the start:

```zex sharing/collection_in.zex
import std.mem

fc main() {
    fix arena = mem.Arena(mem.heap())
    var seen = Set<int>.in(arena)
    print(arena.blocks())
    seen.add(7)
    print(arena.blocks())
    seen.clear()
    seen = Set<int>()
    print(arena.blocks())
}
```

prints

```text sharing/collection_in.out
1
1
0
```

### Values that stay behind in an arena

An arena can only free its memory when none of its blocks is in use. If you store something from inside the block in a
variable outside, the value stays valid, and the arena's memory stays too, until that value is gone. The program is
correct but uses more memory than you'd expect. In a debug build you get a warning, and under `zex test` the test fails:

```zex sharing/arena_escape.zex
import std.mem

test "keep a log" {
    fix arena = mem.Arena(mem.heap())
    var log: [str] = []
    with allocator(arena) {
        loop i in 1..=3 { log.push("entry {i}") }
    }
    assert_eq(log.len(), 3)
}
```

fails with

```text sharing/arena_escape.fails
FAIL  arena_escape :: keep a log
      values outlive the region they are in, so it stays in memory: 4 blocks
        4 blocks, 141 bytes, made at arena_escape.zex:7
        = help: give what stays memory of its own, in `with allocator(mem.heap())`: `mem.rehome(own v)` or `v.clone()`
      at arena_escape.zex:3:6
0 passed, 1 failed, 0 skipped
```

One of the four blocks is the list itself. It was empty before, so it took its memory from the arena. To keep a value,
make the heap current and copy it. `mem.rehome(own value)` gives the value back with all its memory from the current
allocator, and copies only what isn't there already. `clone()` works too:

```zex sharing/arena_kept.zex
import std.mem

fc main() {
    fix arena = mem.Arena(mem.heap())
    var log: [str] = []
    with allocator(arena) {
        loop i in 1..=3 {
            fix entry = "entry {i}"
            with allocator(mem.heap()) { log.push(mem.rehome(entry)) }
        }
    }
    print("{log.len()} entries, {arena.blocks()} blocks")
}
```

prints

```text sharing/arena_kept.out
3 entries, 0 blocks
```

An arena reuses its memory at the end of `with allocator(arena)`, if nothing is left in it, so one arena can serve many
rounds of a loop. `arena.reset()` does the same when you used `.in(arena)`; it needs a `var`. Until then, a freed block
inside an arena isn't used again. A list that keeps growing, or a map whose keys come and go, leaves its old blocks
there. Give such a collection the heap.

### Counting and limiting

`mem.Tracking` counts what's in use with `blocks()` and `bytes()`. `total()` is the number of blocks made so far, and
`peak()` the most bytes that were in use at one time:

```zex sharing/tracking.zex
import std.mem

fc main() {
    fix memory = mem.Tracking(mem.heap())
    with allocator(memory) {
        fix names = ["Ann", "Bob"]
        fix copy = names.clone()
        fix handle = shared own copy
        fix other = handle
        print("{names.len() + other.len()} names, {memory.blocks()} blocks")
    }
    print("{memory.blocks()} blocks, {memory.bytes()} bytes")
}
```

prints

```text sharing/tracking.out
4 names, 3 blocks
0 blocks, 0 bytes
```

If blocks are still in use when a `Tracking` is dropped, it says so on stderr, with the lines that made them. That's a
way to find cycles.

A `FixedBuffer` never asks for more memory. `left()` tells how many bytes remain. Since the buffer is a borrowed array,
no block may stay in it after the `with`. The value of the block is copied out as usual, but if anything else remains,
the program is aborted with a message that names the line which made the last block. For the same reason it can't be
used with `.in`:

```zex sharing/no_block_stays.zex
import std.mem

fc main() {
    var room: [u8; 256] = [0; 256]
    fix buffer = mem.FixedBuffer(mut room)
    var numbers = List<int>.in(buffer)
    numbers.push(1)
}
```

is refused:

```text sharing/no_block_stays.err
error[E0736]: an allocator that cannot keep blocks
 --> no_block_stays.zex:6:19
  |
6 |     var numbers = List<int>.in(buffer)
  |                   ^^^^^^^^^^^^^^^^^^^^ blocks cannot stay with an allocator of type `FixedBuffer`
  = help: only `mem.heap()`, `mem.Arena`, `mem.Pool` and `mem.Tracking` stay as long as their blocks; write `with allocator(a) { ... }`
error: could not compile: 1 error
```

### Running out of memory

When an allocator has no memory left, the program panics with `out of memory`. Code that wants to handle this itself
uses the methods that return an error, `mem.OutOfMemory`:

| | |
|---|---|
| `List<T>`, `Map<K, V>`, `Set<T>` | `try_with_capacity(n)`, called on the type; `try_reserve(n)` |
| list | `try_push(value)`, `try_insert(i, value)` |
| map | `try_set(key, value)` |
| set | `try_add(value)` |
| `str` | `try_concat(other)` |

```zex sharing/fixed_buffer.zex
import std.mem

fc main() {
    var room: [u8; 256] = [0; 256]
    fix buffer = mem.FixedBuffer(mut room)
    with allocator(buffer) {
        var numbers: [int] = []
        loop i in 0..1000 {
            numbers.try_push(i) else {
                print(err.message())
                break
            }
        }
        print(numbers.len() < 1000)
    }
}
```

prints

```text sharing/fixed_buffer.out
out of memory
true
```

### Your own allocator

A type can implement `mem.Allocator`. It's an `unsafe interface` ([Unsafe code](unsafe.md)), because everything that
uses memory relies on it:

```text
unsafe interface Allocator {
    fc alloc(self, size: usize, align: usize): *u8
    unsafe fc resize(self, ptr: *u8, old: usize, new: usize, align: usize): bool
    unsafe fc free(self, ptr: *u8, size: usize, align: usize)
}
```

`alloc` returns `size` bytes that nobody else uses, at an address that's a multiple of `align`, or null if it can't.
`resize` changes a block where it is and returns true, or leaves it alone and returns false. `free` gets the size and
alignment the block was made with.

```zex sharing/own_allocator.zex
import core.ptr

import std.mem

type Limited: unsafe mem.Allocator {
    left: Cell<int>

    fc alloc(self, size: usize, align: usize): *u8 {
        fix bytes = size.to_int()
        if bytes > self.left.get() { return ptr.null<u8>() }
        self.left.set(self.left.get() - bytes)
        mem.heap().alloc(size, align)
    }

    unsafe fc resize(self, _block: *u8, _old: usize, _new: usize, _align: usize): bool { false }

    unsafe fc free(self, block: *u8, size: usize, align: usize) {
        self.left.set(self.left.get() + size.to_int())
        // SAFETY: the block came from the heap, with this size
        unsafe { mem.heap().free(block, size, align) }
    }
}

fc main() {
    fix limited = Limited(left: Cell(10_000))
    with allocator(limited) {
        fix small = List<u8>.try_with_capacity(5_000) else { return }
        print("{small.len()} {limited.left.get() < 10_000}")
        fix large = List<u8>.try_with_capacity(50_000) else {
            print(err.message())
            return
        }
        print(large.len())
    }
}
```

prints

```text sharing/own_allocator.out
0 true
out of memory
```

Using such an allocator with `with allocator(...)` needs no `unsafe`. As with a `FixedBuffer`, no block may stay after
the `with`, and `.in` isn't possible. The three methods must not allocate from the current allocator, which is usually
the allocator itself, and must not wait for anything, such as a lock, a channel or `sleep`. In a program with tasks or
threads, calls through one `with` don't overlap, but calls through two can, so the type has to protect what it changes
with an `Atomic`.

## What the compiler refuses

| Code | When |
|---|---|
| [E0735](../ERRORS.md#e0735-a-value-with-a-cell-lent-in-a-copy) | a value with a `Cell` in it would be copied for a borrow |
| [E0736](../ERRORS.md#e0736-an-allocator-that-cannot-keep-blocks) | `.in` or an `inner` with an allocator that can't keep blocks |
| [E0737](../ERRORS.md#e0737-a-borrow-counted-behind-shared-or-weak) | the second check can't tell what a handle behind `shared` or `weak` holds |

A change to a shared value is E0502, in [Bindings](bindings.md), and `shared x` without `own` is E0507, in
[Functions](functions.md).
