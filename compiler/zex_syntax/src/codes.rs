//! The diagnostic codes, all in one table. `zex explain` and `docs/ERRORS.md` are
//! both generated from it.

pub struct CodeInfo {
    pub code: &'static str,
    pub title: &'static str,
    /// What `zex explain` prints: an explanation, then an example.
    pub explain: &'static str,
}

macro_rules! codes {
    ($( $code:literal, $title:literal, $explain:literal; )*) => {
        pub static CODES: &[CodeInfo] = &[
            $( CodeInfo { code: $code, title: $title, explain: $explain }, )*
        ];
    };
}

codes! {
    // ---- lexical
    "E0101", "unexpected character",
    "A character that cannot start any token was found.\n\nExample:\n    fix x = 5 $ 3\n\nCorrected:\n    fix x = 5 + 3";
    "E0102", "unterminated string",
    "A string literal reaches the end of the line or file without its closing quote.\n\nExample:\n    fix s = \"hello\n\nCorrected:\n    fix s = \"hello\"";
    "E0103", "invalid escape sequence",
    "Only \\n \\r \\t \\\\ \\\" \\' \\0 \\{ and \\u{HEX} are escapes.\n\nExample:\n    fix s = \"a\\qb\"\n\nCorrected:\n    fix s = \"a\\\\qb\"";
    "E0104", "invalid number literal",
    "A number literal has a digit that its base does not allow, a misplaced `_`, or a\nmissing digit after `.` or the exponent.\n\nExample:\n    fix n = 0b102\n\nCorrected:\n    fix n = 0b101";
    "E0105", "unknown unit suffix",
    "A decimal number is followed by letters that are not a Duration suffix\n(ns us ms s m h d) or a Size suffix (b kb mb gb tb).\n\nExample:\n    fix t = 5sec\n\nCorrected:\n    fix t = 5s";
    "E0106", "unit literal is not a whole number",
    "A unit literal with a fraction must give a whole number of nanoseconds or bytes.\n\nExample:\n    fix s = 1.3b\n\nCorrected:\n    fix s = 1.5kb";
    "E0107", "unterminated block comment",
    "A `/*` comment has no closing `*/`. Block comments do not nest.\n\nExample:\n    /* never closed\n\nCorrected:\n    /* closed */";
    "E0108", "invalid character literal",
    "A character literal must hold exactly one character or escape and be closed by `'`.\n\nExample:\n    fix c = 'ab'\n\nCorrected:\n    fix c = 'a'      // or \"ab\", a str";
    "E0109", "malformed multi-line string",
    "After an opening `\"\"\"` the line must end, and the closing `\"\"\"` must stand alone\non its line.\n\nExample:\n    fix s = \"\"\"text\n        \"\"\"\n\nCorrected:\n    fix s = \"\"\"\n        text\n        \"\"\"";
    "E0110", "line indented less than the closing quotes",
    "Every non-blank line of a multi-line string must start with the margin set by the\nwhitespace before the closing `\"\"\"`.\n\nExample:\n    fix s = \"\"\"\n      a\n        \"\"\"\n\nCorrected:\n    fix s = \"\"\"\n        a\n        \"\"\"";
    "E0111", "invalid format spec",
    "The part after `:` in an interpolation must follow\n[[fill]align][+][0][width][.precision][x|X|b|o|e].\n\nExample:\n    fix x = 1.5\n    print(\"{x:>>q}\")\n\nCorrected:\n    fix x = 1.5\n    print(\"{x:>8.2}\")";
    "E0112", "unterminated or empty interpolation",
    "A `{` in a string starts an interpolation that must hold an expression and end\nwith `}`. Write `\\{` for a literal brace.\n\nExample:\n    print(\"value: {}\")\n\nCorrected:\n    fix n = 3\n    print(\"value: {n}\")      // for the sign itself: \"\\{\"";
    "E0113", "literal out of range",
    "A number or unit literal is too large to represent.\n\nExample:\n    fix n = 999999999999999999999999999999999999999999\n\nCorrected:\n    fix n = 999999999999999999";

    // ---- syntax
    "E0201", "unexpected token",
    "The parser found a token that cannot appear at this point.\n\nExample:\n    fix x = )\n\nCorrected:\n    fix x = 5";
    "E0202", "unclosed delimiter",
    "An opening `(`, `[` or `{` has no matching closing delimiter.\n\nExample:\n    fc main() {\n        print(1\n\nCorrected:\n    fc main() {\n        print(1)\n    }";
    "E0203", "operators cannot be chained",
    "Comparison operators and range operators are non-associative: `a < b < c` and\n`a..b..c` are errors. Use `&&` or parentheses.\n\nExample:\n    fix x = 3\n    if 1 < x < 5 { print(x) }\n\nCorrected:\n    fix x = 3\n    if 1 < x && x < 5 { print(x) }";
    "E0204", "positional argument after named argument",
    "In a call, positional arguments come first and named arguments after (§6.2).\n\nExample:\n    fc connect(host: str, port: int) { }\n    connect(port: 1, \"db\")\n\nCorrected:\n    fc connect(host: str, port: int) { }\n    connect(\"db\", port: 1)";
    "E0205", "fields and variants mixed in one type",
    "A `type` body holds either fields (a record) or variants (a choice), never both (§7).\n\nExample:\n    type T {\n        x: int\n        | A\n    }\n\nCorrected:\n    type T {\n        | A(x: int)\n    }";
    "E0206", "expected a declaration",
    "A module holds only declarations: import, const, static, fc, type, interface,\nextern, test. There are no statements at module level (§13).\n\nExample:\n    // src/main.zex\n    print(1)\n    fc main() { }\n\nCorrected:\n    // src/main.zex\n    fc main() { print(1) }";
    "E0207", "invalid assignment target",
    "The left side of an assignment must be a variable, a field or an element (§3).\n`self` itself can be given a new value only in a `mut self` method (§7.1).\n\nExample:\n    fc f(): int { 1 }\n    f() = 3\n\nCorrected:\n    var x = 1\n    x = 3";
    "E0208", "invalid pattern",
    "The pattern does not follow the pattern grammar of §5.4. A qualified variant\nmust be written bare in a pattern, and literal patterns cannot be negative.\n\nExample:\n    type Status { | Pending | Done }\n    fix s = Status.Pending\n    print(match s { Status.Pending -> 0, _ -> 1 })\n\nCorrected:\n    type Status { | Pending | Done }\n    fix s = Status.Pending\n    print(match s { Pending -> 0, _ -> 1 })";
    "E0209", "expected end of statement",
    "Statements end at a newline or `;`. Another token followed on the same line.\n\nExample:\n    fix x = 1 fix y = 2\n\nCorrected:\n    fix x = 1\n    fix y = 2";
    "E0210", "nesting too deep",
    "Expressions, types or blocks are nested deeper than the compiler supports.\n\nExample:\n    fix x = ((((((...))))))\n\nCorrected:\n    fix a = (1 + 2) * 3      // name the parts\n    fix x = (a + 4) * 5";
    "E0211", "invalid optional type",
    "`T??` is not a type: an optional cannot be optional again (§2.2).\n\nExample:\n    fix x: int?? = none\n\nCorrected:\n    fix x: int? = none";
    "E0212", "`mut` is not allowed here",
    "`mut` as a use-site marker is only valid in a call argument, after `fix`,\nafter `in` of a loop, and after `match` and `yield` (§6.1, Appendix A.4).\n\nExample:\n    var y = 1\n    var x = 2\n    x = mut y\n\nCorrected:\n    var y = 1\n    fix x = mut y            // or x = y, for a copy\n    x += 1";
    "E0214", "range without an end outside index brackets",
    "Only inside index brackets can a range leave out an end (§4): `xs[..b]`, `xs[a..]`,\n`xs[..]`, `xs[..=b]`. A missing start is `0`, a missing end is `xs.len()`.\nEverywhere else a range has both ends.\n\nExample:\n    fix r = ..3\n\nCorrected:\n    fix r = 0..3";
    "E0215", "source file too large",
    "A source file has at most 4 MiB (4194304 bytes), and a `zex.toml` at most 128 KiB.\nThe compiler keeps the whole file in memory, with some hundred bytes for each of it.\nData does not belong into source files: read it when the program runs.\n\nExample:\n    const WORDS = [\"a\", \"b\"]    // and so on for ten million words\n\nCorrected:\n    import std.fs\n    fc main() ! {\n        fix words = try fs.read_str(\"words.txt\")\n        print(words.len())\n    }";
    "E0213", "invalid test name",
    "The name of a test block must be a plain string literal without interpolation.\n\nExample:\n    test \"case {n}\" { }\n\nCorrected:\n    test \"case 1\" { }";
    "E0216", "`fn` is written `fc`",
    "A function, a method, a closure and a function type start with `fc` (§6).\n`fn` is the spelling before December 2026; it stays a reserved word so that it\ngives this error. The compiler reads it as `fc` and goes on.\n\nExample:\n    fn add(a: int, b: int): int { a + b }\n\nCorrected:\n    fc add(a: int, b: int): int { a + b }";
    "E0217", "`let` is written `fix`",
    "A name that is not assigned again is bound with `fix`; `var` stays as it is (§3).\n`let` is the spelling before December 2026; it stays a reserved word so that it\ngives this error. The compiler reads it as `fix` and goes on.\n\nExample:\n    let total = 1\n    print(total)\n\nCorrected:\n    fix total = 1\n    print(total)";
    "E0218", "`=>` in a match arm is written `->`",
    "A `match` arm puts `->` between its pattern and its value (§5). `=>` is the\nspelling before December 2026 and is no longer a token of the language; the\ncompiler reads it as `->` and goes on.\n\nExample:\n    fix n = 2\n    fix s = match n {\n        0 => \"zero\"\n        _ => \"many\"\n    }\n    print(s)\n\nCorrected:\n    fix n = 2\n    fix s = match n {\n        0 -> \"zero\"\n        _ -> \"many\"\n    }\n    print(s)";
    "E0219", "`->` before a return type",
    "What a function gives back is written right after the `)` of its parameters, the\nsame for a closure and a function type: `: T` for a value, `! E` for an error\nonly, `: T ! E` for both, `!` and `: T!` for any error, nothing for nothing (§6).\n`-> T` is the spelling before December 2026; the compiler reads it as before and\ngoes on.\n\nExample:\n    fc double(x: int) -> int { x * 2 }\n\nCorrected:\n    fc double(x: int): int { x * 2 }";

    // ---- names and modules
    "E0301", "unknown name",
    "The name is not a local variable, parameter, constant, function, type or import\nvisible here.\n\nExample:\n    fix total = 1\n    print(totl)\n\nCorrected:\n    fix total = 1\n    print(total)";
    "E0302", "unknown type",
    "The name used as a type is not a builtin type, a type, an interface, a generic\nparameter or an imported type.\n\nExample:\n    fix x: Strng = \"a\"\n\nCorrected:\n    fix x: str = \"a\"";
    "E0303", "name defined more than once",
    "A name is declared twice in the same scope, or a declaration reuses a name the\nlanguage defines (builtin types and functions, prelude interfaces).\nParameters share the scope of the top level of the function body (§15 point 6).\n\nExample:\n    fc f(x: int) { fix x = 1 }\n\nCorrected:\n    fc f(x: int) { fix y = 1 }";
    "E0304", "module not found",
    "An `import app.x` names a module that has no file `src/x.zex` (or `src/x/mod.zex`)\nin the package.\n\nExample:\n    // src/main.zex\n    import app.nothing\n    fc main() { }\n\nCorrected:\n    // src/main.zex\n    import app.lines\n    fc main() { }\n    // src/lines.zex\n    pub fc count(): int { 0 }";
    "E0305", "circular import",
    "Modules import each other in a cycle (§13).\n\nExample:\n    // src/main.zex\n    import app.a\n    fc main() { }\n    // src/a.zex\n    import app.b\n    pub fc f(): int { b.g() }\n    // src/b.zex\n    import app.a\n    pub fc g(): int { 1 }\n\nCorrected:\n    // src/main.zex\n    import app.a\n    fc main() { }\n    // src/a.zex\n    import app.b\n    pub fc f(): int { b.g() }\n    // src/b.zex\n    pub fc g(): int { 1 }";
    "E0306", "private item",
    "The item is not `pub`, so it cannot be used from another module (§13). Of a package\nwith a `src/lib.zex`, others see that module and those it names in a `pub import`\n(§38.1).\n\nExample:\n    // src/main.zex\n    import app.db.{secret}\n    fc main() { print(secret()) }\n    // src/db.zex\n    fc secret(): int { 1 }\n\nCorrected:\n    // src/main.zex\n    import app.db.{secret}\n    fc main() { print(secret()) }\n    // src/db.zex\n    pub fc secret(): int { 1 }";
    "E0307", "module has no such item",
    "The imported module does not declare the requested name.\n\nExample:\n    import std.math.{tau}\n    print(tau)\n\nCorrected:\n    import std.math.{pi}\n    print(2.0 * pi)";
    "E0308", "`app` import outside a package",
    "`import app.x` needs a package (a directory with zex.toml). A single file can only\nimport `std` and `core` modules. A file in `tests/` is outside too: it imports the\npackage by its name and sees what is `pub` (§36).\n\nExample:\n    import app.models        // in a file of its own, outside `src/`\n    print(models.one())\n\nCorrected:\n    // src/main.zex\n    import app.models\n    fc main() { print(models.one()) }\n    // src/models.zex\n    pub fc one(): int { 1 }";
    "E0309", "missing or invalid `main`",
    "`zex run` and `zex build` need `fc main()` or `fc main() !` in the entry file, with no\nparameters (§6). `zex check` takes a file without `main`, and looks at one that is\nthere.\n\nExample:\n    fc main(n: int) { }\n\nCorrected:\n    fc main() { }            // the arguments are in std.env.args()";
    "E0310", "unknown loop label",
    "`break` and `continue` with a label need an enclosing loop with that label (§5.3).\n\nExample:\n    loop { break outer }\n\nCorrected:\n    outer: loop { break outer }";
    "E0311", "not a value",
    "The name refers to a type, interface or module, which cannot be used as a value.\n\nExample:\n    fix x = List\n\nCorrected:\n    fix x: [int] = []";

    // ---- types
    "E0401", "mismatched types",
    "The expression has a different type than the place it is used requires. Zex has\nno implicit conversions except, on assignment, argument passing and return, `T` to\n`T?`/`T!` (§15 point 7) and a type to an interface that it declares (§7.4).\n\nExample:\n    fix n: int = \"5\"\n\nCorrected:\n    fix n: int = 5";
    "E0402", "no such field",
    "The type has no field with this name, or the field is private to another module.\n\nExample:\n    type Point { x: int; y: int }\n    fix p = Point(x: 1, y: 2)\n    print(p.z)\n\nCorrected:\n    type Point { x: int; y: int }\n    fix p = Point(x: 1, y: 2)\n    print(p.y)";
    "E0403", "no such method",
    "The type has no method with this name, or the method is private to another module.\n\nExample:\n    5.shout()\n\nCorrected:\n    fc shout(n: int) { print(\"{n}!\") }\n    shout(5)";
    "E0404", "wrong arguments",
    "The call has too many or too few arguments, a named argument that does not\nexist, or the same parameter given twice (§6.2).\n\nExample:\n    fc add(a: int, b: int): int { a + b }\n    print(add(1, 2, 3))\n\nCorrected:\n    fc add(a: int, b: int): int { a + b }\n    print(add(add(1, 2), 3))";
    "E0405", "cannot infer type",
    "`[]`, `{}`, `none` and closures with untyped parameters need a type from context\n(§15 point 5).\n\nExample:\n    fix xs = []\n\nCorrected:\n    fix xs: [int] = []";
    "E0406", "invalid operands",
    "The operator does not apply to these operand types. Numeric operators need both\nsides of the same type; there is no truthiness (§4).\n\nExample:\n    fix n = 1\n    print(n + 2.0)\n\nCorrected:\n    fix n = 1\n    print(n.to_f64() + 2.0)";
    "E0407", "not callable",
    "Only functions, methods, constructors and values of function type can be called.\n\nExample:\n    fix n = 5\n    print(n())\n\nCorrected:\n    fix n = fc() { 5 }\n    print(n())";
    "E0408", "`if` without `else` used as a value",
    "An `if` without `else` has type void and cannot produce a value (§5.2).\n\nExample:\n    fix ok = true\n    fix x = if ok { 1 }\n\nCorrected:\n    fix ok = true\n    fix x = if ok { 1 } else { 0 }";
    "E0409", "optional value used without handling",
    "A `T?` value must be handled with `else`, `?.`, `match` or a `!= none` test before\nit is used as `T` (§8).\n\nExample:\n    fix n: int? = none\n    print(n + 1)\n\nCorrected:\n    fix n: int? = none\n    print((n else 0) + 1)";
    "E0410", "error value ignored",
    "A `T!` value cannot be discarded: handle it with `try` or `else` (§9). `match` does not\ntake one.\n\nExample:\n    fc save(s: str) ! { }\n    fc main() { save(\"a\") }\n\nCorrected:\n    fc save(s: str) ! { }\n    fc main() ! { try save(\"a\") }";
    "E0411", "invalid `try`",
    "`try` needs a `T!` operand inside a function returning `!`, or a `T?` operand\ninside a function returning `?`. In a `T ! E` function the error must be `E` (§9). An error of an interface\nother than `Error` cannot be passed on as `Error`.\n\nExample:\n    fc f(s: str): int { try s.to_int() }\n\nCorrected:\n    fc f(s: str): int! { try s.to_int() }";
    "E0412", "invalid `fail`",
    "`fail e` needs a function returning `!`, and `e` must implement `Error` (§9). In a `T!` function\n`e` is not a value of another interface.\n\nExample:\n    fc f(): int { fail error(\"x\") }\n\nCorrected:\n    fc f(): int! { fail error(\"x\") }";
    "E0413", "missing return value",
    "A function with a return type must produce a value on every path (§6).\n\nExample:\n    fc f(x: int): int {\n        if x > 0 { return 1 }\n    }\n\nCorrected:\n    fc f(x: int): int {\n        if x > 0 { return 1 }\n        0\n    }";
    "E0414", "interface method missing or mismatched",
    "A type that declares an interface must provide every method without a default\nbody, with the declared signature (§7.4). One name is one method: methods of the\nsame name in two interfaces of a type, or in an interface and its parents, have the\nsame signature, and `to_str`, `eq` and `clone` of a type have the signature the\nlanguage calls them with.\n\nExample:\n    interface Shape { fc area(self): f64 }\n    type Circle: Shape { r: f64 }\n\nCorrected:\n    interface Shape { fc area(self): f64 }\n    type Circle: Shape { r: f64\n        fc area(self): f64 { 3.14 * self.r * self.r }\n    }";
    "E0415", "interface usable only as a bound",
    "An interface that mentions `Self` outside the receiver, or has generic methods,\ncan only be a generic bound, not a value type (§7.4).\n\nExample:\n    fc f(x: Eq) { }\n\nCorrected:\n    fc f<T: Eq>(x: T) { }";
    "E0416", "value is not iterable",
    "`loop x in e` needs a Range, List, Set, Map, Seq, slice or fixed array, or a type with\na method `each` that gives a `Seq` (§5.3).\n\nExample:\n    loop x in 5 { print(x) }\n\nCorrected:\n    loop x in 0..5 { print(x) }";
    "E0417", "interface requirement not met",
    "A type does not implement an interface that a bound, a `T ! E` error type, or a\n`Copy` declaration requires. What gives a value of a collection (`get`, `first`,\n`slice`, `to_list`, …) makes a copy, which needs `Clone`; a type with `Drop` has none\nunless it declares its own `clone` (§8, §17). A type is `Copy` only when every\nfield is (in a view type: a read borrow or a copied value), and a choice with `Drop`\nis never `Copy`. In a default method `Self` has only the interface and its parents.\n\nExample:\n    fc show<T: Display>(x: T) { print(x) }\n    show(fc() { })\n\nCorrected:\n    fc show<T: Display>(x: T) { print(x) }\n    show(5)";
    "E0418", "wrong number of type arguments",
    "A generic type or function was given a different number of type arguments than it\ndeclares.\n\nExample:\n    fix m = Map<str>()\n\nCorrected:\n    fix m = Map<str, int>()";
    "E0419", "invalid constructor",
    "A variant with fields is made with `(...)` and all of its fields, one without fields\nwithout parentheses; a choice type itself and a type alias cannot be called (§7).\n\nExample:\n    type Status { | Pending | Done(at: int) }\n    fix s = Status.Pending()\n    fix d = Status.Done\n\nCorrected:\n    type Status { | Pending | Done(at: int) }\n    fix s = Status.Pending\n    fix d = Status.Done(at: 5)";
    "E0420", "not a constant expression",
    "Constants, defaults, variant numbers and compile-time `where` checks need a\nconstant expression: literals, `none`, constants, operators on them, and\nconstructors of constants (§3).\n\nExample:\n    fc read(): int { 5 }\n    const N = read()\n\nCorrected:\n    const N = 5";
    "E0421", "invalid `where` condition",
    "A `where` condition must be a bool (or a Range, meaning `it in range`) and may use\nonly operators, constants, `it`, earlier fields or parameters, and read-only\nmethods of builtin types (§10). It cannot read a `Cell` or a `weak`: others\nchange what they give. A type with a condition has no generic parameters.\n\nExample:\n    fc even(n: int): bool { n % 2 == 0 }\n    type A = int where even(it)\n\nCorrected:\n    type A = int where it % 2 == 0";
    "E0422", "invalid use of `Seq` or `Lend`",
    "`Seq<T>` and `Lend<T>` are second-class (§18). A `Seq<T>` is only a parameter type or\na return type. A `Seq` value can be named with `fix`, iterated with `loop`, passed to\na `Seq` parameter, returned, or used as a method receiver, and is used up by that.\n`Lend<T>` is only a return type. A function value (`fc(..): T`, a closure, or a named\nfunction used as a value) takes and gives no `Seq` or `Lend`.\n\nExample:\n    fc nums(): Seq<int> { yield 1 }\n    var s = nums()\n\nCorrected:\n    fc nums(): Seq<int> { yield 1 }\n    fix s = nums()           // or var s = nums().to_list()\n    print(s.sum())";
    "E0423", "invalid `as`",
    "`x as T` needs an interface value `x` (including errors) and gives `T?` (§7.4).\n\nExample:\n    print(5 as str)\n\nCorrected:\n    print(5.to_str())";
    "E0424", "invalid `self` or `Self`",
    "`self` is only the first parameter of a method; `Self` is only valid inside a\ntype or interface.\n\nExample:\n    fc f(self) { }\n\nCorrected:\n    type P { n: int\n        fc f(self) { }\n    }";
    "E0425", "invalid default parameter",
    "Parameters with defaults must come after those without, and a `mut` parameter\ncannot have a default (§6.2).\n\nExample:\n    fc f(a: int = 1, b: int) { }\n\nCorrected:\n    fc f(b: int, a: int = 1) { }";
    "E0426", "function has no body",
    "Every function and type method needs a body; only interface methods may omit it.\n\nExample:\n    fc twice(n: int): int\n\nCorrected:\n    fc twice(n: int): int { n * 2 }";
    "E0429", "duplicate member",
    "A type names the same field, variant or method twice.\n\nExample:\n    type Point { x: int; x: f64 }\n\nCorrected:\n    type Point { x: int; y: f64 }";
    "E0430", "invalid variant number",
    "Only choices without data can number their variants with `= n`, and numbers must\nbe distinct, written or counted on from the one before, and fit `int` (§7.2).\n\nExample:\n    type K {\n        | A = 1\n        | B = 1\n    }\n\nCorrected:\n    type K {\n        | A = 1\n        | B = 2\n    }";
    "E0432", "conversion to a refined type needed",
    "A value of the base type is not automatically a refined type; convert with\n`T(v)` (panics when the condition fails) or `T.check(v)` (returns `T ! Invalid`).\nConstants are checked at compile time (§10). So is `x += 1` for an `x` of a\nrefined type: it gives a value of the base type.\n\nExample:\n    type Age = int where 0..=150\n    fc f(n: int): Age { n }\n\nCorrected:\n    type Age = int where 0..=150\n    fc f(n: int): Age { Age(n) }";
    "E0433", "invalid value parameter",
    "A value parameter `const N: T` must have an integer type, `bool`, `char`, or a\nfixed array of those, and its argument must be a constant expression: a literal,\na `const` name, another value parameter, or `+ - *` on them. A type argument\ngoes to a type parameter and a value to a value parameter (§24.2).\n\nExample:\n    type Buf<const N: usize> { data: [u8; N] }\n    fix b: Buf<int> = Buf(data: [0; 3])\n\nCorrected:\n    type Buf<const N: usize> { data: [u8; N] }\n    fix b: Buf<3> = Buf(data: [0; 3])";
    "E0434", "array index out of range",
    "A constant index into a fixed array `[T; N]` must be less than `N`; a\nnon-constant index is checked when the program runs (§24.1).\n\nExample:\n    fix a: [int; 3] = [1, 2, 3]\n    print(a[3])\n\nCorrected:\n    fix a: [int; 3] = [1, 2, 3]\n    print(a[2])";
    "E0436", "type is not `Send`",
    "A `static` without `var` lives for the whole program and can be reached from\nevery task, so its type must be `Send`; `Cell<T>` is not (§20.4, §25.2).\n\nExample:\n    static COUNT: Cell<int> = Cell(0)\n\nCorrected:\n    fc main() {\n        fix count = Cell(0)      // pass it on; `Atomic` comes later\n        count.set(count.get() + 1)\n    }";
    "E0437", "invalid `@if` condition",
    "`@if(condition)` stands before a declaration (function, type, field, `import`,\n`static`), and its condition is a constant `bool` expression over the `build`\nmodule (§25.3).\n\nExample:\n    @if(build.os == 1)\n    fc f() { }\n\nCorrected:\n    @if(build.os == \"linux\")\n    fc f() { }";
    "E0438", "move out of a `static`",
    "A `static` is never destroyed and keeps one place for the whole program, so its\nvalue, or a part of it, cannot be moved out; read it, borrow it, or copy it with\n`clone()` (§25.2).\n\nExample:\n    static NAMES: [str] = [\"a\", \"b\"]\n    fc main() {\n        fix xs = own NAMES\n    }\n\nCorrected:\n    static NAMES: [str] = [\"a\", \"b\"]\n    fc main() {\n        fix xs = NAMES.clone()\n    }";
    "E0439", "too much work at compile time",
    "The program is short, but what the compiler would have to do for it is not: a type\nthat is made of itself many times over, a constant that doubles with each step, a\ngeneric function that needs itself for ever larger types, or one function with very\nmany variables, branches and borrows. The compiler counts its steps and gives up after\na fixed number of them, which grows with the size of the code (comments and blank\nspace do not count). What it counts and where it stops are the same on\nevery machine with the same system and processor. The sizes of types may lead to at\nmost 16384 generic functions with their type arguments, and those of the library that\nevery program has are among them: 114 on macOS and on Linux with x86-64, 111 on Linux\nwith arm64, where `c_char` is `u8`. So a program just under that cap may be taken on\none system and refused on another; a later version will count the part of the library\nby itself. The compiler also counts the memory it\nuses, and stops past `ZEX_MEM_MB` megabytes (2048 unless that is set). The shape of a\ntype is taken or refused by `zex check` at once: a type is nested at most 128 levels\ndeep, has at most 4096 parts as it is written and at most 200 as a type argument (a\n`type` with fields is one part, however large), and a value has fewer than 2^31 bytes; a pattern is nested at most 128 levels deep. The\nmessage says what was too much and what to do about it.\n\nExample:\n    type Eight<T> = (T, T, T, T, T, T, T, T)\n    fc f(x: Eight<Eight<Eight<Eight<Eight<int>>>>>) { }\n\nCorrected:\n    fc f(x: [int]) { }";
    "E0440", "a condition would no longer hold",
    "A `where` condition is tested where a value goes in, and holds from then on. So\nthere is no way in without a test: a field that a condition speaks of, and a value\nwhose type is a name with a condition, cannot be borrowed `mut` (by a `mut`\nargument, a `mut self` method, `swap`, `loop ... in mut`, `match mut`) and cannot be\nchanged in part. Assign a whole new value; that is tested (§10).\n\nExample:\n    type Team { names: [str] where it.len() > 0 }\n    fc main() {\n        var t = Team(names: [\"An\"])\n        t.names.clear()\n    }\n\nCorrected:\n    type Team { names: [str] where it.len() > 0 }\n    fc main() {\n        var t = Team(names: [\"An\"])\n        t.names = [\"Ha\"]\n    }";
    "E0441", "the compiler disagrees with itself",
    "An error of the compiler, not of the program: the checker gave a value a type that\nthe lowering cannot convert without a test the checker said was not needed, such as\na `T?` used as a `T` that was never compared with `none`, or a value put into a type\nwith `where` that was never tested. The build stops rather than read what may not be\nthere. Please report it with the program.\n\nExample:\n    (no program gives it while the checker is right)\n\nCorrected:\n    (none needed)";

    // ---- mutability and ownership
    "E0501", "assignment to an immutable variable",
    "Only `var` variables can be assigned; `fix`, parameters without `mut`, and loop\nvariables are immutable (§3).\n\nExample:\n    fix x = 1\n    x = 2\n\nCorrected:\n    var x = 1\n    x = 2";
    "E0502", "modification through an immutable value",
    "Fields and elements can only be changed through a `var` variable, a `mut`\nparameter, or `mut self` (§3, §6.1).\n\nExample:\n    type Point { x: int; y: int }\n    fix p = Point(x: 1, y: 2)\n    p.x = 5\n\nCorrected:\n    type Point { x: int; y: int }\n    var p = Point(x: 1, y: 2)\n    p.x = 5";
    "E0503", "`mut self` method on an immutable value",
    "A method declared with `mut self` needs a receiver that can be modified.\n\nExample:\n    fix xs = [1]\n    xs.push(2)\n\nCorrected:\n    var xs = [1]\n    xs.push(2)";
    "E0504", "`mut` argument needs a `var`",
    "The argument for a `mut` parameter must be a `var` variable (or a field or element\nof one, or another `mut` parameter) (§6.1).\n\nExample:\n    fc grow(mut xs: [int]) { xs.push(1) }\n    fix xs = [1]\n    grow(mut xs)\n\nCorrected:\n    fc grow(mut xs: [int]) { xs.push(1) }\n    var xs = [1]\n    grow(mut xs)";
    "E0505", "missing `mut` at the call",
    "A `mut` parameter needs `mut` written at the call site (§6.1).\n\nExample:\n    fc grow(mut xs: [int]) { xs.push(1) }\n    var xs = [1]\n    grow(xs)\n\nCorrected:\n    fc grow(mut xs: [int]) { xs.push(1) }\n    var xs = [1]\n    grow(mut xs)";
    "E0506", "unexpected `mut` or `own`",
    "`mut` or `own` was written at the call site for a parameter that does not take it.\n\nExample:\n    var x = 1\n    print(mut x)\n\nCorrected:\n    var x = 1\n    print(x)";
    "E0507", "missing `own`",
    "Passing a named variable of a move type to an `own` parameter needs `own` at the\ncall site (§6.1, §12); so does putting one into a cell: `shared own n` (§20.2).\n\nExample:\n    fc store(own xs: [int]) { }\n    fix list = [1]\n    store(list)\n\nCorrected:\n    fc store(own xs: [int]) { }\n    fix list = [1]\n    store(own list)          // or store(list.clone())";
    "E0508", "move variable used without `own` or `clone()`",
    "Copying a variable of a move type (records, choices with data, List, Map, Set,\nclosures, interface values) into another variable, field or collection needs\n`own a` or `a.clone()` (§12).\n\nExample:\n    fix a = [1]\n    var b = a\n\nCorrected:\n    fix a = [1]\n    var b = a.clone()        // or own a";
    "E0509", "`own` on a field or element",
    "`own` applies only to a whole named variable, not to `a.field` or `xs[i]`\n(§12).\n\nExample:\n    type P { name: [int] }\n    fc take(own xs: [int]) { }\n    fix p = P(name: [1])\n    take(own p.name)\n\nCorrected:\n    type P { name: [int] }\n    fc take(own xs: [int]) { }\n    fix p = P(name: [1])\n    take(p.name.clone())";
    "E0510", "borrowing closure escapes",
    "A closure written with `fc` borrows its surroundings and cannot be returned, stored,\npassed to an `own` parameter or be the value of a block; write `own fc` (§6.3,\n§16.5).\n\nExample:\n    fc make(): fc(): int {\n        fix n = 1\n        fc() { n }\n    }\n\nCorrected:\n    fc make(): fc(): int {\n        fix n = 1\n        own fc() { n }\n    }";
    "E0511", "cannot loop with `mut` or `own` over an immutable value",
    "`loop x in mut xs` changes the elements of `xs`, and `loop x in own xs` empties it\n(or moves it), so `xs` must be a `var` variable, a `mut` parameter or `mut self`\n(§18.3).\n\nExample:\n    fix xs = [1, 2]\n    loop x in mut xs { x = x + 1 }\n\nCorrected:\n    var xs = [1, 2]\n    loop x in mut xs { x = x + 1 }";

    // ---- match and control flow
    "E0601", "non-exhaustive match",
    "The arms do not cover every value. Choices, bool, `T?` and tuples of these are\nchecked; numbers and strings need `_` or a binding (§5.4).\n\nExample:\n    fix b = true\n    print(match b { true -> 1 })\n\nCorrected:\n    fix b = true\n    print(match b { true -> 1, false -> 0 })";
    "E0602", "`break` or `continue` outside a loop",
    "`break` and `continue` must be inside a loop of the same function (§5.3).\n\nExample:\n    fc f() { break }\n\nCorrected:\n    fc f() { return }";
    "E0603", "jump out of `defer`",
    "A deferred statement cannot use `return`, `fail` or `try`, nor `break` or `continue`\nof a loop around it; a `T!` must be handled with `else` (§5.5).\n\nExample:\n    fc close() ! { }\n    fc f() ! {\n        defer try close()\n    }\n\nCorrected:\n    fc close() ! { }\n    fc f() ! {\n        defer { close() else { eprint(\"not closed\") } }\n    }";
    "E0604", "refutable pattern in `fix`",
    "A `fix` pattern must always match: names, `_`, and tuples and records of those (§3).\n\nExample:\n    type V { | Some(n: int) | Other }\n    fix v = V.Some(n: 1)\n    fix Some(x) = v\n\nCorrected:\n    type V { | Some(n: int) | Other }\n    fix v = V.Some(n: 1)\n    fix x = match v { Some(n) -> n, Other -> 0 }";
    "E0605", "alternatives bind different names",
    "Every alternative of an `a | b` pattern must bind the same names with the same\ntypes (§5.4), and in a `match own` each name takes its value in all of them or\nborrows it in all of them.\n\nExample:\n    type Shape { | Circle(r: int) | Square(s: int) }\n    fix x = Shape.Circle(r: 1)\n    print(match x { Circle(r) | Square(s) -> r })\n\nCorrected:\n    type Shape { | Circle(r: int) | Square(s: int) }\n    fix x = Shape.Circle(r: 1)\n    print(match x { Circle(r) | Square(r) -> r })";
    "E0606", "pattern does not match the type",
    "The pattern can never match a value of the scrutinee's type.\n\nExample:\n    fix n = 1\n    print(match n { \"a\" -> 1, _ -> 0 })\n\nCorrected:\n    fix n = 1\n    print(match n { 1 -> 1, _ -> 0 })";
    "E0607", "wrong fields in a pattern",
    "A constructor pattern uses either positions or names, must list every field unless\nit ends with `..`, and can only name fields that exist (§5.4).\n\nExample:\n    type Shape { | Rect(w: int, h: int) }\n    fix x = Shape.Rect(w: 1, h: 2)\n    print(match x { Rect(w) -> w })\n\nCorrected:\n    type Shape { | Rect(w: int, h: int) }\n    fix x = Shape.Rect(w: 1, h: 2)\n    print(match x { Rect(w, _) -> w })";

    // ---- constants
    "E0801", "division by zero in a constant",
    "A constant expression divides by zero.\n\nExample:\n    const N = 1 / 0\n\nCorrected:\n    const N = 1 / 2";
    "E0802", "constant out of range",
    "A constant expression overflows its type, or a literal does not fit the type it\nis used as (§15 point 11).\n\nExample:\n    fix b: u8 = 300\n\nCorrected:\n    fix b: u16 = 300";
    "E0803", "constant violates `where`",
    "A constant value given to a refined type, a field or a parameter breaks its\n`where` condition; this is checked at compile time (§10).\n\nExample:\n    type Age = int where 0..=150\n    const OLD: Age = 200\n\nCorrected:\n    type Age = int where 0..=150\n    const OLD: Age = 120";
    "E0804", "circular constant",
    "A constant refers to itself, directly or through other constants.\n\nExample:\n    const A = B\n    const B = A\n\nCorrected:\n    const A = 1\n    const B = A";
    "E0805", "C flag or C compiler that is not allowed",
    "The safety of a built program rests on what zex tells the C compiler, so the user's\nflags come from a short list of those that do not change what the C means, each form\nwritten whole, never a prefix: an option the list does not know may take the next word,\nzex's own flag, as its value. `ZEX_CFLAGS` takes only: `-O0` to `-O3`, `-Os`, `-Oz`,\n`-Og` (not `-Ofast`); `-g`, `-g0` to `-g3`, `-ggdb`, `-ggdb0` to `-ggdb3`, `-gdwarf-2` to\n`-gdwarf-5`, `-gline-tables-only`, `-gz`; `-march=<name>`, `-mcpu=<name>`, `-mtune=<name>`\n(a name is letters, digits, `_`, `+`, `.`, `-`; no other `-m...`); `-fsanitize=` with\n`address`, `undefined`, `leak`, `thread` only, alone or joined by commas;\n`-fno-omit-frame-pointer`, `-fPIC`, `-fPIE`, `-pie`; and `-W<name>` of small letters,\ndigits, `=`, `+`, `-` (no comma, so no `-Wl,`, `-Wa,`, `-Wp,`; not\n`-Wframe-larger-than=`). Never `-D`, `-U` or `-I`. A flag of the list that the C compiler\ndoes not know, or for which it warns about zex's test of the stack, is refused too. No\n`-flto` in any form, in this version: it is refused until zex can check that a program\nbuilt with it still probes its stack.\n\nNo variable gives the linker flags. `-L`, `-l` and `ZEX_LDFLAGS`, which older versions\nread, are refused: name a C library in `[link] libs` of `zex.toml` or with `@link`, and\nits directory in `ZEX_LIB_DIRS` (see E1102). `CC` names one program, with no arguments.\nzex's own flags come after those of the user. Tell the project if you need another flag.\n\nExample:\n    $ ZEX_CFLAGS=-DZX_ONE_THREAD zex build main.zex\n\nCorrected:\n    $ ZEX_CFLAGS=-O1 zex build main.zex";

    // ---- ownership
    "E0701", "use of a moved value",
    "A variable is used after its value was moved out with `own` (§16.2). A `var` can be\ngiven a new value with `=` and used again; a `fix` cannot. A variable moved in only\none branch counts as moved after the branches meet. An argument that moves the owner of\nwhat the same call borrows is this error too: `v.items.push(eat(own v))`.\n\nExample:\n    var a = [1, 2, 3]\n    var b = own a\n    print(a.len())           // a was moved on the line above\n\nCorrected:\n    var a = [1, 2, 3]\n    var b = a.clone()\n    print(a.len())";
    "E0702", "move of an outer variable in a loop",
    "Inside a loop body, a variable declared outside the loop is moved, and some path\nback to the start of the loop does not give it a new value first (§16.2). Assign it\nagain before the next pass, or move a copy.\n\nExample:\n    var item = [1]\n    var all = List<[int]>()\n    loop i in 0..3 {\n        all.push(own item)     // item is empty on the second pass\n    }\n\nCorrected:\n    var item = [1]\n    var all = List<[int]>()\n    loop i in 0..3 {\n        all.push(item.clone())\n    }";
    "E0703", "move of something that is not an owner, or a `Seq` used twice",
    "Only an owner can give its value away (§16.2): not a borrowed parameter, a borrow\nname (`fix b = a`), a loop variable, a name bound by a pattern, or a variable\ncaptured by a closure. `try r` takes the error out of `r`, so `r` is an owner too;\n`try` on a field or an element of something is this error.\n\nA `Seq` value is used once (§18.2): walking it, calling a method on it, or passing\nit uses it up, so a second use is also E0703, including the next pass of a loop.\n\nExample:\n    fc keep(own xs: [int]) { }\n    fc f(xs: [int]) {\n        keep(own xs)           // xs is borrowed\n    }\n    fc g(s: Seq<int>): int {\n        s.sum() + s.sum()      // s is used up by the first sum()\n    }\n\nCorrected:\n    fc keep(own xs: [int]) { }\n    fc f(xs: [int]) {\n        keep(xs.clone())\n    }\n    fc g(s: Seq<int>): int {\n        fix n = s.sum()\n        n + n\n    }";
    "E0704", "move while borrowed",
    "A variable is moved while a borrow of it is still in use (§16.2, §16.3 rule 1).\nMove it after the last use of the borrow, or move a copy. Nor can an expression give\na variable a new value while an earlier part of it still moves the old one.\n\nExample:\n    var a = [1, 2]\n    fix b = a                // b borrows a\n    var c = own a            // a is still borrowed\n    print(b.len())\n\nCorrected:\n    var a = [1, 2]\n    fix b = a\n    print(b.len())\n    var c = own a";
    "E0705", "change while borrowed for reading",
    "A place is changed, or borrowed with `mut`, while a read borrow of it is still in\nuse (§16.3 rule 1). This includes changing a collection inside a loop over it.\n\nExample:\n    var groups = [[1], [2]]\n    fix g = groups[0]        // g borrows groups\n    groups.push([3])         // groups is borrowed\n    print(g)\n\nCorrected:\n    var groups = [[1], [2]]\n    fix g = groups[0]\n    print(g)\n    groups.push([3])";
    "E0706", "use while borrowed with `mut`",
    "A place borrowed with `mut` may only be used through that borrow until its last\nuse (§16.3 rule 2).\n\nExample:\n    var stats = [0, 0]\n    fix s = mut stats\n    print(stats.len())       // stats is borrowed by s\n    s.push(1)\n\nCorrected:\n    var stats = [0, 0]\n    fix s = mut stats\n    s.push(1)\n    print(stats.len())";
    "E0707", "conflicting arguments",
    "Two arguments of one call borrow overlapping places and at least one of them\nborrows with `mut` (§16.3). Two elements of one collection always overlap; two\ndifferent fields of one variable do not.\n\nExample:\n    fc swap(mut a: int, mut b: int) { fix t = a; a = b; b = t }\n    var xs = [1, 2]\n    swap(mut xs[0], mut xs[1])\n\nCorrected:\n    var xs = [1, 2]\n    xs.swap(0, 1)";
    "E0708", "moving a part out of its owner",
    "`return`, `fail` and the last expression of a function body move a named variable\nout, but not a field or an element of one (§12). The value of a block is moved out of\nit in the same way. Return a copy instead.\n\nExample:\n    fc first(own xs: [[int]]): [int] {\n        return xs[0]\n    }\n\nCorrected:\n    fc first(own xs: [[int]]): [int] {\n        return xs[0].clone()\n    }";
    "E0720", "`yield` outside a lending function",
    "`yield` is only allowed in the body of a function that returns `Lend<T>` or\n`Seq<T>` (§18), and not inside an anonymous function or a `defer`.\n\nExample:\n    fc f() {\n        yield 1\n    }\n\nCorrected:\n    fc f(): Seq<int> {\n        yield 1\n    }";
    "E0721", "a lending function must yield exactly once",
    "Every path through a function that returns `Lend<T>` passes exactly one `yield`, or\nfails before it (§18.1). Return `Seq<T>` to yield many values.\n\nExample:\n    type Stack { items: [int]\n        fc top(self): Lend<int> {\n            if self.items.len() > 0 {\n                yield self.items[0]\n            }\n        }\n    }\n\nCorrected:\n    type Stack { items: [int]\n        fc top(self): Lend<int> {\n            if self.items.len() == 0 { panic(\"the stack is empty\") }\n            yield self.items[0]\n        }\n    }";
    "E0722", "`yield` in a loop of a lending function",
    "A function that returns `Lend<T>` yields once, so its `yield` is not inside a loop\n(§18.1). Find the value in the loop and `yield` after it.\n\nExample:\n    type Table { items: [int]\n        fc all(self): Lend<int> {\n            loop x in self.items { yield x }\n        }\n    }\n\nCorrected:\n    type Table { items: [int]\n        fc all(self): Seq<int> {\n            loop x in self.items { yield x }\n        }\n    }";
    "E0723", "failing after `yield`",
    "A lending function may fail only before its `yield`: code after the `yield` runs\nafter the caller is done, and cannot report an error to it (§18.1).\n\nExample:\n    type File { path: str\n        fc close(mut self) ! { }\n    }\n    fc open(p: str): Lend<File>! {\n        var f = File(path: p)\n        yield f\n        try f.close()\n    }\n\nCorrected:\n    type File { path: str\n        fc close(mut self) ! { }\n    }\n    fc open(p: str): Lend<File>! {\n        var f = File(path: p)\n        yield f\n        f.close() else { eprint(\"not closed\") }\n    }";
    "E0724", "wrong `yield` mode",
    "A `Lend<mut T>` or `Seq<mut T>` function lends places with `yield mut x`; a\n`Seq<own T>` function gives values away with `yield own x` or a temporary value; a\nplain `Lend<T>` or `Seq<T>` function writes `yield x` (§18.2).\n\nExample:\n    type Stack { items: [int]\n        fc each_mut(mut self): Seq<mut int> {\n            loop i in 0..self.items.len() { yield self.items[i] }\n        }\n    }\n\nCorrected:\n    type Stack { items: [int]\n        fc each_mut(mut self): Seq<mut int> {\n            loop i in 0..self.items.len() { yield mut self.items[i] }\n        }\n    }";
    "E0725", "invalid `with`",
    "`with name = call { }` needs a call of a lending function; a `Lend<T>!` call is\nwritten `with x = try call() { }`; the form without a name is for `Lend<void>`\n(§18.1).\n\nExample:\n    with n = 5 { print(n) }\n\nCorrected:\n    fix n = 5                // `with` is for what a call lends\n    print(n)";
    "E0726", "view value in a place that outlives it",
    "A view value lives only in local variables, parameters, fields of other views and\nfunction results; not in a field of an ordinary type, a collection, a `static` or an\n`Error` (§19 rule 1).\n\nExample:\n    type Holder { s: Slice<int> }\n\nCorrected:\n    type Holder { s: [int] }";
    "E0727", "view type as a type argument",
    "A view type is a type argument only of another view, `Lend` or `Seq`, never of an\nordinary type (§19 rule 4). The same goes for types the compiler finds by itself, and\nfor the type parameters of functions; `map` of a `Seq` may give views.\n\nExample:\n    fix all: [Slice<int>] = []\n\nCorrected:\n    fix all: [[int]] = []";
    "E0728", "view leaves the place where it is valid",
    "A function returns only views built from its parameters; a view of a local\nvariable would outlive what it borrows (§19 rule 3). A view of a fixed array and a\nview made in a `with` block stay in their block. The value of a block cannot borrow\na variable that ends with the block (§16.3). A variable or a field that holds a view\nonly gets views of what is older than it is, and a view of a value without a name\nends with its statement. A value that is given where a borrowed `T?`, `T!` or interface\nvalue is asked for becomes a new one for the borrow, which ends with the block.\nA `yield` lends what is there, not the value of a block.\n\nExample:\n    fc evens(): Slice<int> {\n        fix xs = [2, 4]\n        xs[0..2]\n    }\n\nCorrected:\n    fc evens(): [int] {\n        [2, 4]\n    }";
    "E0729", "misplaced `mut` or `own`",
    "`mut` and `own` in a type are only allowed on the element of `Seq` and `Lend`\n(`Lend<mut T>`, `Seq<own T>`) and on the fields of a `view type` (§18, §19);\n`Lend<own T>` does not exist.\n\nExample:\n    type Editor { mut lines: [str] }\n\nCorrected:\n    type Editor { lines: [str] }";
    "E0730", "calling `drop` directly",
    "`drop` of a type with `Drop` runs by itself, exactly once, when the owner goes out\nof scope (§17). To destroy a value early, move it into `mem.drop`.\n\nExample:\n    type TempFile: Drop { path: str\n        fc drop(mut self) { }\n    }\n    var f = TempFile(path: \"a.txt\")\n    f.drop()\n\nCorrected:\n    import std.mem\n    type TempFile: Drop { path: str\n        fc drop(mut self) { }\n    }\n    var f = TempFile(path: \"a.txt\")\n    mem.drop(own f)";
    "E0731", "splitting a value with `Drop`",
    "`match own` and `fix pattern = own e` take a value apart, but a type with `Drop`\ncannot be split: its `drop` must see the whole value (§16.4, §17).\n\nExample:\n    type TempFile: Drop { path: [int]\n        fc drop(mut self) { }\n    }\n    fix f = TempFile(path: [1])\n    fix TempFile(path) = own f\n\nCorrected:\n    type TempFile: Drop { path: [int]\n        fc drop(mut self) { }\n    }\n    fix f = TempFile(path: [1])\n    fix path = f.path.clone()";
    "E0732", "`fail` inside `drop`",
    "`drop` returns no error and cannot `fail`; handle a cleanup error where it\nhappens, or add an explicit method such as `close(own self) !` (§17).\n\nExample:\n    type Link: Drop { n: int\n        fc drop(mut self) {\n            fail error(\"cannot close\")\n        }\n    }\n\nCorrected:\n    type Link: Drop { n: int\n        fc drop(mut self) {\n            eprint(\"cannot close\")\n        }\n    }";
    "E0733", "a type with `Drop` declared `Copy`",
    "A value with `Drop` has exactly one owner, so its type cannot be `Copy` (§17).\n\nExample:\n    type Handle: Copy, Drop { id: int\n        fc drop(mut self) { }\n    }\n\nCorrected:\n    type Handle: Drop { id: int\n        fc drop(mut self) { }\n    }";
    "E0734", "a lent value bound with `fix`",
    "A value that a lending call lends, or a view of it, cannot be held by `fix` or\n`var` unless it is copied: the lending function must finish at a fixed point, and\nthe value may be its own temporary (§18.1). Use `with` for a block, or use the\nvalue directly in an expression.\n\nExample:\n    type Stack { items: [[int]]\n        fc top(self): Lend<[int]> { yield self.items[0] }\n    }\n    fix stack = Stack(items: [[1]])\n    fix u = stack.top()\n    print(u)\n\nCorrected:\n    type Stack { items: [[int]]\n        fc top(self): Lend<[int]> { yield self.items[0] }\n    }\n    fix stack = Stack(items: [[1]])\n    with u = stack.top() { print(u) }";
    "E0735", "a value with a `Cell` lent in a copy",
    "A borrowed `T` becomes a `T?` or a `T!` by copying its bytes for the time of the\nborrow. A `Cell` in it would be copied too, and what is written to the copy would\nbe lost (§20.4). Store the value as a `T?` from the start, or move it with `own`. The pairs of\n`loop e in map` and `enumerate` are such copies too: write `loop (k, v) in map`. A\ngeneric function that makes such a copy cannot be called with a type that holds a `Cell`;\n`shared T` can be copied.\n\nExample:\n    type Counter { hits: Cell<int> }\n    fc hit(c: Counter?) { }\n    fix c = Counter(hits: Cell(0))\n    hit(c)\n\nCorrected:\n    type Counter { hits: Cell<int> }\n    fc hit(c: Counter?) { }\n    fix c: Counter? = Counter(hits: Cell(0))\n    hit(c)";
    "E0736", "an allocator that cannot keep blocks",
    "A collection made with `List<T>.in(a)` or `Map<K, V>.in(a)` belongs to `a` for life,\nand an allocator made on top of `a` may outlive the variable. So `a` must be one that\nstays as long as there is a block of it: `mem.heap()`, `mem.Arena`, `mem.Pool` or\n`mem.Tracking` (§21.2). Any other allocator can be the current one for a while:\n`with allocator(a) { ... }`.\n\nExample:\n    import std.mem\n    var buf: [u8; 1024] = [0; 1024]\n    fix fixed = mem.FixedBuffer(mut buf)\n    fix xs = List<int>.in(fixed)\n\nCorrected:\n    import std.mem\n    fix arena = mem.Arena(mem.heap())\n    fix xs = List<int>.in(arena)";
    "E0737", "a borrow counted behind `shared` or `weak`",
    "The second check of borrows, on the code the compiler makes, does not know what a value\nbehind a `shared` or a `weak` holds. So it counts such a value as holding a borrow of\nwhatever it was reached through, unless it knows that it holds none, and it counts what\ngoes into memory that others may own too as kept for ever. A\nprogram that reads a `shared` handle with a function in it, or a function behind a\n`shared`, out of memory it only borrows (`self`, a parameter without `own`, a `with`) and\nputs it into a list, a `Cell` or another `shared` is refused by it, though the first check\naccepts it. Give the handle to the code by value and read it out there.\n\nExample:\n    type H { f: fc(): int }\n    fc copy_first(xs: [shared H], mut out: [shared H]) { out.push(xs[0]) }\n\nCorrected:\n    type H { f: fc(): int }\n    fc add(h: shared H, mut out: [shared H]) { out.push(h) }\n    // the caller: add(xs[0], mut out)";
    "E0740", "an unsafe operation outside `unsafe`",
    "Reading or writing through a raw pointer, calling an `unsafe fc` or a function of C,\nand using a `static var` are only allowed inside `unsafe { ... }` or the body of an\n`unsafe fc` (§22.1): the compiler cannot check that they keep the rules of memory.\n\nExample:\n    fc first(p: *int): int {\n        p.read()\n    }\n\nCorrected:\n    fc first(p: *int): int {\n        // SAFETY: the caller gives a pointer that can be read\n        unsafe { p.read() }\n    }";
    "E0741", "an `unsafe fc` used as a value",
    "Whoever calls a function value or a method of an interface does not see that the\nfunction behind it is `unsafe`. So an `unsafe fc` cannot be a `fc` value and cannot\nimplement a method of an interface that is not an `unsafe fc` there (§22.1). Wrap the call in a function that keeps\nwhat it asks for.\n\nExample:\n    import core.ptr\n    unsafe fc peek(a: usize): u8 { ptr.from_addr<u8>(a).read() }\n    fix f = peek\n\nCorrected:\n    import core.ptr\n    unsafe fc peek(a: usize): u8 { ptr.from_addr<u8>(a).read() }\n    // SAFETY: only called with addresses of the device\n    fix f = fc(a: usize) { unsafe { peek(a) } }";
    "E0742", "a type that cannot cross to C",
    "Only numbers, `bool`, raw pointers, `extern fc` pointers, records with `@repr(c)`,\nchoices without data that have `@repr(c_int)` or another integer type, and fixed\narrays of these inside a record can be passed to or returned from C (§23).\n\nExample:\n    import std.c.{c_char, c_int}\n    extern \"C\" {\n        fc puts(s: str): c_int\n    }\n\nCorrected:\n    import std.c.{c_char, c_int}\n    extern \"C\" {\n        fc puts(s: *c_char): c_int\n    }";
    "E0743", "a bad `extern` declaration",
    "A function declared with `extern \"C\"` follows the rules of C: no generic parameters,\nno `mut` or `own`, no default values, `...` only as the last parameter and only in a\nfunction without a body (§23).\n\nExample:\n    import std.c.{c_void}\n    extern \"C\" {\n        fc free(own p: *c_void)\n    }\n\nCorrected:\n    import std.c.{c_void}\n    extern \"C\" {\n        fc free(p: *c_void)\n    }";
    "E0744", "a misplaced or malformed annotation",
    "`@repr`, `@packed`, `@align`, `@link`, `@export`, `@thread_local`, `@inline`,\n`@noinline`, `@cold` and `@skip` each have a fixed form and a fixed place (§35).\nOthers, such as `@pure`, `@fresh`, `@no_overflow` and `@lang`, are promises that\nthe compiler builds on without a check: only the library in `lib/` may write them.\n\nExample:\n    @packed type Kind { | A | B }\n    @pure fc f(x: int): int { x }\n\nCorrected:\n    @packed type Kind { a: u8; b: u32 }\n    fc f(x: int): int { x }";
    "E0746", "`unsafe` denied by the package",
    "The package has `unsafe = \"deny\"` in its `zex.toml` (§22.1), so `unsafe { }`,\n`unsafe fc` and `unsafe` before an interface are errors in all of its files.\n\nExample:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    unsafe = \"deny\"\n    // src/main.zex\n    fc first(p: *int): int { unsafe { p.read() } }\n    fc main() { }\n\nCorrected:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    unsafe = \"deny\"\n    // src/main.zex\n    fc first(p: [int]): int { p[0] }\n    fc main() { }";
    "E0747", "an opaque C type used by value",
    "A `type` declared inside `extern \"C\" { }` has no known size: only a pointer to it can\nbe used (§23).\n\nExample:\n    extern \"C\" { type Db }\n    fc f(db: Db) { }\n\nCorrected:\n    extern \"C\" { type Db }\n    fc f(db: *Db) { }";
    "E0748", "a `mut` borrow, a slice or a view of a part of a packed record",
    "A field of a `@packed` record may stand at an address its type does not allow, so it\ncannot be borrowed `mut` (§25.1). Copy it, change the copy, and store it back. For the\nsame reason an array in such a record has no slice (`a[i..j]`), no `view()` and no\n`contains`: copy the array first.\n\nExample:\n    @packed type Head { kind: u8; size: u32 }\n    fc grow(mut n: u32) { n += 1 }\n    var head = Head(kind: 1, size: 2)\n    grow(mut head.size)\n\nCorrected:\n    @packed type Head { kind: u8; size: u32 }\n    fc grow(mut n: u32) { n += 1 }\n    var head = Head(kind: 1, size: 2)\n    var n = head.size\n    grow(mut n)\n    head.size = n";
    "E0749", "an `unsafe interface` without `unsafe`, or the other way round",
    "A type with an `unsafe interface` promises what the compiler cannot check: an\n`Allocator` gives memory that nobody else uses, as much as was asked for. Safe code\nrelies on it, so the type says `unsafe` before the interface (§22.1). An interface that\nextends one is an `unsafe interface` too. Before any other interface `unsafe` says\nnothing and is an error.\n\nExample:\n    unsafe interface Source { unsafe fc at(self, i: int): *u8 }\n    type Bytes: Source { data: *u8\n        unsafe fc at(self, i: int): *u8 { self.data.offset(i.to_isize()) }\n    }\n\nCorrected:\n    unsafe interface Source { unsafe fc at(self, i: int): *u8 }\n    type Bytes: unsafe Source { data: *u8\n        unsafe fc at(self, i: int): *u8 { self.data.offset(i.to_isize()) }\n    }";

    "E0750", "above the tier of the package",
    "`tier` in `zex.toml` says how much a package may use (§27.1): `core` allocates no\nmemory, `alloc` does, and `std` also has the operating system. What only tests have (a\n`test` block, what stands under `@if(build.test)`, files in `tests/`) may use all.\n\nExample:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    tier = \"core\"\n    // src/lib.zex\n    pub fc names(): [str] { [] }\n\nCorrected:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    tier = \"alloc\"\n    // src/lib.zex\n    pub fc names(): [str] { [] }";
    "E0751", "a `@thread_local static` whose first value is made by code",
    "Every thread has its own copy of a `@thread_local static`, and it finds the first value\nthere because that value is part of the program file (§25.2). A number, a text, `none`,\n`ptr.null()`, an empty collection, and arrays, tuples, records and variants of those can be\npart of it. Code makes the rest: a collection with items in it, a field of the type it is\na field of (`next: Node?`), a record with a `where`, a conversion like `Age(80)`, arithmetic\nwith `f32`. That code runs once, on the first thread, so every other thread would find\nzeros. Start with a value of the first kind, and make the rest where a thread needs it.\n\nExample:\n    @thread_local static var SEEN: [int] = [1, 2]\n\nCorrected:\n    @thread_local static var SEEN: [int] = []";

    "E0752", "a borrow of a `@thread_local static` across a pause of the task",
    "After a pause (a sleep, a channel, a lock, a file, the end of a `group`) a task may go on\nin another thread, and every thread has its own copy of a `@thread_local static` (§25.2).\nA view or another borrow of it that is still used then would show the copy of the thread\nthat the task left. So in a program that starts tasks no such borrow is alive across a call\nthat may pause. That is every call of which the compiler cannot prove that it does not: it\nfollows the calls of the whole program, also those through function values and interfaces\nand the `drop` at the end of a block. Copy the value out before the call, or end the use of\nthe borrow before it and take the variable by its name again after it.\n\nExample:\n    import std.time\n    @thread_local static STEPS: [int; 3] = [1, 5, 20]\n    fc main() {\n        spawn {\n            fix steps = STEPS.view()\n            time.sleep(1ms)\n            loop n in steps { print(n) }\n        }\n    }\n\nCorrected:\n    import std.time\n    @thread_local static STEPS: [int; 3] = [1, 5, 20]\n    fc main() {\n        spawn {\n            fix steps = STEPS\n            time.sleep(1ms)\n            loop n in steps { print(n) }\n        }\n    }";

    // ---- tasks
    "E0850", "a value that cannot go to another task",
    "What a task or a thread uses moves there, and its result comes back, so both must be\n`Send` (§31.1). A `Cell`, a raw pointer, a view, a function value and whatever holds one\nof them are not: two threads could change the same memory at once. The closure of\n`thread.spawn` is written in the call, where what it holds can be seen. A task of a\n`group` may use a view, when what the view borrows is `Send` (§30.1), and so may the\nclosure of `rt.blocking`.\n\nExample:\n    fix seen = shared Cell(0)\n    fix t = spawn { seen.set(1) }\n    t.wait() else { print(err.message()) }\n\nCorrected:\n    import std.sync.{Atomic}\n    fix seen = shared Atomic(0)\n    fix t = spawn { seen.store(1) }\n    t.wait() else { print(err.message()) }";
    "E0851", "`mut` argument of a task",
    "A task started with `spawn` may live longer than the function that started it, so it\ncannot borrow a variable to change it (§28.2). Give it a value of its own and take the\nresult back with `wait`, or share a `Mutex`. A task of a `group` may borrow a variable\nthat is declared before the `group` (§30.1), but not one of the `group` itself.\n\nExample:\n    fc count(mut n: int) { n += 1 }\n    var n = 0\n    spawn count(mut n)\n\nCorrected:\n    fc count(n: int): int { n + 1 }\n    fix t = spawn count(0)\n    print(t.wait() else 0)";
    "E0852", "`return` in a `spawn` block",
    "The block runs in another task, so it cannot return from the function around it. The\nlast value of the block is the result of the task; `fail` ends the task with an error\n(§28.1).\n\nExample:\n    fix t = spawn { return 1 }\n\nCorrected:\n    fix t = spawn { 1 }\n    print(t.wait() else 0)";
    "E0853", "the error of a task is lost",
    "A task that can fail was started and its handle thrown away: nobody would hear of the\nerror (§28.1). Keep the handle and `wait` for it, handle the error inside the task, or\nwrite `fix _ = spawn ...` when it does not matter.\n\nExample:\n    fc save(n: int)! { if n < 0 { fail error(\"below zero\") } }\n    spawn save(1)\n\nCorrected:\n    fc save(n: int)! { if n < 0 { fail error(\"below zero\") } }\n    fix t = spawn save(1)\n    t.wait() else { print(err.message()) }";
    "E0854", "an `Error` type that cannot leave its task",
    "Any error can be the result of a task, and an `Error` does not show which type it is. So\na type that is an `Error` holds only what is `Send` (§31.1): no `Cell`, no raw pointer and\nno function value. A program that starts no task and no thread may have such a type.\n\nExample:\n    import std.thread\n    type Broken: Error {\n        retry: fc(): bool\n        fc message(self): str { \"broken\" }\n    }\n\nCorrected:\n    type Broken: Error {\n        can_retry: bool\n        fc message(self): str { \"broken\" }\n    }";
    "E0855", "an arm that a `select` cannot wait for",
    "An arm of a `select` begins with `ch.recv()`, `ch.send(...)` or `t.wait()`, where `ch`\nis a channel or one end of it and `t` a task with a name (§29.1). The result of `wait`\nneeds a name, as it may be an error. Besides those arms there is one `after`, or one\n`else`, or neither.\n\nExample:\n    fix ch = Channel<int>(capacity: 1)\n    select {\n        n = ch.len() -> print(n)\n        else -> print(\"nothing yet\")\n    }\n\nCorrected:\n    fix ch = Channel<int>(capacity: 1)\n    select {\n        n = ch.recv() -> print(n else 0)\n        else -> print(\"nothing yet\")\n    }";
    "E0856", "a change to the copy of a variable in a task",
    "A `spawn` block takes a copy of each variable that can be copied (§28). A change to that\ncopy, by an assignment, as a `mut` argument or by a method with `mut self`, would be lost:\nthe variable outside stays as it is. Give the new value back as\nthe result of the task, or share an `Atomic` or a `Mutex`. A task that needs a variable\nto work with declares one. In a `group` a task borrows the variables from outside of it,\nand may change them (§30.1).\n\nExample:\n    var n = 0\n    fix t = spawn { n += 1 }\n    t.wait() else { print(err.message()) }\n    print(n)\n\nCorrected:\n    var n = 0\n    fix t = spawn { n + 1 }\n    n = t.wait() else 0\n    print(n)";
    "E0857", "a change from parts that run at the same time",
    "A function value for `std.par` runs in several tasks at the same time (§37.7). It may\nread what is outside of it and change only what it is given: with a change to a variable\noutside, the result would depend on which part comes first. Give the new value back and\nlet `par.sum` or `par.reduce` put the parts together, or share an `Atomic` or a `Mutex`.\n\nExample:\n    import std.par\n    fix xs = [1, 2, 3]\n    var n = 0\n    fix ys = par.map(xs, fc(x) { n += x; x * 2 })\n\nCorrected:\n    import std.par\n    fix xs = [1, 2, 3]\n    fix ys = par.map(xs, fc(x) { x * 2 })\n    fix n = par.sum(0..xs.len(), fc(i) { xs[i] })";

    "E0858", "a `thread.scope` that cannot see its threads",
    "The threads that the closure of `thread.scope` starts with `thread.spawn` may borrow what\nis outside of it, and all have ended when the call is over (§32.2). Which they are is read\nfrom the closure, so it is written in the call. A name that hides `std.thread` or its\n`scope` is refused for the same reason.\n\nExample:\n    import std.thread\n    fix n = 3\n    fix f = fc() { print(n) }\n    thread.scope(f)\n\nCorrected:\n    import std.thread\n    fix n = 3\n    thread.scope(fc() {\n        thread.spawn(fc() { print(n) })\n    })";

    "E0859", "tasks or threads with `panic = \"abort\"`",
    "With `panic = \"abort\"` a panic ends the program at once, and nothing is cleaned up. Tasks\nand threads need the other way: who waits for one is told of its panic, and one that is\ncancelled leaves through its `defer` and `drop` (§28.1, §30.2). A program that starts one,\nitself or through a package or `std`, keeps `panic = \"unwind\"`.\n\nExample:\n    $ zex build      # zex.toml: panic = \"abort\", and main.zex has `spawn`\n\nCorrected:\n    $ zex build      # zex.toml: panic = \"unwind\", or without the line";

    // ---- unsupported
    "E0902", "construct of a later version",
    "`annotation` declarations are not supported yet.\n\nExample:\n    annotation route(path: str)\n    fc home(): str { \"home\" }\n\nCorrected:\n    fc home(): str { \"home\" }";
    "E0904", "compile-time form of a later version",
    "`const fc`, `const loop`, `const assert` and `const` parameters are not supported\nyet.\n\nExample:\n    const fc square(n: int): int { n * n }\n\nCorrected:\n    fc square(n: int): int { n * n }";
    "E0906", "module not available",
    "The modules of the library that a program can import in this version are\ncore.atomic, core.fmt, core.ops, core.ptr, std.base32, std.base58, std.base64,\nstd.base85, std.breaker, std.c, std.cache, std.cli, std.collections,\nstd.compress, std.cookie, std.csv, std.db.sql, std.db.value, std.decimal,\nstd.env, std.fs, std.hash, std.hex, std.html, std.http, std.http.conditional,\nstd.http.date, std.http.form, std.http.jar, std.http.negotiate, std.http.range,\nstd.http.redirect, std.http.router, std.io, std.json, std.math, std.mem,\nstd.metrics, std.multipart, std.net, std.par, std.path, std.proc, std.punycode,\nstd.quoted_printable, std.rand, std.ratelimit, std.regex, std.retry, std.rt,\nstd.steady, std.sync, std.test, std.text, std.thread, std.time, std.toml and\nstd.url. Modules of this package are under `app`, those of others under the name\nof the package.\n\nExample:\n    import std.db\n\nCorrected:\n    import std.fs";
    "E0907", "key type not supported",
    "Map keys and Set elements need `Hash` (§7.4). Integer types, bool, char, str, bytes,\nDuration and Size have it, and so does a type, a tuple, a list or an optional when all\nof its parts do. `f32` and `f64` have none, as `nan` is not equal to itself. A type\nwith an `eq` of its own needs a `hash` of its own, and a type parameter the bound\n`Hash`.\n\nExample:\n    fix m = Map<f64, int>()\n\nCorrected:\n    fix m = Map<int, int>()";
    "E0908", "literal form of a later version",
    "`x.[a, b]` is not supported yet.\n\nExample:\n    fix q = p.[a, b]\n\nCorrected:\n    fix q = [1, 2]";
    "E0909", "not for the interpreter",
    "`--interp` runs a program without building it. The interpreter has no raw memory and\nno C, so a program with `unsafe` or `extern` runs only as an executable (§39.1):\nwithout `--interp`.\n\nExample:\n    $ zex run --interp sqlite.zex\n\nCorrected:\n    $ zex run sqlite.zex";

    // ---- zex.toml
    "E1001", "`zex.toml` cannot be read",
    "The file is not TOML, or it uses a form of TOML that `zex.toml` has no use for: keys\nwith a `.`, lists of tables, texts of several lines, numbers with a fraction, dates.\n\nExample:\n    # zex.toml\n    [package]\n    name = shop\n    version = \"0.1.0\"\n\nCorrected:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"";
    "E1002", "unknown key in `zex.toml`",
    "A key or a table that has no meaning is an error: a typing mistake must not silently\nturn a setting off (§38.2).\n\nExample:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    teir = \"core\"\n\nCorrected:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    tier = \"core\"";
    "E1003", "wrong value in `zex.toml`",
    "The value does not fit its key, or a key that must be there is missing (§38.2).\n\nExample:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    tier = \"os\"\n\nCorrected:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    tier = \"std\"";
    "E1004", "part of `zex.toml` that is not supported yet",
    "The table belongs to a later version.\n\nExample:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    [workspace]\n    members = [\"api\", \"worker\"]\n\nCorrected:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"";

    // ---- building
    "E1101", "the C compiler cannot guard the stack",
    "Below the stack of a program there is a guard: memory that faults when it is touched,\nso a program that runs out of stack stops with \"panic: stack overflow\". A function\nwith a large local value, such as a fixed array of many megabytes, could jump over the\nguard and write into other memory. So `zex build` asks the C compiler to touch every\npage of a large frame in order from the top: `-fstack-clash-protection` on Linux,\n`-fstack-check` on macOS. zex gives that flag itself, after those of `ZEX_CFLAGS`, and does\nnot rest on what a C compiler turns on by default. A C compiler that does not take that\nflag, or takes it and makes the same code, cannot build a program that keeps its memory\nsafe, and `zex build` stops. `zex doctor` says which compiler it found and what it said.\n\nExample:\n    $ CC=old-cc zex build app.zex\n\nCorrected:\n    $ CC=clang zex build app.zex";
    "E1102", "C library not found",
    "A C library named in `[link] libs` of `zex.toml` or with `@link` was not found, or\n`ZEX_LIB_DIRS` is wrong. zex looks for the file itself and gives the linker its path:\nfirst in the directories of `ZEX_LIB_DIRS`, in their order, then where the C compiler has\nits libraries (on macOS `usr/lib` of the SDK). For the library `z` that is `libz.so` or\n`libz.a` on Linux (only `libz.a` for a program that is linked static), and on macOS\n`libz.tbd`, `libz.dylib` or `libz.a`, in that order. `ZEX_LIB_DIRS` is split as `PATH` is, and each directory\nis an absolute path: an empty or a relative one is this error.\n\nExample:\n    $ ZEX_LIB_DIRS=vendor/lib zex build\n\nCorrected:\n    $ ZEX_LIB_DIRS=/opt/vendor/lib zex build";

    // ---- warnings
    "W0001", "annotation ignored",
    "This annotation has no effect: it is one of the language that this version does not\nuse yet, or one that zex does not know.\n\nExample:\n    @must_use\n    fc f(): int { 1 }\n\nCorrected:\n    fc f(): int { 1 }";
    "W0002", "unused variable",
    "A variable is declared but never used. Prefix the name with `_` to silence this.\n\nExample:\n    fix x = 5\n\nCorrected:\n    fix _x = 5               // or use it";
    "W0003", "unreachable match arm",
    "An arm can never match because earlier arms already cover every value it would.\n\nExample:\n    fix b = true\n    print(match b { _ -> 0, true -> 1 })\n\nCorrected:\n    fix b = true\n    print(match b { true -> 1, _ -> 0 })";
    "W0004", "`unsafe` without its reason",
    "Under `zex check --strict` every `unsafe { }` block needs a comment that says why\nthe code in it is sound, on the same line or right above. The comment starts with\nexactly `// SAFETY:` (§22.1).\n\nExample:\n    fc f(p: *int): int { unsafe { p.read() } }\n\nCorrected:\n    // SAFETY: p points to a local that is still alive\n    fc f(p: *int): int { unsafe { p.read() } }";

    // ---- packages and `zex bindgen`
    "E1103", "two sources for one package",
    "In a build a package is its name and the large number of its version. Two places ask\nfor the same one from two addresses, or at two commits that have no order (`rev`). Zex\ndoes not choose one silently (§38.3).\n\nExample:\n    $ zex add https://example.com/zex/html   # needs markdown from another address\n\nCorrected:\n    $ zex remove markdown     # the one of this package\n    $ zex add https://example.com/zex/html";
    "E1104", "tag does not fit the version",
    "The tag of a release is `v` and the `version` in the `zex.toml` of the package at that\ncommit (§38.3).\n\nExample:\n    $ zex add https://example.com/zex/markdown --tag stable\n\nCorrected:\n    $ zex add https://example.com/zex/markdown --tag v1.4.0";
    "E1105", "content of a package has changed",
    "What was fetched is not what `zex.lock` has the hash of: the files are others than when\nthe package was added. A tag may have been moved, or someone is between you and the\nrepository. Nothing is built from it. `zex vendor` writes the files in `vendor/` again\nwhen those were changed. It is also this error when `zex.lock` says that a package has no\n`unsafe`, no C functions or no C code, and the files have (§38.3).\n\nExample:\n    $ zex build\n\nCorrected:\n    $ zex remove markdown      # only when the change is meant to be there\n    $ zex add https://example.com/zex/markdown --tag v1.4.1";
    "E1106", "`zex.lock` does not fit `zex.toml`",
    "`zex.toml` asks for a package, a version or a feature that `zex.lock` does not have.\nOnly `zex add`, `zex remove` and `zex update` change `zex.lock`; a build uses it as it\nis (§38.3).\n\nExample:\n    $ zex build      # after editing [dependencies] by hand\n\nCorrected:\n    $ zex update";
    "E1107", "`zex.lock` has more than is needed",
    "With `--locked` the lock file has exactly the packages of the build (§38.3).\n\nExample:\n    $ zex build --locked\n\nCorrected:\n    $ zex update";
    "E1108", "files of a package not accepted",
    "A package has plain files and directories with names that mean the same on every\nsystem. Links, `..`, a file named `.git`, names that are not UTF-8, two names that\ndiffer only in the case of letters and names such as `A.ZEX` are refused, so that a package cannot reach\noutside of its directory (§38.3).\n\nExample:\n    $ zex add https://example.com/zex/links --tag v1.0.0\n\nCorrected:\n    $ zex add https://example.com/zex/links --tag v1.0.1";
    "E1109", "package is too large",
    "A package has at most 200 MB, 50,000 files and 50,000 directories, so that one cannot\nfill the disk. All that one command fetches has at most ten times as much. `--max-size`\ngives another limit on the size, not on the number of files, and only for the command\nit stands in: a larger package in the cache is refused too when a later command does\nnot have it (§38.3).\n\nExample:\n    $ zex add https://example.com/zex/models --tag v1.0.0\n\nCorrected:\n    $ zex add https://example.com/zex/models --tag v1.0.0 --max-size 500mb";
    "E1110", "git failed",
    "Packages are fetched with the `git` of the machine, which is missing or gave the error\nthat is shown. `zex doctor` shows whether there is one (§38.3).\n\nExample:\n    $ zex add https://example.com/zex/markdwon --tag v1.4.0\n\nCorrected:\n    $ zex add https://example.com/zex/markdown --tag v1.4.0";
    "E1111", "package is not at hand",
    "With `--offline` nothing is fetched, and this package is not in the cache nor in\n`vendor/`. `zex lsp` works like that always (§38.3).\n\nExample:\n    $ zex build --offline\n\nCorrected:\n    $ zex build";
    "E1112", "package of a higher tier",
    "A package can need only packages of its own tier or a lower one (§38.3): one of tier\n`core` needs `core`, one of tier `alloc` needs `core` and `alloc`.\n\nExample:\n    $ zex build      # tier = \"core\", and a package in [dependencies] of tier \"std\"\n\nCorrected:\n    $ zex build      # tier = \"std\"";
    "E1113", "package can do more than before",
    "The new version has `unsafe`, declares C functions or brings C code, and the one in\n`zex.lock` did not, or `zex update` brings a package that is new and has them. That may\nbe right, and it is also what an attack through a small update looks like, so someone\nhas to look at it. `zex add` and `zex remove` can change the version of another package\ntoo (§38.3).\n\nExample:\n    $ zex update markdown\n\nCorrected:\n    $ zex update markdown --allow markdown";
    "E1114", "`zex.lock` cannot be read",
    "The file is written by `zex add`, `zex remove` and `zex update`, not by hand. Here it has\na key or a value that they do not write, or it is of a newer version of Zex. A command\nthat reads the package says so even when the package needs no other.\n\nExample:\n    $ zex build      # zex.lock: lock = 99\n\nCorrected:\n    $ zex update     # after removing zex.lock";
    "E1115", "packages need each other",
    "A package needs itself, directly or through others. What both use goes into a third\npackage (§38.3).\n\nExample:\n    $ zex build      # a needs b, and b needs a\n\nCorrected:\n    $ zex build      # a and b need c";
    "E1116", "no package there",
    "The directory has no `zex.toml` and `src/lib.zex`: only a library can be used by other\npackages (§38.1). It is also this error when `zex update` is given a name that no\npackage of the build has.\n\nExample:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    [dependencies]\n    models = { path = \"../no_such_dir\" }\n\nCorrected:\n    $ zex new models --lib      # next to this package";
    "E1117", "no such tag or commit",
    "The repository has no tag or commit of that name (§38.3).\n\nExample:\n    $ zex add https://example.com/zex/markdown --tag v9.9.9\n\nCorrected:\n    $ zex add https://example.com/zex/markdown --tag v1.4.0";
    "E1118", "package has no such feature",
    "The features of a package are those under `[features]` in its `zex.toml` (§38.2).\n\nExample:\n    $ zex add https://example.com/zex/imaging --tag v0.9.2 --features webpp\n\nCorrected:\n    $ zex add https://example.com/zex/imaging --tag v0.9.2 --features webp";
    "E1119", "import of a package that is not asked for",
    "A package sees `std`, its own modules under `app`, and the packages of its\n`[dependencies]`; those of `[dev-dependencies]` only in the files of `tests/` (§38.1). What other\npackages need is not seen.\n\nExample:\n    // src/main.zex\n    import markdown\n\n    fc main() { }\n\nCorrected:\n    // src/main.zex\n    fc main() { }";
    "E1120", "command cannot change `zex.toml`",
    "`zex add` and `zex remove` change one entry and leave everything else of the file as it\nis. Here the entry is there already, is not there, or is written in a way they do not\nchange (§38.3).\n\nExample:\n    $ zex remove markdwon\n\nCorrected:\n    $ zex remove markdown";
    "E1121", "`zex.lock` or `zex.toml` leads out of the package",
    "`zex add`, `zex remove`, `zex update` and `zex vendor` write what a link named\n`zex.lock` or `zex.toml` leads to only when that file is in the package too. A project\nthat someone sends could otherwise have zex change the files of another one (§38.3).\n\nExample:\n    $ zex update      # zex.lock -> ../other/zex.lock\n\nCorrected:\n    $ zex update      # zex.lock is a file of the package";
    "E1122", "`ZEX_HOME` can be written by others",
    "Packages are kept in `ZEX_HOME` (`~/.zex` when it is not set) only while it and its\ndirectories are real directories, not links, of the user who runs zex, that neither\ntheir group nor others can write: anybody who can write there could put a package in\nplace of another. zex never changes the modes itself; the help says what does it.\nBuilds do not use the objects kept there either, and each of them says so (§39.2).\n\nExample:\n    $ zex update      # ~/.zex is drwxrwxr-x\n\nCorrected:\n    $ chmod go-w ~/.zex ~/.zex/*\n    $ zex update";
    "E1123", "`target` leads through a link to what zex did not make",
    "zex removes nothing by going through a link, and does not decide by what a directory\nholds. When `target`, a directory under it on the way to what zex makes, or a directory\nof the path typed to it (`zex build sub` with `sub -> ../other`), is a link and the\nstamp of this user is not there (`target/.zex-stamp`, with a copy in\n`ZEX_HOME/targets`), zex neither removes nor writes anything and stops. A project that\nsomeone sends could otherwise have zex remove files elsewhere. `zex clean` does not\nremove anything through a link either (§39.2).\n\nExample:\n    $ zex build       # target -> ../other\n\nCorrected:\n    $ rm target && zex build\n    $ mkdir ../mine && ZEX_TARGET_DIR=../mine zex build    # an empty directory of your own";
    "E1125", "others can write the output directory",
    "zex builds in `target/` only while it, each directory above it (by lstat, links\nincluded) and each directory under it that zex uses (of the machine, of the profile,\n`gen.c`, `gen.o`, `pgo`) belong to the user who runs zex or to root, and neither their\ngroup nor others can write them; above `target/` the sticky bit is enough (as on `/tmp`)\nwhen what is passed through in it is the user's. Otherwise anybody who can write there\ncould put an object in place of one zex made, or swap `target/` while zex builds, so zex\nbuilds in `ZEX_HOME/cache` instead, says so once for the project, and reads and runs\nnothing from `target/`; without a `ZEX_HOME` it can use, in a new temporary directory\nthat goes afterwards. E1125 is when not even that can be made. It also comes when a\nlevel changes while zex makes `target/` or removes what is in it: zex stops, removes\nnothing, and forgets the stamp of that `target/`, so once the modes are right what is\nthere is removed and built again. zex never changes the modes itself; the help says\nwhat does it (§39.2).\n\nExample:\n    $ TMPDIR=/shared zex build   # target/ is drwxrwxrwx, ZEX_HOME is drwxrwxr-x\n\nCorrected:\n    $ chmod go-w target ~/.zex\n    $ zex build";
    "E1126", "the lock of the output directory is not a file",
    "Every zex holds `target/.zex-stamp.lock` while it builds, and one that has to remove\nwhat is in `target/` waits until the others are done. When that file is a symbolic link,\nor not a file (a directory, a fifo), zex stops rather than build without the lock, and\nremoves nothing; `zex clean` too. A project that someone sends could otherwise have zex\nremove what another zex is building, or wait for ever (§39.2).\n\nExample:\n    $ zex build       # target/.zex-stamp.lock -> /dev/null\n\nCorrected:\n    $ rm target/.zex-stamp.lock && zex build";
    "E1127", "a name of zex on what zex cannot remove",
    "When the stamp of `target/` is not the same, and in `zex clean`, zex removes only files\nand links with the names it gives to what it makes, in the directories it names\n(`gen.c`, `gen.o`, `pgo` of each profile); everything else stays. Something with such a\nname that is not a file or a link (a directory, a fifo, a device), or a file that is\nstill there after zex removed it, is not removed: zex stops, and uses nothing in that\n`target/` (§39.2).\n\nExample:\n    $ zex build       # target/debug/gen.o/0123456789abcdef0123456789abcdef.o/ is a directory\n\nCorrected:\n    $ mv target/debug/gen.o/0123456789abcdef0123456789abcdef.o ~/kept && zex build";
    "E1128", "`--pgo` where others can write the output directory",
    "`zex build --pgo` runs a command, and the command runs the program. When others can\nwrite `target/` or a directory above it, zex builds in `ZEX_HOME/cache` and runs\nnothing from `target/`, but it cannot know what a command runs: a script, `sh -c`, or\nanother spelling of the path could start a program that someone else put in\n`target/release/`. So `--pgo` is refused there, before anything is built. Make\n`target/` safe, or build elsewhere (§39.2). With umask 002, as on Ubuntu, the group can\nwrite every new directory; `chmod g-w` on those that the error names is enough then.\n\nExample:\n    $ zex build --release --pgo ./bench.sh     # target/ is drwxrwxrwx\n\nCorrected:\n    $ chmod go-w target && zex build --release --pgo ./bench.sh\n    $ ZEX_TARGET_DIR=~/build/app zex build --release --pgo ./bench.sh";
    "E1129", "address of a package not accepted",
    "A package comes from `https://...`, `ssh://...` or `user@host:path`. Another kind of\naddress, one with a password in it, or one that git could take for an option is refused\nbefore git sees it. So is a commit after `--rev` that is not written in full (40 or 64\ndigits from `0` to `f`). A directory is given with `path` (§38.3).\n\nExample:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    [dependencies]\n    markdown = { git = \"file:///srv/markdown\", tag = \"v1.4.0\" }\n\nCorrected:\n    # zex.toml\n    [package]\n    name = \"shop\"\n    version = \"0.1.0\"\n    # with the address it has on the network:\n    # markdown = { git = \"https://example.com/zex/markdown\", tag = \"v1.4.0\" }";
    "E1130", "package has another name",
    "The name in `[dependencies]` is the one in the `zex.toml` of the package (§38.3).\n\nExample:\n    $ zex build      # zex.toml: md = { path = \"../markdown\" }\n\nCorrected:\n    $ zex build      # zex.toml: markdown = { path = \"../markdown\" }";
    "E1131", "the C compiler did not finish",
    "The C compiler, or a program that it started (`cc1` of gcc, the frontend of clang, the\nlinker), was stopped by a signal, got no more memory, or could not be started. It did\nnot refuse the code, so there may be nothing wrong with the program. zex keeps nothing\nof what was half made: once the cause is gone, the same command builds it.\n\nSIGKILL usually comes from the system when memory is short. Free some memory and build\nagain; to split a very long function can help too, as a C compiler can need much memory\nfor one. SIGSEGV, SIGABRT, SIGILL, SIGBUS, SIGFPE and SIGTRAP mean that the compiler\ncrashed. That is usually a fault in the C compiler, though the C code that it was\ngiven, also what zex wrote, may have set it off: another version, or another compiler\nin `CC`, may do. On Linux `zex bindgen` lets the C compiler use 4096 MB of memory at\nmost, and one that needs more often crashes: there a header that includes less may do.\ngcc says it when it gets no more memory, and ends by itself. When a program could not\nbe started, the machine had no room for one more, or the C compiler is not installed\nwhole.\n\nExample:\n    $ zex build       # while other programs use nearly all the memory\n\nCorrected:\n    $ zex build       # once they have ended";
    "E1201", "header cannot be read",
    "`zex bindgen` has the C compiler expand the header, and the compiler refuses it, or the\nfile cannot be read. What the compiler said is shown. Directories for `#include` are\ngiven with `-I`, macros with `-D` (§23).\n\nExample:\n    $ zex bindgen no_such_file.h\n\nCorrected:\n    $ zex bindgen -I /opt/sqlite/include /opt/sqlite/include/sqlite3.h";
    "E1202", "header is over a limit",
    "After the C compiler expanded it the header has more than 256 MB, more than 1,048,576\ndeclarations or types, or declarations that are nested more than 256 deep; the result\nhas more than 65,536 declarations and fields, for which `--allow` takes a part; or the C\ncompiler did not end in 60 seconds (§23).\n\nExample:\n    $ zex bindgen deep.h\n\nCorrected:\n    $ zex bindgen sqlite3.h";
    "E1203", "declarations do not fit the header",
    "The C compiler compared what `zex bindgen` made with the header itself, and something\ndiffers: a size, the place of a field, the type of a function. Nothing is written, as\nsuch a declaration would corrupt memory. This is a bug in `zex`; `--block <prefix>`\nleaves the declaration out (§23).\n\nExample:\n    $ zex bindgen strange.h\n\nCorrected:\n    $ zex bindgen strange.h --block strange_fn";
    "E1204", "nothing to translate",
    "Of what was asked for, the header declares nothing: no name begins with the prefix\nafter `--allow`, or there is no `enum` of the name after `--enum-choice`, or one with\ntwo names for one number, which no choice has. A header can also consist only of\n`#include`: what those files declare needs `--include` (§23).\n\nExample:\n    $ zex bindgen sqlite3.h --allow sqlite4_\n\nCorrected:\n    $ zex bindgen sqlite3.h --allow sqlite3_";

    // ---- zex bundle, std.ui.webview
    "E1400", "`zex bundle` has nothing to make",
    "`zex bundle` makes an app of macOS, on macOS, from a package whose `zex.toml` has a\n`[bundle]` table with an `id` (§37.9).\n\nExample:\n    $ zex bundle --target linux-x64\n\nCorrected:\n    $ zex bundle --target macos-arm64";
    "E1401", "id of the app not accepted",
    "`[bundle] id` is two or more parts of `A-Z a-z 0-9 -` joined by `.`, at most 155\ncharacters, as macOS wants it (§37.9).\n\nExample:\n    $ zex bundle      # zex.toml: [bundle] id = \"notes\"\n\nCorrected:\n    $ zex bundle      # zex.toml: [bundle] id = \"com.example.notes\"";
    "E1402", "name or version of the app not accepted",
    "`[bundle] name` has 1 to 64 characters, does not start with `.` or `-`, and has no `/`,\n`:`, `\\`, control character or mark of writing direction. `version` is one to three\nnumbers of at most 9 digits joined by `.` (§37.9).\n\nExample:\n    $ zex bundle      # zex.toml: [bundle] name = \"Notes/2\"\n\nCorrected:\n    $ zex bundle      # zex.toml: [bundle] name = \"Notes 2\"";
    "E1403", "icon of the app not accepted",
    "`[bundle] icon` is a PNG file of the package, named by a relative path with no `.` or\n`..`, not through a symbolic link, of at most 16 MiB (§37.9).\n\nExample:\n    $ zex bundle      # zex.toml: [bundle] icon = \"../logo.png\"\n\nCorrected:\n    $ zex bundle      # zex.toml: [bundle] icon = \"assets/logo.png\"";
    "E1404", "a tool of the system failed",
    "`zex bundle` runs `/usr/bin/sips`, `iconutil`, `codesign`, `ditto` and `hdiutil` by\ntheir full paths, never from `PATH`. One of them failed or is missing; what it said is\nshown. It is also this error when a file of the app cannot be written, or when\n`bundle/` or the app in `target/` is a symbolic link (§37.9).\n\nExample:\n    $ zex bundle\n\nCorrected:\n    $ zex bundle --no-dmg      # when only the disk image cannot be made";
    "E1405", "`Info.plist` not accepted",
    "`/usr/bin/plutil -lint` refused the `Info.plist` that `zex bundle` wrote. This is a bug\nin `zex` (§37.9).\n\nExample:\n    $ zex bundle\n\nCorrected:\n    $ zex bundle      # with what `plutil` said, in a report of the bug";
    "E1406", "part of `[bundle]` not made yet",
    "`file_types` and `url_schemes` are not put into the app in this version: the window\ncannot receive the files or addresses yet (§37.9).\n\nExample:\n    $ zex bundle      # zex.toml: [bundle] url_schemes = [\"notes\"]\n\nCorrected:\n    $ zex bundle      # without url_schemes";
    "E1450", "program of `std.ui.webview` without pages",
    "A program that uses `std.ui.webview` serves the pages of the directory that `[ui] dir`\nnames; there is none (§37.9). This version of Zex has no `std.ui.webview` yet (E0906),\nso no program gives this error.\n\nExample:\n    $ zex build      # zex.toml without [ui]\n\nCorrected:\n    $ zex build      # zex.toml: [ui] dir = \"ui\"";
    "E1451", "directory of the pages not accepted",
    "`[ui] dir` is a directory inside the package and not the package itself: a relative\npath with no `.` or `..`, whose parts do not start with `.` (§37.9). This version of\nZex has no `std.ui.webview` yet (E0906), so no program gives this error.\n\nExample:\n    $ zex build      # zex.toml: [ui] dir = \".\"\n\nCorrected:\n    $ zex build      # zex.toml: [ui] dir = \"ui\"";
    "E1452", "symbolic link among the pages",
    "No link is followed in the directory of the pages, also one that points inside it, and\na file with a second name (a hard link) is refused: what is served is what the\ndirectory holds (§37.9). This version of Zex has no `std.ui.webview` yet (E0906), so no\nprogram gives this error.\n\nExample:\n    $ zex build      # ui/shared -> ../shared\n\nCorrected:\n    $ zex build      # ui/shared is a copy";
    "E1453", "file that cannot be a page",
    "A page has one of the extensions css, html, ico, jpg, js, json, mjs, png, svg, txt,\nwebp, woff2, and a name of `A-Z a-z 0-9 . _ -`. `zex.toml`, code of Zex and other files\nnever go into the app. Names that start with `.` are left out (§37.9). This version of\nZex has no `std.ui.webview` yet (E0906), so no program gives this error.\n\nExample:\n    $ zex build      # ui/notes.zex\n\nCorrected:\n    $ zex build      # notes.zex in src/";
    "E1454", "address in `[ui]` not accepted",
    "`[ui] open` takes `https://host[:port][/path]`, `connect` and `img` take\n`https://host[:port]`: no `user@`, query, `%`, wildcard or other scheme (§37.9). This\nversion of Zex has no `std.ui.webview` yet (E0906), so no program gives this error.\n\nExample:\n    $ zex build      # zex.toml: [ui] open = [\"https://example.com@evil.test\"]\n\nCorrected:\n    $ zex build      # zex.toml: [ui] open = [\"https://example.com/docs/\"]";
    "E1455", "pages too large",
    "The pages are at most 4096 files of at most 16 MiB each and 64 MiB together, with paths\nof at most 1000 bytes (§37.9). This version of Zex has no `std.ui.webview` yet (E0906),\nso no program gives this error.\n\nExample:\n    $ zex build      # ui/video.webp of 200 MiB\n\nCorrected:\n    $ zex build      # the video served from a server named in [ui] connect";
}

