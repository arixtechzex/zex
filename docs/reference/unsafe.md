# Unsafe code and C

Some things the compiler can't check: whether an address is valid, or what a C function does with it. This chapter
covers the `unsafe` blocks where such things are allowed, raw pointers, calling C and being called from it, the layout
of records in memory, and `static`.

Most programs need none of this except `static`. Lists, strings and `shared` values are made for safe code.

## `unsafe`

```text
unsafe { ... }
unsafe fc name(...): T { ... }
```

An `unsafe` block is an expression with the value of its last line. An `unsafe fc` is a function that asks something of
its caller that can't be written in its types, so calling it needs `unsafe`. Its own body counts as an `unsafe` block.

```zex unsafe/blocks.zex
import core.ptr

/// `p` must point to at least `count` values.
unsafe fc sum(p: *int, count: int): int {
    var total = 0
    loop i in 0..count { total += p.offset(i.to_isize()).read() }
    total
}

fc total_of(prices: [int]): int {
    // SAFETY: the list holds `len()` values and isn't changed meanwhile
    unsafe { sum(prices.ptr(), prices.len()) }
}

fc main() {
    print(total_of([20, 5, 12]))
}
```

prints

```text unsafe/blocks.out
37
```

These operations are only allowed there:

- calling an `unsafe fc`, which includes reading and writing through a raw pointer;
- calling a C function, or an `extern fc` pointer;
- using a `static var` in any way.

```zex unsafe/needed.zex
import core.ptr

fc main() {
    var count = 1
    fix p = ptr.of(mut count)
    print(p.is_null())
    print(p.read())
}
```

is refused. Asking whether a pointer is null is safe, reading from it isn't:

```text unsafe/needed.err
error[E0740]: an unsafe operation outside `unsafe`
 --> needed.zex:7:11
  |
7 |     print(p.read())
  |           ^^^^^^^^ calling the `unsafe fc` `read` needs `unsafe`
  = help: put it in `unsafe { ... }` with a comment `// SAFETY: ...`
error: could not compile: 1 error
```

### What stays checked

`unsafe` turns nothing off. Types, ownership, borrows, `where` conditions, integer overflow and index checks work as
everywhere else:

```zex unsafe/still_checked.zex
fc main() {
    fix prices = [20, 5, 12]
    fix i = prices.len()
    // SAFETY: nothing here needs `unsafe`
    print(unsafe { prices[i] })
}
```

```text unsafe/still_checked.panic
panic: index out of range: index 3, length 3
  at still_checked.zex:5:20
```

What changes is that you now answer for what the compiler can't see. It relies on two rules that a raw pointer, a
`static var` or a C function can break:

- While something is borrowed with `mut`, nobody else reads or writes it.
- While something is borrowed for reading, nobody writes it, except for what is in a `Cell`, an `Atomic` or a type of
  `std.sync`.

Breaking one of them, using memory that is gone, or reading beyond the end of a block is undefined behavior. The program
may crash without a message, give wrong results, or seem to work.

By convention each `unsafe` block has a comment that starts with `// SAFETY:` and says why the code in it is right. It
stands on the same line or right above. `zex check --strict` warns when it's missing (W0004).

An `unsafe fc` can't be used as a function value (E0741), since whoever calls the value wouldn't know. Wrap it in a
closure: `fc(p: *int) { unsafe { peek(p) } }`.

A package can do without: with `unsafe = "deny"` in the `[package]` table of `zex.toml`, every `unsafe` in it is an
error.

```toml unsafe/denied/zex.toml
[package]
name = "denied"
version = "0.1.0"
unsafe = "deny"
```

```zex unsafe/denied/src/main.zex
fc main() {
    fix name = "ann"
    print(unsafe { name.ptr().read() })
}
```

is refused:

