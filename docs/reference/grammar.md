# Grammar

The complete grammar of what Zex 0.2.0 accepts, from tokens to whole files. The other chapters say what the forms mean;
this one is for looking up how they are written.

## Notation

Each rule has a name on the left of `=` and its form on the right:

```text
"x"        the token x, as written
NAME       a token with a rule under "Tokens"
name       another rule
a b        a, then b
a | b      a or b
[ a ]      a, or nothing
{ a }      a any number of times, also not at all
END        the end of a statement: a line end or ";"
```

The `END` before a closing `}` can be left out, and extra ones do no harm. A line end is only a token where a statement
or a declaration can end. Where it is ignored is described in [lexical.md](lexical.md). Everywhere else in these rules,
spaces, line ends and comments between tokens are left out.

The grammar accepts more than the compiler does: a program also has to have the right names and types, and some forms
are allowed only in certain places. The most important of these conditions are given with the rules.

## Tokens

These are the tokens that have more than one spelling, with the limits given in [lexical.md](lexical.md):

```text
IDENT     = ( letter | "_" ) { letter | digit | "_" }          and not a keyword
INT       = decimal | "0x" hex { hex | "_" } | "0b" bit { bit | "_" } | "0o" octal { octal | "_" }
FLOAT     = decimal "." decimal [ exponent ] | decimal exponent
DURATION  = ( decimal | FLOAT ) ( "ns" | "us" | "ms" | "s" | "m" | "h" | "d" )
SIZE      = ( decimal | FLOAT ) ( "b" | "kb" | "mb" | "gb" | "tb" )
CHAR      = "'" ( character | escape ) "'"
decimal   = digit { [ "_" ] digit }
exponent  = ( "e" | "E" ) [ "+" | "-" ] decimal
escape    = "\n" | "\r" | "\t" | "\\" | "\"" | "\'" | "\0" | "\{" | "\u{" hex { hex } "}"
```

A string can hold expressions, so it's a rule of the grammar as well as a token:

```text
STRING    = '"' { character | escape | "{" expr [ ":" format ] "}" } '"'
          | '"""' newline { character | escape | newline | "{" expr [ ":" format ] "}" } '"""'
          | 'r"' { character } '"'
          | 'r"""' newline { character | newline } '"""'
C_STRING  = 'c"' { character } '"'
format    = [ [ character ] ( "<" | ">" | "^" ) ] [ "+" ] [ "0" ] [ width ] [ "." precision ]
            [ "x" | "X" | "b" | "o" | "e" ]
width     = digit { digit }
precision = digit { digit }
```

## Files and declarations

A file is a list of declarations, each on lines of its own or separated by `;`:

```text
file          = { declaration END }
declaration   = { annotation } [ "pub" ] ( import | const_decl | static_decl | function | type_decl
                                         | view_decl | interface_decl | extern_function )
              | { annotation } ( extern_block | test )
annotation    = "@" ( path | "if" ) [ "(" [ args ] ")" ]
path          = IDENT { "." IDENT }
```

Extern blocks have no `pub` in front; each declaration in them can have its own.

An import names a module, or some of the names in it ([modules.md](modules.md)):

```text
import        = "import" path [ "as" IDENT ]
              | "import" path "." "{" [ IDENT { "," IDENT } [ "," ] ] "}"
```

Constants and static variables have a value, which has to be a constant expression ([compile-time.md](compile-time.md)):

```text
const_decl    = "const" IDENT [ ":" type ] "=" expr
static_decl   = "static" [ "var" ] IDENT ":" type "=" expr
```

A function has a name, parameters, perhaps a result, and a body ([functions.md](functions.md)):

```text
function      = [ "unsafe" ] signature block
signature     = "fc" IDENT [ generics ] "(" [ param { "," param } [ "," ] ] ")" [ result ]
param         = { annotation } [ "mut" | "own" ] "self"
              | { annotation } [ "mut" | "own" ] IDENT ":" type [ "where" expr ] [ "=" expr ]
result        = ":" type | "!" [ optional_type ]
```

`self` is only for methods, and it comes first there. In a condition after `where`, the name `it` stands for the value.

Generic parameters stand for types or, with `const`, for integers ([interfaces.md](interfaces.md)). A comma after the
last one isn't allowed:

```text
generics      = "<" generic_param { "," generic_param } ">"
generic_param = IDENT [ ":" type { "+" type } ] | "const" IDENT ":" type
```

A type holds fields or variants, not both, and methods. The form with `=` gives a type another name, or makes a type
with a condition ([records.md](records.md), [where.md](where.md)):

