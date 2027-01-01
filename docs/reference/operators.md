# Operators

Every operator, how they group, and what each one does with each type of value: arithmetic, comparison, ranges,
indexing, `else`, `as` and assignment. The last part is about the order in which the parts of an expression run.

Operators on your own types are methods of interfaces in `core.ops`; that's in [interfaces.md](interfaces.md). This
chapter is about the built-in types.

## Precedence

From the operators that bind least to those that bind most. Operators on one line have the same precedence.

| Level | Operators | Grouping |
|---|---|---|
| 1 | `\|\|` | from the left |
| 2 | `&&` | from the left |
| 3 | `==` `!=` `<` `<=` `>` `>=` `in` `!in` | not chained |
| 4 | `else` | from the left |
| 5 | `..` `..=` | not chained |
| 6 | `\|` | from the left |
| 7 | `^` | from the left |
| 8 | `&` | from the left |
| 9 | `<<` `>>` | from the left |
| 10 | `+` `-` | from the left |
| 11 | `*` `/` `%` | from the left |
| 12 | `-x` `!x` `~x` `try x` `shared x` | prefix |
| 13 | `f(x)` `a[i]` `a.b` `a?.b` `x as T` | suffix, from the left |

Four things follow from the table that are easy to get wrong. The bit operators bind more tightly than comparisons, so
`flags & 1 == 0` tests the bit. Shifts bind less tightly than `+`. A prefix operator applies to everything behind it
that is joined with dots, calls and brackets, so `-3.abs()` is minus the absolute value of 3. And `else` takes all the
arithmetic on its right.

```zex operators/precedence.zex
fc main() {
    print(2 + 3 * 4)
    print((2 + 3) * 4)
    print(20 - 5 - 3)
    print(1 << 2 + 1)
    print(6 & 3 == 2)
    print(-3.abs())
    print(1 + 2 in 0..5)
    print("12".to_int() else 0 + 100)
    print(("12".to_int() else 0) + 100)
}
```

prints

```text operators/precedence.out
14
20
12
8
true
-3
true
12
112
```

Comparisons don't chain, and neither do ranges. Write `18 <= age && age < 65`, or `age in 18..65`.

```zex operators/chained.zex
fc main() {
    fix age = 30
    print(18 <= age < 65)
}
```

```text operators/chained.err
error[E0203]: operators cannot be chained
 --> chained.zex:3:21
  |
3 |     print(18 <= age < 65)
  |                     ^ comparison and range operators cannot be chained
error: could not compile: 1 error
```

`=`, `+=` and the like aren't operators in this sense. They make statements, not expressions, so `x = y = 1` and
`if (x = 1)` don't exist. Zex has no `++` and no `--` (`--a` is `a` negated twice), no `?:` (use `if` with `else`), and
no unary `+`.

`f<T>(x)` can look like two comparisons. When a `<` after a name can be read as the start of type arguments, and `(` or
`.` follows the closing `>`, it is read that way. In the rare call `pair(a < b, c > (d))`, put the first comparison in
parentheses.

## Numbers and their types

Both sides of an arithmetic, bit or comparison operator must have the same type, and the result of arithmetic has that
type too. Nothing is converted silently, not even from a small integer type to a larger one, or between `int` and `i64`.

Literals are the exception, because a literal has no fixed type yet:

- A literal on one side takes the type of the other side. This includes an integer literal next to a float.
- Where a type is expected, as after `fix x: f64 =`, in an argument or in a `return`, every literal that is an operand
  takes that type. The object of a method call doesn't: `3.max(4)` is an `int`.
- An expression of several literals on the right takes the type of the left side: `weight * (1 + 1)`. On the left it is
  worked out first, on its own: `1 / 2 + 0.5` divides two `int`s.
- Without any of these, an integer literal is an `int` and a float literal an `f64`.

A float literal never becomes an integer. A named constant isn't a literal; it has the type it was declared with.

```zex operators/literal_types.zex
fc main() {
    fix weight = 2.5
    fix level: u8 = 200
    print(weight * 2)
    print(3 - weight)
    print(weight * (1 + 1))
    print(level / 3)
    fix half: f64 = 1 / 2
    print(half)
    print(1 / 2)
}
```

```text operators/literal_types.out
5
0.5
5
66
0.5
0
```

```zex operators/mixed_types.zex
fc main() {
    fix count = 3
    fix price = 2.5
    fix small: i32 = 7
    print(count * price)
    print(count + small)
    print(1 / 2 + 0.5)
}
```