```text unsafe/denied.err
error[E0746]: `unsafe` denied by the package
 --> denied/src/main.zex:3:11
  |
3 |     print(unsafe { name.ptr().read() })
  |           ^^^^^^ this package sets `unsafe = "deny"` in zex.toml
error: could not compile: 1 error
```

### Unsafe interfaces

An interface that safe code relies on in a way the compiler can't check is declared `unsafe interface`. A type that
implements it writes `unsafe` before its name, as a promise that it keeps what the interface asks for:

```zex unsafe/interface.zex
unsafe interface Bytes {
    fc len(self): int
    /// `i` must be in `0..len()`.
    unsafe fc at(self, i: int): u8
}

type Name: unsafe Bytes {
    text: str

    fc len(self): int { self.text.len() }
    unsafe fc at(self, i: int): u8 { self.text.ptr().offset(i.to_isize()).read() }
}

fc sum(b: Bytes): int {
    var total = 0
    // SAFETY: `i` stays below `len()`
    loop i in 0..b.len() { total += unsafe { b.at(i) }.to_int() }
    total
}

fc main() {
    print(sum(Name(text: "abc")))
}
```

prints

```text unsafe/interface.out
294
```

A method of any interface can be an `unsafe fc`. Calling it needs `unsafe`, also through an interface value or a type
parameter. A type may implement it as a safe `fc`, but not the other way round. An interface that extends an
`unsafe interface` must be one too, and `unsafe` before an ordinary interface is an error (E0749).

`Send` is an `unsafe interface`. `type Handle: unsafe Send { ... }` lets values with a raw pointer go to another task
([Tasks](tasks.md)). So is `mem.Allocator` ([Sharing and allocation](sharing.md)).

## Raw pointers

`*T` is an address where a `T` may be. It can be null, it owns nothing, and the compiler doesn't follow what it points
to. Copying it copies the address. It isn't `Send`. The functions `ptr.null` and so on need `import core.ptr`.

```zex unsafe/pointers.zex
import core.ptr

type Shelf {
    books: int
    label: str
}

fc main() {
    var count = 5
    fix p = ptr.of(mut count)
    // SAFETY: `count` lives to the end of `main`
    unsafe { p.write(p.read() + 1) }
    print("{count} {p == ptr.of(mut count)} {p.is_null()}")

    var shelf = Shelf(books: 3, label: "new")
    fix s = ptr.of(mut shelf)
    // SAFETY: `shelf` lives to the end of `main`
    unsafe {
        s.deref().books += 4
        s.deref().label = "old"
        with it = s.deref() { it.books *= 2 }
    }
    print("{shelf.books} {shelf.label}")

    fix row: [u16; 3] = [10, 20, 30]
    fix first = row.ptr()
    fix last = first.offset(2)
    print("{last.addr() - first.addr()} bytes apart")
    // SAFETY: both point into `row`
    unsafe { print("{first.read()} {last.read()}") }
}
```

prints

```text unsafe/pointers.out
6 true false
14 old
4 bytes apart
10 30
```

Getting and moving pointers is safe:

| Operation | Result |
|---|---|
| `ptr.of(mut x)` | the address of a variable, a field or an element; `x` must be a `var` |
| `xs.ptr()` | the address of the first element of a list or array, or the first byte of a `str` |
| `ptr.null<T>()`, `p.is_null()` | the null pointer, and whether `p` is it |
| `p == q`, `p != q` | whether the addresses are equal; there's no `<` |
| `p.offset(n)` | `n` elements further, not bytes; `n` is an `isize` and can be negative |
| `p.cast<U>()` | the same address as a `*U` |
| `p.addr()`, `ptr.from_addr<T>(n)` | to a `usize` and back |

Using what's there needs `unsafe`:

| Operation | What it does |
|---|---|
| `p.read()` | copies the bytes out as a `T` |
| `p.write(v)` | stores `v` without dropping the old value |
| `p.deref()` | the place itself, to use directly or in a `with` |
| `p.read_volatile()`, `p.write_volatile(v)` | the same as `read` and `write`, but the access is never left out or merged with another |