```text
type_decl     = "type" IDENT [ generics ] [ ":" implements { "," implements } ] "{" { member } "}"
              | "type" IDENT [ generics ] "=" type [ "where" expr ]
implements    = [ "unsafe" ] type
member        = { annotation } [ "pub" ] field END
              | { annotation } [ "pub" ] function END
              | { annotation } variant [ END ]
field         = IDENT ":" type [ "where" expr ] [ "=" expr ]
variant       = "|" IDENT [ "(" [ variant_field { "," variant_field } [ "," ] ] ")" ] [ "=" expr ]
variant_field = { annotation } [ "pub" ] field
```

Fields are separated by line ends or `;`, not by commas. The `END` after a variant can be left out before the next `|`,
so variants can follow each other on one line. That doesn't work after one with a number: in `| Low = 1 | High = 2` the
second `|` would be the operator, so put a line end or `;` there. A variant has a number only if none of the variants
has fields.

A view borrows its fields, or some of them ([lending.md](lending.md)):

```text
view_decl     = "view" "type" IDENT [ generics ] "{" { view_member } "}"
view_member   = { annotation } [ "pub" ] ( [ "mut" | "own" ] field | function ) END
```

An interface lists methods, with a body or without ([interfaces.md](interfaces.md)):

```text
interface_decl = [ "unsafe" ] "interface" IDENT [ generics ] [ ":" type { "," type } ] "{" { method } "}"
method         = { annotation } [ "unsafe" ] signature [ block ] END
```

Functions and types of C are declared in a block, and a function for C to call has a body and stands on its own
([unsafe.md](unsafe.md)):

```text
extern_block    = "extern" '"C"' "{" { extern_item END } "}"
extern_item     = { annotation } [ "pub" ] ( "type" IDENT | c_signature )
extern_function = "extern" '"C"' c_signature [ block ]
c_signature     = "fc" IDENT "(" [ param { "," param } [ "," "..." ] ] ")" [ ":" type ]
```

A test has a string for a name, without interpolations ([tests.md](tests.md)):

```text
test          = "test" STRING block
```

## Types

A type is a basic type, perhaps with `?` for "or `none`" and with `!` for "or an error":

```text
type          = optional_type [ "!" [ optional_type ] ]
optional_type = basic_type [ "?" ]
basic_type    = path [ "<" type_arg { "," type_arg } ">" ]
              | "[" type "]"                                          a list
              | "[" type ";" expr "]"                                 a fixed array
              | "{" type ":" type "}"                                 a map
              | "(" type "," type { "," type } [ "," ] ")"            a tuple
              | "(" type ")"                                          the type itself
              | "*" basic_type
              | "shared" basic_type
              | "weak" basic_type
              | [ "extern" ] "fc" "(" [ passed_type { "," passed_type } [ "," ] ] ")" [ result ]
passed_type   = [ "mut" | "own" ] type
type_arg      = passed_type | sum
```

The type after `!` has to start on the same line. A `?` or `!` at the end of a function type belongs to its result:
`fc(int): int?` gives an `int?`, and `(fc(int): int)?` may be missing. `[T]` is the same as `List<T>`, and `{K: V}` the
same as `Map<K, V>`.

A `sum` as a type argument is a constant integer for a `const` parameter, such as `3` or `N * 2`. Operators that bind
less than `+` need parentheses there.

```zex grammar/constant_arguments.zex
type Board<T, const N: usize> {
    cells: [T; N]

    fc size(self): int { self.cells.len() }
}

fc double<const N: usize>(board: Board<int, N>): Board<int, N * 2> {
    Board<int, N * 2>(cells: [board.cells[0]; N * 2])
}

fc main() {
    fix board = Board<int, 1 + 2>(cells: [7; 3])
    print("{board.size()} {double<3>(board).cells}")
}
```

prints

```text grammar/constant_arguments.out
3 [7, 7, 7, 7, 7, 7]
```

## Statements

A block is a list of statements. Its value is that of the last one, if that is an expression:

```text
block         = "{" { statement END } "}"
statement     = binding | const_decl | assignment | loop | defer | yield | block | expr
binding       = ( "fix" | "var" ) pattern [ ":" type ] "=" value
value         = [ "mut" | "own" ] expr
```

`mut` before a value is allowed after `fix`, in an argument, after `in` of a loop, after `match` and after `yield`.
`own` is allowed there too, and after `var` and `=`, and for the parts of lists, maps and tuples. Neither can stand
inside parentheses around one value.

An assignment changes a place, which is a variable, a field or an element ([operators.md](operators.md)):

```text
assignment    = place assign_op [ "own" ] expr
assign_op     = "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "&=" | "|=" | "^=" | "<<=" | ">>="
place         = IDENT | postfix "." ( IDENT | INT ) | postfix "[" expr "]"
```