is refused:

```text operators/mixed_types.err
error[E0406]: invalid operands
 --> mixed_types.zex:5:11
  |
5 |     print(count * price)
  |           ^^^^^^^^^^^^^ cannot apply `*` to int and f64
  = help: convert the integer with `.to_f64()`
error[E0406]: invalid operands
 --> mixed_types.zex:6:11
  |
6 |     print(count + small)
  |           ^^^^^^^^^^^^^ cannot apply `+` to int and i32
  = help: convert one side, for example with `.to_i32()`
error[E0406]: invalid operands
 --> mixed_types.zex:7:11
  |
7 |     print(1 / 2 + 0.5)
  |           ^^^^^^^^^^^ cannot apply `+` to int and f64
  = help: convert the integer with `.to_f64()`
error: could not compile: 3 errors
```

### Conversions

A conversion is a method call: `to_int`, `to_i8`, `to_u32`, `to_f32`, `to_f64` and so on, one for each number type. A
floating-point number has only `to_int`, `to_f32` and `to_f64`.

- Between integer types, a value that doesn't fit panics with "integer overflow".
- From a float to an integer, the fraction is cut off, toward zero. Infinity or a value out of range panics with
  "integer overflow", `nan` with "cannot convert nan to int".
- To a float, the nearest value is taken, and an `f64` too large for an `f32` becomes infinite. An `f64` holds every
  integer up to 2^53 exactly, an `f32` up to 2^24.
- A `char` gives its number with `to_int()`. An integer gives a `char?` with `to_char()`, `none` if there's no such
  character. `bool` has no conversion to a number; write `if b { 1 } else { 0 }`.
- `to_int()` and `to_f64()` of a string read a number and give `int!` and `f64!`, see [errors.md](errors.md).

```zex operators/conversions.zex
fc main() {
    fix count = 3
    fix price = 2.5
    print(count.to_f64() * price)
    print(price.to_int())
    print((-price).to_int())
    print(200.to_u8())
    print('A'.to_int())
    print(66.to_char() else '?')
    print("15".to_int() else 0)
    print(count.to_str() + " cups")
}
```

```text operators/conversions.out
7.5
2
-2
200
65
B
15
3 cups
```

## Arithmetic

`+`, `-`, `*`, `/` and `%` work on every number type, and `-x` on the signed integers and the floats.

With integers, `/` cuts the fraction off, toward zero, and `%` is what is left: `a / b * b + a % b` is `a`. So `%` has
the sign of the left side, or is 0. With floats, `/` divides exactly as far as the type allows, and `%` is the rest
after a whole number of times.

```zex operators/arithmetic.zex
fc main() {
    print("{7 / 2} {-7 / 2} {7 / -2}")
    print("{7 % 2} {-7 % 2} {7 % -2}")
    print("{7.0 / 2.0} {-7.5 % 2.0}")
    print("{1.0 / 0.0} {-1.0 / 0.0} {0.0 / 0.0}")
    print(0.1 + 0.2)
}
```

```text operators/arithmetic.out
3 -3 -3
1 -1 1
3.5 -1.5
inf -inf nan
0.30000000000000004
```

Floats follow IEEE 754. They never panic: a result that is too large is infinite, and `0.0 / 0.0` is `nan`.

### Overflow and division by zero

An integer result that doesn't fit its type stops the program with a panic, "integer overflow". This holds for each type
in its own range, for `-x`, for `+=` and the like, and in release builds as well. Dividing by zero, with `/` or `%`,
panics with "division by zero". The smallest value divided by -1 overflows; its `%` by -1 is 0.

```zex operators/overflow.zex
fc main() {
    var level: u8 = 250
    level += 5
    print(level)
    level += 1
    print(level)
}
```

It prints

```text operators/overflow.out
255
```

and ends with

```text operators/overflow.panic
panic: integer overflow
  at overflow.zex:5:5
```

When you want something else at the edge, say so with a method. `wrapping_add` starts again at the other end,
`saturating_add` stays at the limit, and `checked_add` gives an optional that is `none` on overflow. The same three
exist for `sub` and `mul`.

```zex operators/overflow_methods.zex
fc main() {
    fix level: u8 = 250
    print(level.wrapping_add(10))
    print(level.saturating_add(10))
    print(level.checked_add(10))
    print(level.checked_add(5))
}
```

