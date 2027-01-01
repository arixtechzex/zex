# Built-in functions and methods

Everything a program can use without an `import`: the built-in functions, how values become text, and the methods of
the built-in types. The types themselves are described in [Types](types.md).

In the tables, `n`, `i`, `a` and `b` are of type `int`, `s` is a `str`, `x` is another value of the same type, and `f`
is a function.

## Functions

| Function | What it does |
|---|---|
| `print(x)` | Writes the text of `x` and a line break to the standard output |
| `eprint(x)` | The same on the standard error |
| `panic(msg)` | Stops with a message; its type is `never` |
| `assert(ok)`, `assert(ok, msg)` | Panics when `ok` is false |
| `assert_eq(a, b)` | Panics when the values, of any type, aren't equal, and shows both |
| `error(msg)` | Makes an `Error` with that message |

These arguments have no names, so `print(x: 1)` is refused, except in `error(msg: "…")`. The first five aren't values:
to pass one on, wrap it in a closure, `fc(x: int) { print(x) }`.

### `print` and `eprint`

Both take exactly one value. Put several into one text: `print("{name}: {n}")`. The value can be anything that has a
text, and also a `T?`, for which they write the value or `none`. A `T!` must be handled first (E0401). To write
without the line break, `import std.io` and use `put`: `var out = io.stdout()`, then `out.put("a")`.

### `panic`, `assert` and `assert_eq`

A panic is for mistakes in the program. It prints the message and the place on the standard error, and the program
ends with exit code 101. [Optional values and errors](errors.md) says what is cleaned up on the way.

```zex builtins/assert.zex
fc average(marks: [int]): int {
    assert(!marks.is_empty(), "no marks to average, found {marks}")
    marks.each().sum() / marks.len()
}

fc main() {
    print(average([2, 4]))
    print(average([]))
}
```

prints

```text builtins/assert.out
3
```

and stops:

```text builtins/assert.panic
panic: assertion failed: no marks to average, found []
  at assert.zex:2:5
```

Assertions are checked in release builds too. The message is computed every time, even when the condition is true, so
keep it cheap in code that runs often.

`assert_eq` compares with `==`. Both values need the same type, and that type needs `==` and a text, so it can't
compare `bytes`. It takes no message. Tests use it most ([Tests](tests.md)).

```zex builtins/assert_eq.zex
fc main() {
    fix words = "a b".split(" ").to_list()
    assert_eq(words.len(), 2)
    assert_eq(words, ["a", "c"])
}
```

stops with

```text builtins/assert_eq.panic
panic: assertion failed: ["a", "b"] != ["a", "c"]
  at assert_eq.zex:4:5
```

### `error`

`error(msg)` is the quickest way to make an error for `fail`. The message comes back from its method `message()`:

```zex builtins/error.zex
fc parse_port(text: str): u16! {
    fix n = try text.to_int()
    if n < 1 || n > 65_535 { fail error("{n} is not a port") }
    n.to_u16()
}

fc main() {
    loop text in ["8080", "70000", "http"] {
        fix port = parse_port(text) else {
            print(err.message())
            continue
        }
        print(port)
    }
}
```

prints

```text builtins/error.out
8080
70000 is not a port
invalid integer: "http"
```

For errors that the caller has to tell apart, declare a type of your own ([Optional values and errors](errors.md)).

## How values become text

`print(x)`, `"{x}"` and `x.to_str()` make the same text. Every built-in type has one, except `bytes`, functions,
`void` and `Seq`, and your own types get one from their fields. A value of an interface type has one only if the interface
extends `Display`. `Error` doesn't, so print `err.message()`, not `err`.

```zex builtins/printing.zex
type Parcel {
    to: str
    grams: int
    note: str?
}

type State {
    | Waiting
    | Sent(day: int)
}

fc main() {
    print("plain text")
    print(["in a list", "tab:\t"])
    print(Parcel(to: "Ann", grams: 250, note: none))
    print([State.Waiting, State.Sent(day: 3)])
    print({"a": ('x', 1.0, 90s, 2kb)})
    print(0..=9)
    fix missing: int? = none
    print(missing)
}
```

prints

```text builtins/printing.out
plain text
["in a list", "tab:\t"]
Parcel(to: "Ann", grams: 250, note: none)
[State.Waiting, State.Sent(day: 3)]
{"a": ('x', 1, 90s, 2kb)}
0..=9
none
```