`p.deref().field = v` changes one field. To replace the whole value use `write`, since `p.deref() = v` isn't allowed.

`read` and `write` don't care about ownership. After `p.read()` of a type that is moved, such as a list, there are two
values with the same memory, and both will be freed. Either write something else to the place without dropping what was
there, or don't use `read` for such types. `write` over a list leaks the old one.

A pointer from `ptr.of` is valid only as long as the variable is. One from `xs.ptr()` is valid until the list is
changed, because `push` may move the elements. Reading through a null pointer ends the program with a signal, not with a
panic, and what it printed just before may be lost. The pointer of an empty list isn't null. A pointer can't be printed,
but its `addr()` can.

`std.mem` has functions for memory as bytes. The last four need `unsafe`:

| Function | What it does |
|---|---|
| `mem.size_of<T>()`, `mem.align_of<T>()` | size and alignment in bytes, as a `usize` |
| `mem.copy(to, from, n)` | copies `n` elements, not bytes; the two ranges may overlap |
| `mem.set(p, byte, n)` | sets every byte of `n` elements |
| `mem.transmute<T, U>(v)` | the bytes of `v` as a `U` of the same size |
| `mem.zeroed<T>()` | a `T` whose bytes are all zero |

```zex unsafe/bytes.zex
import core.ptr

import std.mem

fc main() {
    var word: u32 = 0x01020304
    fix p = ptr.of(mut word).cast<u8>()
    // SAFETY: a `u32` has four bytes, and any byte is a valid `u8`
    unsafe {
        print("{p.read()} {p.offset(3).read()}")
        mem.set(p.offset(2), 0, 2)
    }
    print("{word:x}")
    // SAFETY: both types have 8 bytes, and every pattern of them is a number
    print("{unsafe { mem.transmute<f64, u64>(1.0) }:x}")

    var row: [int; 4] = [1, 2, 3, 4]
    fix from = row.ptr()
    // SAFETY: elements 0 to 3 exist
    unsafe { mem.copy(from.offset(1), from, 3) }
    print(row)
}
```

prints

```text unsafe/bytes.out
4 1
304
3ff0000000000000
[1, 1, 2, 3]
```

The first line shows that the lowest byte comes first, which is so on every system that Zex 0.2.0 has a package for.

## Calling C

```text
extern "C" fc name(a: T, b: U): R

extern "C" {
    type Name
    fc name(...): R
}
```

A function without a body after `extern "C"` is one that exists elsewhere, under exactly this name. The block form holds
any number of them. The declaration has to agree with the C header; nothing compares the two. `"C"` is the only
convention there is. A call needs `unsafe`.

```zex unsafe/c_calls.zex
import std.c.{c_char, c_int}

extern "C" {
    fc abs(n: c_int): c_int
    fc strlen(s: *c_char): usize
    fc snprintf(to: *c_char, size: usize, format: *c_char, ...): c_int
}

fc main() {
    fix change = -12
    // SAFETY: any number but the smallest is fine for `abs`
    print(unsafe { abs(change.to_i32()) })

    var line: [c_char; 32] = [0; 32]
    // SAFETY: `snprintf` writes at most 32 bytes, with a zero at the end
    unsafe {
        fix n = snprintf(line.ptr(), 32, c"%d items, %.2f", 3.to_i32(), 4.5)
        print("{n} bytes: {str.from_cstr(line.ptr()) else "?"}")
        print(strlen(c"tea"))
    }
}
```

prints

```text unsafe/c_calls.out
12
13 bytes: 3 items, 4.50
3
```

The functions of the C library, such as those above, are always there. The types of C are in `std.c`:

| `std.c` | Is |
|---|---|
| `c_char` | `i8`, but `u8` on Linux on ARM64 |
| `c_schar`, `c_uchar` | `i8`, `u8` |
| `c_short`, `c_ushort` | `i16`, `u16` |
| `c_int`, `c_uint` | `i32`, `u32` |
| `c_long`, `c_ulong` | `i64`, `u64` on macOS and Linux |
| `c_longlong`, `c_ulonglong` | `i64`, `u64` |
| `c_float`, `c_double` | `f32`, `f64` |
| `c_void` | only behind a pointer: `*c_void` is `void *` |

They're other names for the Zex types, not types of their own, and `usize` and `isize` fit `size_t` and `ptrdiff_t`. An
`int` isn't a `c_int`: convert it with `to_i32()`, which panics when the number is too large.

Only some types can cross to C:

- numbers and `bool`;
- raw pointers and `extern fc` pointers;
- records with `@repr(c)` whose fields can cross, including fixed arrays;
- sum types without data that have `@repr(c_int)` or another integer type.

```zex unsafe/c_type.zex
import std.c.{c_int}

type Point {
    x: c_int
    y: c_int
}

extern "C" {
    fc puts(text: str): c_int
    fc draw(at: Point)
}

fc main() {}
```

is refused:

```text unsafe/c_type.err
error[E0742]: a type that cannot cross to C
 --> c_type.zex:9:19
  |
9 |     fc puts(text: str): c_int
  |                   ^^^ str cannot cross to C: it is not a type of C
  = help: numbers, `bool`, raw pointers, `extern fc`, `@repr(c)` records and choices with `@repr(c_int)` can
error[E0742]: a type that cannot cross to C
  --> c_type.zex:10:17
   |
10 |     fc draw(at: Point)
   |                 ^^^^^ Point cannot cross to C: it has no `@repr(c)`
   = help: numbers, `bool`, raw pointers, `extern fc`, `@repr(c)` records and choices with `@repr(c_int)` can
error: could not compile: 2 errors
```

An array as a parameter is refused, too, since C passes the address of its first element: declare `*T` and pass
`row.ptr()`. A C function has no type parameters, no default values and no `mut` or `own` (E0743).

### Variable arguments

`...` as the last parameter stands for any number of arguments, as in `snprintf` above. There has to be at least one
parameter before it. Numbers, `bool` and pointers can be passed. The types aren't compared with the format string, so a
wrong one is undefined behavior: a plain Zex `int` has 64 bits and needs `%lld`, and `%d` needs a `c_int`. Functions
written in Zex can't have `...`.

### Strings

C strings end with a zero byte, a `str` doesn't. There are three ways across:

- `c"text"` is a literal of type `*c_char`.
- `s.to_cstr()` copies a `str` into a `CString`, and `ptr()` of that gives the `*c_char`. The pointer is valid as long
  as the `CString` is, so keep it in a variable when C holds on to it. A string with a zero byte inside is a panic.
- `str.from_cstr(p)`, an `unsafe fc`, copies a C string into a `str`. It fails when the bytes aren't UTF-8. `p` must not
  be null.

```zex unsafe/c_strings.zex
import std.c.{c_char, c_int}

extern "C" fc atoi(s: *c_char): c_int

fc to_number(text: str): int {
    fix c = text.to_cstr()
    // SAFETY: `c` ends with a zero byte and lives until after the call
    unsafe { atoi(c.ptr()) }.to_int()
}

fc read(bytes: [u8; 3]): str! {
    // SAFETY: the callers put a zero byte at the end
    unsafe { str.from_cstr(bytes.ptr().cast<c_char>()) }
}

fc main() {
    print(to_number("42") + 1)
    print(read([79, 75, 0]) else err.message())
    print(read([255, 254, 0]) else err.message())
}
```

prints

```text unsafe/c_strings.out
43
OK
bytes are not valid UTF-8
```

In a `c"..."` literal of 0.2.0 a backslash only means that the next character is taken as it is. `\"` and `\\` work, but
`\n` is the letter `n`, not a line end. Braces have no special meaning.