A loop runs without end, or while a condition holds, or over elements ([control-flow.md](control-flow.md)):

```text
loop          = [ IDENT ":" ] "loop" block
              | [ IDENT ":" ] "loop" expr block
              | [ IDENT ":" ] "loop" names "in" value block
names         = IDENT | "(" IDENT { "," IDENT } ")"
```

When names and `in` follow `loop`, it is always the third form. A condition that starts that way, like `x in xs`, is put
in parentheses.

`defer` keeps something for the end of the block, and `yield` hands a value out of a function that lends or makes a
sequence ([control-flow.md](control-flow.md), [lending.md](lending.md)):

```text
defer         = "defer" ( block | expr )
yield         = "yield" [ value ]
```

A jump leaves a function or a loop:

```text
jump          = "return" [ expr ] | "fail" expr | "break" [ IDENT ] | "continue" [ IDENT ]
```

By form a jump is an expression, but it can only stand at three places: at the start of a statement, after `else`, and
after the `->` of an arm. The label has to be on the line of its `break` or `continue`, and the value on the line of its
`return`.

```zex grammar/labels.zex
fc first_even(rows: [[int]]): int? {
    rows: loop row in rows {
        loop n in row {
            if n < 0 { continue rows }
            if n == 0 { break rows }
            if n % 2 == 0 { return n }
        }
    }
    none
}

fc main() {
    print(first_even([[1, -1, 2], [3, 4]]))
    print(first_even([[1], [0], [2]]))
    fix even = first_even([[5]]) else return
    print(even)
}
```

prints

```text grammar/labels.out
4
none
```

The last `print` isn't reached, because the `return` after `else` ends `main`. A jump inside a larger expression is
refused:

```zex grammar/jump_inside.zex
fc size(name: str?): int {
    fix text = (name else return 0)
    text.len() + return 1
}

fc main() {
    print(size("An"))
}
```

```text grammar/jump_inside.err
error[E0201]: unexpected token
 --> jump_inside.zex:3:18
  |
3 |     text.len() + return 1
  |                  ^^^^^^ `return` can only start a statement, follow `else` or form a match arm
error: could not compile: 1 error
```

## Expressions

The rules for operators go from the ones that bind least to the ones that bind most:

```text
expr          = and_expr { "||" and_expr }
and_expr      = comparison { "&&" comparison }
comparison    = fallback [ ( "==" | "!=" | "<" | "<=" | ">" | ">=" | "in" | "!in" ) fallback ]
fallback      = range { "else" ( range | block | jump ) }
range         = bit_or [ ( ".." | "..=" ) bit_or ]
bit_or        = bit_xor { "|" bit_xor }
bit_xor       = bit_and { "^" bit_and }
bit_and       = shift { "&" shift }
shift         = sum { ( "<<" | ">>" ) sum }
sum           = product { ( "+" | "-" ) product }
product       = prefix { ( "*" | "/" | "%" ) prefix }
prefix        = ( "-" | "!" | "~" | "try" ) prefix
              | "shared" [ "own" ] prefix
              | postfix
```

Calls, elements, fields and `as` follow a value directly:

```text
postfix       = primary { suffix }
suffix        = "(" [ args ] ")"
              | "<" type_arg { "," type_arg } ">"                     only before "(" or "."
              | "[" ( expr | open_range ) "]"
              | "." ( IDENT | INT | keyword )
              | "?." IDENT
              | "as" type
args          = arg { "," arg } [ "," ]
arg           = [ IDENT ":" ] value
open_range    = bit_or ".." | ( ".." | "..=" ) bit_or | ".."
```

Named arguments come after the ones without a name. Type arguments follow a name or a field, not another expression. A
suffix is on the line where the value before it ends, except that a line can start with `.` or `?.`. A record or a
variant is written as a call: `Point(x: 1, y: 2)`, `Shape.Circle(radius: 3)`.

A primary expression is a literal, a name, something in brackets, or one of the forms that start with a word:

```text
primary       = INT | FLOAT | DURATION | SIZE | CHAR | STRING | C_STRING
              | "true" | "false" | "none" | "self" | IDENT
              | "(" expr ")"
              | "(" value "," value { "," value } ")"                 a tuple
              | "[" [ value { "," value } [ "," ] ] "]"               a list
              | "[" expr ";" expr "]"                                 a fixed array
              | "{" [ entry { "," entry } [ "," ] ] "}"               a map
              | if | const_if | match | with | closure
              | spawn | group | select | unsafe | jump
entry         = expr ":" value
```

Conditions and matches ([control-flow.md](control-flow.md)):

```text
if            = "if" expr block [ "else" ( if | block ) ]
const_if      = "const" if
match         = "match" value "{" { arm } "}"
arm           = pattern { "|" pattern } [ "if" expr ] "->" arm_body ( "," | END )
arm_body      = block | expr
```

