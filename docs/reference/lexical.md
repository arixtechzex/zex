# Lexical structure

How the text of a program is read: files and comments, where a statement ends, names, and every kind of literal. The end
of the chapter lists how large and how deeply nested a program can be.

## Source files

A source file ends in `.zex` and is UTF-8. One that isn't valid UTF-8 can't be read at all. A file has at most 4,194,304
bytes (4 MiB); a larger one is refused with [E0215](../ERRORS.md#e0215-source-file-too-large). Each file is a module,
see [modules.md](modules.md).

Spaces, tabs and carriage returns separate tokens and mean nothing else, so files with Windows line ends work.
Indentation has no meaning except in [multi-line strings](#multi-line-strings). A byte order mark is skipped. Other
characters that look like a space, such as a no-break space or a form feed, are errors outside strings and comments
([E0101](../ERRORS.md#e0101-unexpected-character)), and so is any character that can't start a token: `$`, `#`, a
backquote.

## Comments

`//` starts a comment that runs to the end of the line. `/*` starts one that runs to the next `*/`, over several lines
if need be. Block comments don't nest: the first `*/` ends the comment, whatever came before it.

A comment that starts with exactly three slashes documents what is declared right below it. The compiler treats it like
any other comment. The language server, `zex lsp`, shows it in the editor for the name it stands above. Zex 0.2.0 has no
command that makes pages from these comments.

```zex lexical/comments.zex
/// The price with tax, in cents.
/// `rate` is a percentage.
fc with_tax(cents: int, rate: int): int {
    cents + cents * rate / 100
}

fc main() {
    print(with_tax(1000, 8)) // the usual rate
    print(with_tax(1000, /* reduced */ 5))
    /* print(with_tax(1000, 0))
       print(with_tax(1000, 20)) */
}
```

This prints:

```text lexical/comments.out
1080
1050
```

Comments are recognized everywhere between tokens, but not inside a string or a character literal. A block comment that
contains a line end counts as a line end.

## Where a statement ends

A statement ends at the end of its line. There's no `;` at the end, but `;` can separate two statements on one line, and
extra ones do no harm. Two statements on one line without it are an error
([E0209](../ERRORS.md#e0209-expected-end-of-statement)). The same goes for declarations, and for the fields and methods
of a type.

A line end is ignored, and the statement goes on, in three cases:

1. Inside `( )` or `[ ]`. In a `{ }` block within them, such as the body of a closure, line ends count again.
2. After a token that needs something behind it: a binary operator, `=` or a compound assignment such as `+=`, `,`, `:`,
   `->`, `.`, `?.`, `else`, `in`, or an opening `(`, `[` or `{`. A `-` at the end of a line counts, also when it is a
   sign. Words such as `own`, `mut`, `return`, `if`, `try` and `as` don't count, nor do `!` and `~`: what follows them
   must be on the same line.
3. When the next line starts with `.`, `?.` or `else`.

So a long expression breaks after an operator, and a chain of calls before the dot. `zex fmt` breaks lines this way too.

```zex lexical/lines.zex
fc main() {
    fix net_price_in_cents = 1_250
    fix delivery_in_cents = 300
    fix gift_wrapping_in_cents = 150
    fix total = net_price_in_cents + delivery_in_cents + gift_wrapping_in_cents +
        net_price_in_cents * 20 / 100
    fix longest = "the quick brown fox jumps over the lazy dog"
        .split(" ")
        .to_list()
        .filter(fc(word) { word.len() > 4 })
        .join(", ")
    fix port = "a text that is not a number, which could have come from a settings file".to_int()
        else 8080
    print("{total} {longest} {port}")
}
```

It prints:

```text lexical/lines.out
1950 quick, brown, jumps 8080
```

An operator at the start of a line doesn't continue the line before:

```zex lexical/line_start.zex
fc main() {
    fix price = 100
    fix total = price
        + 8
    print(total)
}
```

The first line of `total` is complete, and no expression starts with `+`:

```text lexical/line_start.err
error[E0201]: unexpected token
 --> line_start.zex:4:9
  |
4 |         + 8
  |         ^ expected an expression, found `+`
error: could not compile: 1 error
```

With `-` there's no error, because a new line can start with a negative number. The second line below is a statement of
its own. It computes -8 and drops it, without a warning:

```zex lexical/line_minus.zex
fc main() {
    fix price = 100
    fix total = price
    -8
    print(total)
}
```

```text lexical/line_minus.out
100
```

In the same way, a line that starts with `(` or `[` is a new statement, not a call or an index of what stands above it.

The `{` of a body has to be on the line of its `if`, `loop`, `fc` or `type`, since the line would end before it
otherwise.

## Names

A name starts with a letter or `_` and goes on with letters, digits and `_`. Letters and digits of all scripts count.
Upper and lower case are different. Names are compared character by character: an `é` typed as one character is a valid
name, while an `e` followed by a combining accent is an error, because the accent on its own isn't a letter.

By convention, variables, functions and modules are written `snake_case`, types and variants `PascalCase`, constants
`UPPER_CASE`. The compiler doesn't check this.

```zex lexical/names.zex
fc main() {
    fix größe = 170
    fix số_lượng = 3
    fix view = "contextual words are names here"
    fix _unused = 0
    print("{größe} {số_lượng} {view}")
}
```

```text lexical/names.out
170 3 contextual words are names here
```

A variable whose name starts with `_` gets no warning when nothing uses it. The name `_` alone throws a value away: it
can be written any number of times, and never read. Only the parameters of a function can't have it twice.

### Keywords

These words are reserved and can't be used as names:

```text
as  break  const  continue  defer  else  extern  fail  false  fc  fix  fn
if  import  in  interface  let  loop  match  mut  none  own  pub
return  self  shared  spawn  static  true  try  type  unsafe  var  weak
where  with  yield
```

`fn` and `let` have no use in the language. They're reserved so that a program written by habit, or for an older Zex,
gets a message that names the right word: [E0216](../ERRORS.md#e0216-fn-is-written-fc) says `fc`,
[E0217](../ERRORS.md#e0217-let-is-written-fix) says `fix`. To convert whole files,
use `zex fmt --migrate` of Zex 0.1.0; it is gone in 0.2.0.

After a dot a keyword is accepted as the name of a member, as in `test.fail(...)` from the library. Your own fields and
functions can't have such a name.

### Words with a meaning in one place

These are ordinary names, except in the position given here:

| Word | Special when |
|---|---|
| `test` | it starts a declaration and a string follows: `test "adds" { ... }` |
| `view` | it stands before `type`: `view type Window { ... }` |
| `annotation` | it starts a declaration and a name follows (refused in Zex 0.2.0, [E0902](../ERRORS.md#e0902-construct-of-a-later-version)) |
| `group`, `select` | `{` follows, in an expression |
| `after` | it starts an arm of a `select` |

A variable called `group` can't be written directly before the `{` of a body, except in the condition of `if`, `loop`,
`match` or `with`, where it is read as the variable.

### Names that the language defines

The built-in types (`int`, `str`, `List` and so on), the built-in functions (`print`, `panic`, `assert` and so on) and
the built-in interfaces need no import; [builtins.md](builtins.md) lists them. A module can't declare its own function,
type or constant with one of these names ([E0303](../ERRORS.md#e0303-name-defined-more-than-once)). A local variable may
use one, and hides it until the end of the block. Where a type is expected, the name still means the type.

Four more names appear by themselves in one place: `Self` is the type being declared ([records.md](records.md)), `never`
the type of an expression that gives no value ([types.md](types.md)), `err` the error after `else`
([errors.md](errors.md)), and `it` the value that a `where` condition tests ([where.md](where.md)).

## Integers

An integer is written in decimal, or in hexadecimal after `0x`, binary after `0b`, or octal after `0o`. The prefix is
lower case; the digits `a` to `f` can be either. `_` can stand between digits to group them. In a decimal number it must
have a digit on both sides; after a prefix it only can't be the last character. A decimal number can start with zeros,
which change nothing: `007` is 7.

A literal has no sign of its own. `-5` is the operator `-` and the literal `5`, but the two are checked together, so the
smallest `int` can be written.

Without a reason to be something else, an integer literal is an `int`. Where another integer type or a float type is
expected, it takes that type; [operators.md](operators.md#numbers-and-their-types) has the exact rule.

```zex lexical/integers.zex
fc main() {
    print(1_000_000)
    print(0xFF)
    print(0b1010_0001)
    print(0o755)
    print(-9_223_372_036_854_775_808)

    fix level: u8 = 200
    fix share: f64 = 3
    print(level)
    print(share / 2)
}
```

```text lexical/integers.out
1000000
255
161
493
-9223372036854775808
200
1.5
```

The value has to fit the type, and a float type has to be able to hold it exactly. Both are checked at compile time:

```zex lexical/int_range.zex
fc main() {
    fix level: u8 = 300
    fix ratio: f32 = 16_777_217
    print("{level} {ratio}")
}
```

```text lexical/int_range.err
error[E0802]: constant out of range
 --> int_range.zex:2:21
  |
2 |     fix level: u8 = 300
  |                     ^^^ the literal 300 does not fit in u8
error[E0802]: constant out of range
 --> int_range.zex:3:22
  |
3 |     fix ratio: f32 = 16_777_217
  |                      ^^^^^^^^^^ the literal 16_777_217 cannot be represented exactly as f32
  = help: write it as a float literal if rounding is intended
error: could not compile: 2 errors
```

A hexadecimal literal is a number, not a bit pattern: `0xFF` doesn't fit in an `i8`. A literal that doesn't even fit in
128 bits is refused with [E0113](../ERRORS.md#e0113-literal-out-of-range), whatever its type.

## Floats

A float literal has a decimal point, an exponent, or both. There must be a digit on each side of the point: `1.0` and
`0.5`, not `1.` or `.5`. The exponent is `e` or `E`, an optional sign, and digits. `_` can group the digits as in a
decimal integer. There's no hexadecimal form.

The type is `f64`, or `f32` where that is expected. The value is the nearest one the type has. A number too large for
`f64` is refused with E0113; one too large for `f32` but not for `f64` becomes infinity without a message, and one too
close to zero becomes 0. A float literal never becomes an integer: `fix n: int = 1.0` is an error.

```zex lexical/floats.zex
fc main() {
    print(3.25)
    print(1e9)
    print(2.5e-3)
    print(6.02E+23)
    fix half: f32 = 0.5
    print(half)
}
```

```text lexical/floats.out
3.25
1000000000
0.0025
6.02e23
0.5
```

As the output shows, a float with a whole value is printed without a point. Infinity and "not a number" have no literal;
`1.0 / 0.0` and `0.0 / 0.0` give them.

## Durations and sizes

A decimal number directly followed by a unit is a `Duration` or a `Size`, two types of their own.

| Type | Units | Kept as |
|---|---|---|
| `Duration` | `ns`, `us`, `ms`, `s`, `m` (minutes), `h`, `d` (24 hours) | whole nanoseconds, 64 bits |
| `Size` | `b`, `kb`, `mb`, `gb`, `tb`, each 1024 times the one before | whole bytes, 64 bits |

The number may have a fraction or an exponent, as long as the result is a whole number of nanoseconds or bytes. The
largest duration is a little over 292 years. No space is allowed before the unit, and no other letters are: a suffix
like `1f` or `10u8` doesn't exist.

```zex lexical/units.zex
fc main() {
    print(1500ms)
    print(1.5h)
    print(120s)
    print(4kb)
    print(1.5kb)
    print(5s + 250ms)
    print(1mb / 4kb)
}
```

When printed, both use the largest unit that gives a whole number:

```text lexical/units.out
1500ms
90m
2m
4kb
1536b
5250ms
256
```

```zex lexical/unit_wrong.zex
fc main() {
    fix pause = 5sec
    fix part = 1.3b
    fix long = 200_000d
    print("{pause} {part} {long}")
}
```

is refused three times:

```text lexical/unit_wrong.err
error[E0105]: unknown unit suffix
 --> unit_wrong.zex:2:18
  |
2 |     fix pause = 5sec
  |                  ^^^ unknown unit suffix `sec`
error[E0106]: unit literal is not a whole number
 --> unit_wrong.zex:3:16
  |
3 |     fix part = 1.3b
  |                ^^^^ this value is not a whole number of bytes
error[E0113]: literal out of range
 --> unit_wrong.zex:4:16
  |
4 |     fix long = 200_000d
  |                ^^^^^^^^ unit literal does not fit in 64 bits
error: could not compile: 3 errors
```

`0b` starts a binary number, so zero bytes is written `0kb`, or `Size.zero()`. What you can do with the two types is in
[operators.md](operators.md#durations-and-sizes).

## `true`, `false` and `none`

`true` and `false` are the two values of `bool`. `none` is the missing value of an optional type `T?`; it needs a place
that says which `T` is meant ([errors.md](errors.md)).

## Characters

A character literal holds one Unicode character, or one escape, between single quotes. Its type is `char`.

These escapes work in characters and in strings:

| Escape | Character |
|---|---|
| `\n` `\r` `\t` | line feed, carriage return, tab |
| `\\` `\"` `\'` | backslash, double quote, single quote |
| `\0` | the character with the number 0 |
| `\{` | an opening brace |
| `\u{1F600}` | the character with this number, one to six hexadecimal digits |

Any other letter after `\` is an error ([E0103](../ERRORS.md#e0103-invalid-escape-sequence)), and so is a `\u` number
above `10FFFF` or in the surrogate range `D800` to `DFFF`. `"` and `{` need no escape in a character literal.

```zex lexical/chars.zex
fc main() {
    fix letters = ['a', 'ế', '\'', '\\', '\u{1F600}']
    loop c in letters { print("{c} {c.to_int()}") }
}
```

```text lexical/chars.out
a 97
ế 7871
' 39
\ 92
😀 128512
```

What looks like one character on the screen can be several. An emoji with a skin tone, or a letter with a combining
accent, doesn't fit in a `char`; use a string.

```zex lexical/char_two.zex
fc main() {
    fix grade = 'A+'
    print(grade)
}
```

```text lexical/char_two.err
error[E0108]: invalid character literal
 --> char_two.zex:2:17
  |
2 |     fix grade = 'A+'
  |                 ^^^^ a character literal holds exactly one character
error: could not compile: 1 error
```

## Strings

A string literal is written between double quotes on one line. Its type is `str`, and its text is UTF-8. It can hold any
character directly except `"`, `\`, `{` and a line end, which are written as escapes. A `}` on its own needs no escape.

Two string literals next to each other aren't joined; use `+`.

### Interpolation

In a string, `{expression}` is replaced by the text of its value, the same text that `to_str()` gives. The expression
can be anything that fits on the line: calls, operators, an `if` with both branches, even other strings with their own
interpolations. They nest up to 16 strings deep, counting the outermost.

```zex lexical/interpolation.zex
fc main() {
    fix item = "tea"
    fix prices = {"tea": 3, "cake": 5}
    print("{item} costs {prices[item]}")
    print("two cost {prices["tea"] * 2}")
    print("{if prices.len() > 1 { "many" } else { "one" }} items: {prices}")
    print("a set is written \{1, 2}")
}
```

```text lexical/interpolation.out
tea costs 3
two cost 6
many items: {"tea": 3, "cake": 5}
a set is written {1, 2}
```

The parts are evaluated from left to right. An empty `{}` is an error, and so is a missing `}`
([E0112](../ERRORS.md#e0112-unterminated-or-empty-interpolation)).

The type of the value has to have the interface `Display`, which the built-in types and your own records have by
themselves; see [interfaces.md](interfaces.md). `void` doesn't have it, although the success of a function that returns
`!` shows as `void`. An optional value is refused as well, so that the word "none" doesn't end up in a text by accident.
`print` does accept one directly.

```zex lexical/interpolate_none.zex
fc main() {
    fix names = ["An", "Binh"]
    print("first: {names.first()}")
}
```

```text lexical/interpolate_none.err
error[E0409]: optional value used without handling
 --> interpolate_none.zex:3:20
  |
3 |     print("first: {names.first()}")
  |                    ^^^^^^^^^^^^^ `names.first()` may be `none`
  = help: handle it first with `else`, or check `!= none`
error: could not compile: 1 error
```

A value that may be an error, `T!`, is accepted, and gives the text of the value or the message of the error. Handle the
error first if the reader of the text shouldn't see it.

### Formats

A `:` after the expression starts a format:

```text
format    = [ [ fill ] align ] [ "+" ] [ "0" ] [ width ] [ "." precision ] [ kind ]
align     = "<" | ">" | "^"
kind      = "x" | "X" | "b" | "o" | "e"
```

- `width` is the smallest number of characters, up to 10,000. Characters are counted, not bytes. A longer text isn't
  cut.
- `align` puts the text on the left, on the right or in the middle of the width. In the middle, an odd space goes to the
  right. Without it, numbers go to the right and everything else to the left.
- `fill` is the one character that fills the rest, a space if left out. It can't be `{`, `}` or `"`.
- `+` writes the sign of positive numbers too.
- `0` fills with zeros between the sign and the digits, and then the alignment has no effect.
- `precision` is the number of digits after the point, up to 10,000, for floats only. The exact value is rounded, and a
  tie goes to the even digit. With a precision a float is never printed with an exponent, unless `e` asks for it.
- `x` and `X` are hexadecimal, `b` binary, `o` octal, for integers only. There's no prefix, and a negative number is a
  `-` and its absolute value. `e` writes a float with an exponent.

```zex lexical/formats.zex
fc main() {
    fix n = 42
    fix pi = 3.14159
    print("[{n:6}] [{n:<6}] [{n:^6}] [{n:*>6}]")
    print("[{n:06}] [{-n:06}] [{n:+}] [{n:+06}]")
    print("[{255:x}] [{255:X}] [{5:b}] [{8:o}] [{255:08x}]")
    print("[{pi:.2}] [{pi:8.2}] [{pi:08.2}] [{12345.678:.2e}]")
    print("[{"tea":6}] [{"tea":>6}] [{"tea":-^9}] [{true:>6}]")
    print("[{2.5:.0}] [{3.5:.0}] [{1e21:.1}]")
}
```

```text lexical/formats.out
[    42] [42    ] [  42  ] [****42]
[000042] [-00042] [+42] [+00042]
[ff] [FF] [101] [10] [000000ff]
[3.14] [    3.14] [00003.14] [1.23e4]
[tea   ] [   tea] [---tea---] [  true]
[2] [4] [1000000000000000000000.0]
```

A format that doesn't suit the type is refused, with [E0406](../ERRORS.md#e0406-invalid-operands). `+` and `0` are for
numbers only; `fill`, `align` and `width` are for every type.

```zex lexical/format_wrong.zex
fc main() {
    fix name = "An"
    print("{name:05}")
    print("{7:.2}")
    print("{1.5:x}")
}
```

```text lexical/format_wrong.err
error[E0406]: invalid operands
 --> format_wrong.zex:3:17
  |
3 |     print("{name:05}")
  |                 ^^^ this format does not apply to a value of type str
error[E0406]: invalid operands
 --> format_wrong.zex:4:14
  |
4 |     print("{7:.2}")
  |              ^^^ this format does not apply to a value of type int
error[E0406]: invalid operands
 --> format_wrong.zex:5:16
  |
5 |     print("{1.5:x}")
  |                ^^ this format does not apply to a value of type f64
error: could not compile: 3 errors
```

Something that isn't a format at all, like `{n:5q}` or `{n: 5}` with a space, is
[E0111](../ERRORS.md#e0111-invalid-format-spec). The width and the precision are fixed numbers; they can't come from a
variable.

The format starts at the first `:` that isn't inside brackets or a nested string. A closure with a return type has such
a `:`, so put it in parentheses: `{(fc(x: int): int { x })(1)}`.

### Raw strings

After `r`, a string is taken as it stands: `\` and `{` are ordinary characters. It ends at the next `"`, which therefore
can't be part of it.

```zex lexical/raw.zex
fc main() {
    fix path = r"C:\new\{user}"
    print(path)
    print(path.len())
}
```

```text lexical/raw.out
C:\new\{user}
13
```

### Multi-line strings

A string that starts with `"""` goes over several lines. The text begins on the next line; nothing but spaces may follow
the opening quotes. The closing `"""` comes first on its own line, and the white space before it is the margin, which is
removed from every line. The last line end, before the closing quotes, isn't part of the string.

Escapes and interpolation work as in other strings, and an interpolation may go over several lines if each of them
starts with the margin. With `r"""` the text is raw. A single `"` needs no escape. Three in a row are written `\"\"\"`.

```zex lexical/multi_line.zex
fc main() {
    fix table = "users"
    fix query = """
        select name
          from {table}

        where note = "new\tuser"
        """
    print(query)
    print(r"""
        \d+ {not a value}
        """)
}
```

```text lexical/multi_line.out
select name
  from users

where note = "new	user"
\d+ {not a value}
```

An empty line may be shorter than the margin. Any other line has to begin with exactly the same white space as the
closing quotes, so tabs and spaces can't be mixed there:

```zex lexical/margin.zex
fc main() {
    fix note = """
        Dear reader,
      this line starts too far left
        """
    print(note)
}
```

```text lexical/margin.err
error[E0110]: line indented less than the closing quotes
 --> margin.zex:4:1
  |
4 |       this line starts too far left
  | ^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^^ this line is indented less than the closing `"""`
error: could not compile: 1 error
```

Spaces at the end of a line are kept. A carriage return there is dropped, so the string is the same in a file with
Windows line ends.

### C strings

`c"..."` is text for a C function: a pointer of type `*c_char` to bytes that end with a zero byte
([unsafe.md](unsafe.md)). `{` is an ordinary character in it.

Zex 0.2.0 doesn't know escapes in a C string. A `\` is dropped and the character behind it is kept as it is, so `\"` and
`\\` do what you expect, but `\n` is the letter n:

```zex lexical/c_string.zex
import std.c

fc main() ! {
    // SAFETY: a C string literal ends with a zero byte.
    fix text = unsafe { try str.from_cstr(c"\"{user}\" a\nb") }
    print(text)
}
```

```text lexical/c_string.out
"{user}" anb
```

For text with a line end, write a normal string and call `to_cstr()` on it.

## Lists, maps and tuples

Values are put together with brackets. The parts are expressions, evaluated from left to right.

| Form | Gives |
|---|---|
| `[a, b, c]` | a list, `[T]`; or a fixed array where `[T; N]` is expected |
| `[value; n]` | a fixed array with `n` copies of a value that can be copied; `n` is a constant |
| `{key: value, ...}` | a map, `{K: V}` |
| `(a, b)` | a tuple with at least two parts |

A comma after the last part is allowed in a list and a map, not in a tuple. `(a)` is just `a`. All elements of a list
have the same type, and so do the keys and the values of a map. An empty `[]` or `{}` needs a place that says its type.

```zex lexical/collections.zex
fc main() {
    fix primes = [2, 3, 5]
    fix stock = {"tea": 12, "cake": 0}
    fix pair = ("An", 31)
    fix row = [0; 4]
    fix guests: [str] = []
    print("{primes} {stock} {pair} {row} {guests}")
}
```

```text lexical/collections.out
[2, 3, 5] {"tea": 12, "cake": 0} ("An", 31) [0, 0, 0, 0] []
```

At the start of a statement, after `else` and after `->`, a `{` opens a block and not a map. In the condition of `if`,
`loop`, `match` and `with` it opens the body; put a map there in parentheses. The types are described in
[types.md](types.md).

## Limits of the compiler

A program that goes over one of these limits is refused with an error; the compiler isn't meant to hang on it.

| What | Limit | Code |
|---|---|---|
| Size of a source file | 4 MiB | E0215 |
| Expressions, blocks, types and patterns inside each other | 2,500 levels; a pair of parentheses takes two, an `if` three | E0210 |
| Operators, calls, fields and `else if` in one chain | 10,000; a method call takes two | E0210 |
| Strings inside interpolations of strings | 16 levels | E0210 |
| Depth of a type or a pattern, `[int]?` being 3 | 128 levels | E0439 |
| Parts of a type as it is written | 4,096 | E0439 |
| Parts of one type argument, where a record counts as one | 200 | E0439 |
| Size of one value | less than 2^31 bytes | E0439 |
| Elements of a fixed array type | 2^60 | E0439 |
| Elements of `[value; n]` | less than 2^31 | E0439 |
| Generic functions with their type arguments, as far as sizes of types lead to them | 16,384 | E0439 |

These limits concern the program text. How long a list gets when the program runs isn't one of them, and a large array
that the compiler accepts can still be too large for the stack.

The compiler also counts its work. Each phase has a budget of steps that grows with the size of the code, and all of
them together have a limit on memory: 2,048 megabytes, or what the environment variable `ZEX_MEM_MB` says. A program
that needs more is refused with E0439. Steps are counted, not timed, so a slow machine gives the same answer as a fast
one. `zex build` does more than `zex check`, so a very large program can pass the check and be refused by the build.

## What the compiler refuses

| Code | When |
|---|---|
| [E0101](../ERRORS.md#e0101-unexpected-character) | a character can't start any token |
| [E0102](../ERRORS.md#e0102-unterminated-string) | a string isn't closed: before the end of the line, or for `"""` before the end of the file |
| [E0103](../ERRORS.md#e0103-invalid-escape-sequence) | an escape doesn't exist, or `\u{...}` isn't the number of a character |
| [E0104](../ERRORS.md#e0104-invalid-number-literal) | a digit doesn't belong to the base, a prefix has no digits, or a `_` is in the wrong place |
| [E0105](../ERRORS.md#e0105-unknown-unit-suffix) | the letters after a number aren't a unit |
| [E0106](../ERRORS.md#e0106-unit-literal-is-not-a-whole-number) | a duration or size isn't a whole number of nanoseconds or bytes |
| [E0107](../ERRORS.md#e0107-unterminated-block-comment) | a `/*` has no `*/` |
| [E0108](../ERRORS.md#e0108-invalid-character-literal) | a character literal is empty, holds more than one character or isn't closed |
| [E0109](../ERRORS.md#e0109-malformed-multi-line-string) | text follows the opening `"""`, or comes before the closing one |
| [E0110](../ERRORS.md#e0110-line-indented-less-than-the-closing-quotes) | a line of a multi-line string starts left of the margin |
| [E0111](../ERRORS.md#e0111-invalid-format-spec) | what follows the `:` in an interpolation isn't a format, or its width or precision is above 10,000 |
| [E0112](../ERRORS.md#e0112-unterminated-or-empty-interpolation) | an interpolation is empty or has no `}` |
| [E0113](../ERRORS.md#e0113-literal-out-of-range) | a whole number doesn't fit in 128 bits, a floating-point number doesn't fit in an `f64`, or a duration or size for 64 bits |
| [E0209](../ERRORS.md#e0209-expected-end-of-statement) | something follows a statement or declaration on the same line |
| [E0210](../ERRORS.md#e0210-nesting-too-deep) | the code is nested too deeply, or a chain is too long |
| [E0215](../ERRORS.md#e0215-source-file-too-large) | a source file is over 4 MiB, or a `zex.toml` over 128 KiB |
| [E0216](../ERRORS.md#e0216-fn-is-written-fc) | `fn` is written |
| [E0217](../ERRORS.md#e0217-let-is-written-fix) | `let` is written |
| [E0439](../ERRORS.md#e0439-too-much-work-at-compile-time) | a type, a value or the work of the compiler is over a limit |