```zex unsafe/c_escapes.zex
import std.c.{c_char}

// SAFETY: the callers give a literal
fc text(s: *c_char): str { unsafe { str.from_cstr(s) } else "?" }

fc main() {
    print(text(c"say \"hi\" {5}"))
    print(text(c"one\ntwo"))
}
```

prints

```text unsafe/c_escapes.out
say "hi" {5}
onentwo
```

For a string with a line end, use `"one\ntwo".to_cstr()`.

### Records and opaque types

A record can be passed and returned by value if it's declared `@repr(c)`, which gives it the layout C uses:

```zex unsafe/c_record.zex
import std.c.{c_int}

@repr(c)
type Division {
    quot: c_int
    rem: c_int
}

extern "C" fc div(a: c_int, b: c_int): Division

fc main() {
    // SAFETY: the divisor isn't zero
    fix d = unsafe { div(17, 5) }
    print("{d.quot} rest {d.rem}")
}
```

prints

```text unsafe/c_record.out
3 rest 2
```

When a library keeps the inside of a type to itself, declare it with `type` in the `extern` block. It has no known size,
so it can only be used behind a pointer (E0747):

```zex unsafe/opaque.zex
import std.c.{c_char, c_int, c_long}

extern "C" {
    type FILE
    fc tmpfile(): *FILE
    fc fputs(text: *c_char, to: *FILE): c_int
    fc ftell(file: *FILE): c_long
    fc fclose(file: *FILE): c_int
}

fc main() {
    // SAFETY: `file` is checked, and not used after `fclose`
    unsafe {
        fix file = tmpfile()
        if file.is_null() { panic("no temporary file") }
        fix _written = fputs(c"bread, milk", file)
        print("{ftell(file)} bytes")
        fix _closed = fclose(file)
    }
}
```

prints

```text unsafe/opaque.out
11 bytes
```

Put `pub` before a function or type in the block to use it from other modules. A variable of C, such as `errno`, can't
be declared.

### Functions for C to call

A function with a body after `extern "C"` is written in Zex and follows the C conventions. In Zex it's called like any
other, without `unsafe`. Its name can be passed where a C function pointer is expected. That type is written
`extern fc(A, B): R`:

```zex unsafe/callback.zex
import std.c.{c_int, c_void}
import std.mem

extern "C" fc qsort(
    base: *c_void,
    count: usize,
    size: usize,
    compare: extern fc(*c_int, *c_int): c_int,
)

extern "C" fc by_size(a: *c_int, b: *c_int): c_int {
    // SAFETY: `qsort` passes pointers to two elements
    fix (x, y) = unsafe { (a.read(), b.read()) }
    if x < y { -1 } else if x > y { 1 } else { 0 }
}

fc main() {
    var prices: [c_int; 4] = [20, 5, 12, -1]
    // SAFETY: count and size are those of `prices`
    unsafe { qsort(prices.ptr().cast<c_void>(), 4, mem.size_of<c_int>(), by_size) }
    print(prices)
}
```

prints

```text unsafe/callback.out
[-1, 5, 12, 20]
```

An `extern fc` pointer is an address and nothing more. A closure can't become one, because C has no place for what it
captured. Ordinary functions can't either, only `extern "C"` ones. Calling through such a pointer needs `unsafe`.

`@export("name")` before the function gives it a name that C code can call directly:

```zex unsafe/with_c/src/main.zex
import std.c.{c_int}

extern "C" fc measure(width: c_int, height: c_int): c_int

@export("note_area")
extern "C" fc note(area: c_int): c_int {
    print("noted {area}")
    area + 1
}

fc main() {
    // SAFETY: `measure` only computes and calls `note_area`
    print(unsafe { measure(3, 4) })
}
```

With this C file