```text operators/overflow_methods.out
4
255
none
255
```

In a constant the same mistakes are found at compile time. This is only so for `const` and other places that need a
constant expression. `print(1 / 0)` in a function compiles, and panics when it runs.

```zex operators/constants.zex
const PER_DAY = 100 / 0
const MASK: u8 = 1 << 8
const BIG = 9_223_372_036_854_775_807 + 1

fc main() {
    print("{PER_DAY} {MASK} {BIG}")
}
```

```text operators/constants.err
error[E0801]: division by zero in a constant
 --> constants.zex:1:23
  |
1 | const PER_DAY = 100 / 0
  |                       ^ division by zero in a constant expression
error[E0802]: constant out of range
 --> constants.zex:2:18
  |
2 | const MASK: u8 = 1 << 8
  |                  ^^^^^^ shift by 8 is out of range
error[E0802]: constant out of range
 --> constants.zex:3:13
  |
3 | const BIG = 9_223_372_036_854_775_807 + 1
  |             ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ the value 9223372036854775808 does not fit in int
error: could not compile: 3 errors
```

## Bits

`&`, `|`, `^`, `~`, `<<` and `>>` work on integers of every size, and on nothing else. Both sides have the same type,
the count of a shift included.

- `~x` turns every bit around. For a signed type that is `-x - 1`.
- `>>` keeps the sign of a signed number, so it rounds down: `-1 >> 1` is -1. For an unsigned type zeros come in.
- `<<` is checked like a multiplication: when the result doesn't fit the type, it panics with "integer overflow". It
  doesn't push bits out silently. To drop them, mask first.
- A shift count that is negative, or not smaller than the number of bits of the type, panics with the same message, for
  both directions.

```zex operators/bits.zex
fc main() {
    fix flags: u8 = 0b1010_0110
    print("{flags & 0x0F:08b}")
    print("{flags | 0b1:08b}")
    print("{flags ^ 0xFF:08b}")
    print("{~flags:08b}")
    print("{flags >> 4:08b}")
    print(1 << 10)
    print(-16 >> 2)
    print(~5)
}
```

```text operators/bits.out
00000110
10100111
01011001
01011001
00001010
1024
-4
-6
```

`&` and `|` don't work on `bool`. Use `&&` and `||`, and `!=` for "one but not both".

## Logic

`&&`, `||` and `!` take and give `bool`. The right side of `&&` runs only if the left side is `true`, and the right side
of `||` only if the left side is `false`.

```zex operators/logic.zex
fc is_open(day: str): bool {
    print("asked about {day}")
    day != "Sunday"
}

fc main() {
    print(is_open("Sunday") && is_open("Monday"))
    print(is_open("Monday") || is_open("Sunday"))
    print(!is_open("Sunday"))
}
```

```text operators/logic.out
asked about Sunday
false
asked about Monday
true
asked about Sunday
true
```

A condition has to be a `bool` too. A number, a string or a list isn't true or false by itself; compare it with
something.

```zex operators/truthy.zex
fc main() {
    fix count = 2
    if count { print("some") }
    fix name = "An"
    print(!name)
}
```

```text operators/truthy.err
error[E0401]: mismatched types
 --> truthy.zex:3:8
  |
3 |     if count { print("some") }
  |        ^^^^^ expected bool, found int
error[E0401]: mismatched types
 --> truthy.zex:5:12
  |
5 |     print(!name)
  |            ^^^^ expected bool, found str
error: could not compile: 2 errors
```

## Equality

`==` and `!=` compare values, not places in memory. They work on all built-in types with parts that can be compared, and
on your own types without any code:

- Two records, tuples, lists or fixed arrays are equal when all their parts are, in the same order. Two variants are
  equal when they are the same variant with equal fields.
- Two maps or two sets are equal when they have the same entries, whatever order these were added in.
- Two optionals are equal when both are `none`, or both have equal values.
- Two ranges are equal when they have the same ends and are of the same kind; `0..3` isn't equal to `0..=2`.
- Floats compare as IEEE 754 says: `nan` isn't equal to anything, itself included, and `0.0` equals `-0.0`. This also
  holds for a float inside a list or a record.