/// Codes with no message yet that mustn't be used for anything else: the tail end
/// of the range set aside for typed annotations.
pub const RESERVED: &[&str] = &["E1546", "E1547"];

pub fn lookup(code: &str) -> Option<&'static CodeInfo> {
    CODES.iter().find(|c| c.code.eq_ignore_ascii_case(code))
}

pub fn title(code: &str) -> &'static str {
    lookup(code).map(|c| c.title).unwrap_or("error")
}

/// Generates the full text of `docs/ERRORS.md`.
pub fn errors_markdown() -> String {
    let mut out = String::from(
        "# Zex error codes\n\nGenerated from the table in `compiler/zex_syntax/src/codes.rs` by \
         `zex explain --markdown`. Don't edit this file by hand.\n\nRanges: `E01xx` tokens, `E02xx` syntax, \
         `E03xx` names and modules, `E04xx` types, `E05xx` mutability and ownership, `E06xx` \
         `match` and control flow, `E07xx` flow checks of ownership and borrows, `unsafe`, FFI and layout, `E08xx` \
         constant evaluation and flags of the C compiler, `E09xx` not supported in this version, `E10xx` `zex.toml`, `E11xx` \
         dependencies, `zex.lock`, the C compiler, C libraries and the build directory, `E12xx` `zex bindgen`, `E14xx` `zex bundle` and `std.ui.webview`, `W0xxx` warnings.\n",
    );
    out.push_str(&format!(
        "\nReserved for typed annotations in a later version, not used by any message yet: `{}`. They keep their numbers.\n",
        RESERVED.join("`, `")
    ));
    for c in CODES {
        out.push_str(&format!(
            "\n## {}: {}\n\n```text\n{}\n```\n",
            c.code, c.title, c.explain
        ));
    }
    out
}