A closure, and `with` for a value that is lent to a block ([functions.md](functions.md), [lending.md](lending.md)):

```text
closure       = [ "own" ] "fc" "(" [ closure_param { "," closure_param } [ "," ] ] ")" [ result ] block
closure_param = [ "mut" | "own" ] IDENT [ ":" type ]
with          = "with" [ IDENT "=" ] expr block
```

Tasks ([tasks.md](tasks.md)) and code with fewer checks ([unsafe.md](unsafe.md)):

```text
spawn         = "spawn" ( block | postfix )                           the postfix is a call
group         = "group" block
select        = "select" "{" { select_arm } "}"
select_arm    = ( [ IDENT "=" ] expr | "after" expr | "else" ) "->" arm_body ( "," | END )
unsafe        = "unsafe" block
```

```zex grammar/closure_forms.zex
fc apply(n: int, change: fc(int): int): int {
    change(n)
}

fc main() {
    fix step = 3
    fix add_step: fc(int): int = own fc(n) { n + step }
    print(apply(10, add_step))
    print(apply(10, fc(n) { n * step }))
    print((fc(n: int): int { n - step })(10))
    fix size = if step > 2 { "big" } else { "small" }
    print(size)
    {
        fix step = "hidden"
        print(step)
    }
    const if build.os == "windows" { print("windows") } else { print("not windows") }
}
```

prints

```text grammar/closure_forms.out
13
30
7
big
hidden
not windows
```

### Braces

A `{` can open a block or a map. The place decides:

- At the start of a statement, after `else`, and after `->`, it opens a block.
- In the condition of `if` and `loop`, in the value of `match` and `with`, and after `in` of a loop, it opens the body.
  Inside brackets of any kind that no longer counts.
- Everywhere else it opens a map. A block as a value, as in `fix x = { ... }`, therefore doesn't exist.

```zex grammar/map_in_condition.zex
fc main() {
    fix prices = {"tea": 3}
    if prices == {"tea": 3} {
        print("same")
    }
}
```

```text grammar/map_in_condition.err
error[E0201]: unexpected token
 --> map_in_condition.zex:3:18
  |
3 |     if prices == {"tea": 3} {
  |                  ^ expected an expression, found `{`
error: could not compile: 1 error
```

With parentheses around the map, `if prices == ({"tea": 3}) {`, it compiles.

## Patterns

Patterns stand in the arms of `match` and after `fix` and `var` ([control-flow.md](control-flow.md),
[bindings.md](bindings.md)):

```text
pattern       = "_"
              | literal [ ( ".." | "..=" ) literal ]
              | "none"
              | IDENT
              | path "(" [ sub { "," sub } [ "," ] ] ")"
              | path "(" { sub "," } ".." ")"
              | "(" pattern "," pattern { "," pattern } [ "," ] ")"
sub           = [ IDENT ":" ] pattern
literal       = INT | FLOAT | DURATION | SIZE | CHAR | STRING | "true" | "false"
```

A name alone is a variant without fields, if the matched type has one of that name, and otherwise a new variable. It
can't be written with its type in front: `Dot`, not `Shape.Dot`. With fields it can: `Shape.Circle(r)`. The parts of a
pattern are all named or all without names. A number in a pattern can't be negative, a string can't have interpolations,
and ranges are for integers and characters. After `fix` and `var` a pattern has to fit every value of the type.

```zex grammar/patterns.zex
type Shape {
    | Dot
    | Circle(radius: int)
    | Box(width: int, height: int)
}

fc describe(shape: Shape): str {
    match shape {
        Dot | Circle(0) -> "a point"
        Circle(radius: 1..=9) -> "a small circle"
        Circle(r) if r % 2 == 0 -> "a circle with an even radius"
        Box(width: w, ..) if w > 100 -> "a wide box"
        Circle(..) | Box(..) -> "something else"
    }
}

fc main() {
    fix (even, wide) = (Shape.Circle(radius: 40), Shape.Box(width: 200, height: 1))
    loop shape in [Shape.Dot, own even, own wide, Shape.Circle(radius: 5)] {
        print(describe(shape))
    }
}
```

prints

```text grammar/patterns.out
a point
a circle with an even radius
a wide box
a small circle
```

## What the compiler refuses

Most mistakes in the form of a program are reported as one of these three. Codes for a single form are in the chapter of
that form.

| Code | When |
|---|---|
| [E0201](../ERRORS.md#e0201-unexpected-token) | a token doesn't fit where it stands; the message says what was expected |
| [E0202](../ERRORS.md#e0202-unclosed-delimiter) | a `(`, `[` or `{` isn't closed |