```zex operators/equality.zex
type Point {
    x: int
    y: int
}

fc main() {
    print(Point(x: 1, y: 2) == Point(x: 1, y: 2))
    print([1, 2] == [2, 1])
    print({"a": 1, "b": 2} == {"b": 2, "a": 1})
    print((1, "one") != (1, "One"))

    fix found: int? = 3
    fix missing: int? = none
    print("{found == none} {found == missing} {missing == none}")

    fix nan = 0.0 / 0.0
    print("{nan == nan} {nan != nan} {[nan] == [nan]} {0.0 == -0.0}")
}
```

```text operators/equality.out
true
false
true
true
false false true
false true false true
```

Both sides must have the same type. An optional can't be compared with a plain value, except with `none`: write
`found else 0 == 3`, or test for `none` first. `none == none` is refused, since nothing says what is missing.

Functions, and values of an interface type, can't be compared, nor can anything that contains a function. A type with an
`eq` method of its own uses that; see [interfaces.md](interfaces.md).

## Order

`<`, `<=`, `>` and `>=` work on numbers, `char`, `str`, `Duration`, `Size`, and types that implement `Ord`.

Strings are compared byte by byte, which is the order of the character numbers: all capitals come before all small
letters, and `z` before `é`. A string comes before every longer one that starts with it. This isn't the order of a
dictionary in any language.

With `nan` on either side, all four are `false`.

```zex operators/ordering.zex
fc main() {
    print("apple" < "banana")
    print("Zoo" < "apple")
    print("app" < "apple")
    print('a' <= 'z')
    print(90s > 1m)
    fix nan = 0.0 / 0.0
    print("{nan < 1.0} {nan >= 1.0}")
}
```

```text operators/ordering.out
true
true
true
true
true
false false
```

`bool`, tuples, lists, maps and optionals have no order. These four comparisons are all refused:

```zex operators/compare_wrong.zex
fc main() {
    fix found: int? = 3
    fix small: i32 = 3
    fix count = 3
    print(found == 3)
    print(small == count)
    print([1, 2] < [1, 3])
    print(3 == "3")
}
```

```text operators/compare_wrong.err
error[E0406]: invalid operands
 --> compare_wrong.zex:5:11
  |
5 |     print(found == 3)
  |           ^^^^^^^^^^ cannot compare int? with int
error[E0406]: invalid operands
 --> compare_wrong.zex:6:11
  |
6 |     print(small == count)
  |           ^^^^^^^^^^^^^^ cannot compare i32 with int
error[E0406]: invalid operands
 --> compare_wrong.zex:7:11
  |
7 |     print([1, 2] < [1, 3])
  |           ^^^^^^^^^^^^^^^ values of type [int] cannot be ordered with `<`
  = help: implement the `Ord` interface
error[E0406]: invalid operands
 --> compare_wrong.zex:8:11
  |
8 |     print(3 == "3")
  |           ^^^^^^^^ cannot compare int with str
error: could not compile: 4 errors
```

## `in` and `!in`

`x in c` tests whether `c` contains `x`, and `x !in c` is the opposite. `!in` is one word, without a space.

| Right side | Tests |
|---|---|
| a range | whether the value lies in it |
| a list or a set | whether an element is equal to it |
| a map | whether it is a key |
| a string | whether the string on the left is part of it; the empty string always is |

```zex operators/membership.zex
fc main() {
    fix stock = {"tea": 12, "cake": 0}
    print("tea" in stock)
    print("milk" !in stock)
    print(3 in [1, 2, 3])
    print(10 in 0..10)
    print('e' in 'a'..='f')
    print("ell" in "hello")
}
```

```text operators/membership.out
true
true
true
false
true
true
```

The left side has the element type of the right side. A literal on the left takes that type, but not the other way
round: with a `u8` called `n`, `n in [1, 2]` and `n in 1..=5` are refused, because those are a list and a range of
`int`. For a character in a string, make it a string: `c.to_str() in text`.

`in` doesn't work on fixed arrays, slices, tuples and `bytes`. A fixed array has the method `contains`.

After `loop`, a name followed by `in` starts a loop over elements. A condition with `in` needs parentheses there:
`loop (job in waiting) { ... }`.

## Ranges

`a..b` goes from `a` up to but not including `b`; `a..=b` includes `b`. Both ends are integers of one type, or both are
`char`. The result is a value of type `Range<T>`, which can be kept in a variable, looped over and compared.

If the end lies before the start, the range is empty. That's not an error, and a loop over it does nothing. Ranges only
go up; `(1..5).rev()` goes down.