```c unsafe/with_c/c/area.c
int note_area(int area);

int measure(int width, int height) {
    return note_area(width * height);
}
```

which `zex.toml` names

```toml unsafe/with_c/zex.toml
[package]
name = "with_c"
version = "0.1.0"

[link]
c_sources = ["c/area.c"]
```

it prints

```text unsafe/with_c.out
noted 12
13
```

A panic can't pass through C. If one leaves a function that C called, the program ends with exit code 101 after the
message and the line `abort: a panic cannot pass through C`. The function itself cleans up after itself first, but
nothing of its callers does, neither the C code nor the Zex code before it.

C code built with `clang -fsanitize=function`, `-fsanitize=cfi-icall` or `-fsanitize=kcfi` compares the types of
functions it calls through pointers. It may report or stop at a Zex function, even if the call is right, because this
release writes some types differently from a C program, for example without `const`. Ordinary builds aren't affected.

### Linking a library

`@link("m")` before an `extern "C"` function or block links the C library `m`. One declaration takes one `@link`. The
table `[link]` in `zex.toml` does the same for the whole package:

| Key | Meaning |
|---|---|
| `libs` | names of libraries, as in `["sqlite3"]` |
| `c_sources` | C files that are compiled and linked with the package |
| `c_include` | directories for `#include` in those files |

For `libs = ["sqlite3"]`, `zex` looks for the library in the directories of the environment variable `ZEX_LIB_DIRS`, and
then, in this release, where the C compiler of the system has its libraries. If it isn't there, the build stops with
E1102. A function that no library has is only noticed when the program is linked, and then the message comes from the
linker; `zex check` doesn't find it.

`zex bindgen file.h` reads a C header and prints the Zex declarations for it, which you save as a module of your
package. It translates functions, records, enums and simple constants, writes a comment for each thing it can't
translate, and makes no safe wrappers.

### C and tasks

A C function that blocks also blocks the thread it's called on, and with it other tasks. Call it in `rt.blocking`
([Tasks](tasks.md)). C code called from a task runs on the stack of the thread, not on the small one of the task. When C
calls back into Zex and that function waits for a channel or a lock, the whole thread waits.

## Layout

The compiler may reorder the fields of a record to save space. An attribute before `type` fixes the layout:

| Attribute | For | Effect |
|---|---|---|
| `@repr(c)` | records | order and alignment as in C |
| `@packed` | records | no gaps between fields; the alignment is 1 |
| `@align(n)` | records | aligned to at least `n` bytes, a power of two up to 65536 |
| `@repr(u8)`, `@repr(c_int)` and other integer types of a fixed size | sum types without data | stored as that type |

```zex unsafe/layout.zex
import std.mem

type Free {
    kind: u8
    size: u32
    flags: u16
}

@repr(c)
type AsInC {
    kind: u8
    size: u32
    flags: u16
}

@packed
type Packed {
    kind: u8
    size: u32
    flags: u16
}

@align(16)
type Aligned { kind: u8 }

@repr(u8)
type Level {
    | Low
    | Mid = 5
    | High
}

fc main() {
    print("Free: {mem.size_of<Free>()} bytes, aligned to {mem.align_of<Free>()}")
    print("AsInC: {mem.size_of<AsInC>()}, {mem.align_of<AsInC>()}")
    print("Packed: {mem.size_of<Packed>()}, {mem.align_of<Packed>()}")
    print("Aligned: {mem.size_of<Aligned>()}, {mem.align_of<Aligned>()}")
    print("Level: {mem.size_of<Level>()}, High is {Level.High.to_int()}")
}
```

prints

```text unsafe/layout.out
Free: 8 bytes, aligned to 4
AsInC: 12, 4
Packed: 7, 1
Aligned: 16, 16
Level: 1, High is 6
```

`@repr(c)` can be combined with `@packed` and `@align`. `@repr(int)` isn't possible, as it isn't a type of a fixed size
in C. A variant number that doesn't fit the type is an error, and so is an attribute in the wrong place ([At compile time](compile-time.md)).