- Text and characters stand for themselves, but inside a list, a map, a tuple or a record they get quotes, and
  characters such as a line break or a quote are written with `\`.
- A record is written like the call that makes it, private fields included. A variant has the name of its type in
  front.
- `bytes` has no text of its own (E0417). Inside another value it looks like a list of numbers.
- A `Duration` and a `Size` are written with the largest unit that gives a whole number: `90s`, `2m`, `1500ms`.

### Floating-point numbers

```zex builtins/floats_as_text.zex
fc main() {
    print("{5.0} {2.50} {0.1 + 0.2} {1.0 / 3.0}")
    print("{1e20} {1e21} {0.0000001} {0.00000001}")
    fix third: f32 = 1.0
    print("{third / 3} {1.0 / 3.0:.2}")
}
```

prints

```text builtins/floats_as_text.out
5 2.5 0.30000000000000004 0.3333333333333333
100000000000000000000 1e21 0.0000001 1e-8
0.33333334 0.33
```

The text is the shortest one that gives the same number when it is read again. A whole number has no point: `5.0` is
written `5`. From 1e21 up, and below 1e-7, the text has an exponent. A format such as `{x:.2}` fixes the number of
digits; all formats are in [Lexical structure](lexical.md). The special values are `inf`, `-inf` and `nan`.

### A text for your own type

A type with a method `to_str(self): str` decides how it looks, everywhere. It can name `Display` too, which generic
functions may ask for ([Interfaces and generics](interfaces.md)):

```zex builtins/own_text.zex
type Money: Display {
    cents: int

    fc to_str(self): str { "{self.cents / 100}.{self.cents % 100:02} EUR" }
}

fc main() {
    fix price = Money(cents: 1205)
    print(price)
    print("Total: {price}, twice: {Money(cents: 2410)}")
    print([Money(cents: 99)])
    print(price.to_str().len())
}
```

prints

```text builtins/own_text.out
12.05 EUR
Total: 12.05 EUR, twice: 24.10 EUR
[0.99 EUR]
9
```

### In a string

`{x}` in a string takes any expression that has a text, but not a `T?`, so that `none` doesn't end up in a text by
accident:

```zex builtins/optional_in_text.zex
fc main() {
    fix stock = {"tea": 4}
    print("tea: {stock.get("tea")}")
}
```

is refused:

```text builtins/optional_in_text.err
error[E0409]: optional value used without handling
 --> optional_in_text.zex:3:18
  |
3 |     print("tea: {stock.get("tea")}")
  |                  ^^^^^^^^^^^^^^^^ `stock.get("tea")` may be `none`
  = help: handle it first with `else`, or check `!= none`