```zex operators/ranges.zex
fc main() {
    fix days = 1..=5
    fix hours = 9..17
    print("{days} {hours}")
    print("{days.len()} {hours.len()} {(5..1).len()}")
    fix start = 2
    print(start + 1..start * 5)
    loop letter in 'a'..'d' { print(letter) }
    loop n in 5..1 { print(n) }
}
```

```text operators/ranges.out
1..=5 9..17
5 8 0
3..10
a
b
c
```

There are no ranges of floats, strings or durations. Compare with `>=` and `<` instead.

Between brackets after a value, an end can be left out: `xs[a..]`, `xs[..b]`, `xs[..=b]`, `xs[..]`. Anywhere else a
range needs both:

```zex operators/open_range.zex
fc main() {
    fix early = ..5
    fix late = [3..]
    print("{early} {late}")
}
```

```text operators/open_range.err
error[E0214]: range without an end outside index brackets
 --> open_range.zex:2:17
  |
2 |     fix early = ..5
  |                 ^^^ a range without a start or an end is only allowed inside index brackets
  = help: write both ends, such as `0..3`; `xs[..3]` and `xs[1..]` work inside `[ ]`
error[E0214]: range without an end outside index brackets
 --> open_range.zex:3:17
  |
3 |     fix late = [3..]
  |                 ^^^ a range without a start or an end is only allowed inside index brackets
  = help: write both ends, such as `0..3`; `xs[..3]` and `xs[1..]` work inside `[ ]`
error: could not compile: 2 errors
```

## Fields, elements and slices

`a.b` is a field or a method of `a`, and `pair.0` the first part of a tuple. `a?.b` is for an optional `a`: it gives
`none` if `a` is `none`, and otherwise the field or the result of the method as an optional ([errors.md](errors.md)).

`a[i]` is an element:

| `a` | `i` | Gives |
|---|---|---|
| a list `[T]` | an `int` | the element; the first is 0 |
| a fixed array `[T; N]` | any integer | the element |
| `bytes` | an `int` | a `u8`, only for reading |
| a map `{K: V}` | a `K` | the value for the key |

An index that is negative or not less than the length panics, and so does a key that isn't in the map ("key not found").
There's no counting from the end; `xs[-1]` panics. `get(i)` and `get(key)` give an optional instead.

```zex operators/past_the_end.zex
fc main() {
    fix sales = [40, 10, 30, 20]
    fix last = sales.len()
    print(sales[last])
}
```

```text operators/past_the_end.panic
panic: index out of range: index 4, length 4
  at past_the_end.zex:4:11
```

For a list or a fixed array, `a[i..j]` is a slice, a `Slice<T>`: a view of a part, without a copy. The range is written
directly between the brackets; a variable that holds a range isn't accepted there. A missing start is 0 and a missing
end the length. The start may be equal to the length, which gives an empty slice. If the start lies after the end, or an
end lies outside, it panics with "slice out of range".

```zex operators/elements.zex
fc sum(numbers: Slice<int>): int {
    var total = 0
    loop n in numbers { total += n }
    total
}

fc main() {
    fix sales = [40, 10, 30, 20]
    fix ages = {"An": 31}
    fix pair = ("tea", 3)
    print("{sales[0]} {sales[sales.len() - 1]} {ages["An"]} {pair.0}")
    print(sum(sales[1..3]))
    print(sum(sales[..2]))
    print(sum(sales[2..]))
    print(sum(sales[..=2]))
    print(sum(sales[..]))
    print(sales[4..].len())
}
```

```text operators/elements.out
40 20 31 tea
40
50
50
80
100
0
```

A slice itself has no brackets: read an element of a slice `s` with `s.get(i)`, which panics outside it, and a part with
`s.slice(i, j)`. The result of `xs[1..3]` is best looped over or passed on. Printing it shows how it is made, with the
whole list it looks into. `mut xs[i..j]` gives a slice for changing; [lending.md](lending.md) has the rules for both.

`bytes` have no slices with brackets, and a `str` has no brackets at all, since its characters don't all have the same
length. Both have `slice(i, j)`, which counts bytes ([builtins.md](builtins.md)).

A constant index into a fixed array is checked at compile time:

```zex operators/array_index.zex
fc main() {
    fix week: [int; 7] = [0; 7]
    print(week[7])
    fix name = "An"
    print(name[0])
}
```