A `@packed` record holds only numbers, `bool`, `char`, raw pointers, and arrays and records of those. Its fields may lie
at addresses that don't suit their type. They can be read and assigned as usual, but not borrowed with `mut`:

```zex unsafe/packed_part.zex
@packed
type Header {
    kind: u8
    size: u32
}

fc grow(mut n: u32) { n += 8 }

fc main() {
    var head = Header(kind: 1, size: 20)
    head.size += 8
    grow(mut head.size)
    print(head.size)
}
```

is refused at the call, not at `head.size += 8`:

```text unsafe/packed_part.err
error[E0748]: a `mut` borrow, a slice or a view of a part of a packed record
  --> packed_part.zex:12:14
   |
12 |     grow(mut head.size)
   |              ^^^^^^^^^ `head.size` is a part of a `@packed` record and cannot be borrowed `mut`
   = help: copy it to a `var`, change that, and store it back
error: could not compile: 1 error
```

An array in such a record has no slices and no `view()` for the same reason.

The other attributes, and `@if`, are in [At compile time](compile-time.md).

## `static`

```text
static NAME: T = value
static var NAME: T = value
```

A `static` stands outside of functions and exists once, for the whole run of the program. A `const` is a value that's
put in wherever it's used; a `static` is a place with an address. The type has to be written, and the first value must
be a constant expression (E0420), which can't refer to another `static`.

```zex unsafe/statics.zex
import std.sync.{Atomic, Mutex}

static DAYS: [str] = ["Mon", "Tue", "Wed"]
static VISITS: Atomic<int> = Atomic(0)
static GUESTS: Mutex<[str]> = Mutex([])
static var LAST: int = 0

fc visit(name: str, at: int) {
    VISITS.add(1)
    GUESTS.lock().push(name)
    // SAFETY: this program has one thread
    unsafe { LAST = at }
}

fc main() {
    visit("ann", 9)
    visit("bob", 11)
    print("{DAYS[1]}: {VISITS.load()} visits, {GUESTS.lock().len()} guests")
    // SAFETY: as above
    print("last at {unsafe { LAST }}")
}
```

prints

```text unsafe/statics.out
Tue: 2 visits, 2 guests
last at 11
```

A plain `static` can't be assigned (E0501), and since every task can reach it, its type must be `Send` (E0436). To
change something in it, use an `Atomic` or a `Mutex` from `std.sync`. It can be read and borrowed, but not moved:

```zex unsafe/static_moved.zex
static DAYS: [str] = ["Mon", "Tue"]

fc main() {
    fix mine = own DAYS
    print(mine)
}
```

is refused:

```text unsafe/static_moved.err
error[E0438]: move out of a `static`
 --> static_moved.zex:4:20
  |
4 |     fix mine = own DAYS
  |                    ^^^^ `DAYS` is a `static`: `DAYS` cannot be moved out of it
  = help: read it in place, or copy it: `DAYS.clone()`
error: could not compile: 1 error
```

A `static var` can be assigned, and any use of it needs `unsafe`, because two threads might use it at once.

A `static` is never dropped, not even at the end of the program.

### One copy for each thread

`@thread_local` before a `static` gives every thread of the operating system a copy of its own, which starts with the
first value:

```zex unsafe/thread_local.zex
import std.thread

@thread_local static var DEPTH: int = 1

fc deeper(): int {
    // SAFETY: no other thread sees this copy
    unsafe {
        DEPTH += 1
        DEPTH
    }
}

fc main() ! {
    fix _a = deeper()
    fix _b = deeper()
    fix other = thread.spawn(own fc() { deeper() })
    print("other thread: {try other.join()}")
    print("main thread: {deeper()}")
}
```

prints

```text unsafe/thread_local.out
other thread: 2
main thread: 4
```

