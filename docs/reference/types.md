# Types

The types that are part of the language, how to write them, and how to get from one to another. The methods of these
types are listed in [Built-in functions and methods](builtins.md); types of your own are in
[Records and sum types](records.md).

## Every value has one type

The compiler knows the type of every value before the program runs, and a value never changes its type. You mostly
write types in the parameters and results of functions and in the fields of records. Elsewhere the compiler works them
out.

| Type | Values | Size in bytes |
|---|---|---|
| `int` | whole numbers from -2^63 to 2^63 - 1 | 8 |
| `i8`, `i16`, `i32`, `i64` | whole numbers with 8, 16, 32 or 64 bits | 1, 2, 4, 8 |
| `u8`, `u16`, `u32`, `u64` | the same without negative numbers | 1, 2, 4, 8 |
| `isize`, `usize` | whole numbers as wide as an address, signed and unsigned | 8 |
| `f64`, `f32` | floating-point numbers with 64 or 32 bits | 8, 4 |
| `bool` | `true` and `false` | 1 |
| `char` | one Unicode character | 4 |
| `str` | text in UTF-8 | 24, and the text |
| `bytes` | a sequence of bytes | 24, and the bytes |
| `Duration` | a length of time in whole nanoseconds | 8 |
| `Size` | an amount of data in whole bytes | 8 |
| `Range<T>` | the numbers or characters between two ends | depends on `T` |
| `(A, B)` | a tuple: a fixed number of values, each with its own type | its parts |
| `[T]` | a list, which can grow | 24, and the elements |
| `{K: V}` | a map from keys to values | 32, and the entries |
| `Set<T>` | a set | 32, and the elements |
| `[T; N]` | a fixed array of `N` elements | its elements |
| `Slice<T>`, `SliceMut<T>` | a part of a list or an array, borrowed | |
| `fc(A, B): R` | a function | 24 |
| `T?` | a `T`, or `none` | depends on `T` |
| `T!`, `T ! E` | a `T`, or an error | depends on `T` |
| `Seq<T>` | elements that are made one at a time while you loop over them | |
| `void` | no value: the result of a function without one | 0 |
| `never` | the result of a function that doesn't return | |

The sizes are those of the systems that Zex 0.2.0 has packages for, which are all 64-bit. `T?` and `T!` are in
[Optional values and errors](errors.md), `Seq` is in [Lending](lending.md), and the types `shared T`, `weak T` and
`Cell<T>` in [Sharing and allocation](sharing.md). Raw pointers, `*T`, are in [Unsafe code and C](unsafe.md).

The names of built-in types are taken: a program that declares its own `type List` or `type Slice` is refused with
E0303.

## Whole numbers

`int` is the type to use unless you have a reason for another. Lengths and indexes are `int`, and a whole number in
the source is an `int` when nothing around it asks for something else.

| Type | Lowest | Highest |
|---|---|---|
| `i8` | -128 | 127 |
| `i16` | -32,768 | 32,767 |
| `i32` | -2,147,483,648 | 2,147,483,647 |
| `i64`, `int`, `isize` | -9,223,372,036,854,775,808 | 9,223,372,036,854,775,807 |
| `u8` | 0 | 255 |
| `u16` | 0 | 65,535 |
| `u32` | 0 | 4,294,967,295 |
| `u64`, `usize` | 0 | 18,446,744,073,709,551,615 |

`int`, `i64` and `isize` have the same values, but they are three different types, and so are `u64` and `usize`. You
convert between them like between any others.