error: could not compile: 1 error
```

Write `{stock.get("tea") else 0}` instead.

The expressions are computed from left to right, and the text of a list, a map or a record is made after all of them.
If a later expression changes that value, the text shows it after the change: with `var xs = [1, 2]`, the string
`"{xs} {xs.pop() else 0}"` is `[1] 2`. Change the value in a statement of its own.

Zex 0.2.0 does accept a `T!` there, though it shouldn't: an error then shows as its message, and the program goes on. The
same happens in a list or a tuple that is printed. Handle it first ([Optional values and errors](errors.md)).

## Whole numbers

All whole number types have the same methods. The result has the type of the number unless the table says otherwise.

| Method | Result |
|---|---|
| `to_int()`, `to_i8()` … `to_u64()`, `to_isize()`, `to_usize()` | The same number in another type; panics when it doesn't fit |
| `to_f64()`, `to_f32()` | The nearest floating-point number |
| `to_char(): char?` | The character with that number, `none` if there isn't one |
| `abs()` | Without the sign; panics for the lowest number of the type |
| `min(x)`, `max(x)` | The smaller or larger of the two |
| `pow(n)` | The number to the power of `n`; panics on overflow and when `n` is negative |
| `wrapping_add(x)`, `wrapping_sub(x)`, `wrapping_mul(x)` | The lowest bits of the result, without a check |
| `saturating_add(x)`, `saturating_sub(x)`, `saturating_mul(x)` | The nearest number of the type when the result doesn't fit |
| `checked_add(x)`, `checked_sub(x)`, `checked_mul(x)` | The result as a `T?`, `none` when it doesn't fit |

```zex builtins/whole_numbers.zex
fc main() {
    fix level: u8 = 250
    print("{level.wrapping_add(10)} {level.saturating_add(10)}")
    print(level.checked_add(10))
    print(level.checked_add(5))
    print("{(-7).abs()} {3.min(8)} {3.max(8)} {2.pow(10)} {0.pow(0)}")
    print(65.to_char())
    print((-1).to_char())
}
```

prints

```text builtins/whole_numbers.out
4 255
none
255
7 3 8 1024 1
A
none
```

A negative literal needs parentheses before a method: `(-7).abs()` is 7, while `-7.abs()` is -7.

### Bits and bytes

| Method | Result |
|---|---|
| `count_ones(): int`, `count_zeros(): int` | How many bits are 1, or 0 |
| `leading_zeros(): int`, `trailing_zeros(): int` | How many 0 bits come before the highest 1, or after the lowest; for 0, all of them |
| `rotate_left(n)`, `rotate_right(n)` | The bits moved by `n` places; those that fall out come back at the other end. `n` can be any number |
| `reverse_bits()`, `swap_bytes()` | The bits, or the bytes, in the opposite order |
| `is_power_of_two(): bool` | Whether the number is 1, 2, 4, 8 and so on |
| `next_power_of_two()` | The smallest power of two that isn't below the number, and 1 for negative ones; panics when it doesn't fit |
| `to_be_bytes()`, `to_le_bytes()` | The bytes as a `[u8; N]`, the highest first (`be`) or the lowest first (`le`) |
| `u32.from_be_bytes(b)`, `u32.from_le_bytes(b)` | The number from such an array; the same for every whole number type |
| `to_be()`, `to_le()`, `u32.from_be(x)`, `u32.from_le(x)` | The number with its bytes in the order for a file or a network, and back |

```zex builtins/bits.zex
fc main() {
    fix mask: u8 = 0b0001_0110
    print("{mask.count_ones()} {mask.leading_zeros()} {mask.trailing_zeros()}")
    print("{mask.rotate_left(4):08b} {mask.reverse_bits():08b}")
    print("{mask.next_power_of_two()} {64.is_power_of_two()}")
    fix address: u32 = 0x7F00_0001
    print("{address.to_be_bytes()} {address.to_le_bytes()}")
    print("{u32.from_be_bytes([10, 0, 0, 1])} {address.swap_bytes():x}")
}
```

prints

```text builtins/bits.out
3 3 1
01100001 01101000
32 true
[127, 0, 0, 1] [1, 0, 0, 127]
167772161 100007f
```

## Floating-point numbers

`f64` and `f32` have these methods. Trigonometry, logarithms and powers are in `std.math`.

| Method | Result |
|---|---|
| `to_int(): int` | Without the part behind the point; panics for `nan` and outside the range of `int` |
| `to_f64()`, `to_f32()` | The same number in the other type, rounded |
| `abs()`, `sqrt()` | Without the sign; the square root, `nan` for a negative number |
| `floor()`, `ceil()` | The next whole number below, or above, still as a floating-point number |
| `round()` | The nearest whole number; a half goes away from zero |
| `min(x)`, `max(x)` | The smaller or larger of the two, with `-0.0` below `0.0`; if one is `nan`, the other |
| `is_nan(): bool` | Whether this is `nan` |

```zex builtins/rounding.zex
fc main() {
    loop x in [2.5, -2.5, 0.4] {
        print("{x}: {x.floor()} {x.ceil()} {x.round()} {x.to_int()}")
    }
    print("{2.0.sqrt()} {(-1.0).sqrt()} {(-1.0).sqrt().is_nan()}")
}
```

prints

```text builtins/rounding.out
2.5: 2 3 3 2
-2.5: -3 -2 -3 -2
0.4: 0 1 0 0
1.4142135623730951 nan true
```

## Text and numbers

`to_str()` turns any number into text; `{n:x}` and other formats are in [Lexical structure](lexical.md). For the other
direction the number types, `bool`, `char`, `str`, `Duration` and `Size` have a function `parse`, which returns an
error when the text isn't exactly one such value. `text.to_int()` is `int.parse(text)`, and `text.to_f64()` is
`f64.parse(text)`.

```zex builtins/parsing.zex
fc main() {
    print("{int.parse("-12") else 0} {u8.parse("+7") else 0} {f64.parse("1e3") else 0.0}")
    print("{bool.parse("true") else false} {Duration.parse("250ms") else 0s} {Size.parse("64kb") else 0kb}")
    loop text in ["", " 5", "1_000", "0x10", "256"] {
        fix n = u8.parse(text) else {
            print(err.message())
            continue
        }
        print(n)
    }
}
```

prints

```text builtins/parsing.out
-12 7 1000
true 250ms 64kb
invalid integer: ""
invalid integer: " 5"
invalid integer: "1_000"
invalid integer: "0x10"
invalid integer: "256"
```

- Whole numbers are decimal, with an optional `+`, or `-` for the signed types. Spaces, `_` and prefixes such as `0x` aren't accepted, and
  neither is a number outside the range of the type. Call `trim()` first for input that may have spaces around it.
- Floating-point numbers can have a `-`, a point and an exponent: `-1`, `.5`, `2.`, `1e-9`. A `+` in front isn't
  accepted, nor are `inf` and `nan`. A number that is too large gives `inf`.
- A `bool` is `true` or `false`, and a `char` is a text of one character.
- A `Duration` or a `Size` is a whole number and a unit, such as `250ms` or `-5kb`. `1.5s` isn't accepted, although it
  is a literal.

The message of the error contains the whole text. Shorten it before you write untrusted input to a log.

## `char`

| Method | Result |
|---|---|
| `to_int(): int` | The Unicode number |
| `is_digit(): bool` | Whether it is one of `0` to `9` |
| `is_alpha(): bool` | Whether it is a letter, of any script |
| `is_whitespace(): bool` | Whether it is a space, a tab, a line break or another blank character of Unicode |
| `to_upper()`, `to_lower()` | The other form of the letter; the same character if there is none that is a single character, as for `ß` |

## `str`

Positions and lengths count bytes. No method changes the text; they return a new one.

| Method | Result |
|---|---|
| `len(): int`, `is_empty(): bool` | The number of bytes; whether it is 0 |
| `char_count(): int` | The number of characters, found by going through the text |
| `chars(): Seq<char>` | The characters |
| `lines(): Seq<str>` | The lines, without `\n` or `\r\n`; a line break at the end doesn't begin another line |
| `split(s): Seq<str>` | The pieces between the places where `s` is, empty ones included; panics when `s` is empty |
| `contains(s): bool`, `starts_with(s): bool`, `ends_with(s): bool` | Whether `s` is in it, at the start, at the end; true for an empty `s` |
| `find(s): int?` | The position where `s` is for the first time |
| `slice(a, b)` | The bytes from `a` up to but not including `b`; panics outside the text and in the middle of a character |
| `trim()` | Without blank characters at both ends |
| `to_upper()`, `to_lower()` | In upper or lower case by the Unicode tables, whatever the language of the system |
| `replace(s, t)` | With `t` in every place where `s` was; an empty `s` is found before each character and at the end |
| `repeat(n)` | The text `n` times; panics when `n` is negative or the result would be longer than 4 GiB |
| `to_int(): int!`, `to_f64(): f64!` | The number that the text is |
| `to_bytes(): bytes` | The bytes |
| `cursor(): StrCursor` | A reader for parsers, see [below](#reading-a-text-step-by-step) |

```zex builtins/strings.zex
fc main() {
    fix line = "  name = Zoë \n"
    fix text = line.trim()
    print("[{text}] {text.len()} {text.char_count()}")
    print("{text.starts_with("name")} {text.contains("=")} {text.to_upper()}")
    fix at = text.find("=") else { return }
    print("[{text.slice(0, at).trim()}] [{text.slice(at + 1, text.len()).trim()}]")
    print("a,b,,c,".split(",").to_list())
    print("one\r\ntwo\n\nthree\n".lines().to_list())
    print("{"-".repeat(5)} {"aaa".replace("aa", "b")} {"ab".replace("", ".")}")
    print("ab".chars().map(fc(c) { c.to_int() }).to_list())
}
```

prints

```text builtins/strings.out
[name = Zoë] 11 10
true true NAME = ZOË
[name] [Zoë]
["a", "b", "", "c", ""]
["one", "two", "", "three"]
----- ba .a.b.
[97, 98]
```

A position from `find` can always be used in `slice`. A number that you counted yourself may lie in a character:

```zex builtins/inside_character.zex
fc main() {
    fix name = "Zoë"
    print(name.slice(0, 3))
}
```

stops with

```text builtins/inside_character.panic
panic: slice is not on a character boundary: index 3
  at inside_character.zex:3:11