```text operators/array_index.err
error[E0434]: array index out of range
 --> array_index.zex:3:16
  |
3 |     print(week[7])
  |                ^ index 7 is out of range for an array of length 7
error[E0406]: invalid operands
 --> array_index.zex:5:11
  |
5 |     print(name[0])
  |           ^^^^^^^ a `str` cannot be indexed
  = help: use `.chars()` or `.slice(a, b)`
error: could not compile: 2 errors
```

## Durations and sizes

`Duration` and `Size` have a small arithmetic of their own. With `D` for either of the two:

| Expression | Gives |
|---|---|
| `D + D`, `D - D` | `D` |
| `D * int`, `D / int` | `D`; the division cuts off toward zero |
| `D / D` | an `int`, cut off toward zero |
| `-D` | `D`, only for `Duration` |

Both sides are of the same type: a duration and a size don't mix. The number is on the right, and it is an `int`:
`5s * 2` works, `2 * 5s` and `5s * 1.5` don't. There's no `%`. Overflow and division by zero panic as they do for `int`.
A result can be negative.

```zex operators/durations.zex
fc main() {
    print(5s + 200ms)
    print(1m * 3)
    print(10s / 4)
    print(10s / 3s)
    print(200ms - 1s)
    print(-5s)
    print(1gb / 4kb)
    print(4kb > 4000b)
}
```

```text operators/durations.out
5200ms
3m
2500ms
3
-800ms
-5s
262144
true
```

## Strings

`+` joins two strings, and `+=` adds to the end of a variable. No other arithmetic works on strings, and `+` converts
nothing: `"a" + 1` is refused. Use `"a{n}"`, or `"a" + n.to_str()`. Lists aren't joined with `+` either.

## `else`

`value else other` gives the value inside an optional or a `T!`, and `other` if there's none. The right side runs only
when it is needed. It can be an expression, a block, or a jump: `return`, `fail`, `break` or `continue`. If it is an
optional itself, so is the result, and another `else` can follow. A `T!` can't stand there without `try`.

```zex operators/fallback.zex
fc main() {
    fix prices = {"tea": 3}
    fix home: int? = none
    fix shop: int? = 9
    print(prices.get("cake") else 0)
    print(home else shop else 1)
    print(prices.get("tea") else 1 == 3)
    fix cake = prices.get("cake") else {
        print("no price for cake")
        5
    }
    print(cake)
    fix milk = prices.get("milk") else return
    print(milk)
}
```

```text operators/fallback.out
0
9
true
no price for cake
5
```