Arithmetic whose result doesn't fit the type stops the program with `panic: integer overflow`, in release builds too.
[Operators](operators.md) has the details, and the methods `wrapping_add`, `saturating_add`, `checked_add` and their
relatives ([Built-in functions and methods](builtins.md#whole-numbers)) do something else instead.

## Floating-point numbers

`f64` is the type of a literal with a point or an exponent. Both types follow IEEE 754, so an operation on them never
panics. It gives `inf`, `-inf` or `nan` instead:

```zex types/float_edges.zex
fc main() {
    fix zero = 0.0
    fix nan = zero / zero
    print("{1.0 / zero} {-1.0 / zero} {nan}")
    print("{nan == nan} {nan != nan} {nan < 1.0} {-0.0 == 0.0}")
    print("{nan.compare(1.0)} {nan.compare(nan)}")
    var readings = [2.0, nan, -1.5]
    readings.sort()
    print(readings)
    print(0.1 + 0.2)
}
```

prints

```text types/float_edges.out
inf -inf nan
false true false true
1 0
[-1.5, 2, nan]
0.30000000000000004
```

`nan` isn't equal to anything, itself included, and every `<`, `<=`, `>` and `>=` with it is false. The method
`compare` puts all numbers in an order all the same: `nan` comes after every other number and is equal to `nan`, and
`-0.0` is equal to `0.0`. `sort` uses that order.

There are no literals for infinity and `nan`. Divide by a variable that holds `0.0`, as above, to get them.

## Literals take the type that is needed

A literal is an `int` or an `f64` only when nothing else is asked for. Where the type is known, from an annotation, a
parameter or the other side of an operator, the literal has that type from the start. A whole number can also become a
floating-point number this way:

```zex types/literals.zex
fc main() {
    fix count = 12
    fix level: u8 = 200
    fix share: f64 = 1
    fix half = share / 2
    fix part: f64 = 1 / 2
    fix weights: [f32] = [1, 2.5]
    print("{count} {level} {share} {half} {part} {weights}")
}
```

prints

```text types/literals.out
12 200 1 0.5 0.5 [1, 2.5]
```

`1 / 2` is `0.5` here because both literals are `f64`. Without the annotation it would be `0`, since both would be
`int`.

The compiler checks that the literal fits. A whole number in the place of an `f32` or `f64` must be one that the type
can hold exactly:

```zex types/literal_too_big.zex
fc main() {
    fix level: u8 = 256
    fix offset: u16 = -1
    fix exact: f32 = 16_777_217
    print("{level} {offset} {exact}")
}
```

is refused:

```text types/literal_too_big.err
error[E0802]: constant out of range
 --> literal_too_big.zex:2:21
  |
2 |     fix level: u8 = 256
  |                     ^^^ the literal 256 does not fit in u8
error[E0802]: constant out of range
 --> literal_too_big.zex:3:23
  |
3 |     fix offset: u16 = -1
  |                       ^^ the literal -1 does not fit in u16
error[E0802]: constant out of range
 --> literal_too_big.zex:4:22
  |
4 |     fix exact: f32 = 16_777_217
  |                      ^^^^^^^^^^ the literal 16_777_217 cannot be represented exactly as f32
  = help: write it as a float literal if rounding is intended
error: could not compile: 3 errors
```

A literal with a point is rounded to the nearest value of its type instead. For an `f32` that can be `inf`: `1e39`
becomes `inf` without a message. A literal above the range of `f64` is refused with E0113.

It doesn't work the other way round. `fix n: int = 1.0` is refused with E0401, even though `1.0` is a whole number.

## Converting between numbers

Only literals adapt. A value that already has a type keeps it, and the two sides of an arithmetic operator must have
the same one:

```zex types/mixed_numbers.zex
fc main() {
    fix items = 3
    fix price = 2.5
    fix stock: i32 = 10
    print(items * price)
    print(stock - items)
}
```

is refused:

```text types/mixed_numbers.err
error[E0406]: invalid operands
 --> mixed_numbers.zex:5:11
  |
5 |     print(items * price)
  |           ^^^^^^^^^^^^^ cannot apply `*` to int and f64
  = help: convert the integer with `.to_f64()`
error[E0406]: invalid operands
 --> mixed_numbers.zex:6:11
  |
6 |     print(stock - items)
  |           ^^^^^^^^^^^^^ cannot apply `-` to i32 and int
  = help: convert one side, for example with `.to_int()`
error: could not compile: 2 errors
```

Convert with a method, which is named after the type it gives:

```zex types/convert.zex
fc main() {
    fix items = 3
    fix price = 2.5
    fix stock: i32 = 10
    print(items.to_f64() * price)
    print(stock.to_int() - items)
    print("{2.9.to_int()} {(-2.9).to_int()} {2.5.round().to_int()}")
    print("{16_777_217.to_f32()} {1e300.to_f32()}")
}
```

prints

```text types/convert.out
7.5
7
2 -2 3
16777216 inf
```

- From a whole number there is `to_int`, `to_i8` … `to_i64`, `to_u8` … `to_u64`, `to_isize`, `to_usize`, `to_f32` and
  `to_f64`. To another whole number the value must fit, or the program panics. To a floating-point number it is
  rounded to the nearest one when it isn't exact, as `16_777_217` is above.
- From a floating-point number there is `to_int`, `to_f32` and `to_f64`. `to_int` cuts off what is behind the point,
  so it goes towards zero; call `round`, `floor` or `ceil` first for something else. It panics when the number is
  outside the range of `int`, and for `nan`. For a smaller type convert twice: `x.to_int().to_u8()`. `to_f32` of a
  number that is too large gives `inf`.
- `c.to_int()` is the Unicode number of a character, and `n.to_char()` gives a `char?`, which is `none` when no
  character has that number.
- A `bool` doesn't convert to a number, and a number isn't a condition. Write `if ok { 1 } else { 0 }` and `n != 0`.

A conversion that doesn't fit stops the program:

```zex types/does_not_fit.zex
fc main() {
    fix total = 70_000
    print(total.to_u16())
}
```

```text types/does_not_fit.panic
panic: integer overflow
  at does_not_fit.zex:3:11
```

Text becomes a number with `to_int` and `to_f64` or the `parse` function of a type, and these return an error when the
text is something else. See [Text and numbers](builtins.md#text-and-numbers).

## `bool`

`bool` has the values `true` and `false`. Comparisons and `!`, `&&`, `||` give one, and `if`, a condition in `loop`
and `assert` need one. Two of them can be compared with `==` and `!=`, but they have no order.

## `char`, `str` and `bytes`

A `char` is one Unicode character: a number from 0 to 0x10FFFF, without the surrogates 0xD800 to 0xDFFF. Characters
compare by that number.

A `str` is a text. It is always valid UTF-8, and it never changes: methods such as `replace` return a new text. Its
length and all positions in it count bytes, not characters. A `bytes` is any sequence of bytes, and doesn't change
either.

```zex types/text.zex
fc main() {
    fix word = "Zoë"
    print("{word.len()} bytes, {word.char_count()} characters")
    loop c in word.chars() {
        print("{c} {c.to_int()}")
    }
    fix raw = word.to_bytes()
    print("{raw.len()} {raw[0]} {raw[2]}")
}
```

prints

```text types/text.out
4 bytes, 3 characters
Z 90
o 111
ë 235
4 90 195
```

A `str` can't be indexed, because one byte of it isn't always a character:

```zex types/index_str.zex
fc main() {
    fix word = "Zoë"
    print(word[0])
}
```

is refused:

```text types/index_str.err
error[E0406]: invalid operands
 --> index_str.zex:3:11
  |
3 |     print(word[0])
  |           ^^^^^^^ a `str` cannot be indexed
  = help: use `.chars()` or `.slice(a, b)`
error: could not compile: 1 error
```

`slice(a, b)` cuts out a part by byte positions, and `chars()` goes through the characters. A `bytes` can be indexed:
`raw[0]` is a `u8`. To get text back from bytes, `raw.to_str()` checks that they are UTF-8, and is an error if not.

Copying a `str` or `bytes` doesn't copy the text. The copies share it, and so do the pieces that `slice`, `trim`,
`split` and `lines` make. A small piece therefore keeps the whole text in memory for as long as the piece is there.

Texts compare byte by byte, which for UTF-8 is the order of the character numbers. It isn't the order of a dictionary:
`"Z" < "a"` is true.

## `Duration` and `Size`

A number with a unit is a `Duration` or a `Size`. The units are `ns`, `us`, `ms`, `s`, `m`, `h` and `d` for time, and
`b`, `kb`, `mb`, `gb` and `tb` for data, where each is 1024 times the one before. [Lexical structure](lexical.md) has
the rules for the literals.

```zex types/units.zex
fc main() {
    fix timeout = 1.5s
    fix limit = 4mb
    print("{timeout} {timeout.to_ms()} {timeout * 2 + 250ms}")
    print("{limit} {limit.to_bytes()} {limit / 4}")
    print("{timeout < 2s} {limit / 1kb} {1s - 3s}")
}
```

prints

```text types/units.out
1500ms 1500 3250ms
4mb 4194304 1mb
true 4096 -2s
```

Both are whole numbers inside, of nanoseconds and of bytes, with the range of `int`. That is about 292 years, and just
under 8,388,608 terabytes. An overflow panics.

You can add and subtract two of the same type, multiply one by an `int`, with the `int` on the right, and divide one
by an `int`. Dividing one by another gives an `int`, without the remainder. Both can become negative. A `Duration` can
also be negated with `-`, but a `Size` can't. A `Duration` and a `Size` don't mix, and neither do they with plain
numbers: take the number out with `to_ms()`, `to_kb()` and so on.

## Ranges

`a..b` is a `Range<T>` of everything from `a` up to but not including `b`, and `a..=b` includes `b`. The ends are two
whole numbers of the same type or two characters. A range whose first end is larger than its second is empty. You can
keep a range in a variable, loop over it and ask whether something is `in` it. How to write one is in
[Operators](operators.md), its methods in [Built-in functions and methods](builtins.md#ranges).

## Tuples

A tuple puts two or more values together without a name for the type. Its parts are `.0`, `.1` and so on, and a
pattern takes them all at once:

```zex types/tuples.zex
fc min_max(readings: [int]): (int, int) {
    var low = readings[0]
    var high = readings[0]
    loop r in readings {
        low = low.min(r)
        high = high.max(r)
    }
    (low, high)
}

fc main() {
    fix range = min_max([18, 24, 15])
    print("{range.0} to {range.1}")
    fix (low, high) = min_max([3])
    print(high - low)
    var position = (0, (2, "north"))
    position.0 = 5
    position.1.0 += 1
    print(position)
    print((1, "a") == (1, "a"))
}
```

prints

```text types/tuples.out
15 to 24
0
(5, (3, "north"))
true
```

A tuple in a `var` can be changed part by part. Two tuples are equal when all their parts are. They have no order, so
`<` is refused. There is no tuple with one part or with none: `(int)` is just `int`. In a tuple value, a comma after the
last part isn't allowed, although it is in lists and maps.

When a tuple gets hard to read, declare a record ([Records and sum types](records.md)).

## Lists, maps and sets

A list holds any number of values of one type, in order. A map holds values under keys, and a set holds values without
repetition. All of them grow as needed.

```zex types/collections.zex
fc main() {
    var queue = ["ann", "bob"]
    queue.push("cy")
    queue[0] = "al"
    print("{queue} {queue[2]} {queue.len()}")

    var ages = {"ann": 31, "bob": 40}
    ages["cy"] = 7
    ages["ann"] = 32
    print("{ages} {ages["bob"]}")

    var seen = Set<int>()
    seen.add(5)
    seen.add(2)
    seen.add(5)
    print("{seen} {2 in seen}")
}
```

prints

```text types/collections.out
["al", "bob", "cy"] cy 3
{"ann": 32, "bob": 40, "cy": 7} 40
{5, 2} true
```

- `[T]` is short for `List<T>`, and `{K: V}` for `Map<K, V>`. The two spellings are the same type, and `zex fmt`
  writes the short one. A set has only the long form, `Set<T>`.
- `[1, 2]` and `{"a": 1}` are literals for lists and maps. When a key is in a map literal twice, the last value
  counts. Sets have no literal: start with `Set<int>()` and `add` to it, or use `to_set()` on the elements of a list,
  `[1, 2].each().to_set()`.
- `[]` and `{}` are empty. So are `List<int>()` and `Map<str, int>()`, which say the type.
- Maps and sets keep the order in which the keys were first added. A new value for an old key doesn't move it;
  removing a key and adding it again puts it at the end.
- Indexes count from 0. Reading or writing `xs[i]` outside the list, or below 0, panics. `m[k] = v` adds the key or
  replaces its value, while reading `m[k]` panics when the key isn't there. `get` returns a `T?` in both cases.

```zex types/missing_key.zex
fc main() {
    fix ages = {"ann": 31}
    print(ages.get("bob") else 0)
    print(ages["bob"])
}
```

prints

```text types/missing_key.out
0
```

and stops:

```text types/missing_key.panic
panic: key not found: "bob"
  at missing_key.zex:4:11
```

The keys of a map and the elements of a set need a hash. Whole numbers, `bool`, `char`, `str`, `bytes`, `Duration` and
`Size` have one, and so do tuples, lists, fixed arrays, optional values, records and sum types when all their parts
have. Floating-point numbers, maps, sets, ranges and functions don't:

```zex types/float_key.zex
fc main() {
    fix names: {f64: str} = {1.5: "low"}
    print(names)
}
```

is refused:

```text types/float_key.err
error[E0907]: key type not supported
 --> float_key.zex:2:16
  |
2 |     fix names: {f64: str} = {1.5: "low"}
  |                ^^^^^^^^^^ `f64` has no `Hash`, so it cannot be a key of a `Map` or an element of a `Set`
  = help: `nan` is not equal to itself: use a whole number or a text
error: could not compile: 1 error
```

A type that defines its own `eq` needs its own `hash` too; see [Interfaces and generics](interfaces.md).

## Fixed arrays

`[T; N]` is an array whose length is part of its type. Its elements lie directly in the variable or in the record that
has the array as a field, and nothing is allocated for them.

```zex types/arrays.zex
const WIDTH = 3

type Row = [int; WIDTH]

fc total(row: Row): int { row[0] + row[1] + row[2] }

fc main() {
    fix weekdays: [str; 2] = ["Sat", "Sun"]
    var grid = [[0; WIDTH]; 2]
    grid[1][2] = 7
    print("{weekdays} {weekdays.len()}")
    print("{grid} {total(grid[1])}")
    var other = grid[1]
    other[0] = 1
    print("{grid[1]} {other} {grid[1] == other}")
}
```

prints

```text types/arrays.out
["Sat", "Sun"] 2
[[0, 0, 0], [0, 0, 7]] 7
[0, 0, 7] [1, 0, 7] false
```

- `[v; N]` makes an array with `N` copies of `v`. The type of `v` must be `Copy`, so `[[1]; 3]`, which would repeat a
  list, is refused with E0417.
- `[1, 2]` is a list unless an array is asked for. With `fix pair: [int; 2] = [1, 2]` it is one, and the number of
  elements must be right.
- `N` is a whole number that the compiler can compute: a literal, a `const` of the module (not one in a function), a
  value parameter ([Interfaces and generics](interfaces.md)), or an expression of those, such as `WIDTH * 2`. It can
  be 0.
- Assigning an array copies it when its elements can be copied.
- A list and an array are different types. Neither turns into the other by itself, and they can't be compared.

An index that is a constant is checked by the compiler:

```zex types/array_index.zex
fc main() {
    fix hours = [0; 24]
    print(hours[24])
}
```

is refused:

```text types/array_index.err
error[E0434]: array index out of range
 --> array_index.zex:3:17
  |
3 |     print(hours[24])
  |                 ^^ index 24 is out of range for an array of length 24
error: could not compile: 1 error
```

Any other index is checked when the program runs, and panics like that of a list. To change every element, write
`loop x in mut row`. A function that takes arrays of any length takes a `Slice<T>`, or has the length as a parameter
([Interfaces and generics](interfaces.md)).

## Slices

`xs[a..b]` is a part of a list or a fixed array, without a copy: a `Slice<T>`. `xs[a..]`, `xs[..b]`, `xs[a..=b]` and
`xs[..]` work too. As a parameter, `Slice<T>` accepts lists and arrays of any length. `SliceMut<T>` is a part that the
function can change, and the call says `mut`:

```zex types/slices.zex
fc total(prices: Slice<int>): int { prices.each().sum() }

fc clear(mut prices: SliceMut<int>) {
    loop p in mut prices { p = 0 }
}

fc main() {
    var prices = [5, 7, 9, 11]
    fix fixed: [int; 2] = [1, 2]
    print("{total(prices[..])} {total(prices[1..3])} {total(prices[2..])} {total(fixed[..])}")
    clear(mut prices[..=1])
    print(prices)
}
```

prints

```text types/slices.out
32 16 20 3
[0, 0, 9, 11]
```

The range must lie within the list, or the program panics: `slice out of range: start 0, end 2, length 1`. A list
isn't turned into a slice by itself, so write `total(prices[..])` or `total(prices.view())`, not `total(prices)`.

A slice can't be indexed with `[i]`. Loop over it, or use its method `get` ([Lending](lending.md)), which gives a `T`,
not a `T?`, and panics outside the slice. A slice borrows the list, which can't change as long as the slice is used, and
a slice can't be put into a list or a record. `str` and `bytes` have the method `slice` instead of `[a..b]`.

## Function types

`fc(int, str): bool` is the type of a function that takes an `int` and a `str` and returns a `bool`. Without a result
the type is `fc(int)`. Parameters have no names there, but `mut` and `own` are part of the type.

```zex types/function_types.zex
fc double(n: int): int { n * 2 }

fc add_vat(n: int): int { n + n / 5 }

fc apply(n: int, steps: [fc(int): int]): int {
    var result = n
    loop step in steps {
        result = step(result)
    }
    result
}

fc main() {
    print(apply(50, [double, add_vat]))
    fix bump: fc(mut int) = fc(mut n) { n += 1 }
    var visits = 9
    bump(mut visits)
    print(visits)
    fix on_exit: (fc())? = none
    print(on_exit == none)
}
```

prints

```text types/function_types.out
120
10
true
```

A value of a function type is the name of a function or a closure ([Functions](functions.md)). Functions can't be
compared, and one can't be printed by itself.

`fc(): int?` is a function that returns an `int?`. For a function that may be missing, put the type in parentheses:
`(fc(): int)?`. To call a function that is in a tuple, give it a name first: `fix f = pair.0`, then `f(5)`.

## `void` and `never`

A function without a result has the result type `void`. You can write `: void`, but nobody needs to. There is no value
of that type, so `fix x = print("a")` is refused with E0401.

`never` is the type of something that doesn't come back: `panic(…)`, and a block that ends in `return`, `fail`,
`break` or `continue`. It fits wherever another type is expected, and that is why one arm of a `match` can panic while
the others give a number. A function of your own can have it as its result, if it can't reach its end:

```zex types/never.zex
fc give_up(why: str): never {
    panic("cannot go on: {why}")
}

fc weight(kind: str): int {
    match kind {
        "letter" -> 20
        "parcel" -> 900
        _ -> give_up("unknown kind {kind}")
    }
}

fc main() {
    print(weight("parcel"))
}
```

prints

```text types/never.out
900
```

## Writing a type

```text
type      = base [ "?" ] [ "!" [ error ] ]
base      = name [ "<" type { "," type } ">" ]
          | "[" type "]"  |  "[" type ";" length "]"  |  "{" type ":" type "}"
          | "(" type { "," type } ")"
          | "fc" "(" [ [ "mut" | "own" ] type { "," [ "mut" | "own" ] type } ] ")" [ ":" type ]
```

A name can have its module in front, as in `time.Date`. `T??` isn't a type (E0211). A value of a type must be smaller
than 2^31 bytes, where a list counts with its 24 bytes, however many elements it has. That limit and those on how deep
a type can nest are in [Lexical structure](lexical.md). The complete grammar is in [Grammar](grammar.md).

## What the compiler works out

You can leave out the type of a `fix`, `var` or `const`, the type arguments of most calls, and the parameter types of
a closure that is passed to something with a function type. The type comes from the value, and an expected type goes
into literals:

```zex types/inferred.zex
fc main() {
    fix words = ["pear", "fig"]
    fix lengths = words.map(fc(w) { w.len() })
    var by_length: {int: [str]} = {}
    loop w in words {
        by_length[w.len()] = [w]
    }
    fix marks: [int?] = [4, none]
    fix pair: (int?, f64) = (1, 2)
    print("{lengths} {by_length} {marks} {pair}")
}
```

prints

```text types/inferred.out
[4, 3] {4: ["pear"], 3: ["fig"]} [4, none] (1, 2)
```

A list gets the type of its first element, and the others must match it: `[2.5, 1]` is a list of `f64`, but `[1, 2.5]`
is refused. The same goes for maps. In `[1, none]` the elements are `int?`, but `none` can't come first, and in a map it
needs a written type: `fix m: {int: int?} = {1: 2, 2: none}`.

`[]`, `{}` and `none` say nothing about their type, and what happens to the variable later isn't considered:

```zex types/nothing_to_infer.zex
fc main() {
    var names = []
    names.push("ann")
    print(names)
}
```

is refused:

```text types/nothing_to_infer.err
error[E0405]: cannot infer type
 --> nothing_to_infer.zex:2:17
  |
2 |     var names = []
  |                 ^^ cannot infer the element type of an empty list
  = help: give the variable a type, such as `fix xs: [int] = []`
error: could not compile: 1 error
```

The parameters and the result of a function are never worked out from its body. Write them.

## What converts by itself

Very little. When a value is assigned, passed as an argument or returned:

- a `T` becomes a `T?` or a `T!`, but not in a `mut` argument
- a value becomes the interface type that its type declares ([Interfaces and generics](interfaces.md))

For the literal of a tuple, a list or a map this also works for its parts, as with `marks` and `pair` above. It
doesn't work for a variable: an `(int, str)` in a variable doesn't become an `(int?, str)`. A type with a condition
can be used as the type it is based on ([Types with conditions](where.md)). Everything else that doesn't match is
E0401.

## Other names for a type

`type` with `=` gives a type a second name:

```zex types/aliases.zex
type UserId = int
type Scores = {UserId: [int]}
type Pair<T> = (T, T)

fc best(scores: Scores, id: UserId): int { scores[id].each().max() else 0 }

fc main() {
    fix scores: Scores = {7: [3, 9, 4]}
    fix plain: int = 7
    fix ends: Pair<str> = ("a", "z")
    print("{best(scores, plain)} {ends}")
}
```

prints

```text types/aliases.out
9 ("a", "z")
```

The new name means the same type. A `UserId` can be used as an `int` and the other way round, so an alias protects
from no mix-up; for that, declare a record, or add a condition with `where`. Messages of the compiler show the type
behind the name. An alias can have type parameters, can't refer to itself (E0302), and can't be called like a
constructor (E0419): write `[]`, not `Names()`, for `type Names = [str]`.

## What can be compared and printed

| Type | `==` | `<` | `print` | Key |
|---|---|---|---|---|
| whole numbers, `char`, `str`, `Duration`, `Size` | yes | yes | yes | yes |
| `f32`, `f64` | yes | yes | yes | no |
| `bool` | yes | no | yes | yes |
| `bytes` | yes | no | no | yes |
| tuples, lists, fixed arrays, `T?` | yes | no | yes | yes |
| maps, sets | yes | no | yes | no |
| ranges | yes | no | yes | no |
| functions | no | no | no | no |

For a type with parts, a "yes" needs the same of all its parts. Functions are an exception: in a list, a tuple, a map or
a record they are printed as `<fn>`. Two maps or sets are equal when they have the same contents, in whatever order.
`bytes` can be printed as part of something else, where they look like `[104, 105]`. Records and sum types get `==`,
`print` and the hash from their fields, and can define all of these themselves ([Interfaces and
generics](interfaces.md)).

## Copied or moved

Numbers, `bool`, `char`, `str`, `bytes`, `Duration`, `Size` and ranges are copied when you assign them or pass them
on. So are tuples, fixed arrays and optional values made only of these. A list, a map, a set and a function have one
owner. To hand one over you write `own`, and `clone()` makes a second list, map or set. A function has no `clone`.

```zex types/copied.zex
fc main() {
    fix port = 80
    var next = port
    next += 1
    print("{port} {next}")

    fix hosts = ["a", "b"]
    var more = hosts.clone()
    more.push("c")
    print("{hosts} {more}")
    fix all = own more
    print(all)
}
```

prints

```text types/copied.out
80 81
["a", "b"] ["a", "b", "c"]
["a", "b", "c"]
```

[Ownership](ownership.md) explains what else you can do, and when a value goes away.

## What the compiler refuses

| Code | When |
|---|---|
| [E0302](../ERRORS.md#e0302-unknown-type) | A type that doesn't exist, or an alias that refers to itself |
| [E0401](../ERRORS.md#e0401-mismatched-types) | A value of one type where another is needed |
| [E0405](../ERRORS.md#e0405-cannot-infer-type) | Nothing says what type `[]`, `{}`, `none` or a parameter of a closure has |
| [E0418](../ERRORS.md#e0418-wrong-number-of-type-arguments) | A type or a function with the wrong number of type arguments, such as `Map<str>` or `List` |
| [E0907](../ERRORS.md#e0907-key-type-not-supported) | A key of a map or an element of a set that has no hash |

The lengths of arrays that can't be used (E0433) are in [Interfaces and generics](interfaces.md), operands that don't
fit an operator (E0406) and a constant index outside a fixed array (E0434) in [Operators](operators.md), and constants
that don't fit their type (E0802) in [At compile time](compile-time.md).