```

`slice`, `trim`, `split`, `lines` and `to_bytes` copy no text, they point into the old one. `+` makes a new text each
time, so joining many pieces that way copies the beginning again and again. Use `StrBuilder` from `std.text`, or
`join` on a list.

### Reading a text step by step

`text.cursor()` gives a `StrCursor`, which you keep in a `var`. It holds all the characters of the text in a list.

| Method | What it does |
|---|---|
| `peek(): char?`, `peek_at(n): char?` | The next character, or the one `n` places after it, without moving on; `none` past the end; `peek_at(-1)` is the character before |
| `next(): char?` | The next character, and moves on |
| `eat(c): bool` | Moves on if the next character is `c`, and says whether it was |
| `take_while(f): str`, `skip_while(f)` | Moves on as long as `f` is true for the character, and returns what it passed, or nothing |
| `skip_spaces()` | Moves past spaces, tabs and line breaks |
| `at_end(): bool`, `offset(): int`, `rest(): str` | Whether nothing is left; the position in bytes; the text from here on |

## `bytes`

| Method | Result |
|---|---|
| `len(): int`, `is_empty(): bool` | The number of bytes; whether it is 0 |
| `raw[i]`, `get(i): u8?` | The byte at `i`; `[i]` panics when there is none, `get` returns `none` |
| `slice(a, b)` | The bytes from `a` up to but not including `b`, without copying them; panics outside |
| `to_str(): str!` | The bytes as text; an error if they aren't valid UTF-8 |
| `view(): Slice<u8>` | All bytes, to loop over |

```zex builtins/bytes.zex
fc main() {
    fix raw = "Zoë".to_bytes()
    print("{raw.len()} {raw[0]} {raw.get(9) else 0}")
    loop b in raw.view() {
        print("{b:02x}")
    }
    print(raw.slice(0, 2).to_str() else "?")
    fix half = raw.slice(0, 3).to_str() else { err.message() }
    print(half)
}
```

prints

```text builtins/bytes.out
4 90 0
5a
6f
c3
ab
Zo
bytes are not valid UTF-8
```

A `bytes` can't be looped over directly, joined with `+`, or put in order with `<`.

## `Duration` and `Size`

| Method | Result |
|---|---|
| `d.to_ns()`, `d.to_us()`, `d.to_ms()`, `d.to_s()` | The time as an `int` in that unit |
| `z.to_bytes()`, `z.to_kb()`, `z.to_mb()` | The amount as an `int` in that unit |
| `Size.zero()` | No bytes at all, the same as `0kb` |

What doesn't fill a whole unit is cut off, towards zero.

```zex builtins/units.zex
fc main() {
    fix run = 2h + 5m + 1999ms
    print("{run} {run.to_ms()} {run.to_s()} {(-1999ms).to_s()}")
    print("{90s} {120s} {24h} {0s} {1536b} {1.5s}")
    fix disk = 3000kb
    print("{disk} {disk.to_bytes()} {disk.to_kb()} {disk.to_mb()} {Size.zero()}")
}
```

prints

```text builtins/units.out
7501999ms 7501999 7501 -1
90s 2m 1d 0s 1536b 1500ms
3000kb 3072000 3000 2 0b
```

## Ranges

| Method | Result |
|---|---|
| `contains(x): bool` | Whether `x` is in the range; the same as `x in r` |
| `is_empty(): bool` | Whether nothing is in it |
| `len(): int` | How many numbers are in it |
| `rev(): Seq<T>` | The numbers from the last to the first |
| `step(n): Seq<T>` | Every `n`th number, beginning with the first; panics unless `n` is above 0 |

`len`, `rev` and `step` are only for ranges of whole numbers. A range has no methods such as `map`; loop over it, or
begin with `r.step(1)`, which is a `Seq`.

```zex builtins/ranges.zex
fc main() {
    fix hours = 8..18
    print("{hours} {hours.len()} {hours.contains(18)} {(3..3).is_empty()}")
    print(hours.step(4).to_list())
    print((1..=3).rev().to_list())
    print(('a'..='f').contains('d'))
}
```

prints

```text builtins/ranges.out
8..18 10 false true
[8, 12, 16]
[3, 2, 1]
true
```

## Lists

Methods that change the list need a `var`.

| Method | What it does |
|---|---|
| `len(): int`, `is_empty(): bool` | The number of elements; whether it is 0 |
| `xs[i]`, `get(i): T?` | The element at `i`; `[i]` panics when there is none, `get` returns `none` |
| `first(): T?`, `last(): T?` | The first and the last element |
| `push(x)` | Adds `x` at the end |
| `pop(): T?` | Takes the last element out |
| `insert(i, x)` | Puts `x` at `i` and moves the rest up; `i` can be `len()`, and anything beyond panics |
| `remove(i): T` | Takes the element at `i` out and moves the rest down; panics when there is none |
| `swap(i, j)` | Exchanges two elements; panics when there is none at `i` or `j` |
| `clear()` | Removes all elements |
| `reverse()` | Turns the order around, in place |
| `sort()`, `sort_by(f)` | Sorts in place, see [below](#sorting) |
| `contains(x): bool` | Whether an element is equal to `x`; the same as `x in xs` |
| `slice(a, b): [T]` | A new list with the elements from `a` up to but not including `b`; `xs[a..b]` is one without a copy |
| `map(f): [U]` | A new list with `f(x)` for every element |
| `filter(f): [T]` | A new list with the elements for which `f` is true |
| `fold(start, f)` | Begins with `start` and replaces it with `f(it, x)` for every element |
| `join(s): str` | The texts with `s` between them; only for `[str]` |
| `enumerate(): Seq<(int, T)>` | The elements with their indexes |
| `each(): Seq<T>`, `each_mut(): Seq<mut T>` | The elements as a sequence, to read or to change |
| `view(): Slice<T>` | The whole list as a slice |
| `cursor(): Cursor<T>` | A position that you move by hand ([Lending](lending.md)) |
| `clone(): [T]` | An independent copy |
| `compare(x): int` | Negative, 0 or positive: which list comes first by its first difference |

```zex builtins/lists.zex
fc main() {
    var queue = ["bob", "cy"]
    queue.push("di")
    queue.insert(0, "ann")
    print(queue)
    print("{queue.remove(1)} {queue.pop() else "-"} {queue}")
    print(queue.first())
    print(queue.get(5))
    queue.swap(0, 1)
    print("{queue} {queue.contains("cy")} {queue.join("+")}")
    queue.clear()
    print(queue.pop())
}
```

prints

```text builtins/lists.out
["ann", "bob", "cy", "di"]
bob di ["ann", "cy"]
ann
none
["cy", "ann"] true cy+ann
none
```

```zex builtins/list_functions.zex
fc main() {
    fix prices = [40, 5, 12, 5]
    print(prices.map(fc(p) { p * 2 }))
    print(prices.filter(fc(p) { p > 10 }))
    print(prices.fold("", fc(text, p) { "{text}<{p}>" }))
    print(prices.slice(1, 3))
    loop (i, p) in prices.enumerate() {
        if p == 5 { print("a five at {i}") }
    }
}
```

prints

```text builtins/list_functions.out
[80, 10, 24, 10]
[40, 12]
<40><5><12><5>
[5, 12]
a five at 1
a five at 3
```

`get`, `first`, `last`, `slice`, `filter` and `clone` return copies, so the elements must have a `clone` (E0417). To
take an element out without a copy use `pop` or `remove`.

`push` is cheap, because a full list at least doubles its room. `insert` and `remove` move all elements behind the
place. A list keeps its room when elements leave it, `clear` included. For a queue that you empty from the front, use
`Deque` from `std.collections`.

A list can't be changed while you loop over it (E0705, [Ownership](ownership.md)), and `+` doesn't join two lists.

### Sorting

`sort` puts the elements in the order of `<`. It works for numbers, `char`, `str`, `Duration`, `Size` and types that
declare `Ord`. `sort_by` works for every type. It asks a function about two elements, which returns a negative number
if the first one comes first, a positive one if the second does, and 0 if it doesn't matter; `a.compare(b)` gives such
a number. Elements for which it is 0 keep their order. `sort` puts `nan` behind all other numbers.

```zex builtins/sorting.zex
fc main() {
    var marks = [("ann", 7), ("bob", 9), ("cy", 7)]
    marks.sort_by(fc(a, b) { b.1 - a.1 })
    print(marks)
    fix words = ["pear", "Fig", "apple"]
    var sorted = words.clone()
    sorted.sort()
    print(sorted)
    sorted.reverse()
    print(sorted)
}
```

prints

```text builtins/sorting.out
[("bob", 9), ("ann", 7), ("cy", 7)]
["Fig", "apple", "pear"]
["pear", "apple", "Fig"]
```

`bool`, tuples and lists have no order that `sort` could use:

```zex builtins/no_order.zex
fc main() {
    var flags = [true, false]
    flags.sort()
    print(flags)
}
```

is refused:

```text builtins/no_order.err
error[E0417]: interface requirement not met
 --> no_order.zex:3:11
  |