- The first value has to be one that needs no code to make: numbers, strings, `none`, `ptr.null()`, empty collections,
  and arrays, tuples, records and variants of these. A list with elements is refused (E0751).
- What a thread leaves in its copy isn't dropped when the thread ends, so memory, files and locks in it aren't released.
  With a `static var`, assign an empty value before that.
- After a pause a task may be on another thread and see the copy of that one. So in a program with tasks, a borrow of
  such a variable must not stay in use across a call that may pause. The compiler refuses that (E0752): for a slice or
  another view, for a second name, `fix b = B` or `fix b = mut B`, and for a `loop` over the variable. The
  borrow can't leave the function (E0728) or go to another task (E0850) either. Copy the value out first. For a value
  that belongs to a task, `std.rt` has `TaskLocal`.

## What isn't there

Zex 0.2.0 has no inline assembly, no bit fields, no `union`, and no support for running without an operating system:
`core.hw` can't be imported (E0906), and `@entry`, `@interrupt` and `@bits` have no effect except a warning (W0001).

`zex run --interp` has no raw memory and no C, so it refuses a program that contains `unsafe` or `extern` (E0909).

## What the compiler refuses

| Code | When |
|---|---|
| [E0436](../ERRORS.md#e0436-type-is-not-send) | the type of a `static` isn't `Send` |
| [E0438](../ERRORS.md#e0438-move-out-of-a-static) | a `static`, or a part of it, is moved |
| [E0740](../ERRORS.md#e0740-an-unsafe-operation-outside-unsafe) | an operation that needs `unsafe` stands outside of it |
| [E0741](../ERRORS.md#e0741-an-unsafe-fc-used-as-a-value) | an `unsafe fc` is used as a value, or implements a safe method |
| [E0742](../ERRORS.md#e0742-a-type-that-cannot-cross-to-c) | a type in an `extern` declaration that C doesn't have |
| [E0743](../ERRORS.md#e0743-a-bad-extern-declaration) | an `extern` declaration that doesn't follow the rules of C |
| [E0746](../ERRORS.md#e0746-unsafe-denied-by-the-package) | `unsafe` in a package with `unsafe = "deny"` |
| [E0747](../ERRORS.md#e0747-an-opaque-c-type-used-by-value) | an opaque C type without a pointer |
| [E0748](../ERRORS.md#e0748-a-mut-borrow-a-slice-or-a-view-of-a-part-of-a-packed-record) | a `mut` borrow, slice or view of a part of a `@packed` record |
| [E0749](../ERRORS.md#e0749-an-unsafe-interface-without-unsafe-or-the-other-way-round) | `unsafe` missing before an `unsafe interface`, or written before another |
| [E0751](../ERRORS.md#e0751-a-thread_local-static-whose-first-value-is-made-by-code) | the first value of a `@thread_local static` needs code |
| [E0752](../ERRORS.md#e0752-a-borrow-of-a-thread_local-static-across-a-pause-of-the-task) | a borrow of a `@thread_local static` across a pause |
| [E0909](../ERRORS.md#e0909-not-for-the-interpreter) | `unsafe` or `extern` in a program run with `--interp` |
| [E1102](../ERRORS.md#e1102-c-library-not-found) | a C library isn't found |
| [E1201](../ERRORS.md#e1201-header-cannot-be-read) | `zex bindgen` can't read the header |
| [E1202](../ERRORS.md#e1202-header-is-over-a-limit) | the header is too large, or the C compiler takes too long |
| [E1203](../ERRORS.md#e1203-declarations-do-not-fit-the-header) | what `zex bindgen` made doesn't agree with the header |
| [E1204](../ERRORS.md#e1204-nothing-to-translate) | the header declares nothing of what was asked for |
| [W0004](../ERRORS.md#w0004-unsafe-without-its-reason) | under `--strict`, an `unsafe` block without a `// SAFETY:` comment |