The last `print` never runs. `value` has to be able to be missing; `else` after an `int` is
[E0406](../ERRORS.md#e0406-invalid-operands). `else`, `try` and the name `err` that an `else` can use are described in
[errors.md](errors.md). An `else` right behind the block of an `if` belongs to the `if`.

## `as`

`x as T` asks whether a value of an interface type holds a `T`, and gives a `T?`. `T` is one of your own types that
implements the interface. Errors are interface values too, so this is how you find out which error you have.

```zex operators/downcast.zex
interface Shape { fc area(self): f64 }

type Square: Shape {
    side: f64

    fc area(self): f64 { self.side * self.side }
}

type Circle: Shape {
    radius: f64

    fc area(self): f64 { 3.14 * self.radius * self.radius }
}

fc main() {
    fix shape: Shape = Square(side: 2.0)
    print(shape as Square)
    print(shape as Circle)
    fix side = (shape as Square)?.side else 0.0
    print(side)
}
```

```text operators/downcast.out
Square(side: 2)
none
2
```

The result is a copy, so the type needs `Clone`, which most types have by themselves. `as` doesn't convert numbers:

```zex operators/as_number.zex
fc main() {
    fix count = 3
    print(count as f64)
}
```

```text operators/as_number.err
error[E0423]: invalid `as`
 --> as_number.zex:3:11
  |
3 |     print(count as f64)
  |           ^^^^^^^^^^^^ `as` converts an interface value to a concrete type; found int
  = help: convert numbers with methods such as `.to_int()` or `.to_f64()`
error: could not compile: 1 error
```

A type with a `where` condition can't be asked for, because an interface value holds it as its base type. Ask for the
base type, then convert ([where.md](where.md)).

## Assignment

`place = value` stores a value. The place is a variable, a field, a part of a tuple, or an element, in any combination:
`x`, `p.x`, `t.0`, `xs[i]`, `m[key].x`. The variable at its start has to be declared with `var` or be a `mut` parameter
([bindings.md](bindings.md)). `m[key] = v` on a map adds the key if it isn't there; `xs[i] = v` on a list needs an
element at `i`.

Each binary operator on numbers has an assignment:

```text
+=   -=   *=   /=   %=   &=   |=   ^=   <<=   >>=
```

`x += v` is `x = x + v` with the place worked out only once, and it follows the same rules on types and overflow. The
value is everything to the right, so `n *= 2 + 1` multiplies by 3. `m[key] += v` panics if the key isn't there.

```zex operators/assignment.zex
type Account { balance: int }

fc main() {
    var n = 10
    n -= 2 * 3
    n *= 2 + 1
    print(n)

    var account = Account(balance: 5)
    account.balance += 20
    var visits = {"home": 1}
    visits["home"] += 1
    visits["about"] = 1
    var title = "Ze"
    title += "x"
    print("{account} {visits} {title}")
}
```

```text operators/assignment.out
12
Account(balance: 25) {"home": 2, "about": 1} Zex
```

## The order of evaluation

The parts of an expression run from left to right: operands, arguments (also named ones, in the order they are written),
elements of a list, entries of a map, and the parts of a string with interpolations. Each part is finished before the
next one starts. If one panics, those behind it don't run.

In an assignment to an element, the index or key runs first, then the value, and then the element is looked up and
written. An index that is out of range therefore panics after the right side has run.

```zex operators/order.zex
fc step(n: int): int {
    print("step {n}")
    n
}

fc main() {
    print(step(1) + step(2) * step(3))
    var cells = [0, 0, 0]
    cells[step(1)] = step(20)
    print(cells)
}
```

```text operators/order.out
step 1
step 2
step 3
7
step 1
step 20
[0, 20, 0]
```

A variable with a number, a `str` or another copied value is read when its turn comes. If a later part changes it, the
value that was read stays. This is different for `+=`, which reads the old value last, after the right side has run:

```zex operators/old_value.zex
fc grow(mut n: int): int {
    n += 10
    n
}

fc main() {
    var a = 1
    a = a + grow(mut a)
    print(a)

    var b = 1
    b += grow(mut b)
    print(b)
}
```

```text operators/old_value.out
12
22
```

In `a + grow(mut a)`, `a` was read as 1. With `+=`, `b` was already 11.

A list, a map or another value that isn't copied is only looked at, not read out. In a string it is turned into text when
the whole string is built, so the text shows what a later part did to it:

```zex operators/text_order.zex
fc main() {
    var queue = [1, 2]
    print("{queue} {queue.pop() else 0}")

    var again = [1, 2]
    fix before = "{again}"
    print("{before} {again.pop() else 0}")
}
```

```text operators/text_order.out
[1] 2
[1, 2] 2
```

The same goes for an argument: in `f(xs, wipe(mut xs))` the function `f` gets the list as `wipe` left it. Put the change
in a statement of its own.

Reading an element, `xs[i]`, looks it up in its turn. A number, a string or another value that can be copied is copied
then. A value that can't be copied stays borrowed until the whole expression is done, so a later part can't change the
list; that is an error at compile time, see [lending.md](lending.md).

## What the compiler refuses

| Code | When |
|---|---|
| [E0203](../ERRORS.md#e0203-operators-cannot-be-chained) | a second comparison or range follows one without parentheses |
| [E0214](../ERRORS.md#e0214-range-without-an-end-outside-index-brackets) | a range lacks an end and isn't an index |
| [E0406](../ERRORS.md#e0406-invalid-operands) | an operator, an index or a format doesn't work on the types it is given |
| [E0423](../ERRORS.md#e0423-invalid-as) | `as` is used on a value that isn't of an interface type, or with a type it can't hold |
| [E0434](../ERRORS.md#e0434-array-index-out-of-range) | a constant index is outside a fixed array |
| [E0908](../ERRORS.md#e0908-literal-form-of-a-later-version) | `x.[a, b]` is written, which Zex 0.2.0 doesn't have |

Division by zero and overflow in a constant are [E0801](../ERRORS.md#e0801-division-by-zero-in-a-constant) and
[E0802](../ERRORS.md#e0802-constant-out-of-range), see [compile-time.md](compile-time.md).

A condition or an operand of `&&` that isn't a `bool` is [E0401](../ERRORS.md#e0401-mismatched-types), see
[types.md](types.md). An operator on an optional is [E0409](../ERRORS.md#e0409-optional-value-used-without-handling),
see [errors.md](errors.md).