3 |     flags.sort()
  |           ^^^^ `sort` needs elements that implement `Ord`; bool does not
error: could not compile: 1 error
```

## Maps

| Method | What it does |
|---|---|
| `len(): int`, `is_empty(): bool` | The number of entries; whether it is 0 |
| `m[k]`, `get(k): V?` | The value of the key; `[k]` panics when there is none, `get` returns `none` |
| `m[k] = v` | Adds the key or replaces its value; `m[k] += v` needs a key that is there and panics without |
| `contains(k): bool` | Whether the key is there; the same as `k in m` |
| `remove(k): V?` | Removes the entry and returns its value |
| `keys(): Seq<K>`, `values(): Seq<V>` | The keys and the values |
| `clear()` | Removes all entries |
| `clone(): {K: V}` | An independent copy |

```zex builtins/maps.zex
fc main() {
    var stock = {"tea": 4, "milk": 1}
    stock["bread"] = 2
    print(stock.remove("milk"))
    print(stock.remove("milk"))
    stock["milk"] = 6
    print("{stock} {stock.contains("tea")} {stock.get("jam") else 0}")
    print(stock.keys().to_list())
    print(stock.values().sum())
    loop (_, n) in mut stock { n += 10 }
    loop (name, n) in stock {
        print("{name}: {n}")
    }
}
```

prints

```text builtins/maps.out
1
none
{"tea": 4, "bread": 2, "milk": 6} true 0
["tea", "bread", "milk"]
12
tea: 14
bread: 12
milk: 16
```

A loop over a map gives pairs, in the order in which the keys were added. `loop (k, v) in mut m` lets you change the
values.

Looking up, adding and removing one key takes the same time on average however large the map is. A map keeps the
memory for the largest number of entries it ever had, after `remove` and `clear` too. `m = m.clone()` replaces it with
one that fits.

`Map<K, V>.trusted_keys()` is an empty map with a faster hash. Use it only when nobody outside of the program can
choose the keys: somebody who can is able to make such a map very slow.

## Sets

| Method | What it does |
|---|---|
| `len(): int`, `is_empty(): bool` | The number of elements; whether it is 0 |
| `add(x)` | Adds `x` unless it is there; returns nothing |
| `contains(x): bool` | Whether `x` is there; the same as `x in s` |
| `remove(x): bool` | Removes `x` and says whether it was there |
| `clear()`, `clone()` | As for a map |

```zex builtins/sets.zex
fc main() {
    var seen = Set<str>()
    loop word in "the cat and the dog".split(" ") {
        if seen.contains(word) { print("again: {word}") }
        seen.add(word)
    }
    print("{seen} {seen.len()}")
    print("{seen.remove("cat")} {seen.remove("cat")}")
}
```

prints

```text builtins/sets.out
again: the
{"the", "cat", "and", "dog"} 4
true false
```

A set has no `each`, and none of `union`, `intersect` and the like. Loop over it. What is said above about the order,
time and memory of maps goes for sets too, and there is `Set<T>.trusted_keys()`.

## Fixed arrays and slices

A fixed array has `len()`, `contains(x)`, `clone()` and `view()`. Everything else goes through a slice:
`row[..].each().sum()`. These are the methods of `Slice<T>` and, with the last three, `SliceMut<T>`:

| Method | What it does |
|---|---|
| `len(): int`, `is_empty(): bool` | The number of elements; whether it is 0 |
| `each(): Seq<T>` | The elements as a sequence |
| `slice(a, b)` | A part of the part; panics when it reaches outside |
| `get(i)` | Lends the element at `i`: `with x = part.get(0) { … }`; panics when there is none |
| `get_mut(i)` | The same for changing it |
| `set(i, x)` | Replaces the element at `i`; panics when there is none |
| `each_mut(): Seq<mut T>` | The elements, to change them |

`with` is in [Lending](lending.md). A slice can't be indexed or cut with brackets, and `in` works neither on a slice nor
on a fixed array. The text of a slice shows the whole list and the two ends; to print only the part, use
`xs[1..3].each().to_list()`.

## Sequences

A `Seq<T>` gives its elements one at a time. You get one from `xs.each()`, `text.split(",")`, `m.keys()` and the like,
or from a generator of your own ([Lending](lending.md)).

These methods return another sequence:

| Method | Elements |
|---|---|
| `map(f)` | `f(x)` for each `x` |
| `filter(f)` | Those for which `f` is true |
| `take(n)`, `skip(n)` | The first `n`, or all but the first `n`; a negative `n` is like 0 |
| `take_while(f)`, `skip_while(f)` | Those before the first for which `f` is false, or that one and all after it |
| `enumerate()` | Pairs `(i, x)`, counted from 0 |
| `flat_map(f)` | All elements of the list `f(x)`, for each `x` |
| `chunks(n)` | Lists of `n` elements, the last one with what is left; panics unless `n` is above 0 |

These go through the sequence and give a result:

| Method | Result |
|---|---|
| `to_list(): [T]`, `to_set(): Set<T>` | Copies of all elements; their type needs `clone` (E0417) |
| `to_map(): {K: V}` | A map from a sequence of pairs; a later pair replaces an earlier one with the same key |
| `count(): int` | How many there are |
| `sum(): T` | The sum of numbers, 0 if there are none; panics on overflow. Not for `Duration` and `Size` |
| `min(): T?`, `max(): T?` | The smallest and the largest, in the order of `sort`; `none` if there are none |
| `first(): T?`, `last(): T?` | Copies of the first and the last |
| `find(f): T?` | The first for which `f` is true |
| `any(f): bool`, `all(f): bool` | Whether `f` is true for at least one, or for every one; without elements `any` is false and `all` is true |
| `fold(start, f)` | As for a list |
| `join(s): str` | The texts with `s` between them; only for `Seq<str>` |
| `each(f)` | Nothing; calls `f(x)` for each `x` |

```zex builtins/sequences.zex
fc main() {
    fix orders = [30, 5, 80, 12, 45]
    print(orders.each().filter(fc(n) { n > 10 }).map(fc(n) { n / 2 }).to_list())
    print("{orders.each().skip(1).take(3).sum()} {orders.each().count()}")
    print(orders.each().max())
    print(orders.each().find(fc(n) { n < 10 }))
    print(orders.each().take_while(fc(n) { n != 80 }).to_list())
    print(orders.each().chunks(2).to_list())
    print("{orders.each().any(fc(n) { n > 70 })} {orders.each().all(fc(n) { n > 70 })}")
    print(["ann", "bob"].each().map(fc(name) { (name, name.len()) }).to_map())
}
```

prints

```text builtins/sequences.out
[15, 40, 6, 22]
97 5
80
5
[30, 5]
[[30, 5], [80, 12], [45]]
true false
{"ann": 3, "bob": 3}
```

Nothing is computed until something asks for the elements, and no more of them than needed. No list is made in
between:

```zex builtins/one_at_a_time.zex
fc main() {
    fix lengths = ["one", "three", "five"].each().map(fc(word) {
        print("measuring {word}")
        word.len()
    })
    print("nothing measured yet")
    print(lengths.find(fc(n) { n > 3 }))
}
```

prints

```text builtins/one_at_a_time.out
nothing measured yet
measuring one
measuring three
5
```

A sequence can be used once. A second use of the same name is refused with E0703; make the sequence again, or keep the
elements with `to_list()`. A sequence has no index and no `len`. There is no `zip`: to go through two lists together,
loop over the index.

## Methods that many types have

| Method | Types |
|---|---|
| `to_str(): str` | All that have a text, see [above](#how-values-become-text) |
| `clone()` | All but sequences, functions, interface values, types of your own with a `Drop` and no `clone`, and whatever contains one of these |
| `eq(x): bool` | All that have `==`; it is the same comparison |
| `compare(x): int` | Numbers, `char`, `str`, `Duration`, `Size` and lists: negative, 0 or positive |
| `hash(mut h)` | All that can be keys, for types that write their own `hash` ([Interfaces and generics](interfaces.md)) |
| `ptr()` | `str`, `bytes`, lists, fixed arrays and slices: the address, for [unsafe code](unsafe.md) |

A `T?` has none of its own. `x?.len()` calls a method if there is a value ([Optional values and errors](errors.md)).

## When memory runs out

A program that can't get memory stops. These return an error instead: `List<T>.try_with_capacity(n)`,
`try_reserve(n)`, `try_push(x)` and `try_insert(i, x)` for lists, `try_with_capacity(n)`, `try_reserve(n)` and
`try_set(k, v)` for maps, `try_with_capacity(n)`, `try_reserve(n)` and `try_add(x)` for sets, and `try_concat(s)` for
text. `List<T>.in(a)`, and the same for `Map` and `Set`, makes an empty one that gets its memory from the allocator
`a`. See [Sharing and allocation](sharing.md).

## Other names that need no import

The interfaces `Display`, `Eq`, `Ord`, `Hash`, `Clone`, `Copy`, `Error`, `Drop`, `Iterable`, `IterableMut`, `Drain`
and `Send`, which are in [Interfaces and generics](interfaces.md), [Ownership](ownership.md) and [Tasks](tasks.md).
`Invalid` is the error of a value that breaks a condition ([Types with conditions](where.md)), and `allocator` sets
the allocator for a block ([Sharing and allocation](sharing.md)). So are the names of the types in this chapter, and
`Cell`, `Channel`, `Task`, `Slice` and `SliceMut`.

## What the compiler refuses

| Code | When |
|---|---|
| [E0311](../ERRORS.md#e0311-not-a-value) | A built-in function, a type or a module where a value is needed, such as `fix show = print` |
| [E0403](../ERRORS.md#e0403-no-such-method) | A method that the type doesn't have |

```zex builtins/no_such_method.zex
fc main() {
    fix names = ["ann", "bob"]
    print(names.length())
    print(names.each().len())
    print("ann".reverse())
}
```

is refused:

```text builtins/no_such_method.err
error[E0403]: no such method
 --> no_such_method.zex:3:17
  |
3 |     print(names.length())
  |                 ^^^^^^ [str] has no method `length`
error[E0403]: no such method
 --> no_such_method.zex:4:24
  |
4 |     print(names.each().len())
  |                        ^^^ Seq<str> has no method `len`
error[E0403]: no such method
 --> no_such_method.zex:5:17
  |
5 |     print("ann".reverse())
  |                 ^^^^^^^ str has no method `reverse`
error: could not compile: 3 errors
```

A wrong number of arguments (E0404) is in [Functions](functions.md), and an element without the interface that a
method needs (E0417) in [Interfaces and generics](interfaces.md).
